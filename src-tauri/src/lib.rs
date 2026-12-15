use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddr, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager, RunEvent, Runtime,
};
use tauri_plugin_opener::OpenerExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x08000000;

pub const GATEWAY_PORT: u16 = 18789;

/// A closed loopback port can take seconds to refuse on Windows, so never wait on the OS default
const PORT_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// How much of a log file is read to show its last lines
const LOG_TAIL_MAX_BYTES: u64 = 256 * 1024;

/// Maximum log lines an IPC caller may request in one call
const MAX_LOG_LINES: usize = 2_000;

/// Maximum config file size read when extracting the gateway auth token (1 MiB)
const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;

/// How often the tray status line is re-checked
const TRAY_STATUS_INTERVAL: Duration = Duration::from_secs(3);

/// The gateway process this app spawned. Kept so a second start cannot race the first one, and so
/// the process is terminated/reaped cleanly on stop or app exit.
static GATEWAY_CHILD: Mutex<Option<Child>> = Mutex::new(None);

/// Prevents concurrent start attempts without holding `GATEWAY_CHILD` across file I/O or spawn().
static GATEWAY_START_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Shutdown coordination for the background tray status monitor thread.
static SHUTDOWN_LOCK: Mutex<bool> = Mutex::new(false);
static SHUTDOWN_CV: Condvar = Condvar::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayControlAction {
    Stop,
    Restart,
}

impl GatewayControlAction {
    fn as_arg(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Restart => "restart",
        }
    }
}

/// Bounded O(1)-push / O(1)-evict ring buffer for streaming gateway log lines.
#[derive(Debug, Clone)]
pub struct LogRingBuffer {
    lines: VecDeque<String>,
    capacity: usize,
}

impl LogRingBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            lines: VecDeque::with_capacity(capacity.min(MAX_LOG_LINES)),
            capacity,
        }
    }

    pub fn push_line(&mut self, line: impl Into<String>) {
        if self.capacity == 0 {
            return;
        }
        if self.lines.len() == self.capacity {
            self.lines.pop_front();
        }
        self.lines.push_back(line.into());
    }

    pub fn push_chunk(&mut self, chunk: &str) {
        if self.capacity == 0 {
            return;
        }
        for line in chunk.lines() {
            let clean = sanitize_log_output(line);
            self.push_line(clean.into_owned());
        }
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn clear(&mut self) {
        self.lines.clear();
    }

    pub fn render_tail(&self, max_lines: usize) -> String {
        if max_lines == 0 || self.lines.is_empty() {
            return String::new();
        }
        let skip = self.lines.len().saturating_sub(max_lines);
        let slice_iter = self.lines.iter().skip(skip);
        let total_bytes: usize = slice_iter
            .clone()
            .map(|s| s.len() + 1)
            .sum::<usize>()
            .saturating_sub(1);
        let mut out = String::with_capacity(total_bytes);
        for (idx, line) in slice_iter.enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(line);
        }
        out
    }
}

struct StartFlightGuard;

