use crate::auth::antigravity::{agy_command, find_agy_binary};
use crate::config;
use chrono::{DateTime, Local, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

const MAX_SCANNED_FILES: usize = 256;
const ACTIVE_WINDOW_SECS: i64 = 90;
const RUNNING_STEP_WINDOW_SECS: i64 = 180;
const WAITING_WINDOW_SECS: i64 = 300;

/// Local-only developer telemetry gathered from CLI logs/state (zero cloud API calls).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderTelemetry {
    /// Local coding sessions currently executing a model turn.
    pub active_sessions: u32,
    /// Local sessions paused awaiting user input or tool approval.
    pub waiting_sessions: u32,
    /// Today's non-cached input tokens (since local midnight).
    pub today_input_tokens: u64,
    /// Today's output tokens (since local midnight).
    pub today_output_tokens: u64,
    /// Today's prompt-cache read tokens.
    pub today_cache_read_tokens: u64,
    /// Today's prompt-cache creation tokens.
    pub today_cache_create_tokens: u64,
    /// Today's reasoning tokens (when reported separately, e.g. Codex).
    pub today_reasoning_tokens: u64,
    /// Estimated equivalent API cost today in USD.
    pub today_api_equiv_usd: f64,
    /// Prompt cache hit ratio across today's input tokens (0.0..=100.0).
    pub cache_hit_ratio: Option<f64>,
    /// Context window fill % of the most recently active session (0.0..=100.0).
    pub active_context_percent: Option<f64>,
    /// Model name seen in the most recent active turn.
    pub active_model: Option<String>,
}

impl ProviderTelemetry {
    pub fn today_total_tokens(&self) -> u64 {
        self.today_input_tokens
            .saturating_add(self.today_output_tokens)
            .saturating_add(self.today_cache_read_tokens)
            .saturating_add(self.today_cache_create_tokens)
            .saturating_add(self.today_reasoning_tokens)
    }

    /// Format large token counts concisely (e.g., `14.2M`, `842K`, `520`).
    pub fn format_tokens(count: u64) -> String {
        if count >= 1_000_000_000 {
            format!("{:.2}B", count as f64 / 1_000_000_000.0)
        } else if count >= 10_000_000 {
            format!("{:.1}M", count as f64 / 1_000_000.0)
        } else if count >= 1_000_000 {
            format!("{:.2}M", count as f64 / 1_000_000.0)
        } else if count >= 1_000 {
            format!("{:.0}K", count as f64 / 1_000.0)
        } else {
            count.to_string()
        }
    }
}

/// Realistic preview telemetry for `--demo` mode.
pub fn demo_telemetry() -> [ProviderTelemetry; 3] {
    [
        ProviderTelemetry {
            active_sessions: 1,
            waiting_sessions: 0,
            ..Default::default()
        },
        ProviderTelemetry {
            active_sessions: 1,
            waiting_sessions: 1,
            today_input_tokens: 420_000,
            today_output_tokens: 185_000,
            today_cache_read_tokens: 11_800_000,
            today_cache_create_tokens: 740_000,
            today_reasoning_tokens: 0,
            today_api_equiv_usd: 11.40,
            cache_hit_ratio: Some(91.0),
            active_context_percent: Some(64.0),
            active_model: Some("claude-sonnet-4-5".to_string()),
        },
        ProviderTelemetry {
            active_sessions: 0,
            waiting_sessions: 0,
            today_input_tokens: 310_000,
            today_output_tokens: 120_000,
            today_cache_read_tokens: 4_250_000,
            today_cache_create_tokens: 0,
            today_reasoning_tokens: 68_000,
            today_api_equiv_usd: 3.72,
            cache_hit_ratio: Some(93.2),
            active_context_percent: Some(41.0),
            active_model: Some("gpt-5.3-codex".to_string()),
        },
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionActivity {
    Idle,
    Active,
    Waiting,
}

#[derive(Debug, Clone, Default)]
struct FileTelemetrySummary {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_create_tokens: u64,
    reasoning_tokens: u64,
    api_equiv_usd: f64,
    last_context_percent: Option<f64>,
    last_model: Option<String>,
    last_event_ts: i64,
    last_turn_waiting: bool,
    last_turn_active: bool,
    /// True when the latest log entry explicitly marks an in-flight/running step.
    has_open_running_step: bool,
}

#[derive(Debug, Clone)]
struct CachedFileEntry {
    day_ordinal: i32,
    mtime_secs: i64,
    file_len: u64,
    summary: FileTelemetrySummary,
}

#[derive(Debug, Default)]
struct TelemetryFileCache {
    files: HashMap<PathBuf, CachedFileEntry>,
}

fn global_cache() -> &'static Mutex<TelemetryFileCache> {
    static CACHE: OnceLock<Mutex<TelemetryFileCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(TelemetryFileCache::default()))
}

