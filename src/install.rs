use crate::config::Config;
use anyhow::{Context, Result};
use chrono::Utc;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MARKER_START: &str = "# >>> ctx-guard >>>";
const MARKER_END: &str = "# <<< ctx-guard <<<";

pub fn run_install(config: &Config) -> Result<()> {
    let exe_path = std::env::current_exe().context("Cannot determine current executable path")?;
    let exe_str = exe_path.to_string_lossy().to_string();

    // 1. Create ~/.ctx-guard/config.toml & directories
    Config::ensure_dirs()?;
    if !Config::config_path().exists() {
        config.save()?;
        println!("[1/4] Created default config: {}", Config::config_path().display());
    } else {
        println!("[1/4] Preserved existing config: {}", Config::config_path().display());
    }

    // 2. Register background daemon
    install_daemon_service(&exe_str)?;

    // 3. Configure shell environment & transparent CLI wrappers
    install_shell_profile(config, &exe_str)?;

    // 4. Register global MCP configs (with mandatory backups)
    install_mcp_configs(&exe_str)?;

    println!("\nctx-guard installation complete.");
    Ok(())
}

pub fn run_uninstall(config: &Config) -> Result<()> {
    uninstall_daemon_service()?;
    uninstall_shell_profile()?;
    uninstall_mcp_configs()?;
    let _ = config;
    println!("ctx-guard uninstalled cleanly (user data in ~/.ctx-guard preserved).");
    Ok(())
}

fn backup_file(path: &Path) -> Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let ts = Utc::now().format("%Y%m%d%H%M%S");
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let backup = path.with_file_name(format!("{file_name}.bak.{ts}"));
    fs::copy(path, &backup)?;
    Ok(Some(backup))
}

fn upsert_marker_block(existing: &str, block: &str) -> String {
    if let (Some(start), Some(end)) = (existing.find(MARKER_START), existing.find(MARKER_END)) {
        let after_end = end + MARKER_END.len();
        let prefix = existing[..start].trim_end();
        let suffix = existing[after_end..].trim_start_matches(['\r', '\n']);
        let mut out = String::new();
        if !prefix.is_empty() {
            out.push_str(prefix);
            out.push_str("\n\n");
        }
        out.push_str(block);
        if !suffix.is_empty() {
            out.push_str("\n\n");
            out.push_str(suffix);
        } else {
            out.push('\n');
        }
        out
    } else if existing.trim().is_empty() {
        format!("{block}\n")
    } else {
        format!("{}\n\n{block}\n", existing.trim_end())
    }
}

fn remove_marker_block(existing: &str) -> Option<String> {
    let start = existing.find(MARKER_START)?;
    let end = existing.find(MARKER_END)?;
    let after_end = end + MARKER_END.len();
    let prefix = existing[..start].trim_end();
    let suffix = existing[after_end..].trim_start_matches(['\r', '\n']);
    let mut out = String::new();
    if !prefix.is_empty() {
        out.push_str(prefix);
        out.push('\n');
    }
    if !suffix.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(suffix);
    }
    Some(out)
}

// ============================================================================
// Daemon Service Installation (macOS LaunchAgent / Windows Task Scheduler)
// ============================================================================

#[cfg(target_os = "macos")]
fn install_daemon_service(exe_str: &str) -> Result<()> {
    let home = Config::home_dir();
    let launch_agents = home.join("Library").join("LaunchAgents");
    fs::create_dir_all(&launch_agents)?;
    let plist_path = launch_agents.join("com.ctx-guard.daemon.plist");
    let stdout_log = Config::logs_dir().join("daemon.out.log");
    let stderr_log = Config::logs_dir().join("daemon.err.log");

    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.ctx-guard.daemon</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe_str}</string>
        <string>daemon</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>{}</string>
    <key>StandardErrorPath</key>
    <string>{}</string>