impl StartFlightGuard {
    fn try_acquire() -> Option<Self> {
        GATEWAY_START_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for StartFlightGuard {
    fn drop(&mut self) {
        GATEWAY_START_IN_FLIGHT.store(false, Ordering::Release);
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GatewayDiagnostics {
    pub openclaw_installed: bool,
    pub gateway_running: bool,
    pub gateway_port: u16,
    pub dashboard_url: String,
    pub openclaw_version: Option<String>,
    pub profile_name: Option<String>,
    pub log_path: String,
    pub error_log_path: String,
}

fn openclaw_home_dir() -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or("Could not find home directory")?;
    let openclaw_dir = home.join(".openclaw");
    if !openclaw_dir.exists() {
        fs::create_dir_all(&openclaw_dir)
            .map_err(|e| format!("Failed to create OpenClaw directory: {e}"))?;
        // It will hold the gateway token and logs: keep it private when this app creates it
        restrict_to_owner(&openclaw_dir, 0o700);
    }
    Ok(openclaw_dir)
}

/// Best-effort owner-only permissions
#[cfg(unix)]
fn restrict_to_owner(path: &Path, mode: u32) {
    if let Err(e) = fs::set_permissions(path, fs::Permissions::from_mode(mode)) {
        eprintln!("Could not restrict permissions on {}: {e}", path.display());
    }
}

/// The user profile ACL already keeps these paths private on Windows
#[cfg(not(unix))]
fn restrict_to_owner(_path: &Path, _mode: u32) {}

fn reject_symlink(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("Refusing to follow symlink at {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn gateway_log_paths() -> Result<(PathBuf, PathBuf), String> {
    let openclaw_dir = openclaw_home_dir()?;
    Ok((
        openclaw_dir.join("gateway.log"),
        openclaw_dir.join("gateway_error.log"),
    ))
}

/// Build a command that never opens a console window on Windows
fn hidden_command(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(target_os = "windows")]
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

/// CLIs installed by npm are `.cmd` shims on Windows. `Command` only resolves `.exe` files by
/// bare name, so those have to go through `cmd /c`.
fn shim_command(name: &str) -> Command {
    #[cfg(target_os = "windows")]
    {
        let mut command = hidden_command("cmd");
        command.args(["/c", name]);
        command
    }
    #[cfg(not(target_os = "windows"))]
    {
        hidden_command(name)
    }
}

fn openclaw_command() -> Command {
    shim_command("openclaw")
}

fn npm_command() -> Command {
    shim_command("npm")
}

fn run_openclaw_output(args: &[&str]) -> Result<std::process::Output, String> {
    openclaw_command()
        .args(args)
        .output()
        .map_err(|e| format!("Failed to run openclaw {}: {}", args.join(" "), e))
}

fn run_openclaw_gateway_control(action: GatewayControlAction) -> Result<String, String> {
    let arg = action.as_arg();
    let output = run_openclaw_output(&["daemon", arg])?;
    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if stdout.is_empty() {
            Ok(format!("Gateway {arg} command sent"))
        } else {
            Ok(stdout)
        }
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            Err(format!("openclaw daemon {arg} failed"))
        } else {
            Err(stderr)
        }
    }
}

/// Start a fresh log file with owner-only permissions at creation time and return a handle in
/// append mode. An append handle always writes at the real end of the file, so clearing the log
/// while the gateway runs cannot leave a hole in it.
fn open_fresh_log(path: &Path) -> std::io::Result<fs::File> {
    reject_symlink(path)?;
    {
        let mut create_opts = OpenOptions::new();
        create_opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        create_opts.mode(0o600);
        let _ = create_opts.open(path)?;
    }
    // Enforce 0600 on pre-existing files as well (verbose gateway output can include URLs)
    restrict_to_owner(path, 0o600);
    OpenOptions::new().append(true).open(path)
}

fn truncate_log_file_safely(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    reject_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.write(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let _ = opts.open(path)?;
    restrict_to_owner(path, 0o600);
    Ok(())
}

fn lock_gateway_child() -> MutexGuard<'static, Option<Child>> {
    // A poisoned lock only means another thread panicked while holding it; the slot is still usable
    GATEWAY_CHILD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// True while the tracked process is alive. Once it has exited it is reaped and the slot cleared.
fn child_still_running(slot: &mut Option<Child>) -> bool {
    let alive = slot
        .as_mut()
        .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
    if !alive {
        *slot = None;
    }
    alive
}

/// Terminate and reap a tracked foreground gateway process without holding the global mutex
/// across `kill()`/`wait()` syscalls. Returns `true` if a live child was terminated.
fn terminate_child_handle(child: &mut Child) -> bool {
    match child.try_wait() {
        Ok(Some(_)) => false,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            true
        }
        Err(_) => false,
    }
}

fn terminate_tracked_gateway_child() -> bool {
    let child = {
        let mut slot = lock_gateway_child();
        slot.take()
    };
    let Some(mut child) = child else {
        return false;
    };
    terminate_child_handle(&mut child)
}

fn shutdown_background_resources() {
    {
        let mut stopped = SHUTDOWN_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *stopped = true;
    }
    SHUTDOWN_CV.notify_all();
    terminate_tracked_gateway_child();
}

fn start_gateway_foreground_to_logs() -> Result<(), String> {
    let Some(_flight_guard) = StartFlightGuard::try_acquire() else {
        // Another thread is already spawning the gateway
        return Ok(());
    };

    {
        let mut slot = lock_gateway_child();
        if child_still_running(&mut slot) {
            return Ok(());
        }
    }

    let (log_path, error_log_path) = gateway_log_paths()?;

    let stdout_file =
        open_fresh_log(&log_path).map_err(|e| format!("Failed to open gateway log file: {e}"))?;
    let stderr_file = open_fresh_log(&error_log_path)
        .map_err(|e| format!("Failed to open gateway error log file: {e}"))?;

    let child = openclaw_command()
        .args(["gateway", "--port", &GATEWAY_PORT.to_string(), "--verbose"])
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .map_err(|e| format!("Failed to start gateway: {e}"))?;

    let mut slot = lock_gateway_child();
    *slot = Some(child);
    Ok(())
}

fn detect_openclaw_version() -> Option<String> {
    let output = run_openclaw_output(&["--version"]).ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Read the gateway token from OpenClaw config file
fn read_gateway_token() -> Option<String> {
    let home = dirs::home_dir()?;
    let config_path = home.join(".openclaw").join("openclaw.json");

    if !config_path.exists() {
        let legacy_path = home.join(".clawdbot").join("clawdbot.json");
        if legacy_path.exists() {
            return read_token_from_file(&legacy_path);
        }
        return None;
    }

    read_token_from_file(&config_path)
}

fn read_token_from_file(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CONFIG_FILE_BYTES {
        return None;
    }
    let content = fs::read_to_string(path).ok()?;
    parse_gateway_token(&content)
}

/// Extract `gateway.auth.token` from the contents of an OpenClaw config file, rejecting empty or
/// control-character tokens.
pub fn parse_gateway_token(content: &str) -> Option<String> {
    let json: Value = serde_json::from_str(content).ok()?;
    let token = json
        .get("gateway")
        .and_then(|g| g.get("auth"))
        .and_then(|a| a.get("token"))
        .and_then(|t| t.as_str())?;
    let trimmed = token.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_string())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GatewayStatus {
    pub running: bool,
    pub port: u16,
    pub dashboard_url: String,
}

fn dashboard_base_url() -> String {
    format!("http://127.0.0.1:{GATEWAY_PORT}/")
}

/// Append the gateway auth token (URL-encoded) to the dashboard URL when available
pub fn build_dashboard_url(base_url: &str, token: Option<&str>) -> String {
    match token {
        Some(token) => format!("{}?token={}", base_url, urlencoding::encode(token)),
        None => base_url.to_string(),
    }
}

/// Validate that a dashboard navigation URL strictly targets the local loopback gateway port.
/// Prevents SSRF or unexpected scheme/host navigation.
pub fn validate_loopback_dashboard_url(
    raw_url: &str,
    expected_port: u16,
) -> Result<tauri::Url, String> {
    let parsed = raw_url
        .parse::<tauri::Url>()
        .map_err(|e| format!("Invalid dashboard URL: {e}"))?;
    if parsed.scheme() != "http" {
        return Err(format!(
            "Refusing non-http dashboard URL scheme: {}",
            parsed.scheme()
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Refusing dashboard URL with embedded credentials".to_string());
    }
    let host_ok = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost"));
    if !host_ok {
        return Err(format!(
            "Refusing non-loopback dashboard host: {:?}",
            parsed.host_str()
        ));
    }
    if parsed.port_or_known_default() != Some(expected_port) {
        return Err(format!(
            "Refusing dashboard URL on unexpected port: {:?}",
            parsed.port_or_known_default()
        ));
    }
    Ok(parsed)
}

/// Zero-copy reverse byte scan returning the last `max_lines` lines of `content` without
/// allocating a `Vec<&str>` over the full buffer.
pub fn tail_lines_slice(content: &str, max_lines: usize) -> &str {
    if max_lines == 0 || content.is_empty() {
        return "";
    }
    // Match `str::lines()` behavior: ignore a single trailing `\n` (and preceding `\r`).
    let mut end = content.len();
    let bytes = content.as_bytes();
    if end > 0 && bytes[end - 1] == b'\n' {
        end -= 1;
        if end > 0 && bytes[end - 1] == b'\r' {
            end -= 1;
        }
    }
    if end == 0 {
        return "";
    }

    let mut remaining = max_lines;
    let mut pos = end;
    while pos > 0 {
        pos -= 1;
        if bytes[pos] == b'\n' {
            remaining -= 1;
            if remaining == 0 {
                return &content[pos + 1..end];
            }
        }
    }
    &content[..end]
}

/// Return the last `max_lines` lines of `content`, normalizing `\r\n` only when `\r` is present.
pub fn tail_lines(content: &str, max_lines: usize) -> String {
    let slice = tail_lines_slice(content, max_lines);
    if !slice.as_bytes().contains(&b'\r') {
        return slice.to_string();
    }
    slice.replace("\r\n", "\n")
}

/// Strip ANSI escape sequences (CSI, OSC, and 2-byte ESC codes) in a single linear pass.
/// Zero-copy (`Cow::Borrowed`) when no ESC (`0x1B`) byte is present.
pub fn strip_ansi_cow(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let Some(first_esc) = bytes.iter().position(|&b| b == 0x1b) else {
        return Cow::Borrowed(input);
    };

    let mut out = String::with_capacity(input.len());
    out.push_str(&input[..first_esc]);
    let mut i = first_esc;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    // CSI sequence: ESC [ <param/intermediate>* <final 0x40..=0x7E>
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' => {
                    // OSC sequence terminated by BEL (0x07) or ST (ESC \)
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    // 2-byte escape sequence
                    i += 1;
                }
            }
        } else {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != 0x1b {
                i += 1;
            }
            out.push_str(&input[start..i]);
        }
    }
    Cow::Owned(out)
}

fn is_token_value_byte(b: u8) -> bool {
    !matches!(
        b,
        b' ' | b'\t' | b'\r' | b'\n' | b'&' | b'#' | b'"' | b'\'' | b')' | b']' | b'>' | b','
    )
}

fn matches_ascii_prefix_ignore_case(haystack: &[u8], offset: usize, needle_lower: &[u8]) -> bool {
    if offset + needle_lower.len() > haystack.len() {
        return false;
    }
    haystack[offset..offset + needle_lower.len()]
        .iter()
        .zip(needle_lower.iter())
        .all(|(&h, &n)| h.to_ascii_lowercase() == n)
}

/// Redact gateway auth tokens (`?token=...`, `&token=...`, `Bearer ...`) from verbose log lines.
/// Zero-copy (`Cow::Borrowed`) when no sensitive marker appears in `input`.
pub fn redact_sensitive_log_data(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    // Fast scan for either '=' (token=) or ' ' (Bearer ) before doing deeper matching
    let mut i = 0;
    let mut first_match = None;
    while i < bytes.len() {
        let b = bytes[i].to_ascii_lowercase();
        if (b == b't' && matches_ascii_prefix_ignore_case(bytes, i, b"token="))
            || (b == b'b' && matches_ascii_prefix_ignore_case(bytes, i, b"bearer "))
        {
            first_match = Some(i);
            break;
        }
        i += 1;
    }
    let Some(start_match) = first_match else {
        return Cow::Borrowed(input);
    };

    let mut out = String::with_capacity(input.len());
    out.push_str(&input[..start_match]);
    i = start_match;
    while i < bytes.len() {
        let b = bytes[i].to_ascii_lowercase();
        if b == b't' && matches_ascii_prefix_ignore_case(bytes, i, b"token=") {
            out.push_str(&input[i..i + 6]);
            i += 6;
            let val_start = i;
            while i < bytes.len() && is_token_value_byte(bytes[i]) {
                i += 1;
            }
            if i > val_start {
                out.push_str("[REDACTED]");
            }
        } else if b == b'b' && matches_ascii_prefix_ignore_case(bytes, i, b"bearer ") {
            out.push_str(&input[i..i + 7]);
            i += 7;
            let val_start = i;
            while i < bytes.len() && is_token_value_byte(bytes[i]) {
                i += 1;
            }
            if i > val_start {
                out.push_str("[REDACTED]");
            }
        } else {
            let ch_start = i;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                if matches!(c, b't' | b'T' | b'b' | b'B') {
                    break;
                }
                i += 1;
            }
            out.push_str(&input[ch_start..i]);
        }
    }
    Cow::Owned(out)
}

