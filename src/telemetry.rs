use crate::auth::antigravity::{agy_command, find_agy_binary};
use crate::config;
use crate::models::StackStr;
use crate::net::contains_ascii_icase;
use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use serde::de::{self, Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

const MAX_SCANNED_FILES: usize = 256;
const ACTIVE_WINDOW_SECS: i64 = 90;
const RUNNING_STEP_WINDOW_SECS: i64 = 180;
const WAITING_WINDOW_SECS: i64 = 300;
const BUF_READER_CAP: usize = 64 * 1024;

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

    /// Zero-allocation stack-formatted token count (e.g., `14.2M`, `842K`, `520`).
    pub fn format_tokens_stack(count: u64) -> StackStr<16> {
        let mut out = StackStr::<16>::new();
        if count >= 1_000_000_000 {
            let _ = write!(out, "{:.2}B", count as f64 / 1_000_000_000.0);
        } else if count >= 10_000_000 {
            let _ = write!(out, "{:.1}M", count as f64 / 1_000_000.0);
        } else if count >= 1_000_000 {
            let _ = write!(out, "{:.2}M", count as f64 / 1_000_000.0);
        } else if count >= 1_000 {
            let _ = write!(out, "{:.0}K", count as f64 / 1_000.0);
        } else {
            let _ = write!(out, "{count}");
        }
        out
    }

    /// Format large token counts concisely (e.g., `14.2M`, `842K`, `520`).
    pub fn format_tokens(count: u64) -> String {
        Self::format_tokens_stack(count).as_str().to_string()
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogKind {
    Agy,
    Claude,
    Codex,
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

#[derive(Debug, Clone, Default)]
struct AgyStepUsage {
    input: u64,
    output: u64,
    cache_read: u64,
    model: String,
    in_today: bool,
}

#[derive(Debug, Clone, Default)]
struct ClaudeMessageUsage {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_create: u64,
    model: String,
    in_today: bool,
}

#[derive(Debug, Clone)]
enum IncrementalState {
    Agy {
        dedup: HashMap<u64, AgyStepUsage>,
        anon_counter: u64,
        summary: FileTelemetrySummary,
    },
    Claude {
        dedup: HashMap<String, ClaudeMessageUsage>,
        anon_counter: u64,
        summary: FileTelemetrySummary,
    },
    Codex {
        current_model: String,
        context_window: u64,
        last_seen_total: u64,
        summary: FileTelemetrySummary,
    },
}

impl IncrementalState {
    fn new(kind: LogKind) -> Self {
        match kind {
            LogKind::Agy => IncrementalState::Agy {
                dedup: HashMap::new(),
                anon_counter: 1_000_000,
                summary: FileTelemetrySummary::default(),
            },
            LogKind::Claude => IncrementalState::Claude {
                dedup: HashMap::new(),
                anon_counter: 0,
                summary: FileTelemetrySummary::default(),
            },
            LogKind::Codex => IncrementalState::Codex {
                current_model: String::new(),
                context_window: 200_000,
                last_seen_total: 0,
                summary: FileTelemetrySummary::default(),
            },
        }
    }

    fn matches_kind(&self, kind: LogKind) -> bool {
        matches!(
            (self, kind),
            (IncrementalState::Agy { .. }, LogKind::Agy)
                | (IncrementalState::Claude { .. }, LogKind::Claude)
                | (IncrementalState::Codex { .. }, LogKind::Codex)
        )
    }

    fn finalize_summary(&mut self) -> &FileTelemetrySummary {
        match self {
            IncrementalState::Agy { dedup, summary, .. } => {
                summary.input_tokens = 0;
                summary.output_tokens = 0;
                summary.cache_read_tokens = 0;
                summary.cache_create_tokens = 0;
                summary.reasoning_tokens = 0;
                summary.api_equiv_usd = 0.0;
                for step in dedup.values() {
                    if !step.in_today {
                        continue;
                    }
                    summary.input_tokens = summary.input_tokens.saturating_add(step.input);
                    summary.output_tokens = summary.output_tokens.saturating_add(step.output);
                    summary.cache_read_tokens =
                        summary.cache_read_tokens.saturating_add(step.cache_read);
                    summary.api_equiv_usd += estimate_gemini_cost_usd(
                        &step.model,
                        step.input,
                        step.cache_read,
                        step.output,
                    );
                }
                summary
            }
            IncrementalState::Claude { dedup, summary, .. } => {
                summary.input_tokens = 0;
                summary.output_tokens = 0;
                summary.cache_read_tokens = 0;
                summary.cache_create_tokens = 0;
                summary.reasoning_tokens = 0;
                summary.api_equiv_usd = 0.0;
                for msg in dedup.values() {
                    if !msg.in_today {
                        continue;
                    }
                    summary.input_tokens = summary.input_tokens.saturating_add(msg.input);
                    summary.output_tokens = summary.output_tokens.saturating_add(msg.output);
                    summary.cache_read_tokens =
                        summary.cache_read_tokens.saturating_add(msg.cache_read);
                    summary.cache_create_tokens =
                        summary.cache_create_tokens.saturating_add(msg.cache_create);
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
            IncrementalState::Codex { summary, .. } => summary,
        }
    }

    fn summary_ref(&self) -> &FileTelemetrySummary {
        match self {
            IncrementalState::Agy { summary, .. }
            | IncrementalState::Claude { summary, .. }
            | IncrementalState::Codex { summary, .. } => summary,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedFileEntry {
    day_ordinal: i32,
    mtime_secs: i64,
    file_len: u64,
    /// Byte offset up to the end of the last complete `\n`-terminated line parsed so far.
    parsed_offset: u64,
    state: IncrementalState,
}

#[derive(Debug, Default)]
struct TelemetryFileCache {
    files: HashMap<PathBuf, CachedFileEntry>,
}

fn global_cache() -> &'static Mutex<TelemetryFileCache> {
    static CACHE: OnceLock<Mutex<TelemetryFileCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(TelemetryFileCache::default()))
}

/// Collect local telemetry for enabled providers only (disk logs + local `agy server status`).
pub async fn collect_all(
    custom_agy_binary: Option<String>,
    enabled: [bool; 3],
) -> [ProviderTelemetry; 3] {
    if !enabled[0] && !enabled[1] && !enabled[2] {
        return Default::default();
    }

    let now = Utc::now();
    let (today_start, day_ord) = local_day_bounds();

    let agy_srv_fut = async {
        if enabled[0] {
            collect_antigravity_server_status(custom_agy_binary).await
        } else {
            ProviderTelemetry::default()
        }
    };

    let disk_fut = tokio::task::spawn_blocking(move || {
        let mut cache = global_cache().lock().unwrap_or_else(|e| e.into_inner());
        let agy_local = if enabled[0] {
            collect_antigravity_local(&mut cache, today_start, day_ord, now)
        } else {
            ProviderTelemetry::default()
        };
        let claude = if enabled[1] {
            collect_claude_local(&mut cache, today_start, day_ord, now)
        } else {
            ProviderTelemetry::default()
        };
        let chatgpt = if enabled[2] {
            collect_codex_local(&mut cache, today_start, day_ord, now)
        } else {
            ProviderTelemetry::default()
        };
        // Prevent unbounded cache growth across days
        if cache.files.len() > 512 {
            cache.files.retain(|_, v| v.day_ordinal == day_ord);
        }
        (agy_local, claude, chatgpt)
    });

    let (agy_srv, disk_res) = tokio::join!(agy_srv_fut, disk_fut);
    let (mut agy, claude, chatgpt) = disk_res.unwrap_or_default();
    agy.active_sessions = agy.active_sessions.max(agy_srv.active_sessions);
    agy.waiting_sessions = agy.waiting_sessions.max(agy_srv.waiting_sessions);
    [agy, claude, chatgpt]
}

fn local_day_bounds() -> (DateTime<Utc>, i32) {
    let now_local = Local::now();
    let local_date = now_local.date_naive();
    let day_ord = local_date.num_days_from_ce();
    let naive_midnight = local_date.and_hms_opt(0, 0, 0).expect("valid midnight");
    let today_start = Local
        .from_local_datetime(&naive_midnight)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| Utc::now() - chrono::Duration::hours(24));
    (today_start, day_ord)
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
        if (contains_ascii_icase(line, "active turn")
            || contains_ascii_icase(line, "active_turns")
            || contains_ascii_icase(line, "running turn"))
            && let Some(n) = extract_first_u32(line)
        {
            active = active.max(n);
        }
        if (contains_ascii_icase(line, "waiting")
            || contains_ascii_icase(line, "needs input")
            || contains_ascii_icase(line, "approval"))
            && let Some(n) = extract_first_u32(line)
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
    let mut val = 0u32;
    let mut seen = false;
    for b in s.bytes() {
        if b.is_ascii_digit() {
            seen = true;
            val = val.saturating_mul(10).saturating_add((b - b'0') as u32);
        } else if seen {
            break;
        }
    }
    seen.then_some(val)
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
    day_ord: i32,
    now: DateTime<Utc>,
) -> ProviderTelemetry {
    let today_ts = today_start.timestamp();
    let mut files = Vec::new();
    for dir in agy_brain_dirs() {
        if dir.is_dir() {
            files.extend(collect_recent_agy_transcripts(&dir, today_ts));
        }
    }
    if files.is_empty() {
        return ProviderTelemetry::default();
    }
    aggregate_files(files, day_ord, today_ts, now.timestamp(), LogKind::Agy, cache)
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
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let transcript = entry
            .path()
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
    day_ord: i32,
    now: DateTime<Utc>,
) -> ProviderTelemetry {
    for dir in claude_projects_dirs() {
        if dir.is_dir() {
            return scan_claude_projects_dir(&dir, today_start, day_ord, now, cache);
        }
    }
    ProviderTelemetry::default()
}

fn collect_codex_local(
    cache: &mut TelemetryFileCache,
    today_start: DateTime<Utc>,
    day_ord: i32,
    now: DateTime<Utc>,
) -> ProviderTelemetry {
    for dir in codex_sessions_dirs() {
        if dir.is_dir() {
            return scan_codex_sessions_dir(&dir, today_start, day_ord, now, cache);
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
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                let path = entry.path();
                if !path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"))
                {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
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
    day_ord: i32,
    now: DateTime<Utc>,
    cache: &mut TelemetryFileCache,
) -> ProviderTelemetry {
    let today_ts = today_start.timestamp();
    let files = collect_recent_jsonl_files(root, today_ts);
    aggregate_files(
        files,
        day_ord,
        today_ts,
        now.timestamp(),
        LogKind::Claude,
        cache,
    )
}

fn scan_codex_sessions_dir(
    root: &Path,
    today_start: DateTime<Utc>,
    day_ord: i32,
    now: DateTime<Utc>,
    cache: &mut TelemetryFileCache,
) -> ProviderTelemetry {
    let today_ts = today_start.timestamp();
    let files = collect_recent_jsonl_files(root, today_ts);
    aggregate_files(
        files,
        day_ord,
        today_ts,
        now.timestamp(),
        LogKind::Codex,
        cache,
    )
}

fn aggregate_files(
    files: Vec<(PathBuf, i64, u64)>,
    day_ord: i32,
    today_ts: i64,
    now_ts: i64,
    kind: LogKind,
    cache: &mut TelemetryFileCache,
) -> ProviderTelemetry {
    let mut out = ProviderTelemetry::default();
    let mut newest_ctx_ts: i64 = 0;
    // Reuse ONE line buffer across all newly-appended JSONL lines in this scan.
    let mut line_buf = String::with_capacity(4096);

    for (path, mtime_secs, file_len) in files {
        let needs_parse = match cache.files.get(&path) {
            Some(hit)
                if hit.day_ordinal == day_ord
                    && hit.mtime_secs == mtime_secs
                    && hit.file_len == file_len
                    && hit.state.matches_kind(kind) =>
            {
                false
            }
            _ => true,
        };

        let summary: &FileTelemetrySummary = if !needs_parse {
            cache.files[&path].state.summary_ref()
        } else {
            let entry = cache.files.entry(path.clone()).or_insert_with(|| CachedFileEntry {
                day_ordinal: day_ord,
                mtime_secs: 0,
                file_len: 0,
                parsed_offset: 0,
                state: IncrementalState::new(kind),
            });

            // Reset parser state on midnight rollover, file truncation/rewrite, or kind mismatch.
            if entry.day_ordinal != day_ord
                || file_len < entry.parsed_offset
                || !entry.state.matches_kind(kind)
            {
                entry.day_ordinal = day_ord;
                entry.parsed_offset = 0;
                entry.state = IncrementalState::new(kind);
            }

            let new_offset = parse_jsonl_incremental(
                &path,
                entry.parsed_offset,
                today_ts,
                &mut entry.state,
                &mut line_buf,
            );
            entry.parsed_offset = new_offset;
            entry.mtime_secs = mtime_secs;
            entry.file_len = file_len;
            entry.state.finalize_summary()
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
            out.active_model = summary.last_model.clone();
        }
    }

    let total_prompt_input = out
        .today_input_tokens
        .saturating_add(out.today_cache_read_tokens)
        .saturating_add(out.today_cache_create_tokens);
    if total_prompt_input > 0 && out.today_cache_read_tokens > 0 {
        out.cache_hit_ratio = Some(
            ((out.today_cache_read_tokens as f64 / total_prompt_input as f64) * 100.0)
                .clamp(0.0, 100.0),
        );
    }

    out
}

/// Seek to `start_offset` and incrementally parse only newly appended JSONL lines using typed
/// structs (skipping massive unknown content/tool payloads with zero DOM allocations).
/// Advances the returned offset only past complete `\n`-terminated lines so mid-flush writes
/// are safely re-read once completed.
fn parse_jsonl_incremental(
    path: &Path,
    start_offset: u64,
    today_ts: i64,
    state: &mut IncrementalState,
    line_buf: &mut String,
) -> u64 {
    let Ok(mut file) = File::open(path) else {
        return start_offset;
    };
    if start_offset > 0 && file.seek(SeekFrom::Start(start_offset)).is_err() {
        return start_offset;
    }

    let mut reader = BufReader::with_capacity(BUF_READER_CAP, file);
    let mut offset = start_offset;

    loop {
        line_buf.clear();
        let Ok(bytes_read) = reader.read_line(line_buf) else {
            break;
        };
        if bytes_read == 0 {
            break;
        }
        let ends_with_newline = line_buf.ends_with('\n');
        let trimmed = line_buf.trim();
        if !trimmed.is_empty() && trimmed.starts_with('{') {
            match state {
                IncrementalState::Agy {
                    dedup,
                    anon_counter,
                    summary,
                } => parse_agy_line(trimmed, today_ts, dedup, anon_counter, summary),
                IncrementalState::Claude {
                    dedup,
                    anon_counter,
                    summary,
                } => parse_claude_line(trimmed, today_ts, dedup, anon_counter, summary),
                IncrementalState::Codex {
                    current_model,
                    context_window,
                    last_seen_total,
                    summary,
                } => parse_codex_line(
                    trimmed,
                    today_ts,
                    current_model,
                    context_window,
                    last_seen_total,
                    summary,
                ),
            }
        }
        if ends_with_newline {
            offset = offset.saturating_add(bytes_read as u64);
        }
    }

    offset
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

/// Zero-allocation detector for whether a JSON field is a non-empty array.
#[derive(Debug, Default)]
struct NonEmptyArray(bool);

impl<'de> Deserialize<'de> for NonEmptyArray {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = NonEmptyArray;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut non_empty = false;
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    non_empty = true;
                }
                Ok(NonEmptyArray(non_empty))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(NonEmptyArray(false))
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(NonEmptyArray(false))
            }
            fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(NonEmptyArray(false))
            }
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Deserialize)]
struct AgyLine<'a> {
    #[serde(borrow)]
    created_at: Option<Cow<'a, str>>,
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(rename = "type", borrow)]
    ev_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    status: Option<Cow<'a, str>>,
    #[serde(default)]
    tool_calls: NonEmptyArray,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    #[serde(borrow)]
    model: Option<Cow<'a, str>>,
    step_index: Option<u64>,
}

fn parse_agy_line(
    trimmed: &str,
    today_ts: i64,
    dedup: &mut HashMap<u64, AgyStepUsage>,
    anon_counter: &mut u64,
    summary: &mut FileTelemetrySummary,
) {
    let Ok(val) = serde_json::from_str::<AgyLine<'_>>(trimmed) else {
        return;
    };

    let event_ts = val
        .created_at
        .as_deref()
        .or(val.timestamp.as_deref())
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp());
    if let Some(ts) = event_ts {
        summary.last_event_ts = summary.last_event_ts.max(ts);
    }
    let in_today = event_ts.map(|ts| ts >= today_ts).unwrap_or(true);

    let ev_type = val.ev_type.as_deref().unwrap_or("");
    let status = val.status.as_deref().unwrap_or("");
    let has_tool_calls = val.tool_calls.0;

    if status.eq_ignore_ascii_case("RUNNING") || status.eq_ignore_ascii_case("IN_PROGRESS") {
        summary.last_turn_active = true;
        summary.last_turn_waiting = false;
        summary.has_open_running_step = true;
    } else if ev_type == "USER_INPUT" || ev_type == "SYSTEM_MESSAGE" || ev_type == "GENERIC" {
        summary.last_turn_active = true;
        summary.last_turn_waiting = false;
        summary.has_open_running_step = false;
    } else if ev_type == "PLANNER_RESPONSE" {
        summary.has_open_running_step = false;
        if has_tool_calls {
            summary.last_turn_active = true;
            summary.last_turn_waiting = false;
        } else {
            summary.last_turn_active = false;
            summary.last_turn_waiting = true;
        }
    }

    let input = val.input_tokens.unwrap_or(0);
    let output = val.output_tokens.unwrap_or(0);
    let cache_read = val.cache_read_tokens.unwrap_or(0);

    if input > 0 || output > 0 || cache_read > 0 {
        let model = val.model.as_deref().unwrap_or("");
        let context_tokens = input.saturating_add(cache_read);
        if context_tokens > 0 {
            let limit = 1_000_000u64; // Gemini 1M context window
            summary.last_context_percent =
                Some(((context_tokens as f64 / limit as f64) * 100.0).clamp(0.0, 100.0));
            if !model.is_empty() {
                summary.last_model = Some(model.to_string());
            }
        }

        let step_key = val.step_index.unwrap_or_else(|| {
            *anon_counter += 1;
            *anon_counter
        });
        let entry = dedup.entry(step_key).or_default();
        entry.input = entry.input.max(input);
        entry.output = entry.output.max(output);
        entry.cache_read = entry.cache_read.max(cache_read);
        if !model.is_empty() && entry.model != model {
            entry.model.clear();
            entry.model.push_str(model);
        }
        entry.in_today |= in_today;
    }
}

fn estimate_gemini_cost_usd(model: &str, uncached_input: u64, cache_read: u64, output: u64) -> f64 {
    let (in_rate, cached_rate, out_rate) = if contains_ascii_icase(model, "flash-lite")
        || contains_ascii_icase(model, "flash_lite")
    {
        (0.10, 0.025, 0.40)
    } else if contains_ascii_icase(model, "flash") || contains_ascii_icase(model, "carbon") {
        (0.30, 0.075, 2.50)
    } else {
        // Pro / Neon / Helium default tier
        (1.25, 0.31, 10.0)
    };
    (uncached_input as f64 * in_rate + cache_read as f64 * cached_rate + output as f64 * out_rate)
        / 1_000_000.0
}

#[derive(Deserialize)]
struct ClaudeLine<'a> {
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(rename = "type", borrow)]
    entry_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    message: Option<ClaudeMsg<'a>>,
}