/// Collect local telemetry for all 3 providers (disk logs + local `agy server status`).
pub async fn collect_all(custom_agy_binary: Option<String>) -> [ProviderTelemetry; 3] {
    let now = Utc::now();
    let today_start = local_midnight_utc();

    let agy_srv_fut = collect_antigravity_server_status(custom_agy_binary);
    let disk_fut = tokio::task::spawn_blocking(move || {
        let mut cache = global_cache().lock().unwrap_or_else(|e| e.into_inner());
        let agy_local = collect_antigravity_local(&mut cache, today_start, now);
        let claude = collect_claude_local(&mut cache, today_start, now);
        let chatgpt = collect_codex_local(&mut cache, today_start, now);
        // Prevent unbounded cache growth across days
        if cache.files.len() > 512 {
            let today_ord = local_day_ordinal();
            cache.files.retain(|_, v| v.day_ordinal == today_ord);
        }
        (agy_local, claude, chatgpt)
    });

    let (agy_srv, disk_res) = tokio::join!(agy_srv_fut, disk_fut);
    let (mut agy, claude, chatgpt) = disk_res.unwrap_or_default();
    agy.active_sessions = agy.active_sessions.max(agy_srv.active_sessions);
    agy.waiting_sessions = agy.waiting_sessions.max(agy_srv.waiting_sessions);
    [agy, claude, chatgpt]
}

fn local_day_ordinal() -> i32 {
    let local_date = Local::now().date_naive();
    chrono::Datelike::num_days_from_ce(&local_date)
}

fn local_midnight_utc() -> DateTime<Utc> {
    let now_local = Local::now();
    let naive_midnight = now_local
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("valid midnight");
    Local
        .from_local_datetime(&naive_midnight)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| Utc::now() - chrono::Duration::hours(24))
}

async fn collect_antigravity_server_status(custom_binary: Option<String>) -> ProviderTelemetry {
    let Some(binary) = find_agy_binary(custom_binary.as_deref()) else {
        return ProviderTelemetry::default();
    };

    let out = tokio::time::timeout(
        Duration::from_secs(3),
        agy_command(&binary)
            .args(["server", "status"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await;

    match out {
        Ok(Ok(output)) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            parse_agy_server_status(&stdout)
        }
        _ => ProviderTelemetry::default(),
    }
}

/// Parse `agy server status` output (JSON or plain text) for active/waiting turns.
pub fn parse_agy_server_status(raw: &str) -> ProviderTelemetry {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ProviderTelemetry::default();
    }

    if let Some(idx) = trimmed.find('{')
        && let Ok(val) = serde_json::from_str::<Value>(&trimmed[idx..])
    {
        let active = val
            .get("active_turns")
            .or_else(|| val.get("activeTurns"))
            .or_else(|| val.get("running"))
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_array().map(|a| a.len() as u64))
            })
            .unwrap_or(0) as u32;
        let waiting = val
            .get("waiting_turns")
            .or_else(|| val.get("waitingTurns"))
            .or_else(|| val.get("waiting"))
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_array().map(|a| a.len() as u64))
            })
            .unwrap_or(0) as u32;
        return ProviderTelemetry {
            active_sessions: active,
            waiting_sessions: waiting,
            ..Default::default()
        };
    }

    let mut active = 0u32;
    let mut waiting = 0u32;
    for line in trimmed.lines() {
        let lower = line.to_lowercase();
        if (lower.contains("active turn") || lower.contains("active_turns") || lower.contains("running turn"))
            && let Some(n) = extract_first_u32(&lower)
        {
            active = active.max(n);
        }
        if (lower.contains("waiting") || lower.contains("needs input") || lower.contains("approval"))
            && let Some(n) = extract_first_u32(&lower)
        {
            waiting = waiting.max(n);
        }
    }

    ProviderTelemetry {
        active_sessions: active,
        waiting_sessions: waiting,
        ..Default::default()
    }
}

fn extract_first_u32(s: &str) -> Option<u32> {
    let mut digits = String::new();
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if !digits.is_empty() {
            break;
        }
    }
    digits.parse().ok()
}

fn agy_brain_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = config::home_dir() {
        let gemini = home.join(".gemini");
        dirs.push(gemini.join("antigravity-cli").join("brain"));
        dirs.push(gemini.join("antigravity").join("brain"));
    }
    dirs
}

