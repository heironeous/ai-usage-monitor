# AI Usage Monitor

**Think of it as a live fuel gauge for your AI subscriptions.**

AI Usage Monitor is a lightweight, translucent floating dashboard (and taskbar/tray icon) for Windows and Linux that shows how much usage you have left—and when your limits reset—across:

- **Google Antigravity** (5-hour and weekly Gemini limits, optional partner-model limits, and live session activity)
- **Anthropic Claude** (hourly, 5-hour, weekly all-model, and weekly Sonnet/Opus limits, plan tier badge, paid extra-usage tracking, and live Claude Code activity)
- **OpenAI ChatGPT / Codex** (hourly, 5-hour, weekly, code-review, and extra model limits, banked reset credits, extra credits, and live Codex activity)

Instead of getting cut off mid-task or digging through three different websites to check your limits, you can glance at one small overlay in the corner of your screen.

---

## What It Looks Like

| Expanded Dashboard | Compact Mini Overlay |
| :---: | :---: |
| ![Expanded Dashboard](docs/screenshot-expanded.png) | ![Compact HUD Overlay](docs/screenshot-compact.png) |

- **Expanded Dashboard** shows detailed bars, trend lines, daily usage, live session stats, and reset timers.
- **Compact Overlay** shrinks down into a tiny always-on-top strip that stays out of your way while you work.

---

## Quick Start (No Coding Required)

