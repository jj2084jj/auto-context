use crate::config::{Config, RuntimeState};
use crate::project::{project_hash, resolve_project_root};
use anyhow::{Context, Result};
use crossterm::terminal::{self, disable_raw_mode, enable_raw_mode};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct RawModeGuard;

impl RawModeGuard {
    fn new() -> Result<Self> {
        enable_raw_mode().context("Failed to enable terminal raw mode")?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn run_wrap(config: &Config, cli: &str, args: &[String]) -> Result<i32> {
    let pty_system = native_pty_system();
    let (cols, rows) = terminal::size().unwrap_or((120, 40));

    let pair = pty_system.openpty(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })?;

    let cwd = std::env::current_dir().unwrap_or_else(|_| Config::home_dir());
    let project_root = resolve_project_root(Some(&cwd));
    let proj_hash = project_hash(&project_root);

    let mut cmd = build_command(cli, args);
    cmd.cwd(&cwd);

    // Route API-key-based requests through local proxy while keeping OAuth working seamlessly
    let base = config.base_url();
    cmd.env("ANTHROPIC_BASE_URL", format!("{base}/anthropic"));
    cmd.env("OPENAI_BASE_URL", format!("{base}/openai"));
    cmd.env("GEMINI_API_BASE_URL", format!("{base}/gemini"));
    cmd.env("CTX_GUARD_PROJECT_HASH", &proj_hash);
    cmd.env(
        "CTX_GUARD_PROJECT_ROOT",
        project_root.to_string_lossy().as_ref(),
    );

    let mut child = pair
        .slave
        .spawn_command(cmd)
        .with_context(|| format!("Failed to spawn '{cli}' in PTY"))?;
    drop(pair.slave);

    let mut reader = pair.master.try_clone_reader()?;
    let writer = Arc::new(Mutex::new(pair.master.take_writer()?));
    let master = Arc::new(Mutex::new(pair.master));

    let _raw_guard = RawModeGuard::new()?;

    let running = Arc::new(AtomicBool::new(true));
    let threshold_hit = Arc::new(AtomicBool::new(false));
    let accumulated_bytes = Arc::new(AtomicUsize::new(0));
    let last_input_ms = Arc::new(AtomicU64::new(now_ms()));
    let last_output_ms = Arc::new(AtomicU64::new(now_ms()));
    let last_compact_ms = Arc::new(AtomicU64::new(0));

    // Thread 1: Forward stdin -> PTY master
    let writer_in = Arc::clone(&writer);
    let running_in = Arc::clone(&running);
    let last_in = Arc::clone(&last_input_ms);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 1024];
        while running_in.load(Ordering::Relaxed) {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    last_in.store(now_ms(), Ordering::Relaxed);
                    if let Ok(mut w) = writer_in.lock() {
                        if w.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        let _ = w.flush();
                    }
                }
            }
        }
    });

    // Thread 2: Forward PTY master -> stdout + inspect for 70% signal / byte threshold
    let running_out = Arc::clone(&running);
    let threshold_out = Arc::clone(&threshold_hit);
    let bytes_out = Arc::clone(&accumulated_bytes);
    let last_out = Arc::clone(&last_output_ms);
    let byte_limit = config.pty_byte_threshold;
    let ratio_pct = (config.threshold_ratio * 100.0).round() as usize;

    let out_handle = std::thread::spawn(move || {
        let mut stdout = std::io::stdout();
        let mut buf = [0u8; 4096];
        let mut rolling_text = String::new();

        while running_out.load(Ordering::Relaxed) {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    last_out.store(now_ms(), Ordering::Relaxed);
                    let _ = stdout.write_all(&buf[..n]);
                    let _ = stdout.flush();

                    let total = bytes_out.fetch_add(n, Ordering::Relaxed) + n;
                    if total >= byte_limit {
                        threshold_out.store(true, Ordering::Relaxed);
                    }

                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    let clean = strip_ansi(&chunk);
                    rolling_text.push_str(&clean);
                    if rolling_text.len() > 4096 {
                        let keep_from = rolling_text.len() - 2048;
                        // Find char boundary
                        let boundary = rolling_text
                            .char_indices()
                            .find(|(i, _)| *i >= keep_from)
                            .map(|(i, _)| i)
                            .unwrap_or(0);
                        rolling_text.drain(..boundary);
                    }

                    if detect_context_threshold_signal(&rolling_text, ratio_pct) {
                        threshold_out.store(true, Ordering::Relaxed);
                        rolling_text.clear();
                    }
                }
            }
        }
    });

    // Thread 3: Idle & Resize watcher -> inject /compact when idle after threshold hit
    let running_watch = Arc::clone(&running);
    let writer_watch = Arc::clone(&writer);
    let master_watch = Arc::clone(&master);
    let threshold_watch = Arc::clone(&threshold_hit);
    let bytes_watch = Arc::clone(&accumulated_bytes);
    let last_in_watch = Arc::clone(&last_input_ms);
    let last_out_watch = Arc::clone(&last_output_ms);
    let last_compact_watch = Arc::clone(&last_compact_ms);
    let idle_ms = config.pty_idle_ms;
    let cooldown_ms = config.pty_cooldown_secs * 1000;

    std::thread::spawn(move || {
        let mut prev_size = (cols, rows);
        while running_watch.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));

            if let Ok(new_size) = terminal::size() {
                if new_size != prev_size {
                    prev_size = new_size;
                    if let Ok(m) = master_watch.lock() {
                        let _ = m.resize(PtySize {
                            rows: new_size.1,
                            cols: new_size.0,
                            pixel_width: 0,
                            pixel_height: 0,
                        });
                    }
                }
            }

            if !threshold_watch.load(Ordering::Relaxed) {
                continue;
            }

            let now = now_ms();
            let last_activity = last_in_watch
                .load(Ordering::Relaxed)
                .max(last_out_watch.load(Ordering::Relaxed));
            let last_comp = last_compact_watch.load(Ordering::Relaxed);

            if now.saturating_sub(last_activity) >= idle_ms
                && now.saturating_sub(last_comp) >= cooldown_ms
            {
                if RuntimeState::load().paused {
                    continue;
                }
                let compact_cmd = "/compact ①현재 목표 ②수정된 파일 경로 및 핵심 변경점 ③확정된 결정사항/제약조건 ④미해결 에러 및 다음 액션 ⑤폐기된 시도 위 5개 항목만 남겨 압축해줘\r";
                if let Ok(mut w) = writer_watch.lock() {
                    let _ = w.write_all(compact_cmd.as_bytes());
                    let _ = w.flush();
                }
                threshold_watch.store(false, Ordering::Relaxed);
                bytes_watch.store(0, Ordering::Relaxed);
                last_compact_watch.store(now, Ordering::Relaxed);
            }
        }
    });

    let exit_status = child.wait()?;
    running.store(false, Ordering::Relaxed);
    let _ = out_handle.join();

    Ok(exit_status.exit_code() as i32)
}