/// Strip ANSI escape sequences and redact leaked auth tokens with zero allocations on clean logs.
pub fn sanitize_log_output(input: &str) -> Cow<'_, str> {
    match strip_ansi_cow(input) {
        Cow::Borrowed(clean) => redact_sensitive_log_data(clean),
        Cow::Owned(stripped) => match redact_sensitive_log_data(&stripped) {
            Cow::Borrowed(_) => Cow::Owned(stripped),
            Cow::Owned(redacted) => Cow::Owned(redacted),
        },
    }
}

/// Read the last `max_lines` lines of a log without loading the whole file: only the final
/// `max_bytes` are read into a single pre-sized buffer, invalid UTF-8 is replaced lossily,
/// ANSI codes are stripped, and leaked tokens are redacted.
pub fn read_log_tail(path: &Path, max_lines: usize, max_bytes: u64) -> std::io::Result<String> {
    if max_lines == 0 {
        return Ok(String::new());
    }
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(max_bytes);
    let expected_len = (len - start) as usize;
    file.seek(SeekFrom::Start(start))?;

    let mut bytes = Vec::with_capacity(expected_len);
    file.take(max_bytes).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);

    // A read that starts mid-file almost always starts mid-line: drop that partial first line
    let visible: &str = if start > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &text
    };
    let tail_slice = tail_lines_slice(visible, max_lines);
    let sanitized = sanitize_log_output(tail_slice);
    if sanitized.as_bytes().contains(&b'\r') {
        Ok(sanitized.replace("\r\n", "\n"))
    } else {
        Ok(sanitized.into_owned())
    }
}