### 1. Download & Install
Grab the latest installer for your computer from the [**GitHub Releases**](https://github.com/heironeous/ai-usage-monitor/releases) page:

- **Windows:** Download `ai-usage-monitor-...-windows-x86_64.exe` and double-click it to run. *(No installation wizard needed—you can place it anywhere and enable "Launch automatically on system startup" inside Settings.)*
- **Ubuntu / Debian Linux:** Download the `.deb` file and install it with `sudo apt install ./ai-usage-monitor_*.deb`.
- **Fedora / RHEL Linux:** Download the `.rpm` file and install it with `sudo dnf install ./ai-usage-monitor-*.rpm`.

> **Want to try it before signing in?** Open **Settings** (the sliders icon in the top-right) and turn on **Show demo preview data** to explore the dashboard with sample numbers.

### 2. Connect Your Accounts
When you open the app, it automatically detects if you are already signed in to **Antigravity (`agy`)**, **Claude Code**, or **OpenAI Codex** on your computer.

If an account isn't detected automatically, just click the **Sign in** button on that card:
- **Google Antigravity:** Opens your browser to sign in with your Google account via the `agy` CLI.
- **Claude:** Opens Anthropic's official sign-in page in your browser, then asks you to paste the one-time code shown on screen back into the app.
- **ChatGPT:** Opens OpenAI's official sign-in page in your browser and connects automatically as soon as you approve it.

---

## How to Read the Dashboard

You don't need a technical background to understand every number on screen. Here is what each piece means:

### Usage Bars & The White Pace Line
- **Bar color** shows how much capacity is left: **Green** (plenty left), **Amber** (getting low, 40% or less), **Red** (critical, 15% or less).
- **The small white vertical tick mark** on each bar shows how much *time* is left in that reset window:
  - If the colored bar is **to the right** of the white mark, you have plenty of breathing room.
  - If the colored bar is **to the left** of the white mark, you are using your allowance faster than it refills.
- **Window labels** tell you how often a limit resets: `1h` (hourly), `5h` (rolling 5-hour session), `7d` (weekly).
- **Hover your mouse over any bar** to see a plain-English summary, exact local reset time, and burn-rate estimate.

### Badges & Indicators at a Glance

| What you see | What it means |
| :--- | :--- |
| **Green / Amber / Red dot** next to the provider name | Live service health from the provider's official status page (green = healthy, amber = degraded/slow, red = outage). **Click the dot** to open the provider's status page in your browser. |
| **`Pro` / `Max 5x` / `Max 20x` / `Plus`** | Your detected subscription plan tier. |
| **`1 active` / `1 run`** (green) | One of your local AI sessions is actively thinking or running a task right now. |
| **`1 waiting` / `1 wait`** (amber) | A local AI session finished its reply or needs your approval/input. |
| **`LOW`** (red) | That provider dropped below your low-usage alert threshold (20% by default). |
| **`THROTTLED`** (red) | The provider is currently blocking new requests because a limit was reached. |
| **`OVERAGE`** (amber) | You have gone past your included subscription limit and are spending paid extra-usage credits (shown with a spend progress bar). |
| **`~24%/h`** or **`Empty ~47m`** | Estimated burn speed based on recent usage, or roughly how soon you'll hit 0% at your current pace. |
| **`Today -17%`** | How much of your **weekly** allowance you have used today. Turns amber if you go past the steady pace of ~14% per day. |
| **`Reset credits: 2 banked`** | Emergency rate-limit reset tokens available on your ChatGPT plan, plus when the soonest one expires. |
| **`Retry 4m 12s`** | The provider temporarily asked the app to slow down its status checks; checking will resume automatically (or click **Refresh** to retry immediately). |

### Local Activity Bar (Bottom of Each Card)
When you use Antigravity, Claude Code, or Codex on your computer, a compact stats bar appears at the bottom of the card (hover over it for a full breakdown):
- **`13.1M tok`** — Total AI text/code units ("tokens") processed today.
- **`~$11.40`** — Rough estimate of what today's usage would have cost at pay-as-you-go API prices (handy for seeing the value of your monthly subscription).
- **`Cache 91%`** — How often the AI was able to reuse earlier conversation context instead of re-reading everything from scratch. **Higher is better**—if it drops below 70% (amber), your quota drains much faster.
- **`Ctx 64%`** — How full your latest conversation's working memory is. Turns amber/red as you get close to the model's memory limit.

### Footer Recommendations
- **Headroom** (bottom-left): Suggests which connected AI currently has the best breathing room, automatically factoring in outages, throttles, and limits that are about to reset.
- **Refill** (bottom-right): Countdown to the soonest quota reset across all your connected accounts.

---

## Everyday Controls & Shortcuts

### Mouse Controls
- **Move window:** Click and drag the top title bar.
- **Resize window:** Drag any edge or corner.
- **Switch Compact ↔ Expanded:** **Double-click** the top title bar (or click the stacked-bars button).
- **Adjust transparency:** Hover over the top title bar and **scroll your mouse wheel** up or down.
- **Quick menu:** **Right-click** the top title bar to snap to any screen corner, pick an opacity preset, copy a summary, or hide to the tray.
- **Collapse a single provider:** Click a provider's name or the small arrow (`▾`) next to it to fold it into a single summary line.

### Click-Through Mode (Ghost Mode)
Turning on **Click-Through** makes the overlay completely non-interactive so mouse clicks pass right through it to windows underneath—ideal if you keep it floating over a corner of your editor or browser.

> **How to turn Click-Through back off:** Because clicks pass through the window while it is active, right-click the **AI Usage Monitor icon in your system tray** (near your clock) and uncheck **Click-Through**.

### System Tray Icon & Notifications
- Even when you hide/close the overlay window, the app keeps running quietly in your taskbar/system tray using almost zero CPU.
- The tiny tray icon shows **3 live color bars** (top = Antigravity, middle = Claude, bottom = ChatGPT) that turn amber or red when a limit gets low.
- **Left-click** the tray icon to show or hide the overlay. **Right-click** it for quick toggles, **Copy Usage Summary**, **Force Refresh**, **Settings**, or **Quit**.
- Optional desktop notifications alert you once when a quota gets low and again when it resets back to full.

### Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| **`Ctrl + Alt + U`** *(Windows)* | Show or hide the overlay from anywhere |
| **`F5`** or **`Ctrl + R`** | Refresh all limits right now |
| **`Ctrl + C`** | Copy a clean text summary of your current limits to the clipboard |
| **`Esc`** | Return from Settings / Sign-In to the main dashboard |

---

## Customizing Settings

Click the **Settings** button (sliders icon in the top-right) to customize:
- **Appearance:** 4 built-in themes (*Obsidian*, *Midnight*, *Nord*, *High Contrast*), opacity slider, auto-brighten on hover, and a 2×2 screen-corner snap picker.
- **Display toggles:** Turn sparklines, headroom recommendations, live provider incident dots, local activity stats, or Antigravity's 3rd-party partner quota pool on or off individually.
- **Refresh interval:** Check every 15 seconds up to once an hour (default: every 60 seconds).
- **Alerts & Startup:** Pick your low-quota warning percentage (5%–50%), toggle low/reset desktop notifications, enable **Launch automatically on system startup**, and enable/disable individual providers.

---

## Privacy & Safety

- **Direct connections only:** Your credentials are only ever sent to the official provider endpoints (Google Antigravity CLI, Anthropic, and OpenAI). There is no telemetry server, analytics, or third-party backend.
- **Local-only storage:** Any tokens saved by the app stay strictly on your own computer in your user settings folder (with owner-only `0600` permissions on Linux).
- **Your chats stay private:** Local activity stats (`tok`, `Cache %`, `Ctx %`, active/waiting) only read numeric usage metadata and timestamps from your local CLI files—your prompts, messages, and source code are never uploaded or logged.

---

## Troubleshooting & FAQ

**I turned on Click-Through and now I can't move or click the overlay!**
Right-click the **AI Usage Monitor** icon in your system tray (next to the clock) and uncheck **Click-Through**.

**I clicked the close/minimize button, why is it still running?**
Closing or minimizing hides the overlay to the system tray so your live tray bars and low-quota alerts keep working. To exit completely, right-click the tray icon and choose **Quit AI Usage Monitor** (or click **Quit App** in Settings).

**Why does Claude show `Retry 4m ...` or an HTTP 429 message?**
Anthropic occasionally rate-limits frequent usage checks. The app automatically pauses scheduled checks for 5 minutes and keeps your last known numbers visible. You can increase the refresh interval in Settings (e.g. to `2m` or `5m`) if you see this often.

**Antigravity says `agy` was not found.**
Install the Antigravity CLI and sign in with `agy login`. If `agy` is installed in a custom folder, paste its full file path into **Settings → Antigravity → agy path**.

**The window got lost off-screen after unplugging a monitor.**
Simply restart the app—it automatically detects off-screen positions on Windows and moves itself back onto your visible display—or right-click the title bar / open Settings and snap it to a corner.

---

## For Developers (Building from Source & Tests)

### Windows
Use the included helper script (automatically finds Visual Studio / MSVC Build Tools and places a standalone `.exe` in `.\dist\ai-usage-monitor.exe`):
```powershell
.\build.ps1 -StopRunning -Run
```
Or run directly with Cargo:
```powershell
cargo run --release --locked
```

### Linux
No GTK or AppIndicator development headers are required — the Linux system tray agent uses pure-Rust D-Bus (`StatusNotifierItem`).

```bash
./build.sh --run
```
Or run directly with Cargo:
```bash
cargo run --release --locked
```

`./build.sh` mirrors `build.ps1` (`-r`/`--run`, `-o`/`--open-folder`, `-s`/`--stop-running`, `-i`/`--install`), automatically detects your OS and Linux distribution, places the release binary in `./dist/ai-usage-monitor`, and packages a `.deb` (Debian/Ubuntu, via `cargo-deb` or built-in `dpkg-deb`) or `.rpm` (Fedora/RHEL/SUSE, via `cargo-generate-rpm`, `rpmbuild`, or the bundled pure-Rust `rpm-builder`—no extra `cargo install` needed). You can also choose a format explicitly with `--deb`, `--rpm`, `--package both`, or `--no-package`.

> **Linux Desktop Notes:**
> - **System Tray:** Automatically activates whenever your desktop provides a `StatusNotifierWatcher` host (KDE Plasma, XFCE, Cinnamon, COSMIC, Waybar, Ubuntu GNOME, etc.). On **Fedora Workstation (GNOME)**, install and enable the AppIndicator extension (`sudo dnf install gnome-shell-extension-appindicator`) to show the tray icon in the top bar. When no system tray host is present, the app gracefully switches to minimize/exit behavior instead of hiding to a missing tray.
> - **Always on Top (GNOME / Wayland):** Because Wayland's `xdg-shell` protocol does not allow clients to set Always-on-Top or window position, the app prefers X11/XWayland whenever `DISPLAY` is available and falls back automatically to native Wayland otherwise (override with `WINIT_UNIX_BACKEND=wayland`).
> - **Transparency:** Transparent frameless overlays work best on a composited X11 desktop or a Wayland compositor that supports transparency hints.

### CLI Flags
- `--demo` — Launch in isolated preview mode with sample data (does not modify saved settings or cache).
- `--compact` — Start in Compact HUD mode.
- `--toggle` — Show/hide an already running instance.
- `--refresh` — Trigger an immediate refresh on the running instance.

### Local Data Files
Settings, caches, and saved credentials are stored in your OS config directory:
- **Windows:** `%APPDATA%\ai-usage-monitor\ai-usage-monitor\config\`
- **Linux:** `~/.config/ai-usage-monitor/`

Files stored there: `config.toml` (preferences), `cache.json` (last known limits), `history.json` (sparkline samples & daily weekly-budget anchors), and `credentials.json` (only if you sign in through the app's browser OAuth flow).

### Running Tests & Lints
```bash
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```