fn claude_projects_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
        dirs.push(PathBuf::from(dir).join("projects"));
    }
    if let Some(home) = config::home_dir() {
        dirs.push(home.join(".claude").join("projects"));
    }
    dirs
}

fn codex_sessions_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(dir) = std::env::var("CODEX_HOME") {
        dirs.push(PathBuf::from(dir).join("sessions"));
    }
    if let Some(home) = config::home_dir() {
        dirs.push(home.join(".codex").join("sessions"));
    }
    dirs
}

fn collect_antigravity_local(
    cache: &mut TelemetryFileCache,
    today_start: DateTime<Utc>,
    now: DateTime<Utc>,
) -> ProviderTelemetry {
    let today_ts = today_start.timestamp();
    let day_ord = local_day_ordinal();
    let mut files = Vec::new();
    for dir in agy_brain_dirs() {
        if dir.is_dir() {
            files.extend(collect_recent_agy_transcripts(&dir, today_ts));
        }
    }
    if files.is_empty() {
        return ProviderTelemetry::default();
    }
    aggregate_files(files, day_ord, now.timestamp(), cache, |path| {
        parse_agy_transcript_file(path, today_ts)
    })
}

/// Locate `<brain>/<conversation-id>/.system_generated/logs/transcript.jsonl` files modified since
/// `min_mtime_secs` without walking arbitrary artifact or scratch directories.
fn collect_recent_agy_transcripts(brain_root: &Path, min_mtime_secs: i64) -> Vec<(PathBuf, i64, u64)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(brain_root) else {
        return out;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_SCANNED_FILES {
            break;
        }
        let conv_dir = entry.path();
        if !conv_dir.is_dir() {
            continue;
        }
        let transcript = conv_dir
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let Ok(meta) = fs::metadata(&transcript) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        if mtime_secs >= min_mtime_secs {
            out.push((transcript, mtime_secs, meta.len()));
        }
    }
    out
}

fn collect_claude_local(
    cache: &mut TelemetryFileCache,
    today_start: DateTime<Utc>,
    now: DateTime<Utc>,
) -> ProviderTelemetry {
    for dir in claude_projects_dirs() {
        if dir.is_dir() {
            return scan_claude_projects_dir(&dir, today_start, now, cache);
        }
    }
    ProviderTelemetry::default()
}

fn collect_codex_local(
    cache: &mut TelemetryFileCache,
    today_start: DateTime<Utc>,
    now: DateTime<Utc>,
) -> ProviderTelemetry {
    for dir in codex_sessions_dirs() {
        if dir.is_dir() {
            return scan_codex_sessions_dir(&dir, today_start, now, cache);
        }
    }
    ProviderTelemetry::default()
}

fn collect_recent_jsonl_files(root: &Path, min_mtime_secs: i64) -> Vec<(PathBuf, i64, u64)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if out.len() >= MAX_SCANNED_FILES {
                return out;
            }
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
            {
                let mtime_secs = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                if mtime_secs >= min_mtime_secs {
                    out.push((path, mtime_secs, meta.len()));
                }
            }
        }
    }
    out
}

fn scan_claude_projects_dir(
    root: &Path,
    today_start: DateTime<Utc>,
    now: DateTime<Utc>,
    cache: &mut TelemetryFileCache,
) -> ProviderTelemetry {
    let today_ts = today_start.timestamp();
    let day_ord = local_day_ordinal();
    let files = collect_recent_jsonl_files(root, today_ts);
    aggregate_files(files, day_ord, now.timestamp(), cache, |path| {
        parse_claude_jsonl_file(path, today_ts)
    })
}

fn scan_codex_sessions_dir(
    root: &Path,
    today_start: DateTime<Utc>,
    now: DateTime<Utc>,
    cache: &mut TelemetryFileCache,
) -> ProviderTelemetry {
    let today_ts = today_start.timestamp();
    let day_ord = local_day_ordinal();
    let files = collect_recent_jsonl_files(root, today_ts);
    aggregate_files(files, day_ord, now.timestamp(), cache, |path| {
        parse_codex_jsonl_file(path, today_ts)
    })
}