/// Gateway output, followed by the error log when that has any content. Startup failures are
/// written to stderr, so without this the log panel would show nothing useful for them.
pub fn compose_gateway_logs(output: &str, errors: &str) -> String {
    if errors.trim().is_empty() {
        return output.to_string();
    }
    let mut buf = String::with_capacity(output.len() + errors.len() + 34);
    buf.push_str(output);
    buf.push_str("\n\n===== gateway_error.log =====\n");
    buf.push_str(errors);
    buf.trim().to_string()
}

/// Check whether something accepts connections on a loopback port, waiting at most `timeout`
fn is_port_open(port: u16, timeout: Duration) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, timeout).is_ok()
}

/// Check if the OpenClaw gateway is running by probing the port
fn is_gateway_running() -> bool {
    is_port_open(GATEWAY_PORT, PORT_PROBE_TIMEOUT)
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file())
        .unwrap_or(false)
}

/// Fast in-process `PATH` executable lookup that avoids spawning `which`/`where` subprocesses.
/// Rejects names containing path separators to prevent unintended traversal.
pub fn find_executable_in_path_with(program: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    if program.is_empty()
        || program.contains('/')
        || program.contains('\\')
        || program.contains('\0')
    {
        return None;
    }
    let path_var = path_var?;

    #[cfg(target_os = "windows")]
    let extensions: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(|ext| ext.to_string())
        .collect();

    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let direct = dir.join(program);
        if is_executable_file(&direct) {
            return Some(direct);
        }
        #[cfg(target_os = "windows")]
        {
            for ext in &extensions {
                let with_ext = dir.join(format!("{program}{ext}"));
                if is_executable_file(&with_ext) {
                    return Some(with_ext);
                }
            }
        }
    }
    None
}

/// Sort nvm version directory names (`v22.3.0`) newest first
#[cfg(not(target_os = "windows"))]
fn sort_node_versions_newest_first(mut names: Vec<String>) -> Vec<String> {
    fn version_key(name: &str) -> Vec<u32> {
        name.trim_start_matches('v')
            .split('.')
            .filter_map(|part| part.parse().ok())
            .collect()
    }
    names.sort_by_key(|name| std::cmp::Reverse(version_key(name)));
    names
}

/// Directories where Node, npm and globally installed CLIs usually live
#[cfg(not(target_os = "windows"))]
fn extra_path_candidates(home: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/home/linuxbrew/.linuxbrew/bin"),
        home.join(".npm-global/bin"),
        home.join(".local/bin"),
        home.join(".volta/bin"),
        home.join(".bun/bin"),
        home.join("Library/pnpm"),
        home.join(".local/share/pnpm"),
        home.join(".local/share/fnm/aliases/default/bin"),
        home.join("Library/Application Support/fnm/aliases/default/bin"),
    ];

    // nvm keeps one directory per installed Node version
    let nvm_versions = home.join(".nvm/versions/node");
    if let Ok(entries) = fs::read_dir(&nvm_versions) {
        let names = entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        for name in sort_node_versions_newest_first(names) {
            candidates.push(nvm_versions.join(name).join("bin"));
        }
    }

    candidates
}

/// Append each candidate that exists and is not already listed, keeping the current order first
#[cfg(not(target_os = "windows"))]
fn merge_path_dirs(
    current: Vec<PathBuf>,
    candidates: Vec<PathBuf>,
    exists: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut merged = current;
    for dir in candidates {
        if exists(&dir) && !merged.contains(&dir) {
            merged.push(dir);
        }
    }
    merged
}

/// Apps launched from Finder or a desktop launcher do not inherit the login shell `PATH`, so
/// `openclaw`, `npm` and `node` installed through Homebrew, nvm, volta and friends are not found.
/// Append the usual locations once at startup; every command this app spawns inherits them.
#[cfg(not(target_os = "windows"))]
fn augment_process_path() {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let current: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let merged = merge_path_dirs(current, extra_path_candidates(&home), Path::is_dir);
    match std::env::join_paths(merged) {
        Ok(path) => std::env::set_var("PATH", path),
        Err(e) => eprintln!("Could not extend PATH: {e}"),
    }
}

/// Run blocking work (process spawns, socket and file IO) on the blocking thread pool. Commands
/// that are not `async` run on the main thread, where this work would freeze the window and tray.
async fn run_blocking<T, F>(task: F) -> Result<T, String>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|e| format!("Background task failed: {e}"))
}

fn gateway_status() -> GatewayStatus {
    GatewayStatus {
        running: is_gateway_running(),
        port: GATEWAY_PORT,
        dashboard_url: dashboard_base_url(),
    }
}

/// Get the current gateway status
#[tauri::command]
async fn get_gateway_status() -> Result<GatewayStatus, String> {
    run_blocking(gateway_status).await
}

fn start_gateway_blocking() -> Result<String, String> {
    if is_gateway_running() {
        return Ok("Gateway is already running".to_string());
    }

    start_gateway_foreground_to_logs()?;

    Ok("Gateway starting...".to_string())
}

