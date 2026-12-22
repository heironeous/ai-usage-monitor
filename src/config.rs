use crate::history::UsageHistory;
use crate::models::ProviderSnapshot;
use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// Visual color theme preset for the transparent HUD overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OverlayTheme {
    #[default]
    Obsidian,
    Midnight,
    Nord,
    HighContrast,
}

impl OverlayTheme {
    pub const ALL: [OverlayTheme; 4] = [
        OverlayTheme::Obsidian,
        OverlayTheme::Midnight,
        OverlayTheme::Nord,
        OverlayTheme::HighContrast,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            OverlayTheme::Obsidian => "Obsidian",
            OverlayTheme::Midnight => "Midnight",
            OverlayTheme::Nord => "Nord",
            OverlayTheme::HighContrast => "High Contrast",
        }
    }
}

/// Persistent user configuration saved in `<config_dir>/ai-usage-monitor/config.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Background polling interval in seconds (default: 60s).
    pub refresh_interval_secs: u64,
    /// Overlay background opacity (0.20 ..= 0.98).
    pub overlay_opacity: f32,
    /// Keep floating overlay on top of other windows.
    pub always_on_top: bool,
    /// Start in compact HUD mode (minimal translucent widget) vs expanded mode.
    pub compact_mode: bool,
    /// Enable click-through (mouse passthrough) on the overlay.
    pub click_through: bool,
    /// Show realistic demo values when a provider is not authenticated (useful for previewing UI).
    pub demo_mode: bool,
    /// Remembered window position [x, y].
    pub window_pos: Option<[f32; 2]>,
    /// Remembered window size [w, h] in expanded mode.
    pub window_size: [f32; 2],
    /// Remembered window size [w, h] in compact HUD mode.
    pub compact_size: [f32; 2],
    /// Automatically fit compact height to show all enabled providers without scrolling.
    pub compact_auto_fit: bool,
    /// Warn visually when any active bucket drops at or below this remaining %.
    pub low_quota_threshold_percent: u8,
    /// Send a desktop notification when a quota drops to or below the low threshold.
    pub notify_on_low_quota: bool,
    /// Send a desktop notification when a previously low/exhausted quota resets.
    pub notify_on_reset: bool,
    /// Show mini usage history sparklines & burn-rate ETA in expanded view.
    pub show_sparklines: bool,
    /// Show a subtle "Best headroom" provider recommendation pill in the footer.
    pub show_best_headroom: bool,
    /// Smoothly brighten overlay opacity while hovered for effortless reading.
    pub hover_brighten: bool,
    /// Enable the system-wide Ctrl+Alt+U hotkey (Windows) to toggle the overlay.
    pub global_hotkey_enabled: bool,
    /// Color theme preset for the overlay.
    pub theme: OverlayTheme,
    /// Launch AI Usage Monitor automatically on OS login.
    pub start_on_login: bool,
    /// Provider enable toggles & optional overrides.
    pub providers: ProvidersConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProvidersConfig {
    pub antigravity_enabled: bool,
    pub claude_enabled: bool,
    pub chatgpt_enabled: bool,
    /// Optional custom path to the `agy` CLI binary (if not on PATH).
    pub agy_binary_path: Option<String>,
}

impl Default for ProvidersConfig {
    fn default() -> Self {
        Self {
            antigravity_enabled: true,
            claude_enabled: true,
            chatgpt_enabled: true,
            agy_binary_path: None,
        }
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            refresh_interval_secs: 60,
            overlay_opacity: 0.84,
            always_on_top: true,
            compact_mode: false,
            click_through: false,
            demo_mode: false,
            window_pos: None,
            window_size: [360.0, 480.0],
            compact_size: [300.0, 305.0],
            compact_auto_fit: true,
            low_quota_threshold_percent: 20,
            notify_on_low_quota: true,
            notify_on_reset: true,
            show_sparklines: true,
            show_best_headroom: true,
            hover_brighten: true,
            global_hotkey_enabled: true,
            theme: OverlayTheme::Obsidian,
            start_on_login: false,
            providers: ProvidersConfig::default(),
        }
    }
}