fn aggregate_files(
    files: Vec<(PathBuf, i64, u64)>,
    day_ord: i32,
    now_ts: i64,
    cache: &mut TelemetryFileCache,
    parser: impl Fn(&Path) -> FileTelemetrySummary,
) -> ProviderTelemetry {
    let mut out = ProviderTelemetry::default();
    let mut newest_ctx_ts: i64 = 0;

    for (path, mtime_secs, file_len) in files {
        let summary = if let Some(hit) = cache.files.get(&path)
            && hit.day_ordinal == day_ord
            && hit.mtime_secs == mtime_secs
            && hit.file_len == file_len
        {
            hit.summary.clone()
        } else {
            let parsed = parser(&path);
            cache.files.insert(
                path,
                CachedFileEntry {
                    day_ordinal: day_ord,
                    mtime_secs,
                    file_len,
                    summary: parsed.clone(),
                },
            );
            parsed
        };

        out.today_input_tokens = out.today_input_tokens.saturating_add(summary.input_tokens);
        out.today_output_tokens = out.today_output_tokens.saturating_add(summary.output_tokens);
        out.today_cache_read_tokens = out
            .today_cache_read_tokens
            .saturating_add(summary.cache_read_tokens);
        out.today_cache_create_tokens = out
            .today_cache_create_tokens
            .saturating_add(summary.cache_create_tokens);
        out.today_reasoning_tokens = out
            .today_reasoning_tokens
            .saturating_add(summary.reasoning_tokens);
        out.today_api_equiv_usd += summary.api_equiv_usd;

        let effective_ts = summary.last_event_ts.max(mtime_secs);
        let age_secs = now_ts.saturating_sub(effective_ts);
        match classify_activity(
            age_secs,
            summary.last_turn_active,
            summary.last_turn_waiting,
            summary.has_open_running_step,
        ) {
            SessionActivity::Active => out.active_sessions = out.active_sessions.saturating_add(1),
            SessionActivity::Waiting => {
                out.waiting_sessions = out.waiting_sessions.saturating_add(1)
            }
            SessionActivity::Idle => {}
        }

        if summary.last_context_percent.is_some() && effective_ts >= newest_ctx_ts {
            newest_ctx_ts = effective_ts;
            out.active_context_percent = summary.last_context_percent;
            out.active_model = summary.last_model;
        }
    }

    let total_prompt_input = out
        .today_input_tokens
        .saturating_add(out.today_cache_read_tokens)
        .saturating_add(out.today_cache_create_tokens);
    if total_prompt_input > 0 && out.today_cache_read_tokens > 0 {
        out.cache_hit_ratio =
            Some(((out.today_cache_read_tokens as f64 / total_prompt_input as f64) * 100.0).clamp(0.0, 100.0));
    }

    out
}

fn classify_activity(
    age_secs: i64,
    last_turn_active: bool,
    last_turn_waiting: bool,
    has_open_running_step: bool,
) -> SessionActivity {
    let active_limit = if has_open_running_step {
        RUNNING_STEP_WINDOW_SECS
    } else {
        ACTIVE_WINDOW_SECS
    };
    if age_secs <= active_limit && (last_turn_active || has_open_running_step) {
        SessionActivity::Active
    } else if age_secs <= WAITING_WINDOW_SECS && last_turn_waiting {
        SessionActivity::Waiting
    } else {
        SessionActivity::Idle
    }
}

#[derive(Debug, Default)]
struct AgyStepUsage {
    input: u64,
    output: u64,
    cache_read: u64,
    model: String,
    in_today: bool,
}