#[derive(Deserialize)]
struct ClaudeMsg<'a> {
    #[serde(borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow)]
    stop_reason: Option<Cow<'a, str>>,
    #[serde(borrow)]
    model: Option<Cow<'a, str>>,
    usage: Option<ClaudeUsage>,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
}

fn parse_claude_line(
    trimmed: &str,
    today_ts: i64,
    dedup: &mut HashMap<String, ClaudeMessageUsage>,
    anon_counter: &mut u64,
    summary: &mut FileTelemetrySummary,
) {
    let Ok(val) = serde_json::from_str::<ClaudeLine<'_>>(trimmed) else {
        return;
    };

    let event_ts = val
        .timestamp
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp());
    if let Some(ts) = event_ts {
        summary.last_event_ts = summary.last_event_ts.max(ts);
    }
    let in_today = event_ts.map(|ts| ts >= today_ts).unwrap_or(true);

    let entry_type = val.entry_type.as_deref().unwrap_or("");
    if entry_type == "user" {
        summary.last_turn_active = true;
        summary.last_turn_waiting = false;
    }

    if let Some(msg) = val.message {
        let role = msg.role.as_deref().unwrap_or(entry_type);
        let stop_reason = msg.stop_reason.as_deref();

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

        if let Some(usage) = msg.usage {
            let input = usage.input_tokens.unwrap_or(0);
            let output = usage.output_tokens.unwrap_or(0);
            let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
            let cache_create = usage.cache_creation_input_tokens.unwrap_or(0);
            let model = msg.model.as_deref().unwrap_or("");

            let context_tokens = input.saturating_add(cache_read).saturating_add(cache_create);
            if context_tokens > 0 {
                let limit = claude_context_window(model, context_tokens);
                summary.last_context_percent =
                    Some(((context_tokens as f64 / limit as f64) * 100.0).clamp(0.0, 100.0));
                if !model.is_empty() {
                    summary.last_model = Some(model.to_string());
                }
            }

            let entry = if let Some(id) = msg.id.as_deref() {
                if let Some(existing) = dedup.get_mut(id) {
                    existing
                } else {
                    dedup.entry(id.to_string()).or_default()
                }
            } else {
                *anon_counter += 1;
                dedup.entry(format!("anon-{}", *anon_counter)).or_default()
            };

            entry.input = entry.input.max(input);
            entry.output = entry.output.max(output);
            entry.cache_read = entry.cache_read.max(cache_read);
            entry.cache_create = entry.cache_create.max(cache_create);
            if !model.is_empty() && entry.model != model {
                entry.model.clear();
                entry.model.push_str(model);
            }
            entry.in_today |= in_today;
        }
    }
}

