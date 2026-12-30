use crate::history::UsageHistory;
use crate::models::ProviderSnapshot;
use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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
    /// Poll public provider status pages and display incident badges in the HUD.
    pub show_provider_status: bool,
    /// Read local CLI session logs (Claude Code, Codex, Antigravity) for tokens, cache %, context %, and active agents.
    pub show_local_telemetry: bool,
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
    /// Include Antigravity's shared 3rd-party / partner model quota pool in the HUD.
    pub include_agy_partner_pool: bool,
}

impl Default for ProvidersConfig {
    fn default() -> Self {
        Self {
            antigravity_enabled: true,
            claude_enabled: true,
            chatgpt_enabled: true,
            agy_binary_path: None,
            include_agy_partner_pool: false,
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
            show_provider_status: true,
            show_local_telemetry: true,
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
    /// Optional user email/label extracted from token or profile.
    pub account_label: Option<String>,
    /// Optional human-readable subscription tier (e.g. "Max 5x", "Pro").
    #[serde(default)]
    pub plan_label: Option<String>,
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
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        if let Some(proj) = ProjectDirs::from("dev", "ai-usage-monitor", "ai-usage-monitor") {
            proj.config_dir().to_path_buf()
        } else if let Some(home) = home_dir() {
            home.join(".ai-usage-monitor")
        } else {
            PathBuf::from(".")
        }
    })
    .clone()
}

pub fn home_dir() -> Option<PathBuf> {
    static HOME: OnceLock<Option<PathBuf>> = OnceLock::new();
    HOME.get_or_init(|| directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()))
        .clone()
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

/// Replace `path` atomically (temp file + rename) so a crash mid-write can't leave a truncated file.
/// The temp file is owner-only on Unix from creation, so credentials are never briefly readable.
fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    static WRITE_LOCK: Mutex<()> = Mutex::new(());
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // A stale temp file would keep its old permissions.
    let _ = fs::remove_file(&tmp);

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .with_context(|| format!("create {}", tmp.display()))?;
    file.write_all(contents.as_bytes())
        .and_then(|()| file.sync_all())
        .with_context(|| format!("write {}", tmp.display()))?;
    drop(file);
    fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))
}

/// Load a user-owned file, falling back to defaults. An unparsable file is copied aside first,
/// because the next save would otherwise overwrite the user's settings or sign-ins for good.
fn load_or_default<T: Default, E: std::fmt::Display>(
    path: &Path,
    parse: impl FnOnce(&str) -> std::result::Result<T, E>,
) -> T {
    let Ok(contents) = fs::read_to_string(path) else {
        return T::default();
    };
    parse(&contents).unwrap_or_else(|err| {
        let mut backup = path.as_os_str().to_owned();
        backup.push(".invalid");
        let _ = fs::copy(path, &backup);
        log::warn!("Ignoring invalid {}: {err}", path.display());
        T::default()
    })
}

pub fn load_usage_history() -> UsageHistory {
    let path = history_file_path();
    match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents).unwrap_or_default(),
        Err(_) => UsageHistory::default(),
    }
}

pub fn save_usage_history(history: &UsageHistory) -> Result<()> {
    let serialized = serde_json::to_string(history).context("serialize usage history")?;
    write_atomic(&history_file_path(), &serialized)
}

pub fn load_usage_cache() -> Vec<ProviderSnapshot> {
    let path = cache_file_path();
    match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

pub fn save_usage_cache(snapshots: &[ProviderSnapshot]) -> Result<()> {
    let cacheable: Vec<&ProviderSnapshot> = snapshots
        .iter()
        .filter(|s| !s.buckets.is_empty() && !s.is_demo())
        .collect();
    let serialized = serde_json::to_string(&cacheable).context("serialize usage cache")?;
    write_atomic(&cache_file_path(), &serialized)
}

pub fn load_config() -> AppConfig {
    load_or_default(&config_file_path(), toml::from_str)
}

pub fn save_config(cfg: &AppConfig) -> Result<()> {
    let serialized = toml::to_string_pretty(cfg).context("serialize config to TOML")?;
    write_atomic(&config_file_path(), &serialized)
}

pub fn load_stored_credentials() -> StoredCredentials {
    load_or_default(&credentials_file_path(), |s| serde_json::from_str(s))
}

pub fn save_stored_credentials(creds: &StoredCredentials) -> Result<()> {
    let serialized =
        serde_json::to_string_pretty(creds).context("serialize credentials to JSON")?;
    write_atomic(&credentials_file_path(), &serialized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_and_invalid_files_are_backed_up() {
        let dir = std::env::temp_dir().join(format!("ai-usage-monitor-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        write_atomic(&path, "first, much longer contents").unwrap();
        write_atomic(&path, "not = [valid").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "not = [valid");
        assert!(!dir.join("config.toml.tmp").exists());

        let cfg: AppConfig = load_or_default(&path, toml::from_str);
        assert_eq!(cfg.refresh_interval_secs, 60);
        assert_eq!(
            fs::read_to_string(dir.join("config.toml.invalid")).unwrap(),
            "not = [valid"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