/// Parse an Antigravity `brain/<conversation-id>/.system_generated/logs/transcript.jsonl` log.
fn parse_agy_transcript_file(path: &Path, today_ts: i64) -> FileTelemetrySummary {
    let Ok(file) = File::open(path) else {
        return FileTelemetrySummary::default();
    };
    let reader = BufReader::new(file);

    let mut dedup: HashMap<u64, AgyStepUsage> = HashMap::new();
    let mut anon_counter = 1_000_000u64;
    let mut summary = FileTelemetrySummary::default();

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let event_ts = val
            .get("created_at")
            .or_else(|| val.get("timestamp"))
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp());
        if let Some(ts) = event_ts {
            summary.last_event_ts = summary.last_event_ts.max(ts);
        }
        let in_today = event_ts.map(|ts| ts >= today_ts).unwrap_or(true);

        let ev_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        let status = val.get("status").and_then(Value::as_str).unwrap_or("");
        let has_tool_calls = val
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());

        if status.eq_ignore_ascii_case("RUNNING") || status.eq_ignore_ascii_case("IN_PROGRESS") {
            summary.last_turn_active = true;
            summary.last_turn_waiting = false;
            summary.has_open_running_step = true;
        } else if ev_type == "USER_INPUT" || ev_type == "SYSTEM_MESSAGE" || ev_type == "GENERIC" {
            // User submitted input, background task notified the agent, or a tool step finished
            // and the planner is about to run its next turn.
            summary.last_turn_active = true;
            summary.last_turn_waiting = false;
            summary.has_open_running_step = false;
        } else if ev_type == "PLANNER_RESPONSE" {
            summary.has_open_running_step = false;
            if has_tool_calls {
                summary.last_turn_active = true;
                summary.last_turn_waiting = false;
            } else {
                // Final assistant reply without further tool calls -> awaiting user input.
                summary.last_turn_active = false;
                summary.last_turn_waiting = true;
            }
        }

        let input = val.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let output = val.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cache_read = val
            .get("cache_read_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);

        if input > 0 || output > 0 || cache_read > 0 {
            let model = val
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let context_tokens = input.saturating_add(cache_read);
            if context_tokens > 0 {
                let limit = 1_000_000u64; // Gemini 1M context window
                summary.last_context_percent =
                    Some(((context_tokens as f64 / limit as f64) * 100.0).clamp(0.0, 100.0));
                if !model.is_empty() {
                    summary.last_model = Some(model.clone());
                }
            }

            let step_key = val.get("step_index").and_then(Value::as_u64).unwrap_or_else(|| {
                anon_counter += 1;
                anon_counter
            });
            let entry = dedup.entry(step_key).or_default();
            entry.input = entry.input.max(input);
            entry.output = entry.output.max(output);
            entry.cache_read = entry.cache_read.max(cache_read);
            if !model.is_empty() {
                entry.model = model;
            }
            entry.in_today |= in_today;
        }
    }

    for step in dedup.values() {
        if !step.in_today {
            continue;
        }
        summary.input_tokens = summary.input_tokens.saturating_add(step.input);
        summary.output_tokens = summary.output_tokens.saturating_add(step.output);
        summary.cache_read_tokens = summary.cache_read_tokens.saturating_add(step.cache_read);
        summary.api_equiv_usd +=
            estimate_gemini_cost_usd(&step.model, step.input, step.cache_read, step.output);
    }

    summary
}

fn estimate_gemini_cost_usd(model: &str, uncached_input: u64, cache_read: u64, output: u64) -> f64 {
    let lower = model.to_lowercase();
    let (in_rate, cached_rate, out_rate) = if lower.contains("flash-lite") || lower.contains("flash_lite") {
        (0.10, 0.025, 0.40)
    } else if lower.contains("flash") || lower.contains("carbon") {
        (0.30, 0.075, 2.50)
    } else {
        // Pro / Neon / Helium default tier
        (1.25, 0.31, 10.0)
    };
    (uncached_input as f64 * in_rate + cache_read as f64 * cached_rate + output as f64 * out_rate)
        / 1_000_000.0
}

#[derive(Debug, Default)]
struct ClaudeMessageUsage {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_create: u64,
    model: String,
    in_today: bool,
}

/// Parse a Claude Code `~/.claude/projects/**/*.jsonl` transcript, deduplicating streaming
/// content blocks by `message.id` so token totals are never double-counted.
fn parse_claude_jsonl_file(path: &Path, today_ts: i64) -> FileTelemetrySummary {
    let Ok(file) = File::open(path) else {
        return FileTelemetrySummary::default();
    };
    let reader = BufReader::new(file);

    let mut dedup: HashMap<String, ClaudeMessageUsage> = HashMap::new();
    let mut anon_counter = 0u64;
    let mut summary = FileTelemetrySummary::default();

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let event_ts = val
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp());
        if let Some(ts) = event_ts {
            summary.last_event_ts = summary.last_event_ts.max(ts);
        }
        let in_today = event_ts.map(|ts| ts >= today_ts).unwrap_or(true);

        let entry_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        if entry_type == "user" {
            summary.last_turn_active = true;
            summary.last_turn_waiting = false;
        }

        if let Some(msg) = val.get("message") {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or(entry_type);
            let stop_reason = msg.get("stop_reason").and_then(Value::as_str);

            if role == "assistant" {
                match stop_reason {
                    Some("end_turn") | Some("tool_use") => {
                        summary.last_turn_active = false;
                        summary.last_turn_waiting = true;
                    }
                    None => {
                        summary.last_turn_active = true;
                        summary.last_turn_waiting = false;
                    }
                    _ => {
                        summary.last_turn_active = false;
                        summary.last_turn_waiting = false;
                    }
                }
            } else if role == "user" {
                summary.last_turn_active = true;
                summary.last_turn_waiting = false;
            }

            if let Some(usage) = msg.get("usage") {
                let input = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let output = usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                let cache_read = usage
                    .get("cache_read_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cache_create = usage
                    .get("cache_creation_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);

                let model = msg
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();

                let context_tokens = input.saturating_add(cache_read).saturating_add(cache_create);
                if context_tokens > 0 {
                    let limit = claude_context_window(&model, context_tokens);
                    summary.last_context_percent =
                        Some(((context_tokens as f64 / limit as f64) * 100.0).clamp(0.0, 100.0));
                    if !model.is_empty() {
                        summary.last_model = Some(model.clone());
                    }
                }

                let key = msg
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| {
                        anon_counter += 1;
                        format!("anon-{anon_counter}")
                    });

                let entry = dedup.entry(key).or_default();
                entry.input = entry.input.max(input);
                entry.output = entry.output.max(output);
                entry.cache_read = entry.cache_read.max(cache_read);
                entry.cache_create = entry.cache_create.max(cache_create);
                if !model.is_empty() {
                    entry.model = model;
                }
                entry.in_today |= in_today;
            }
        }
    }

    for msg in dedup.values() {
        if !msg.in_today {
            continue;
        }
        summary.input_tokens = summary.input_tokens.saturating_add(msg.input);
        summary.output_tokens = summary.output_tokens.saturating_add(msg.output);
        summary.cache_read_tokens = summary.cache_read_tokens.saturating_add(msg.cache_read);
        summary.cache_create_tokens = summary.cache_create_tokens.saturating_add(msg.cache_create);
        summary.api_equiv_usd += estimate_claude_cost_usd(
            &msg.model,
            msg.input,
            msg.output,
            msg.cache_read,
            msg.cache_create,
        );
    }

    summary
}