/// Start the OpenClaw gateway
#[tauri::command]
async fn start_gateway() -> Result<String, String> {
    run_blocking(start_gateway_blocking).await?
}

fn stop_gateway_blocking() -> Result<String, String> {
    let stopped_tracked = terminate_tracked_gateway_child();
    match run_openclaw_gateway_control(GatewayControlAction::Stop) {
        Ok(msg) => Ok(msg),
        Err(_) if stopped_tracked => Ok("Gateway stopped".to_string()),
        Err(err) => Err(err),
    }
}

/// Stop the OpenClaw gateway
#[tauri::command]
async fn stop_gateway() -> Result<String, String> {
    run_blocking(stop_gateway_blocking).await?
}

fn restart_gateway_blocking() -> Result<String, String> {
    let stopped_tracked = terminate_tracked_gateway_child();
    if stopped_tracked {
        start_gateway_foreground_to_logs()?;
        return Ok("Gateway restarting...".to_string());
    }
    run_openclaw_gateway_control(GatewayControlAction::Restart)
}

/// Restart the OpenClaw gateway
#[tauri::command]
async fn restart_gateway() -> Result<String, String> {
    run_blocking(restart_gateway_blocking).await?
}

fn auto_start_gateway_blocking() -> Result<bool, String> {
    if is_gateway_running() {
        Ok(false) // already running
    } else {
        start_gateway_foreground_to_logs()?;
        Ok(true) // started
    }
}

/// Auto-start gateway if not already running (called on app launch)
#[tauri::command]
async fn auto_start_gateway() -> Result<bool, String> {
    run_blocking(auto_start_gateway_blocking).await?
}

fn openclaw_installed() -> bool {
    find_executable_in_path_with("openclaw", std::env::var_os("PATH").as_deref()).is_some()
}

/// Check if OpenClaw is installed
#[tauri::command]
async fn is_openclaw_installed() -> Result<bool, String> {
    run_blocking(openclaw_installed).await
}

fn gateway_diagnostics() -> Result<GatewayDiagnostics, String> {
    let (log_path, error_log_path) = gateway_log_paths()?;
    Ok(GatewayDiagnostics {
        openclaw_installed: openclaw_installed(),
        gateway_running: is_gateway_running(),
        gateway_port: GATEWAY_PORT,
        dashboard_url: dashboard_base_url(),
        openclaw_version: detect_openclaw_version(),
        profile_name: std::env::var("OPENCLAW_PROFILE").ok(),
        log_path: log_path.display().to_string(),
        error_log_path: error_log_path.display().to_string(),
    })
}

#[tauri::command]
async fn get_gateway_diagnostics() -> Result<GatewayDiagnostics, String> {
    run_blocking(gateway_diagnostics).await?
}

fn run_doctor_blocking() -> Result<String, String> {
    let output = run_openclaw_output(&["doctor"])?;
    let stdout = sanitize_log_output(&String::from_utf8_lossy(&output.stdout)).into_owned();
    let stderr = sanitize_log_output(&String::from_utf8_lossy(&output.stderr)).into_owned();

    if output.status.success() {
        if stdout.trim().is_empty() {
            Ok("OpenClaw doctor finished with no output".to_string())
        } else {
            Ok(stdout)
        }
    } else {
        let mut msg = String::from("OpenClaw doctor failed");
        if !stderr.trim().is_empty() {
            msg.push_str("\n\n");
            msg.push_str(stderr.trim());
        }
        if !stdout.trim().is_empty() {
            msg.push_str("\n\n");
            msg.push_str(stdout.trim());
        }
        Err(msg)
    }
}

#[tauri::command]
async fn run_openclaw_doctor() -> Result<String, String> {
    run_blocking(run_doctor_blocking).await?
}

fn install_openclaw_blocking() -> Result<String, String> {
    let output = npm_command()
        .args(["install", "-g", "openclaw"])
        .output()
        .map_err(|e| format!("Failed to run npm (is Node.js installed?): {e}"))?;

    if output.status.success() {
        Ok("OpenClaw installed successfully".to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            Err("npm install -g openclaw failed".to_string())
        } else {
            Err(stderr)
        }
    }
}

/// Install OpenClaw via npm
#[tauri::command]
async fn install_openclaw() -> Result<String, String> {
    run_blocking(install_openclaw_blocking).await?
}

/// Dashboard URL carrying the gateway auth token, when one is configured
fn tokenized_dashboard_url() -> Result<tauri::Url, String> {
    let raw = build_dashboard_url(&dashboard_base_url(), read_gateway_token().as_deref());
    validate_loopback_dashboard_url(&raw, GATEWAY_PORT)
}

/// Open the dashboard in the default browser. The tokenized URL is built and opened here, so the
/// token never has to be handed to the webview.
#[tauri::command]
async fn open_dashboard_in_browser(app: tauri::AppHandle) -> Result<(), String> {
    let url = run_blocking(tokenized_dashboard_url).await??;
    app.opener()
        .open_url(url.as_str(), None::<&str>)
        .map_err(|e| format!("Failed to open the dashboard in a browser: {e}"))
}

/// Navigate main window to the dashboard
#[tauri::command]
async fn open_dashboard_window(app: tauri::AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or("Main window is not available")?;
    let url = run_blocking(tokenized_dashboard_url).await??;
    window
        .navigate(url)
        .map_err(|e| format!("Failed to navigate: {e}"))
}

fn gateway_logs(lines: Option<usize>) -> Result<String, String> {
    let (log_path, error_log_path) = gateway_log_paths()?;

    if !log_path.exists() {
        return Ok("No logs available yet. Start the gateway to see logs.".to_string());
    }

    let max_lines = lines.unwrap_or(100).min(MAX_LOG_LINES);
    let output = read_log_tail(&log_path, max_lines, LOG_TAIL_MAX_BYTES)
        .map_err(|e| format!("Failed to read log file: {e}"))?;
    let errors = if error_log_path.exists() {
        read_log_tail(&error_log_path, max_lines, LOG_TAIL_MAX_BYTES)
            .map_err(|e| format!("Failed to read error log file: {e}"))?
    } else {
        String::new()
    };

    Ok(compose_gateway_logs(&output, &errors))
}

