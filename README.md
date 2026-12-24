# AI Usage Monitor

A lightweight, pure-Rust cross-platform (Windows & Linux) system tray agent and transparent always-on-top HUD overlay for monitoring your subscription usage limits across:

- **Google Antigravity** (5-hour & weekly Gemini quota pools)
- **Anthropic Claude** (hourly, 5-hour session, weekly all-models, weekly Sonnet/Opus, and extra usage)
- **OpenAI ChatGPT / Codex** (hourly, 5-hour, weekly limits, additional model limits, code review, and credits)

## Screenshots

| Expanded Dashboard | Compact HUD Overlay |
| :---: | :---: |
| ![Expanded Dashboard](docs/screenshot-expanded.png) | ![Compact HUD Overlay](docs/screenshot-compact.png) |

## Features

- **Dynamic System Tray Agent**: Runs quietly in the background with a **live-rendered tray icon** whose 3 horizontal bars reflect real-time remaining capacity for Antigravity, Claude, and ChatGPT (turning amber/red when low), a multi-line tooltip with countdowns, single-instance guard (re-launching focuses the existing overlay), and a native checkmark tray menu (Show Overlay, Compact HUD, Always on Top, Click-Through, Force Refresh, Settings, Quit).
- **Transparent Always-on-Top Overlay**: Frameless translucent dark-glass window resizable from any edge or corner, draggable header (**double-click** to toggle Compact HUD ↔ Expanded, **scroll wheel** over header to adjust opacity), auto-fitted Compact HUD showing all providers at once, and **Click-Through** (mouse passthrough) mode.
- **Burn-Rate Pacing Indicators & Low-Quota Alerts**: Every active usage bar renders a white pacing tick showing elapsed window time so you can see at a glance if you're ahead of or behind steady burn pace (hover any bar for detailed pacing buffer & local reset time). Configurable low-quota alert threshold highlights cards and the tray icon border.
- **Instant Startup Cache + Configurable Auto-Refresh**: Persists last known limits (`cache.json`) so the overlay displays immediately on launch and survives transient rate limits. Defaults to polling every 60s (configurable 15s–1h), with global Force Refresh (`↻` / `F5` / `Ctrl+R`) and per-provider refresh buttons.
- **Launch on System Startup**: Built-in cross-platform autostart toggle in Settings (Windows Registry `HKCU\...\Run` and Linux `~/.config/autostart/`).
- **Auto-Detect Local CLI Sessions + Browser OAuth Fallback**:
  - **Antigravity**: Automatically queries `agy usage --json`. If not signed in, offers a one-click browser sign-in (`agy login`).
  - **Claude**: Auto-detects Claude Code CLI credentials (`~/.claude/.credentials.json` or `$CLAUDE_CONFIG_DIR`). If none exist, launches Claude's OAuth 2.0 + PKCE flow in your browser and exchanges the callback code automatically, with automatic token refresh.
  - **ChatGPT**: Auto-detects Codex CLI credentials (`~/.codex/auth.json` or `$CODEX_HOME/auth.json`). If none exist, spins up a temporary local OAuth callback listener (`localhost:1455/auth/callback`) and opens ChatGPT's OAuth 2.0 + PKCE login in your browser, with automatic token refresh.
- **Demo Preview Mode**: Toggleable in Settings to preview the overlay layout with sample limits before connecting all three accounts.

## Building & Running

### Windows
```powershell
cargo run --release
```

### Linux
No GTK or AppIndicator development headers are required — the Linux system tray agent uses pure-Rust D-Bus (`StatusNotifierItem`).

```bash
cargo run --release
```

> **Linux Desktop Notes:**
> - **System Tray:** Automatically activates whenever your desktop provides a `StatusNotifierWatcher` host (KDE Plasma, XFCE, Cinnamon, COSMIC, Waybar, Ubuntu GNOME, etc.). On **Fedora Workstation (GNOME)**, install and enable the AppIndicator extension (`sudo dnf install gnome-shell-extension-appindicator`) to show the tray icon in the top bar. When no system tray host is present, the app gracefully switches to minimize/exit behavior instead of hiding to a missing tray.
> - **Always on Top (GNOME / Wayland):** Because Wayland's `xdg-shell` protocol does not allow clients to set Always-on-Top or window position, the app prefers X11/XWayland whenever `DISPLAY` is available and falls back automatically to native Wayland otherwise (override with `WINIT_UNIX_BACKEND=wayland`).

## Configuration

Settings are automatically persisted to your OS config directory:
- **Windows:** `%APPDATA%\ai-usage-monitor\ai-usage-monitor\config\config.toml`
- **Linux:** `~/.config/ai-usage-monitor/config.toml`

App-obtained OAuth tokens (when not using existing CLI sessions) are saved locally in `credentials.json` inside the same config directory (with `0600` permissions on Linux) and are never sent anywhere except their official provider endpoints.

## Running Tests

```bash
cargo test
```
