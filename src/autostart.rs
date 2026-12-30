use anyhow::{anyhow, Context, Result};

#[cfg(target_os = "windows")]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(target_os = "windows")]
const VALUE_NAME: &str = "AIUsageMonitor";
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Enable or disable launching AI Usage Monitor automatically on OS login.
pub fn set_start_on_login(enabled: bool) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        if enabled {
            let exe = std::env::current_exe().context("resolve current executable path")?;
            let exe_quoted = format!("\"{}\"", exe.display());
            let status = Command::new("reg")
                .args(["add", RUN_KEY, "/v", VALUE_NAME, "/t", "REG_SZ", "/d", &exe_quoted, "/f"])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .context("invoke reg.exe to enable startup")?;
            if !status.success() {
                return Err(anyhow!("Failed to add startup registry entry (exit {:?})", status.code()));
            }
        } else {
            let _ = Command::new("reg")
                .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        let autostart_dir = crate::config::home_dir()
            .ok_or_else(|| anyhow!("Could not locate home directory"))?
            .join(".config")
            .join("autostart");
        let desktop_file = autostart_dir.join("ai-usage-monitor.desktop");

        if enabled {
            std::fs::create_dir_all(&autostart_dir)?;
            let exe = std::env::current_exe().context("resolve current executable path")?;
            let content = format!(
                "[Desktop Entry]\nType=Application\nName=AI Usage Monitor\nExec=\"{}\"\nIcon=ai-usage-monitor\nStartupWMClass=ai-usage-monitor\nX-GNOME-Autostart-enabled=true\n",
                exe.display()
            );
            std::fs::write(&desktop_file, content)
                .with_context(|| format!("write {}", desktop_file.display()))?;
        } else if desktop_file.exists() {
            std::fs::remove_file(&desktop_file)?;
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = enabled;
        Err(anyhow!("Start-on-login is only implemented for Windows and Linux"))
    }
}
