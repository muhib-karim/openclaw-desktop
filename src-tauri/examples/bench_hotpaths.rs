use openclaw_desktop_lib::{
    find_executable_in_path_with, sanitize_log_output, tail_lines_slice, LogRingBuffer,
};
use std::hint::black_box;
use std::process::Command;
use std::time::Instant;

/// Baseline O(total_lines) Vec<&str>::collect + join implementation (before optimization).
fn baseline_tail_lines(content: &str, max_lines: usize) -> String {
    let log_lines: Vec<&str> = content.lines().collect();
    let start = log_lines.len().saturating_sub(max_lines);
    log_lines[start..].join("\n")
}

/// Baseline Vec::remove(0) bounded log buffer (O(N) shift per eviction).
fn baseline_vec_shift_ring(lines: &[String], capacity: usize) -> usize {
    let mut buf: Vec<String> = Vec::with_capacity(capacity);
    for line in lines {
        if buf.len() == capacity {
            buf.remove(0);
        }
        buf.push(line.clone());
    }
    buf.len()
}

fn main() {
    // 1. 256 KiB log tailing benchmark (4,000 lines, tail last 200)
    let log_blob: String = (0..4_000)
        .map(|i| format!("2026-12-15T12:00:{:02}.123Z [INFO] gateway request #{i:05} handled 200 OK in 4ms\n", i % 60))
        .collect();
    let iters = 5_000;

    let t0 = Instant::now();
    let mut acc_before = 0usize;
    for _ in 0..iters {
        let out = baseline_tail_lines(black_box(&log_blob), 200);
        acc_before = acc_before.wrapping_add(out.len());
    }
    let before_tail_us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;

    let t1 = Instant::now();
    let mut acc_after = 0usize;
    for _ in 0..iters {
        let out = tail_lines_slice(black_box(&log_blob), 200);
        acc_after = acc_after.wrapping_add(out.len());
    }
    let after_tail_us = t1.elapsed().as_secs_f64() * 1e6 / iters as f64;
    black_box((acc_before, acc_after));

    // 2. Bounded ring buffer eviction benchmark (20,000 pushes, cap 2,000)
    let sample_lines: Vec<String> = (0..20_000)
        .map(|i| format!("gateway event line #{i}"))
        .collect();
    let ring_iters = 20;

    let t2 = Instant::now();
    for _ in 0..ring_iters {
        black_box(baseline_vec_shift_ring(black_box(&sample_lines), 2_000));
    }
    let before_ring_us = t2.elapsed().as_secs_f64() * 1e6 / ring_iters as f64;

    let t3 = Instant::now();
    for _ in 0..ring_iters {
        let mut ring = LogRingBuffer::new(2_000);
        for line in &sample_lines {
            ring.push_line(line.clone());
        }
        black_box(ring.len());
    }
    let after_ring_us = t3.elapsed().as_secs_f64() * 1e6 / ring_iters as f64;

    // 3. ANSI + token sanitization throughput (clean fast-path & dirty ANSI+token path)
    let clean_tail = tail_lines_slice(&log_blob, 200);
    let dirty_blob: String = (0..200)
        .map(|i| format!("\x1b[32m[INFO]\x1b[0m req #{i} GET /ws?token=secret_{i} Authorization: Bearer tok_{i}\n"))
        .collect();
    let san_iters = 10_000;
    let t4 = Instant::now();
    for _ in 0..san_iters {
        let out = sanitize_log_output(black_box(clean_tail));
        black_box(out.len());
    }
    let clean_san_us = t4.elapsed().as_secs_f64() * 1e6 / san_iters as f64;

    let t5 = Instant::now();
    for _ in 0..san_iters {
        let out = sanitize_log_output(black_box(&dirty_blob));
        black_box(out.len());
    }
    let dirty_san_us = t5.elapsed().as_secs_f64() * 1e6 / san_iters as f64;

    // 4. Executable lookup: `which sh` subprocess vs in-process PATH scan
    let path_var = std::env::var_os("PATH");
    let lookup_iters = 50;
    let t6 = Instant::now();
    for _ in 0..lookup_iters {
        let ok = Command::new("which")
            .arg("sh")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        black_box(ok);
    }
    let before_lookup_us = t6.elapsed().as_secs_f64() * 1e6 / lookup_iters as f64;

    let fast_lookup_iters = 10_000;
    let t7 = Instant::now();
    for _ in 0..fast_lookup_iters {
        let found = find_executable_in_path_with(black_box("sh"), path_var.as_deref());
        black_box(found.is_some());
    }
    let after_lookup_us = t7.elapsed().as_secs_f64() * 1e6 / fast_lookup_iters as f64;

    println!("=== OpenClaw Desktop Rust Hot-Path Microbenchmarks (release) ===");
    println!(
        "tail_lines (256KB / 4k lines -> last 200): BEFORE={:.2} us | AFTER={:.2} us | speedup={:.2}x",
        before_tail_us,
        after_tail_us,
        before_tail_us / after_tail_us.max(1e-6)
    );
    println!(
        "log_ring_buffer (20k pushes, cap 2,000):   BEFORE={:.2} us | AFTER={:.2} us | speedup={:.2}x",
        before_ring_us,
        after_ring_us,
        before_ring_us / after_ring_us.max(1e-6)
    );
    println!(
        "sanitize_log_output (200 lines clean):     {:.2} us/call (zero-copy Cow::Borrowed)",
        clean_san_us
    );
    println!(
        "sanitize_log_output (200 lines ANSI+tok):  {:.2} us/call (single-pass strip + redact)",
        dirty_san_us
    );
    println!(
        "cli_lookup (`which` fork vs PATH scan):    BEFORE={:.2} us | AFTER={:.2} us | speedup={:.2}x",
        before_lookup_us,
        after_lookup_us,
        before_lookup_us / after_lookup_us.max(1e-6)
    );
}
