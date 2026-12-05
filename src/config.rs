use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_listen_addr")]
    pub listen_addr: String,
    #[serde(default = "default_threshold_ratio")]
    pub threshold_ratio: f64,
    #[serde(default = "default_pty_byte_threshold")]
    pub pty_byte_threshold: usize,
    #[serde(default = "default_pty_idle_ms")]
    pub pty_idle_ms: u64,
    #[serde(default = "default_pty_cooldown_secs")]
    pub pty_cooldown_secs: u64,
    #[serde(default)]
    pub summarizer: SummarizerConfig,
    #[serde(default)]
    pub upstreams: UpstreamsConfig,
    #[serde(default = "default_cli_wrappers")]
    pub cli_wrappers: Vec<String>,
    #[serde(default)]
    pub model_limits: HashMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SummarizerConfig {
    /// "auto", "gemini", "anthropic", or "openai"
    #[serde(default = "default_summarizer_provider")]
    pub provider: String,
    #[serde(default = "default_anthropic_model")]
    pub anthropic_model: String,
    #[serde(default = "default_openai_model")]
    pub openai_model: String,
    #[serde(default = "default_gemini_model")]
    pub gemini_model: String,
    #[serde(default)]
    pub api_key: Option<String>,
}

impl Default for SummarizerConfig {
    fn default() -> Self {
        Self {
            provider: default_summarizer_provider(),
            anthropic_model: default_anthropic_model(),
            openai_model: default_openai_model(),
            gemini_model: default_gemini_model(),
            api_key: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpstreamsConfig {
    #[serde(default = "default_anthropic_upstream")]
    pub anthropic: String,
    #[serde(default = "default_openai_upstream")]
    pub openai: String,
    #[serde(default = "default_gemini_upstream")]
    pub gemini: String,
}

impl Default for UpstreamsConfig {
    fn default() -> Self {
        Self {
            anthropic: default_anthropic_upstream(),
            openai: default_openai_upstream(),
            gemini: default_gemini_upstream(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RuntimeState {
    pub paused: bool,
    pub pid: Option<u32>,
    pub compressions_total: u64,
    pub tokens_saved_estimate: u64,
    pub last_compression_at: Option<String>,
    pub last_project_hash: Option<String>,
}

fn default_listen_addr() -> String {
    "127.0.0.1:8787".to_string()
}
fn default_threshold_ratio() -> f64 {
    0.70
}
fn default_pty_byte_threshold() -> usize {
    120_000
}
fn default_pty_idle_ms() -> u64 {
    2500
}
fn default_pty_cooldown_secs() -> u64 {
    60
}
fn default_summarizer_provider() -> String {
    "auto".to_string()
}
fn default_anthropic_model() -> String {
    "claude-3-5-haiku-latest".to_string()
}
fn default_openai_model() -> String {
    "gpt-4o-mini".to_string()
}
fn default_gemini_model() -> String {
    "gemini-2.5-flash".to_string()
}
fn default_anthropic_upstream() -> String {
    "https://api.anthropic.com".to_string()
}
fn default_openai_upstream() -> String {
    "https://api.openai.com".to_string()
}
fn default_gemini_upstream() -> String {
    "https://generativelanguage.googleapis.com".to_string()
}
fn default_cli_wrappers() -> Vec<String> {
    vec![
        "agy".to_string(),
        "claude".to_string(),
        "codex".to_string(),
        "raon".to_string(),
    ]
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen_addr: default_listen_addr(),
            threshold_ratio: default_threshold_ratio(),
            pty_byte_threshold: default_pty_byte_threshold(),
            pty_idle_ms: default_pty_idle_ms(),
            pty_cooldown_secs: default_pty_cooldown_secs(),
            summarizer: SummarizerConfig::default(),
            upstreams: UpstreamsConfig::default(),
            cli_wrappers: default_cli_wrappers(),
            model_limits: HashMap::new(),
        }
    }
}

impl Config {
    pub fn home_dir() -> PathBuf {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
    }

    pub fn base_dir() -> PathBuf {
        Self::home_dir().join(".ctx-guard")
    }

    pub fn config_path() -> PathBuf {
        Self::base_dir().join("config.toml")
    }

    pub fn state_path() -> PathBuf {
        Self::base_dir().join("state.json")
    }

    pub fn projects_dir() -> PathBuf {
        Self::base_dir().join("projects")
    }

    pub fn logs_dir() -> PathBuf {
        Self::base_dir().join("logs")
    }

    pub fn ensure_dirs() -> Result<()> {
        fs::create_dir_all(Self::base_dir())?;
        fs::create_dir_all(Self::projects_dir())?;
        fs::create_dir_all(Self::logs_dir())?;
        Ok(())
    }

    pub fn load_or_create() -> Result<Self> {
        Self::ensure_dirs()?;
        let path = Self::config_path();
        if path.exists() {
            let content = fs::read_to_string(&path)
                .with_context(|| format!("Failed to read {}", path.display()))?;
            let cfg: Config = toml::from_str(&content)
                .with_context(|| format!("Failed to parse {}", path.display()))?;
            Ok(cfg)
        } else {
            let cfg = Config::default();
            cfg.save()?;
            Ok(cfg)
        }
    }

    pub fn save(&self) -> Result<()> {
        Self::ensure_dirs()?;
        let toml_str = toml::to_string_pretty(self)?;
        fs::write(Self::config_path(), toml_str)?;
        Ok(())
    }

    pub fn context_limit_for_model(&self, model: &str) -> usize {
        let m = model.to_lowercase();
        if let Some(&limit) = self.model_limits.get(&m) {
            return limit;
        }
        if let Some(&limit) = self.model_limits.get(model) {
            return limit;
        }
        if m.contains("gemini") {
            return 1_000_000;
        }
        if m.contains("claude") {
            return 200_000;
        }
        if m.contains("gpt-4.1") || m.contains("o3") || m.contains("o4") || m.contains("codex") {
            return 200_000;
        }
        if m.contains("gpt-4") || m.contains("o1") || m.contains("gpt-3.5") {
            return 128_000;
        }
        128_000
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.listen_addr)
    }
}

impl RuntimeState {
    pub fn load() -> Self {
        let path = Config::state_path();
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(state) = serde_json::from_str(&raw) {
                return state;
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<()> {
        Config::ensure_dirs()?;
        let json = serde_json::to_string_pretty(self)?;
        fs::write(Config::state_path(), json)?;
        Ok(())
    }
}