</dict>
</plist>
"#,
        stdout_log.display(),
        stderr_log.display()
    );

    fs::write(&plist_path, plist)?;
    let _ = Command::new("launchctl")
        .args(["unload", "-w"])
        .arg(&plist_path)
        .output();
    let status = Command::new("launchctl")
        .args(["load", "-w"])
        .arg(&plist_path)
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("[2/4] Registered & started LaunchAgent: {}", plist_path.display());
        }
        _ => {
            println!(
                "[2/4] Created LaunchAgent plist at {} (run `launchctl load -w {}` if needed)",
                plist_path.display(),
                plist_path.display()
            );
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn uninstall_daemon_service() -> Result<()> {
    let plist_path = Config::home_dir()
        .join("Library")
        .join("LaunchAgents")
        .join("com.ctx-guard.daemon.plist");
    if plist_path.exists() {
        let _ = Command::new("launchctl")
            .args(["unload", "-w"])
            .arg(&plist_path)
            .output();
        fs::remove_file(&plist_path)?;
        println!("Removed LaunchAgent: {}", plist_path.display());
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn install_daemon_service(exe_str: &str) -> Result<()> {
    let task_cmd = format!("\"{}\" daemon", exe_str);
    let out = Command::new("schtasks")
        .args([
            "/Create",
            "/TN",
            "CtxGuardDaemon",
            "/TR",
            &task_cmd,
            "/SC",
            "ONLOGON",
            "/RL",
            "LIMITED",
            "/F",
        ])
        .output();

    match out {
        Ok(o) if o.status.success() => {
            let _ = Command::new("schtasks")
                .args(["/Run", "/TN", "CtxGuardDaemon"])
                .output();
            println!("[2/4] Registered & started Windows Scheduled Task: CtxGuardDaemon");
        }
        _ => {
            // Fallback: spawn detached background daemon directly
            let _ = Command::new(exe_str).arg("daemon").spawn();
            println!("[2/4] Started ctx-guard daemon in background (Scheduled Task creation skipped)");
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn uninstall_daemon_service() -> Result<()> {
    let _ = Command::new("schtasks")
        .args(["/End", "/TN", "CtxGuardDaemon"])
        .output();
    let _ = Command::new("schtasks")
        .args(["/Delete", "/TN", "CtxGuardDaemon", "/F"])
        .output();
    println!("Removed Windows Scheduled Task: CtxGuardDaemon");
    Ok(())
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn install_daemon_service(exe_str: &str) -> Result<()> {
    let unit_dir = Config::home_dir()
        .join(".config")
        .join("systemd")
        .join("user");
    fs::create_dir_all(&unit_dir)?;
    let unit_path = unit_dir.join("ctx-guard.service");
    let unit = format!(
        "[Unit]\nDescription=ctx-guard AI CLI Context Proxy Daemon\nAfter=network.target\n\n[Service]\nExecStart={exe_str} daemon\nRestart=always\n\n[Install]\nWantedBy=default.target\n"
    );
    fs::write(&unit_path, unit)?;
    let _ = Command::new("systemctl")
        .args(["--user", "enable", "--now", "ctx-guard"])
        .output();
    println!("[2/4] Created systemd user service: {}", unit_path.display());
    Ok(())
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn uninstall_daemon_service() -> Result<()> {
    let unit_path = Config::home_dir()
        .join(".config")
        .join("systemd")
        .join("user")
        .join("ctx-guard.service");
    if unit_path.exists() {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "ctx-guard"])
            .output();
        fs::remove_file(&unit_path)?;
    }
    Ok(())
}

// ============================================================================
// Shell Profile Configuration (.zshrc on macOS/Unix, PowerShell + User Env on Windows)
// ============================================================================

#[cfg(not(target_os = "windows"))]
fn install_shell_profile(config: &Config, exe_str: &str) -> Result<()> {
    let zshrc = Config::home_dir().join(".zshrc");
    let existing = if zshrc.exists() {
        let _ = backup_file(&zshrc)?;
        fs::read_to_string(&zshrc)?
    } else {
        String::new()
    };

    let base = config.base_url();
    let mut wrappers = String::new();
    for cli in &config.cli_wrappers {
        wrappers.push_str(&format!(
            "{cli}() {{ \"{exe_str}\" wrap {cli} \"$@\"; }}\n"
        ));
    }

    let block = format!(
        "{MARKER_START}\n\
export ANTHROPIC_BASE_URL=\"{base}/anthropic\"\n\
export OPENAI_BASE_URL=\"{base}/openai\"\n\
export GEMINI_API_BASE_URL=\"{base}/gemini\"\n\
{wrappers}{MARKER_END}"
    );

    let updated = upsert_marker_block(&existing, &block);
    fs::write(&zshrc, updated)?;
    println!("[3/4] Updated shell profile: {}", zshrc.display());
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn uninstall_shell_profile() -> Result<()> {
    let zshrc = Config::home_dir().join(".zshrc");
    if zshrc.exists() {
        let existing = fs::read_to_string(&zshrc)?;
        if let Some(updated) = remove_marker_block(&existing) {
            let _ = backup_file(&zshrc)?;
            fs::write(&zshrc, updated)?;
            println!("Cleaned ctx-guard block from {}", zshrc.display());
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn install_shell_profile(config: &Config, exe_str: &str) -> Result<()> {
    let base = config.base_url();

    // 1. Set persistent Windows User environment variables (for cmd.exe & GUI apps)
    let ps_env = format!(
        "[Environment]::SetEnvironmentVariable('ANTHROPIC_BASE_URL', '{base}/anthropic', 'User'); \
         [Environment]::SetEnvironmentVariable('OPENAI_BASE_URL', '{base}/openai', 'User'); \
         [Environment]::SetEnvironmentVariable('GEMINI_API_BASE_URL', '{base}/gemini', 'User');"
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps_env])
        .output();

    // 2. Update PowerShell profiles (pwsh 7+ and Windows PowerShell 5.1)
    let docs = dirs::document_dir().unwrap_or_else(|| Config::home_dir().join("Documents"));
    let profiles = [
        docs.join("PowerShell").join("Microsoft.PowerShell_profile.ps1"),
        docs.join("WindowsPowerShell")
            .join("Microsoft.PowerShell_profile.ps1"),
    ];

    let mut wrappers = String::new();
    for cli in &config.cli_wrappers {
        wrappers.push_str(&format!(
            "function {cli} {{ & \"{exe_str}\" wrap {cli} @args }}\n"
        ));
    }

    let block = format!(
        "{MARKER_START}\n\
$env:ANTHROPIC_BASE_URL = \"{base}/anthropic\"\n\
$env:OPENAI_BASE_URL = \"{base}/openai\"\n\
$env:GEMINI_API_BASE_URL = \"{base}/gemini\"\n\
{wrappers}{MARKER_END}"
    );

    for profile in profiles {
        if let Some(parent) = profile.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let existing = if profile.exists() {
            let _ = backup_file(&profile)?;
            fs::read_to_string(&profile)?
        } else {
            String::new()
        };
        let updated = upsert_marker_block(&existing, &block);
        fs::write(&profile, updated)?;
        println!("[3/4] Updated PowerShell profile: {}", profile.display());
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn uninstall_shell_profile() -> Result<()> {
    let ps_env = "[Environment]::SetEnvironmentVariable('ANTHROPIC_BASE_URL', $null, 'User'); \
                  [Environment]::SetEnvironmentVariable('OPENAI_BASE_URL', $null, 'User'); \
                  [Environment]::SetEnvironmentVariable('GEMINI_API_BASE_URL', $null, 'User');";
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", ps_env])
        .output();

    let docs = dirs::document_dir().unwrap_or_else(|| Config::home_dir().join("Documents"));
    let profiles = [
        docs.join("PowerShell").join("Microsoft.PowerShell_profile.ps1"),
        docs.join("WindowsPowerShell")
            .join("Microsoft.PowerShell_profile.ps1"),
    ];
    for profile in profiles {
        if profile.exists() {
            let existing = fs::read_to_string(&profile)?;
            if let Some(updated) = remove_marker_block(&existing) {
                let _ = backup_file(&profile)?;
                fs::write(&profile, updated)?;
            }
        }
    }
    Ok(())
}

// ============================================================================
// Global MCP Config Registration (with mandatory backups)
// ============================================================================

fn mcp_json_targets() -> Vec<PathBuf> {
    let home = Config::home_dir();
    let mut targets = vec![
        home.join(".claude.json"),
        home.join(".gemini").join("settings.json"),
    ];

    if let Some(cfg_dir) = dirs::config_dir() {
        let claude_desktop = cfg_dir.join("Claude").join("claude_desktop_config.json");
        if claude_desktop.parent().map(|p| p.exists()).unwrap_or(false) {
            targets.push(claude_desktop);
        }
    }
    targets
}

fn install_mcp_configs(exe_str: &str) -> Result<()> {
    let entry = json!({
        "command": exe_str,
        "args": ["mcp"]
    });

    for target in mcp_json_targets() {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut root: Value = if target.exists() {
            let _ = backup_file(&target)?;
            let raw = fs::read_to_string(&target)?;
            serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
        } else {
            json!({})
        };

        if !root.is_object() {
            root = json!({});
        }
        let obj = root.as_object_mut().unwrap();
        let servers = obj
            .entry("mcpServers")
            .or_insert_with(|| json!({}));
        if !servers.is_object() {
            *servers = json!({});
        }
        servers
            .as_object_mut()
            .unwrap()
            .insert("ctx-guard".to_string(), entry.clone());

        fs::write(&target, serde_json::to_string_pretty(&root)?)?;
        println!("[4/4] Registered MCP server in {}", target.display());
    }

    // Also register in Codex config.toml if ~/.codex exists
    let codex_dir = Config::home_dir().join(".codex");
    if codex_dir.exists() {
        let codex_cfg = codex_dir.join("config.toml");
        let existing = if codex_cfg.exists() {
            let _ = backup_file(&codex_cfg)?;
            fs::read_to_string(&codex_cfg)?
        } else {
            String::new()
        };
        let escaped_exe = exe_str.replace('\\', "\\\\");
        let block = format!(
            "{MARKER_START}\n[mcp_servers.ctx-guard]\ncommand = \"{escaped_exe}\"\nargs = [\"mcp\"]\n{MARKER_END}"
        );
        let updated = upsert_marker_block(&existing, &block);
        fs::write(&codex_cfg, updated)?;
        println!("[4/4] Registered MCP server in {}", codex_cfg.display());
    }

    Ok(())
}

fn uninstall_mcp_configs() -> Result<()> {
    for target in mcp_json_targets() {
        if target.exists() {
            let raw = fs::read_to_string(&target)?;
            if let Ok(mut root) = serde_json::from_str::<Value>(&raw) {
                if let Some(servers) = root.get_mut("mcpServers").and_then(|s| s.as_object_mut()) {
                    if servers.remove("ctx-guard").is_some() {
                        let _ = backup_file(&target)?;
                        fs::write(&target, serde_json::to_string_pretty(&root)?)?;
                        println!("Removed ctx-guard from {}", target.display());
                    }
                }
            }
        }
    }

    let codex_cfg = Config::home_dir().join(".codex").join("config.toml");
    if codex_cfg.exists() {
        let existing = fs::read_to_string(&codex_cfg)?;
        if let Some(updated) = remove_marker_block(&existing) {
            let _ = backup_file(&codex_cfg)?;
            fs::write(&codex_cfg, updated)?;
        }
    }

    Ok(())
}
