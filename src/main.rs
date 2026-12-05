mod compressor;
mod config;
mod install;
mod mcp;
mod project;
mod proxy;
mod pty_wrap;

use anyhow::Result;
use clap::{Parser, Subcommand};
use config::{Config, RuntimeState};
use project::load_project_summary;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "ctx-guard",
    version,
    about = "70% context auto-compactor & cross-agent MCP context bridge for AI CLIs"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the local HTTP reverse proxy daemon (127.0.0.1:8787)
    Daemon,
    /// Run the standard stdio MCP server for cross-agent context sharing
    Mcp,
    /// Wrap an AI CLI inside a PTY to detect 70% context & auto-inject /compact
    Wrap {
        /// Target CLI executable (e.g., agy, claude, codex, raon)
        cli: String,
        /// Arguments forwarded to the wrapped CLI
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// One-click install: config, background service, shell wrappers, and MCP registration
    Install,
    /// Show daemon status, compression stats, and current project context path
    Status,
    /// Pause automatic context compression (proxy keeps forwarding transparently)
    Pause,
    /// Resume automatic context compression
    Resume,
    /// Uninstall background service, shell wrappers, and MCP registration
    Uninstall,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = Config::load_or_create()?;

    match cli.command {
        Commands::Daemon => {
            tracing_subscriber::fmt()
                .with_env_filter(
                    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
                )
                .init();
            proxy::run_daemon(config).await?;
        }
        Commands::Mcp => {
            mcp::run_mcp_server()?;
        }
        Commands::Wrap { cli: target, args } => {
            let code = pty_wrap::run_wrap(&config, &target, &args)?;
            std::process::exit(code);
        }
        Commands::Install => {
            install::run_install(&config)?;
        }
        Commands::Uninstall => {
            install::run_uninstall(&config)?;
        }
        Commands::Status => {
            run_status(&config).await?;
        }
        Commands::Pause => {
            set_paused(&config, true).await?;
        }
        Commands::Resume => {
            set_paused(&config, false).await?;
        }
    }

    Ok(())
}

async fn run_status(config: &Config) -> Result<()> {
    let url = format!("{}/__ctx_guard/status", config.base_url());
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()?;

    match client.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => {
            let val: serde_json::Value = resp.json().await?;
            println!("Daemon:       RUNNING ({})", config.listen_addr);
            println!(
                "State:        {}",
                if val["paused"].as_bool().unwrap_or(false) {
                    "PAUSED"
                } else {
                    "ACTIVE"
                }
            );
            println!(
                "Threshold:    {:.0}%",
                config.threshold_ratio * 100.0
            );
            println!(
                "Compressions: {} (est. {} tokens saved)",
                val["compressions_total"].as_u64().unwrap_or(0),
                val["tokens_saved_estimate"].as_u64().unwrap_or(0)
            );
            if let Some(ts) = val["last_compression_at"].as_str() {
                println!("Last Compact: {ts}");
            }
        }
        _ => {
            let rt = RuntimeState::load();
            println!("Daemon:       STOPPED (expected at {})", config.listen_addr);
            println!(
                "State:        {}",
                if rt.paused { "PAUSED" } else { "ACTIVE" }
            );
            println!(
                "Compressions: {} (est. {} tokens saved)",
                rt.compressions_total, rt.tokens_saved_estimate
            );
        }
    }

    if let Ok((info, _)) = load_project_summary(None) {
        println!("Project Root: {}", info.root_path);
        println!(
            "Context File: {} ({})",
            info.context_file,
            if info.exists { "saved" } else { "none yet" }
        );
    }
    Ok(())
}

async fn set_paused(config: &Config, paused: bool) -> Result<()> {
    let mut rt = RuntimeState::load();
    rt.paused = paused;
    let _ = rt.save();

    let action = if paused { "pause" } else { "resume" };
    let url = format!("{}/__ctx_guard/{action}", config.base_url());
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()?;
    let _ = client.post(&url).send().await;

    println!(
        "ctx-guard auto-compression {}",
        if paused { "PAUSED" } else { "RESUMED" }
    );
    Ok(())
}