/// Get the gateway logs from the log files
#[tauri::command]
async fn get_gateway_logs(lines: Option<usize>) -> Result<String, String> {
    run_blocking(move || gateway_logs(lines)).await?
}

fn clear_gateway_logs_blocking() -> Result<(), String> {
    let (log_path, error_log_path) = gateway_log_paths()?;
    truncate_log_file_safely(&log_path).map_err(|e| format!("Failed to clear logs: {e}"))?;
    truncate_log_file_safely(&error_log_path)
        .map_err(|e| format!("Failed to clear error logs: {e}"))?;
    Ok(())
}

/// Clear both stdout and stderr gateway logs off the UI thread.
#[tauri::command]
async fn clear_gateway_logs() -> Result<(), String> {
    run_blocking(clear_gateway_logs_blocking).await?
}

fn tray_status_label(running: bool) -> &'static str {
    if running {
        "🟢 Running"
    } else {
        "🔴 Stopped"
    }
}

/// Build the tray menu. The status item is returned too so it can be updated later.
fn create_tray_menu<R: Runtime>(
    app: &tauri::AppHandle<R>,
) -> tauri::Result<(Menu<R>, MenuItem<R>)> {
    // Starts as "stopped"; the status monitor corrects it within moments without probing here
    let status_item =
        MenuItem::with_id(app, "status", tray_status_label(false), false, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &status_item,
            &MenuItem::with_id(app, "separator", "─────────", false, None::<&str>)?,
            &MenuItem::with_id(app, "start", "▶ Start Gateway", true, None::<&str>)?,
            &MenuItem::with_id(app, "stop", "⏹ Stop Gateway", true, None::<&str>)?,
            &MenuItem::with_id(app, "dashboard", "🌐 Open Dashboard", true, None::<&str>)?,
            &MenuItem::with_id(app, "separator2", "─────────", false, None::<&str>)?,
            &MenuItem::with_id(app, "quit", "✖ Quit", true, None::<&str>)?,
        ],
    )?;

    Ok((menu, status_item))
}

/// Keep the tray status line in sync with the gateway, reap the gateway process once it exits,
/// and exit cleanly when shutdown is signaled.
fn spawn_tray_status_monitor<R: Runtime>(status_item: MenuItem<R>) {
    std::thread::spawn(move || {
        let mut shown = false;
        loop {
            child_still_running(&mut lock_gateway_child());

            let running = is_gateway_running();
            if running != shown {
                match status_item.set_text(tray_status_label(running)) {
                    Ok(()) => shown = running,
                    Err(e) => eprintln!("Failed to update tray status: {e}"),
                }
            }

            let guard = SHUTDOWN_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *guard {
                break;
            }
            let (guard, _) = SHUTDOWN_CV
                .wait_timeout(guard, TRAY_STATUS_INTERVAL)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *guard {
                break;
            }
        }
    });
}

