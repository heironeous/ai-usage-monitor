use anyhow::{anyhow, Context, Result};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::process::Command;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(60);

struct CachedBinary {
    custom_key: Option<String>,
    resolved: Option<PathBuf>,
    checked_at: Instant,
}

/// Resolve the `agy` CLI binary path (custom override, PATH lookup, or common install paths).
/// Caches both positive and negative lookups so repeated 20s/60s polls and UI frames never
/// repeatedly scan every directory in `$PATH`.
pub fn find_agy_binary(custom_path: Option<&str>) -> Option<PathBuf> {
    static CACHE: OnceLock<Mutex<Option<CachedBinary>>> = OnceLock::new();
    let key = custom_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let mutex = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = mutex.lock()
        && let Some(entry) = guard.as_ref()
        && entry.custom_key == key
    {
        match entry.resolved {
            Some(ref p) if p.is_file() => return Some(p.clone()),
            None if entry.checked_at.elapsed() < NEGATIVE_CACHE_TTL => return None,
            _ => {}
        }
    }

    let resolved = resolve_agy_binary_uncached(key.as_deref());
    if let Ok(mut guard) = mutex.lock() {
        *guard = Some(CachedBinary {
            custom_key: key,
            resolved: resolved.clone(),
            checked_at: Instant::now(),
        });
    }
    resolved
}

fn resolve_agy_binary_uncached(custom_path: Option<&str>) -> Option<PathBuf> {
    if let Some(custom) = custom_path {
        let p = PathBuf::from(custom);
        if p.exists() {
            return Some(p);
        }
    }

    // Check PATH candidates
    let names: &[&str] = if cfg!(target_os = "windows") {
        &["agy.exe", "agy.cmd", "agy.bat", "agy"]
    } else {
        &["agy"]
    };

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    // Fallback common install locations
    if let Some(home) = crate::config::home_dir() {
        let extra = if cfg!(target_os = "windows") {
            vec![
                home.join(".antigravity").join("bin").join("agy.exe"),
                home.join("AppData")
                    .join("Local")
                    .join("Programs")
                    .join("Antigravity")
                    .join("bin")
                    .join("agy.exe"),
                home.join("AppData")
                    .join("Local")
                    .join("Antigravity")
                    .join("agy.exe"),
            ]
        } else {
            vec![
                home.join(".local").join("bin").join("agy"),
                home.join(".antigravity").join("bin").join("agy"),
                PathBuf::from("/usr/local/bin/agy"),
            ]
        };
        for candidate in extra {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// Build a `tokio::process::Command` for `agy` that avoids flashing console windows on Windows.
pub fn agy_command(binary: &PathBuf) -> Command {
    #[cfg(target_os = "windows")]
    {
        let mut cmd = Command::new(binary);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(not(target_os = "windows"))]
    {
        Command::new(binary)
    }
}

/// Launch `agy login` which opens the system browser to Google Antigravity's OAuth sign-in page.
pub async fn launch_browser_login(custom_path: Option<&str>) -> Result<()> {
    let binary = find_agy_binary(custom_path).ok_or_else(|| {
        anyhow!(
            "Antigravity CLI (`agy`) not found on PATH. Install `agy` or set its path in Settings."
        )
    })?;

    let status = agy_command(&binary)
        .arg("login")
        .status()
        .await
        .with_context(|| format!("Failed to launch {} login", binary.display()))?;

    if status.success() {
        Ok(())
    } else {
        Err(anyhow!(
            "`agy login` exited with status {:?}. Please finish Google sign-in in your browser.",
            status.code()
        ))
    }
}