#[derive(Deserialize)]
struct CodexLine<'a> {
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(rename = "type", borrow)]
    top_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    payload: Option<CodexPayload<'a>>,
    // Fallback flat fields when payload is absent
    #[serde(borrow)]
    model: Option<Cow<'a, str>>,
    model_context_window: Option<u64>,
}

#[derive(Deserialize)]
struct CodexPayload<'a> {
    #[serde(rename = "type", borrow)]
    ev_type: Option<Cow<'a, str>>,
    #[serde(borrow)]
    model: Option<Cow<'a, str>>,
    model_context_window: Option<u64>,
    info: Option<CodexTokenInfo>,
}

#[derive(Deserialize)]
struct CodexTokenInfo {
    model_context_window: Option<u64>,
    total_token_usage: Option<CodexTokenUsage>,
    last_token_usage: Option<CodexTokenUsage>,
}

#[derive(Deserialize)]
struct CodexTokenUsage {
    total_tokens: Option<u64>,
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    reasoning_output_tokens: Option<u64>,
}

fn parse_codex_line(
    trimmed: &str,
    today_ts: i64,
    current_model: &mut String,
    context_window: &mut u64,
    last_seen_total: &mut u64,
    summary: &mut FileTelemetrySummary,
) {
    let Ok(val) = serde_json::from_str::<CodexLine<'_>>(trimmed) else {
        return;
    };

    let event_ts = val
        .timestamp
        .as_deref()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp());
    if let Some(ts) = event_ts {
        summary.last_event_ts = summary.last_event_ts.max(ts);
    }
    let in_today = event_ts.map(|ts| ts >= today_ts).unwrap_or(true);

    let top_type = val.top_type.as_deref().unwrap_or("");

    if top_type == "turn_context" || top_type == "session_meta" {
        let model = val
            .payload
            .as_ref()
            .and_then(|p| p.model.as_deref())
            .or(val.model.as_deref());
        if let Some(m) = model
            && !m.trim().is_empty()
        {
            current_model.clear();
            current_model.push_str(m);
            summary.last_model = Some(current_model.clone());
        }
        let cw = val
            .payload
            .as_ref()
            .and_then(|p| p.model_context_window)
            .or(val.model_context_window);
        if let Some(cw) = cw
            && cw > 0
        {
            *context_window = cw;
        }
    }

    if top_type == "event_msg"
        && let Some(payload) = val.payload
    {
        let ev_type = payload.ev_type.as_deref().unwrap_or("");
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
                if let Some(info) = payload.info {
                    if let Some(cw) = info.model_context_window
                        && cw > 0
                    {
                        *context_window = cw;
                    }

                    // Deduplicate repeated token_count snapshots with identical cumulative totals.
                    let cumulative_total = info
                        .total_token_usage
                        .as_ref()
                        .and_then(|t| t.total_tokens)
                        .unwrap_or(0);
                    if cumulative_total > 0 && cumulative_total == *last_seen_total {
                        return;
                    }
                    if cumulative_total > 0 {
                        *last_seen_total = cumulative_total;
                    }

                    let turn = info
                        .last_token_usage
                        .as_ref()
                        .or(info.total_token_usage.as_ref());
                    if let Some(u) = turn {
                        let raw_input = u.input_tokens.unwrap_or(0);
                        let cached = u.cached_input_tokens.unwrap_or(0);
                        // OpenAI reports `input_tokens` inclusive of `cached_input_tokens`.
                        let uncached_input = raw_input.saturating_sub(cached);
                        let output = u.output_tokens.unwrap_or(0);
                        let reasoning = u.reasoning_output_tokens.unwrap_or(0);

                        if raw_input > 0 {
                            summary.last_context_percent = Some(
                                ((raw_input as f64 / (*context_window).max(1) as f64) * 100.0)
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
                                current_model,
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

fn claude_context_window(model: &str, observed_tokens: u64) -> u64 {
    if contains_ascii_icase(model, "1m") || observed_tokens > 200_000 {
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
    let (in_rate, out_rate) = if contains_ascii_icase(model, "opus") {
        (15.0, 75.0)
    } else if contains_ascii_icase(model, "haiku") {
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
    let (in_rate, cached_rate, out_rate) = if contains_ascii_icase(model, "mini")
        || contains_ascii_icase(model, "nano")
    {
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
    use std::io::Write;

    #[test]
    fn parses_claude_jsonl_with_message_id_deduplication_and_incremental_append() {
        let dir = std::env::temp_dir().join(format!("ai-usage-claude-tel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let now = Utc::now();
        let ts = now.to_rfc3339();
        let (_, day_ord) = local_day_bounds();
        let path = dir.join("session.jsonl");
        // Two streaming lines with the SAME message.id must deduplicate instead of double-counting.
        let jsonl = format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"msg_1\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5\",\"stop_reason\":null,\"usage\":{{\"input_tokens\":1000,\"output_tokens\":200,\"cache_read_input_tokens\":49000,\"cache_creation_input_tokens\":0}}}}}}\n\
             {{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"msg_1\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5\",\"stop_reason\":\"end_turn\",\"usage\":{{\"input_tokens\":1000,\"output_tokens\":500,\"cache_read_input_tokens\":49000,\"cache_creation_input_tokens\":0}}}}}}\n"
        );
        fs::write(&path, jsonl).unwrap();

        let mut cache = TelemetryFileCache::default();
        let tel = scan_claude_projects_dir(
            &dir,
            now - chrono::Duration::hours(1),
            day_ord,
            now,
            &mut cache,
        );
        assert_eq!(tel.today_input_tokens, 1000);
        assert_eq!(tel.today_output_tokens, 500);
        assert_eq!(tel.today_cache_read_tokens, 49_000);
        assert_eq!(tel.waiting_sessions, 1);
        assert_eq!(tel.active_sessions, 0);
        assert!((tel.cache_hit_ratio.unwrap() - 98.0).abs() < 0.1);
        assert!((tel.active_context_percent.unwrap() - 25.0).abs() < 0.1);
        assert!(tel.today_api_equiv_usd > 0.0);

        // Append a second message and verify incremental tail-parsing accumulates accurately.
        let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(
            f,
            "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"msg_2\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5\",\"stop_reason\":null,\"usage\":{{\"input_tokens\":2000,\"output_tokens\":300,\"cache_read_input_tokens\":58000,\"cache_creation_input_tokens\":0}}}}}}"
        )
        .unwrap();
        drop(f);

        let tel2 = scan_claude_projects_dir(
            &dir,
            now - chrono::Duration::hours(1),
            day_ord,
            now,
            &mut cache,
        );
        assert_eq!(tel2.today_input_tokens, 3000);
        assert_eq!(tel2.today_output_tokens, 800);
        assert_eq!(tel2.today_cache_read_tokens, 107_000);
        assert_eq!(tel2.active_sessions, 1);
        assert_eq!(tel2.waiting_sessions, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_codex_rollout_jsonl_and_deduplicates_cumulative_snapshots() {
        let dir = std::env::temp_dir().join(format!("ai-usage-codex-tel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let now = Utc::now();
        let ts = now.to_rfc3339();
        let (_, day_ord) = local_day_bounds();
        let jsonl = format!(
            "{{\"type\":\"turn_context\",\"timestamp\":\"{ts}\",\"payload\":{{\"model\":\"gpt-5.3-codex\",\"model_context_window\":200000}}}}\n\
             {{\"type\":\"event_msg\",\"timestamp\":\"{ts}\",\"payload\":{{\"type\":\"task_started\"}}}}\n\
             {{\"type\":\"event_msg\",\"timestamp\":\"{ts}\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"model_context_window\":200000,\"total_token_usage\":{{\"total_tokens\":101000}},\"last_token_usage\":{{\"input_tokens\":100000,\"cached_input_tokens\":90000,\"output_tokens\":800,\"reasoning_output_tokens\":200}}}}}}}}\n\
             {{\"type\":\"event_msg\",\"timestamp\":\"{ts}\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"model_context_window\":200000,\"total_token_usage\":{{\"total_tokens\":101000}},\"last_token_usage\":{{\"input_tokens\":100000,\"cached_input_tokens\":90000,\"output_tokens\":800,\"reasoning_output_tokens\":200}}}}}}}}\n"
        );
        fs::write(dir.join("rollout-2026-12-29.jsonl"), jsonl).unwrap();

        let mut cache = TelemetryFileCache::default();
        let tel = scan_codex_sessions_dir(
            &dir,
            now - chrono::Duration::hours(1),
            day_ord,
            now,
            &mut cache,
        );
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
        let (_, day_ord) = local_day_bounds();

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

        let today_ts = (now - chrono::Duration::hours(1)).timestamp();
        let files = collect_recent_agy_transcripts(&root, today_ts);
        assert_eq!(files.len(), 2);

        let mut cache = TelemetryFileCache::default();
        let tel = aggregate_files(
            files,
            day_ord,
            today_ts,
            now.timestamp(),
            LogKind::Agy,
            &mut cache,
        );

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