/// Tray actions spawn processes, so they run off the main thread. Failures are logged, not dropped.
fn run_tray_action<F>(name: &'static str, action: F)
where
    F: FnOnce() -> Result<String, String> + Send + 'static,
{
    std::thread::spawn(move || {
        if let Err(e) = action() {
            eprintln!("Tray action '{name}' failed: {e}");
        }
    });
}

fn show_main_window<R: Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(not(target_os = "windows"))]
    augment_process_path();

    let app = tauri::Builder::default()
        // Must be the first plugin: it has to see a second launch before anything else runs
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            // Focus existing window instead of opening a duplicate
            show_main_window(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_shell::init())
        .setup(|app| {
            // Create system tray
            let (menu, status_item) = create_tray_menu(app.handle())?;

            let mut tray = TrayIconBuilder::new()
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "start" => run_tray_action("start", start_gateway_blocking),
                    "stop" => run_tray_action("stop", stop_gateway_blocking),
                    "dashboard" => show_main_window(app),
                    "quit" => {
                        shutdown_background_resources();
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            let _tray = tray.build(app)?;

            spawn_tray_status_monitor(status_item);

            // Handle window close - minimize to tray instead of quitting
            if let Some(main_window) = app.get_webview_window("main") {
                let main_window_clone = main_window.clone();
                main_window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        // Prevent the window from closing
                        api.prevent_close();
                        // Hide the window instead
                        let _ = main_window_clone.hide();
                    }
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_gateway_status,
            start_gateway,
            stop_gateway,
            restart_gateway,
            auto_start_gateway,
            open_dashboard_in_browser,
            is_openclaw_installed,
            install_openclaw,
            open_dashboard_window,
            get_gateway_logs,
            clear_gateway_logs,
            get_gateway_diagnostics,
            run_openclaw_doctor,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|_app_handle, event| {
        if matches!(event, RunEvent::Exit) {
            shutdown_background_resources();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::Instant;

    fn temp_file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "openclaw-desktop-test-{}-{name}",
            std::process::id()
        ))
    }

    fn program_and_args(command: &Command) -> (String, Vec<String>) {
        (
            command.get_program().to_string_lossy().into_owned(),
            command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
        )
    }

    /// A command that exits immediately on every platform
    fn quick_exit_command() -> Command {
        #[cfg(target_os = "windows")]
        {
            let mut command = hidden_command("cmd");
            command.args(["/c", "exit", "0"]);
            command
        }
        #[cfg(not(target_os = "windows"))]
        {
            hidden_command("true")
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn npm_and_openclaw_go_through_cmd_on_windows() {
        let (program, args) = program_and_args(&npm_command());
        assert_eq!(program, "cmd");
        assert_eq!(args, ["/c", "npm"]);

        let (program, args) = program_and_args(&openclaw_command());
        assert_eq!(program, "cmd");
        assert_eq!(args, ["/c", "openclaw"]);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn npm_and_openclaw_run_directly_off_windows() {
        let (program, args) = program_and_args(&npm_command());
        assert_eq!(program, "npm");
        assert!(args.is_empty());

        let (program, args) = program_and_args(&openclaw_command());
        assert_eq!(program, "openclaw");
        assert!(args.is_empty());
    }

    #[test]
    fn is_port_open_detects_a_listener_and_gives_up_quickly_on_a_closed_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind test listener");
        let port = listener.local_addr().expect("listener address").port();
        assert!(is_port_open(port, Duration::from_millis(500)));

        drop(listener);
        let started = Instant::now();
        assert!(!is_port_open(port, Duration::from_millis(500)));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn run_blocking_moves_work_off_the_calling_thread() {
        let caller = std::thread::current().id();
        let worker = tauri::async_runtime::block_on(run_blocking(|| std::thread::current().id()));
        assert_eq!(worker.map(|id| id != caller), Ok(true));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn merge_path_dirs_appends_existing_dirs_once_and_keeps_order() {
        let current = vec![PathBuf::from("/usr/bin"), PathBuf::from("/usr/local/bin")];
        let candidates = vec![
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/missing/bin"),
            PathBuf::from("/opt/homebrew/bin"),
        ];
        let merged = merge_path_dirs(current, candidates, |dir| dir != Path::new("/missing/bin"));
        assert_eq!(
            merged,
            [
                PathBuf::from("/usr/bin"),
                PathBuf::from("/usr/local/bin"),
                PathBuf::from("/opt/homebrew/bin"),
            ]
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn node_versions_sort_numerically_newest_first() {
        let names = vec![
            "v9.11.2".to_string(),
            "v22.3.0".to_string(),
            "v18.20.4".to_string(),
        ];
        assert_eq!(
            sort_node_versions_newest_first(names),
            ["v22.3.0", "v18.20.4", "v9.11.2"]
        );
    }

    #[test]
    fn read_log_tail_tolerates_invalid_utf8() {
        let path = temp_file("invalid-utf8.log");
        fs::write(&path, b"ok\n\xff\xfe broken\nlast\n").expect("write test log");

        let tail = read_log_tail(&path, 10, 1024).expect("read tail");
        assert!(tail.starts_with("ok\n"));
        assert!(tail.ends_with("last"));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_log_tail_only_reads_the_end_of_a_large_file() {
        let path = temp_file("large.log");
        let lines: Vec<String> = (0..1000).map(|i| format!("line {i}")).collect();
        fs::write(&path, lines.join("\n") + "\n").expect("write test log");

        let tail = read_log_tail(&path, 200, 64).expect("read tail");
        let lines: Vec<&str> = tail.lines().collect();
        assert_eq!(lines.last(), Some(&"line 999"));
        assert!(lines.len() < 10);
        assert!(
            lines.iter().all(|line| line.starts_with("line ")),
            "partial first line leaked: {lines:?}"
        );

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn read_log_tail_strips_ansi_and_redacts_tokens() {
        let path = temp_file("ansi-secret.log");
        fs::write(
            &path,
            "\x1b[32mINFO\x1b[0m GET /?token=supersecret123&ok=1\n\x1b[31mAUTH\x1b[0m Authorization: Bearer tok_live_987654\n",
        )
        .expect("write test log");

        let tail = read_log_tail(&path, 10, 4096).expect("read tail");
        assert_eq!(
            tail,
            "INFO GET /?token=[REDACTED]&ok=1\nAUTH Authorization: Bearer [REDACTED]"
        );

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn compose_gateway_logs_is_just_the_output_when_there_are_no_errors() {
        assert_eq!(compose_gateway_logs("started", ""), "started");
        assert_eq!(compose_gateway_logs("started", "  \n"), "started");
    }

    #[test]
    fn compose_gateway_logs_appends_the_error_log() {
        assert_eq!(
            compose_gateway_logs("started", "EADDRINUSE"),
            "started\n\n===== gateway_error.log =====\nEADDRINUSE"
        );
        assert_eq!(
            compose_gateway_logs("", "config missing"),
            "===== gateway_error.log =====\nconfig missing"
        );
    }

    #[test]
    fn child_still_running_is_false_for_an_empty_slot() {
        let mut slot = None;
        assert!(!child_still_running(&mut slot));
    }

    #[test]
    fn child_still_running_reaps_an_exited_child() {
        let child = quick_exit_command()
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn test child");
        let mut slot = Some(child);

        let deadline = Instant::now() + Duration::from_secs(10);
        while child_still_running(&mut slot) {
            assert!(Instant::now() < deadline, "test child did not exit in time");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(slot.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn child_still_running_is_true_for_a_live_child_and_terminate_reaps_it() {
        let child = hidden_command("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let mut slot = Some(child);
        assert!(child_still_running(&mut slot));
        let mut child = slot.take().expect("child present");
        assert!(terminate_child_handle(&mut child));
        assert!(!terminate_child_handle(&mut child));
        assert!(slot.is_none());
    }

    #[test]
    fn open_fresh_log_keeps_writing_at_the_end_after_the_log_is_cleared() {
        let path = temp_file("append.log");
        let mut handle = open_fresh_log(&path).expect("open log");
        handle.write_all(b"first\n").expect("write first line");

        truncate_log_file_safely(&path).expect("clear log");
        handle.write_all(b"second\n").expect("write second line");

        assert_eq!(fs::read(&path).expect("read log"), b"second\n");
        let _ = fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn open_fresh_log_is_private_to_the_owner_and_rejects_symlinks() {
        let path = temp_file("private.log");
        let _handle = open_fresh_log(&path).expect("open log");
        let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let link_path = temp_file("private-symlink.log");
        let _ = fs::remove_file(&link_path);
        std::os::unix::fs::symlink(&path, &link_path).expect("create symlink");
        let err = open_fresh_log(&link_path).expect_err("symlink must be rejected");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);

        let _ = fs::remove_file(&link_path);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn tray_status_label_reflects_the_gateway_state() {
        assert_eq!(tray_status_label(true), "🟢 Running");
        assert_eq!(tray_status_label(false), "🔴 Stopped");
    }

    #[test]
    fn parse_gateway_token_reads_nested_token() {
        let config = r#"{"gateway": {"auth": {"token": "abc123"}}}"#;
        assert_eq!(parse_gateway_token(config), Some("abc123".to_string()));
    }

    #[test]
    fn parse_gateway_token_handles_missing_invalid_or_control_char_data() {
        assert_eq!(parse_gateway_token(r#"{"gateway": {}}"#), None);
        assert_eq!(
            parse_gateway_token(r#"{"gateway": {"auth": {"token": 42}}}"#),
            None
        );
        assert_eq!(
            parse_gateway_token(r#"{"gateway": {"auth": {"token": "   "}}}"#),
            None
        );
        assert_eq!(
            parse_gateway_token(r#"{"gateway": {"auth": {"token": "abc\ndef"}}}"#),
            None
        );
        assert_eq!(parse_gateway_token("not json"), None);
    }

    #[test]
    fn read_token_from_file_returns_none_for_missing_file() {
        let path = Path::new("/nonexistent/openclaw-desktop/openclaw.json");
        assert_eq!(read_token_from_file(path), None);
    }

    #[test]
    fn dashboard_base_url_uses_gateway_port() {
        assert_eq!(dashboard_base_url(), "http://127.0.0.1:18789/");
    }

    #[test]
    fn build_dashboard_url_without_token_is_base_url() {
        assert_eq!(
            build_dashboard_url("http://127.0.0.1:18789/", None),
            "http://127.0.0.1:18789/"
        );
    }

    #[test]
    fn build_dashboard_url_encodes_token() {
        assert_eq!(
            build_dashboard_url("http://127.0.0.1:18789/", Some("a b&c")),
            "http://127.0.0.1:18789/?token=a%20b%26c"
        );
    }

    #[test]
    fn dashboard_url_validates_strict_loopback_and_rejects_ssrf() {
        let url = build_dashboard_url(&dashboard_base_url(), Some("t/k"));
        assert!(validate_loopback_dashboard_url(&url, GATEWAY_PORT).is_ok());
        assert!(validate_loopback_dashboard_url("http://localhost:18789/", GATEWAY_PORT).is_ok());

        // Reject external hosts, non-http schemes, wrong port, embedded userinfo
        assert!(
            validate_loopback_dashboard_url("http://169.254.169.254:18789/", GATEWAY_PORT).is_err()
        );
        assert!(validate_loopback_dashboard_url("https://127.0.0.1:18789/", GATEWAY_PORT).is_err());
        assert!(validate_loopback_dashboard_url("file:///etc/passwd", GATEWAY_PORT).is_err());
        assert!(validate_loopback_dashboard_url("http://127.0.0.1:9999/", GATEWAY_PORT).is_err());
        assert!(
            validate_loopback_dashboard_url("http://user:pass@127.0.0.1:18789/", GATEWAY_PORT)
                .is_err()
        );
    }

    #[test]
    fn tail_lines_keeps_last_lines_and_handles_crlf() {
        assert_eq!(tail_lines("a\nb\nc\nd", 2), "c\nd");
        assert_eq!(tail_lines("a\r\nb\r\nc\r\n", 2), "b\nc");
    }

    #[test]
    fn tail_lines_returns_everything_when_short() {
        assert_eq!(tail_lines("a\nb", 10), "a\nb");
        assert_eq!(tail_lines("", 5), "");
    }

    #[test]
    fn tail_lines_with_zero_limit_is_empty() {
        assert_eq!(tail_lines("a\nb", 0), "");
    }

    #[test]
    fn strip_ansi_cow_is_zero_copy_when_clean_and_strips_csi_and_osc() {
        let clean = "plain log line without escapes";
        assert!(matches!(strip_ansi_cow(clean), Cow::Borrowed(_)));
        assert_eq!(
            strip_ansi_cow("\x1b[1;34mhello\x1b[0m \x1b]0;title\x07world"),
            "hello world"
        );
    }

    #[test]
    fn redact_sensitive_log_data_is_zero_copy_when_clean() {
        let clean = "gateway ready on 127.0.0.1:18789";
        assert!(matches!(redact_sensitive_log_data(clean), Cow::Borrowed(_)));
        assert_eq!(
            redact_sensitive_log_data("GET /ws?token=abc_123&mode=1 Authorization: Bearer xyz999"),
            "GET /ws?token=[REDACTED]&mode=1 Authorization: Bearer [REDACTED]"
        );
    }

    #[test]
    fn log_ring_buffer_bounds_capacity_and_renders_tail() {
        let mut ring = LogRingBuffer::new(3);
        for i in 1..=5 {
            ring.push_line(format!("line {i}"));
        }
        assert_eq!(ring.len(), 3);
        assert_eq!(ring.render_tail(3), "line 3\nline 4\nline 5");
        assert_eq!(ring.render_tail(2), "line 4\nline 5");
        assert_eq!(ring.render_tail(0), "");
        ring.clear();
        assert!(ring.is_empty());
    }

    #[test]
    fn find_executable_in_path_rejects_traversal_and_finds_binaries() {
        assert_eq!(
            find_executable_in_path_with("../sh", std::env::var_os("PATH").as_deref()),
            None
        );
        assert_eq!(
            find_executable_in_path_with("", std::env::var_os("PATH").as_deref()),
            None
        );
        #[cfg(unix)]
        assert!(find_executable_in_path_with("sh", std::env::var_os("PATH").as_deref()).is_some());
    }
}
