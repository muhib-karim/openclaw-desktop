# Changelog

All notable changes to this project are documented in this file. Entries follow the
[GitHub releases](https://github.com/muhib-karim/openclaw-desktop/releases) of this repository.

## [Unreleased]

- Changes on `master` since v0.2.0: see the [comparison](https://github.com/muhib-karim/openclaw-desktop/compare/v0.2.0...master).

## [0.2.0] - 2026-12-16

[Comparison since v0.1.0](https://github.com/muhib-karim/openclaw-desktop/compare/v0.1.0...v0.2.0).

### Performance & Hardening

- Replaced full-buffer `Vec<&str>` log tailing with zero-copy reverse byte scanning (`tail_lines_slice`, **4.75×** faster on 256 KiB logs: `111.82 µs` → `23.54 µs`) and added an O(1) bounded `VecDeque` `LogRingBuffer` (**40.66×** faster vs `Vec::remove(0)` shifting: `20,541.90 µs` → `505.25 µs`).
- Added single-pass `sanitize_log_output` (`strip_ansi_cow` + `redact_sensitive_log_data`, zero-copy `Cow::Borrowed` on clean logs) to strip ANSI CSI/OSC codes and redact `?token=` / `Bearer` secrets from gateway logs and doctor output.
- Replaced `which`/`where` subprocess spawning with in-process `PATH` executable discovery (`find_executable_in_path_with`, **80.55×** faster: `2,314.27 µs` → `28.73 µs`).
- Eliminated zombie/orphan foreground gateway child processes by terminating and reaping `GATEWAY_CHILD` on stop, restart, tray quit, and `RunEvent::Exit`, and decoupled `GATEWAY_CHILD` lock scope from file I/O and `spawn()` via an atomic `StartFlightGuard` plus `Condvar`-based tray monitor shutdown.
- Made `clear_gateway_logs` async off the UI thread (clearing both `gateway.log` and `gateway_error.log`), added atomic `0600` creation + symlink rejection for log files, enforced strict loopback URL validation (`validate_loopback_dashboard_url`), removed unused `opener`/`tokio` direct dependencies, and tuned `[profile.release]` (`opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `strip = "symbols"`).
- Reduced React UI re-renders via status/log state deduplication, `React.memo`-isolated `LogPanel`, `useMemo` log composition, and `useCallback` handlers.
- Added reproducible Rust microbenchmark (`src-tauri/examples/bench_hotpaths.rs`) and expanded Rust + Vitest unit tests (30 Rust + 26 Vitest passing, 0 clippy warnings).

### Fixed

- Windows: **Install OpenClaw** failed with "program not found" because `npm` is `npm.cmd`.
- Windows: console windows no longer flash when the app checks status, runs diagnostics or doctor,
  or stops/restarts the gateway.
- macOS and Linux: OpenClaw, npm and Node are now found when the app is started from Finder or a
  desktop launcher instead of a terminal.
- The window no longer freezes while `openclaw doctor`, `npm install` or a status check is running.
- **Run Doctor** output no longer disappears a second after it is shown.
- The app no longer hangs on "Checking installation..." or "Starting..." when something goes wrong;
  failures are shown in the window with a way to retry.
- A second gateway process is no longer started while the first is still coming up.
- The tray menu shows the live gateway status instead of the status at launch.
- The log panel reads only the end of the log, tolerates non-UTF-8 output, and includes
  `gateway_error.log`.

### Security

- The gateway token is no longer passed through the webview for **Open in browser**.
- Tighter Content Security Policy and webview permissions (`opener:default` removed).
- Log files are created with owner-only permissions on macOS and Linux.

### Changed

- Removed the Ko-fi support links from the app, the README and the release notes template.
- pnpm is the only supported package manager (`bun.lock` removed); dev tooling refreshed.
- CI: ESLint, a Windows Rust job, a gitleaks scan, pinned actions, timeouts and Dependabot.
- Unified `.github/workflows/release.yml` collecting cross-platform Tauri installers into a single release with verified `SHA256SUMS.txt`.
- Updated Rust lockfile (`serde` 1.0.230, `serde_json` 1.0.157), dev tooling (`vite` 8.4.2, `eslint` 10.17.0, `jsdom` 31.2.0, `typescript-eslint` 8.75.0, `globals` 17.15.0), and pinned GitHub Actions (`actions/setup-node` v7.2.0, `github/codeql-action` v4.39.6).

## [0.1.0] - 2026-02-17

[Release page](https://github.com/muhib-karim/openclaw-desktop/releases/tag/v0.1.0).

- Desktop builds for macOS Intel (`.dmg`, `.app.tar.gz`) and Linux (`.AppImage`, `.deb`, `.rpm`).
- No Windows or Apple Silicon build is attached to this release; use v0.0.2 for those.

## [0.0.2] - 2026-02-08

[Release page](https://github.com/muhib-karim/openclaw-desktop/releases/tag/v0.0.2).

- Desktop builds for Windows (`.msi`, setup `.exe`), macOS Intel and Apple Silicon (`.dmg`, `.app.tar.gz`) and Linux (`.AppImage`, `.deb`, `.rpm`).