/// Locally cached OAuth tokens obtained through the app's built-in browser OAuth flows
/// (only used when local CLI sessions are absent or user explicitly signed in via this app).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredCredentials {
    pub claude: Option<OAuthTokenRecord>,
    pub chatgpt: Option<OAuthTokenRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthTokenRecord {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix epoch milliseconds when the access token expires.
    pub expires_at_ms: Option<i64>,
    /// Optional account/organization ID (used by ChatGPT `ChatGPT-Account-Id` header).
    pub account_id: Option<String>,
    /// Optional user email/label extracted from token.
    pub account_label: Option<String>,
}

impl OAuthTokenRecord {
    /// Returns true if the token is expired or within 2 minutes of expiring.
    pub fn is_expired_soon(&self) -> bool {
        let Some(exp_ms) = self.expires_at_ms else {
            return false;
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        now_ms + 120_000 >= exp_ms
    }
}

pub fn app_config_dir() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("dev", "ai-usage-monitor", "ai-usage-monitor") {
        proj.config_dir().to_path_buf()
    } else if let Some(home) = home_dir() {
        home.join(".ai-usage-monitor")
    } else {
        PathBuf::from(".")
    }
}

pub fn home_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf())
}

pub fn config_file_path() -> PathBuf {
    app_config_dir().join("config.toml")
}

pub fn credentials_file_path() -> PathBuf {
    app_config_dir().join("credentials.json")
}

pub fn cache_file_path() -> PathBuf {
    app_config_dir().join("cache.json")
}

pub fn history_file_path() -> PathBuf {
    app_config_dir().join("history.json")
}

pub fn load_usage_history() -> UsageHistory {
    let path = history_file_path();
    match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents).unwrap_or_default(),
        Err(_) => UsageHistory::default(),
    }
}

pub fn save_usage_history(history: &UsageHistory) -> Result<()> {
    let dir = app_config_dir();
    fs::create_dir_all(&dir).with_context(|| format!("create config dir {}", dir.display()))?;
    let serialized = serde_json::to_string(history).context("serialize usage history")?;
    fs::write(history_file_path(), serialized).context("write history.json")?;
    Ok(())
}

pub fn load_usage_cache() -> Vec<ProviderSnapshot> {
    let path = cache_file_path();
    match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

pub fn save_usage_cache(snapshots: &[ProviderSnapshot]) -> Result<()> {
    let dir = app_config_dir();
    fs::create_dir_all(&dir).with_context(|| format!("create config dir {}", dir.display()))?;
    let cacheable: Vec<&ProviderSnapshot> = snapshots
        .iter()
        .filter(|s| !s.buckets.is_empty())
        .collect();
    let serialized = serde_json::to_string(&cacheable).context("serialize usage cache")?;
    fs::write(cache_file_path(), serialized).context("write cache.json")?;
    Ok(())
}

pub fn load_config() -> AppConfig {
    let path = config_file_path();
    match fs::read_to_string(&path) {
        Ok(contents) => toml::from_str(&contents).unwrap_or_default(),
        Err(_) => AppConfig::default(),
    }
}

pub fn save_config(cfg: &AppConfig) -> Result<()> {
    let dir = app_config_dir();
    fs::create_dir_all(&dir).with_context(|| format!("create config dir {}", dir.display()))?;
    let serialized = toml::to_string_pretty(cfg).context("serialize config to TOML")?;
    fs::write(config_file_path(), serialized).context("write config.toml")?;
    Ok(())
}

pub fn load_stored_credentials() -> StoredCredentials {
    let path = credentials_file_path();
    match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents).unwrap_or_default(),
        Err(_) => StoredCredentials::default(),
    }
}

pub fn save_stored_credentials(creds: &StoredCredentials) -> Result<()> {
    let dir = app_config_dir();
    fs::create_dir_all(&dir).with_context(|| format!("create config dir {}", dir.display()))?;
    let path = credentials_file_path();
    let serialized =
        serde_json::to_string_pretty(creds).context("serialize credentials to JSON")?;
    fs::write(&path, serialized).context("write credentials.json")?;

    // Restrict file permissions to owner-only on Unix.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }

    Ok(())
}