/// Parse an OpenAI Codex `~/.codex/sessions/**/rollout-*.jsonl` file.
fn parse_codex_jsonl_file(path: &Path, today_ts: i64) -> FileTelemetrySummary {
    let Ok(file) = File::open(path) else {
        return FileTelemetrySummary::default();
    };
    let reader = BufReader::new(file);

    let mut summary = FileTelemetrySummary::default();
    let mut current_model = String::new();
    let mut context_window: u64 = 200_000;
    let mut last_seen_total: u64 = 0;

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let event_ts = val
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp());
        if let Some(ts) = event_ts {
            summary.last_event_ts = summary.last_event_ts.max(ts);
        }
        let in_today = event_ts.map(|ts| ts >= today_ts).unwrap_or(true);

        let top_type = val.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = val.get("payload").unwrap_or(&val);

        if top_type == "turn_context" || top_type == "session_meta" {
            if let Some(m) = payload.get("model").and_then(Value::as_str)
                && !m.trim().is_empty()
            {
                current_model = m.to_string();
                summary.last_model = Some(current_model.clone());
            }
            if let Some(cw) = payload.get("model_context_window").and_then(Value::as_u64)
                && cw > 0
            {
                context_window = cw;
            }
        }

        if top_type == "event_msg" {
            let ev_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
            match ev_type {
                "task_started" | "user_message" => {
                    summary.last_turn_active = true;
                    summary.last_turn_waiting = false;
                }
                "task_complete" | "agent_message" => {
                    summary.last_turn_active = false;
                    summary.last_turn_waiting = true;
                }
                "token_count" => {
                    if let Some(info) = payload.get("info") {
                        if let Some(cw) = info.get("model_context_window").and_then(Value::as_u64)
                            && cw > 0
                        {
                            context_window = cw;
                        }

                        // Deduplicate repeated token_count snapshots with identical cumulative totals.
                        let cumulative_total = info
                            .get("total_token_usage")
                            .and_then(|t| t.get("total_tokens"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        if cumulative_total > 0 && cumulative_total == last_seen_total {
                            continue;
                        }
                        if cumulative_total > 0 {
                            last_seen_total = cumulative_total;
                        }

                        let turn = info
                            .get("last_token_usage")
                            .or_else(|| info.get("total_token_usage"));
                        if let Some(u) = turn {
                            let raw_input =
                                u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                            let cached = u
                                .get("cached_input_tokens")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            // OpenAI reports `input_tokens` inclusive of `cached_input_tokens`.
                            let uncached_input = raw_input.saturating_sub(cached);
                            let output =
                                u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                            let reasoning = u
                                .get("reasoning_output_tokens")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);

                            if raw_input > 0 {
                                summary.last_context_percent = Some(
                                    ((raw_input as f64 / context_window.max(1) as f64) * 100.0)
                                        .clamp(0.0, 100.0),
                                );
                                if !current_model.is_empty() {
                                    summary.last_model = Some(current_model.clone());
                                }
                            }

                            if in_today {
                                summary.input_tokens =
                                    summary.input_tokens.saturating_add(uncached_input);
                                summary.cache_read_tokens =
                                    summary.cache_read_tokens.saturating_add(cached);
                                summary.output_tokens = summary.output_tokens.saturating_add(output);
                                summary.reasoning_tokens =
                                    summary.reasoning_tokens.saturating_add(reasoning);
                                summary.api_equiv_usd += estimate_codex_cost_usd(
                                    &current_model,
                                    uncached_input,
                                    cached,
                                    output.saturating_add(reasoning),
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    summary
}

fn claude_context_window(model: &str, observed_tokens: u64) -> u64 {
    let lower = model.to_lowercase();
    if lower.contains("1m") || observed_tokens > 200_000 {
        1_000_000
    } else {
        200_000
    }
}

fn estimate_claude_cost_usd(
    model: &str,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_create: u64,
) -> f64 {
    let lower = model.to_lowercase();
    let (in_rate, out_rate) = if lower.contains("opus") {
        (15.0, 75.0)
    } else if lower.contains("haiku") {
        (0.80, 4.0)
    } else {
        // Sonnet default
        (3.0, 15.0)
    };
    let cache_read_rate = in_rate * 0.1;
    let cache_create_rate = in_rate * 1.25;

    (input as f64 * in_rate
        + output as f64 * out_rate
        + cache_read as f64 * cache_read_rate
        + cache_create as f64 * cache_create_rate)
        / 1_000_000.0
}

fn estimate_codex_cost_usd(model: &str, uncached_input: u64, cached: u64, output: u64) -> f64 {
    let lower = model.to_lowercase();
    let (in_rate, cached_rate, out_rate) = if lower.contains("mini") || lower.contains("nano") {
        (0.40, 0.10, 1.60)
    } else {
        (2.50, 0.25, 10.0)
    };
    (uncached_input as f64 * in_rate + cached as f64 * cached_rate + output as f64 * out_rate)
        / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_jsonl_with_message_id_deduplication() {
        let dir = std::env::temp_dir().join(format!("ai-usage-claude-tel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let now = Utc::now();
        let ts = now.to_rfc3339();
        // Two streaming lines with the SAME message.id must deduplicate instead of double-counting.
        let jsonl = format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"msg_1\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5\",\"stop_reason\":null,\"usage\":{{\"input_tokens\":1000,\"output_tokens\":200,\"cache_read_input_tokens\":49000,\"cache_creation_input_tokens\":0}}}}}}\n\
             {{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"msg_1\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5\",\"stop_reason\":\"end_turn\",\"usage\":{{\"input_tokens\":1000,\"output_tokens\":500,\"cache_read_input_tokens\":49000,\"cache_creation_input_tokens\":0}}}}}}\n"
        );
        fs::write(dir.join("session.jsonl"), jsonl).unwrap();

        let mut cache = TelemetryFileCache::default();
        let tel = scan_claude_projects_dir(&dir, now - chrono::Duration::hours(1), now, &mut cache);
        assert_eq!(tel.today_input_tokens, 1000);
        assert_eq!(tel.today_output_tokens, 500);
        assert_eq!(tel.today_cache_read_tokens, 49_000);
        assert_eq!(tel.waiting_sessions, 1);
        assert_eq!(tel.active_sessions, 0);
        // 49k / 50k = 98% cache hit ratio
        assert!((tel.cache_hit_ratio.unwrap() - 98.0).abs() < 0.1);
        // 50k / 200k = 25% context fill
        assert!((tel.active_context_percent.unwrap() - 25.0).abs() < 0.1);
        assert!(tel.today_api_equiv_usd > 0.0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_codex_rollout_jsonl_and_deduplicates_cumulative_snapshots() {
        let dir = std::env::temp_dir().join(format!("ai-usage-codex-tel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let now = Utc::now();
        let ts = now.to_rfc3339();
        let jsonl = format!(
            "{{\"type\":\"turn_context\",\"timestamp\":\"{ts}\",\"payload\":{{\"model\":\"gpt-5.3-codex\",\"model_context_window\":200000}}}}\n\
             {{\"type\":\"event_msg\",\"timestamp\":\"{ts}\",\"payload\":{{\"type\":\"task_started\"}}}}\n\
             {{\"type\":\"event_msg\",\"timestamp\":\"{ts}\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"model_context_window\":200000,\"total_token_usage\":{{\"total_tokens\":101000}},\"last_token_usage\":{{\"input_tokens\":100000,\"cached_input_tokens\":90000,\"output_tokens\":800,\"reasoning_output_tokens\":200}}}}}}}}\n\
             {{\"type\":\"event_msg\",\"timestamp\":\"{ts}\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"model_context_window\":200000,\"total_token_usage\":{{\"total_tokens\":101000}},\"last_token_usage\":{{\"input_tokens\":100000,\"cached_input_tokens\":90000,\"output_tokens\":800,\"reasoning_output_tokens\":200}}}}}}}}\n"
        );
        fs::write(dir.join("rollout-2026-12-29.jsonl"), jsonl).unwrap();

        let mut cache = TelemetryFileCache::default();
        let tel = scan_codex_sessions_dir(&dir, now - chrono::Duration::hours(1), now, &mut cache);
        assert_eq!(tel.today_input_tokens, 10_000);
        assert_eq!(tel.today_cache_read_tokens, 90_000);
        assert_eq!(tel.today_output_tokens, 800);
        assert_eq!(tel.today_reasoning_tokens, 200);
        assert_eq!(tel.active_sessions, 1);
        assert!((tel.cache_hit_ratio.unwrap() - 90.0).abs() < 0.1);
        assert!((tel.active_context_percent.unwrap() - 50.0).abs() < 0.1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_agy_server_status_text_and_json() {
        let txt = parse_agy_server_status("Server: running\nActive turns: 2\nWaiting for approval: 1\n");
        assert_eq!(txt.active_sessions, 2);
        assert_eq!(txt.waiting_sessions, 1);

        let js = parse_agy_server_status(r#"{"active_turns": 3, "waiting_turns": 1}"#);
        assert_eq!(js.active_sessions, 3);
        assert_eq!(js.waiting_sessions, 1);
    }

    #[test]
    fn parses_agy_brain_transcript_for_active_waiting_and_tokens() {
        let root = std::env::temp_dir().join(format!("ai-usage-agy-tel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);

        let now = Utc::now();
        let ts = now.to_rfc3339();

        // Conversation 1: actively running tool step (and a duplicate transcript_full.jsonl that must be ignored)
        let conv1_logs = root.join("conv-active").join(".system_generated").join("logs");
        fs::create_dir_all(&conv1_logs).unwrap();
        let active_jsonl = format!(
            "{{\"step_index\":1,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{ts}\"}}\n\
             {{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"model\":\"gemini-4-neon-high\",\"input_tokens\":5000,\"cache_read_tokens\":195000,\"output_tokens\":400,\"tool_calls\":[{{\"name\":\"run_command\"}}]}}\n\
             {{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"status\":\"RUNNING\",\"created_at\":\"{ts}\"}}\n"
        );
        fs::write(conv1_logs.join("transcript.jsonl"), &active_jsonl).unwrap();
        fs::write(conv1_logs.join("transcript_full.jsonl"), &active_jsonl).unwrap();

        // Conversation 2: finished reply with no tool calls -> waiting on user
        let conv2_logs = root.join("conv-waiting").join(".system_generated").join("logs");
        fs::create_dir_all(&conv2_logs).unwrap();
        let waiting_jsonl = format!(
            "{{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{ts}\",\"model\":\"gemini-4-neon-high\",\"input_tokens\":1000,\"cache_read_tokens\":49000,\"output_tokens\":250,\"content\":\"All done!\"}}\n"
        );
        fs::write(conv2_logs.join("transcript.jsonl"), waiting_jsonl).unwrap();

        let files = collect_recent_agy_transcripts(&root, (now - chrono::Duration::hours(1)).timestamp());
        assert_eq!(files.len(), 2);

        let mut cache = TelemetryFileCache::default();
        let tel = aggregate_files(files, local_day_ordinal(), now.timestamp(), &mut cache, |p| {
            parse_agy_transcript_file(p, (now - chrono::Duration::hours(1)).timestamp())
        });

        assert_eq!(tel.active_sessions, 1);
        assert_eq!(tel.waiting_sessions, 1);
        assert_eq!(tel.today_input_tokens, 6_000);
        assert_eq!(tel.today_cache_read_tokens, 244_000);
        assert_eq!(tel.today_output_tokens, 650);
        // 244k / 250k = 97.6%
        assert!((tel.cache_hit_ratio.unwrap() - 97.6).abs() < 0.1);
        assert!(tel.active_context_percent.is_some());
        assert!(tel.today_api_equiv_usd > 0.0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn formats_token_counts_concisely() {
        assert_eq!(ProviderTelemetry::format_tokens(520), "520");
        assert_eq!(ProviderTelemetry::format_tokens(48_200), "48K");
        assert_eq!(ProviderTelemetry::format_tokens(2_350_000), "2.35M");
        assert_eq!(ProviderTelemetry::format_tokens(14_200_000), "14.2M");
    }
}
