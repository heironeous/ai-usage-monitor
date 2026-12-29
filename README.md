# AI Usage Monitor

A lightweight, pure-Rust cross-platform (Windows & Linux) system tray agent and transparent always-on-top HUD overlay for monitoring your subscription usage limits across:

- **Google Antigravity** (5-hour & weekly Gemini quota pools, optional 3rd-party/partner pool, and live local `agy` server turns)
- **Anthropic Claude** (hourly, 5-hour session, weekly all-models, weekly Sonnet/Opus, actual plan tier `Pro` / `Max 5x` / `Max 20x`, extra-usage overage bar, and local Claude Code CLI telemetry)
- **OpenAI ChatGPT / Codex** (hourly, 5-hour, weekly limits, additional model limits, code review, throttle state, extra credits, banked reset credits, and local Codex CLI telemetry)

## Screenshots

| Expanded Dashboard | Compact HUD Overlay |
| :---: | :---: |
| ![Expanded Dashboard](docs/screenshot-expanded.png) | ![Compact HUD Overlay](docs/screenshot-compact.png) |

## Features

- **Dynamic System Tray Agent**: Runs quietly in the background with a **live-rendered tray icon** whose 3 horizontal bars reflect real-time remaining capacity for Antigravity, Claude, and ChatGPT (turning amber/red when low), a multi-line tooltip with countdowns, single-instance guard (re-launching focuses the existing overlay), and a native checkmark tray menu (Show Overlay, Compact HUD, Always on Top, Click-Through, Force Refresh, Settings, Quit).
- **Transparent Always-on-Top Overlay**: Frameless translucent dark-glass window resizable from any edge or corner, draggable header (**double-click** to toggle Compact HUD ↔ Expanded, **scroll wheel** over header to adjust opacity), auto-fitted Compact HUD showing all providers at once, and **Click-Through** (mouse passthrough) mode.
- **Burn-Rate Pacing, Daily Weekly-Budget Share & Smart Recommendations**: Every active usage bar renders a white pacing tick showing elapsed window time, sparklines with burn-rate ETAs, and a `Today -X%` share badge on weekly buckets (highlighted when exceeding the steady `14.3%/day` pace). The expanded footer highlights the **reset- and outage-aware** provider with the most sustainable headroom alongside a cross-provider **Next Refill** countdown.
- **Throttle, Overage, Reset Credits & Latency Alerts**: Automatically surfaces `THROTTLED` badges when ChatGPT reports `allowed: false` / `limit_reached: true`, `OVERAGE` badges with a spend progress bar when Claude Extra Usage is actively charging beyond included quota, banked ChatGPT reset credits with next expiry, live HTTP 429 backoff countdowns, and slow-response latency badges (with exact millisecond latency on hover).
- **Live Provider Incident / Outage Monitoring**: Polls public, unauthenticated status feeds (`status.anthropic.com`, `status.openai.com`, and Google Cloud AI incidents) every 3 minutes to show clickable operational/degraded/outage indicators right on each provider card (toggleable in Settings).
- **Local CLI Developer Telemetry (Zero Extra API Calls)**: Incrementally reads local CLI session logs (`~/.gemini/antigravity-cli/brain/*/…/transcript.jsonl`, `~/.claude/projects/**/*.jsonl`, `~/.codex/sessions/**/rollout-*.jsonl`) and `agy server status` to display live **active / waiting agent pills** (`1 active · 1 waiting` / `1 run · 1 wait`), **today's token volume**, **estimated API-equivalent value ($)**, **prompt cache hit ratio** (highlighted when `< 70%`), and **latest session context window fill %** (toggleable in Settings).
- **Instant Startup Cache + Configurable Auto-Refresh**: Persists last known limits (`cache.json`) and usage history/daily anchors (`history.json`) so the overlay displays immediately on launch and survives transient rate limits. Defaults to polling every 60s (configurable 15s–1h), with global Force Refresh (`↻` / `F5` / `Ctrl+R`), clipboard summary copy (`Ctrl+C`), and per-provider refresh buttons.
- **Launch on System Startup**: Built-in cross-platform autostart toggle in Settings (Windows Registry `HKCU\...\Run` and Linux `~/.config/autostart/`).
- **Auto-Detect Local CLI Sessions + Browser OAuth Fallback**:
  - **Antigravity**: Automatically queries `agy usage --json` (with an optional Settings toggle to include the 3rd-party/partner quota pool) and `agy server status` for active turns. If not signed in, offers a one-click browser sign-in (`agy login`).
  - **Claude**: Auto-detects Claude Code CLI credentials (`~/.claude/.credentials.json` or `$CLAUDE_CONFIG_DIR`), including `subscriptionType` / `rateLimitTier` (`Pro`, `Max 5x`, `Max 20x`), and enriches browser OAuth sessions once per token via `/api/oauth/profile`. Otherwise launches Claude's OAuth 2.0 + PKCE flow in your browser with automatic token refresh.
  - **ChatGPT**: Auto-detects Codex CLI credentials (`~/.codex/auth.json` or `$CODEX_HOME/auth.json`). If none exist, spins up a temporary local OAuth callback listener (`localhost:1455/auth/callback`) and opens ChatGPT's OAuth 2.0 + PKCE login in your browser, with automatic token refresh.
- **Demo Preview Mode**: Toggleable in Settings to preview the overlay layout with sample limits before connecting all three accounts.

## Building & Running

### Windows
```powershell
cargo run --release
```

### Linux
Install GTK 3 development headers required to build `tray-icon` on Linux (at runtime, `libayatana-appindicator3` or `libappindicator-gtk3` is also needed for the system tray icon):

**Debian / Ubuntu:**
```bash
sudo apt install libgtk-3-dev pkg-config libayatana-appindicator3-1
cargo run --release
```

**Fedora:**
```bash
sudo dnf install gtk3-devel pkg-config libappindicator-gtk3
cargo run --release
```

> **Linux Transparency Note:** Transparent frameless overlays work best on a composited X11 desktop or a Wayland compositor supporting layer/transparency hints.

## Configuration

Settings are automatically persisted to your OS config directory:
- **Windows:** `%APPDATA%\ai-usage-monitor\ai-usage-monitor\config\config.toml`
- **Linux:** `~/.config/ai-usage-monitor/config.toml`

App-obtained OAuth tokens (when not using existing CLI sessions) are saved locally in `credentials.json` inside the same config directory (with `0600` permissions on Linux) and are never sent anywhere except their official provider endpoints. Local CLI telemetry reads only token/usage metadata from your local session files and never uploads or logs prompt contents.

## Running Tests

```bash
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```