#[cfg(target_os = "windows")]
fn build_command(cli: &str, args: &[String]) -> CommandBuilder {
    // On Windows, many AI CLIs (claude, codex, gemini) are installed as .cmd/.bat shims via npm.
    // Running through `cmd.exe /C` ensures both .exe and .cmd/.bat resolve properly in ConPTY.
    let mut cmd = CommandBuilder::new("cmd.exe");
    cmd.arg("/C");
    cmd.arg(cli);
    for a in args {
        cmd.arg(a);
    }
    cmd
}

#[cfg(not(target_os = "windows"))]
fn build_command(cli: &str, args: &[String]) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(cli);
    for a in args {
        cmd.arg(a);
    }
    cmd
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if let Some(&next) = chars.peek() {
                if next == '[' {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                    continue;
                } else if next == ']' {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ch == '\x07' {
                            break;
                        }
                    }
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

fn detect_context_threshold_signal(text: &str, threshold_pct: usize) -> bool {
    let lower = text.to_lowercase();
    let has_ctx_word = lower.contains("context") || lower.contains("컨텍스트") || lower.contains("token");
    if !has_ctx_word {
        return false;
    }

    // Look for "70%".."99%" or "100%" near context keywords, or "context left: 30%"..0%
    for (idx, _) in lower.match_indices('%') {
        let start = idx.saturating_sub(4);
        let slice = &lower[start..idx];
        let digits: String = slice
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if let Ok(pct) = digits.parse::<usize>() {
            let line_start = lower[..idx].rfind('\n').map(|p| p + 1).unwrap_or(0);
            let ctx_window = &lower[line_start..idx];
            if ctx_window.contains("left") || ctx_window.contains("remaining") || ctx_window.contains("남음") {
                if pct <= 100usize.saturating_sub(threshold_pct) {
                    return true;
                }
            } else if pct >= threshold_pct && pct <= 100 {
                return true;
            }
        }
    }
    false
}
