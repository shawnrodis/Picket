//! Fully automatic updates. Checked on fresh opening, every
//! few minutes (jittered) while running in the tray, and brought forward on wake/unlock;
//! failures back off and GitHub rate limits are honoured (ETag
//! conditional requests, Retry-After / X-RateLimit-Reset). A
//! newer release — or a same-version patched asset, detected by
//! fingerprint (name|size|updated_at|digest) — is downloaded in
//! the background, verified fail-closed by size + MZ + SHA-256
//! (no size/digest from GitHub = refused), and staged. The host then restarts itself
//! at the next safe moment (never mid-fullscreen-game or
//! mid-drag; a staged update also applies on next launch): a
//! helper copy of this exe waits for this process to exit, runs
//! the per-user NSIS installer silently (/S, no UAC) into the
//! current install folder, promotes the pending marker, and
//! relaunches. No button press anywhere in the loop; the manual
//! Check / Reinstall buttons in About remain as extras.
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/shawnrodis/Picket/releases/latest";

/// Steady-state check cadence: every 5 minutes, jittered
/// ±1 minute so a fleet of installs (main PC + server) does
/// not hit GitHub in lockstep. Checks are ETag-conditional
/// (304s cost no rate limit), so a patch published while the
/// host sits in the tray is picked up within minutes — never
/// waiting on Settings being opened. Same in server mode.
pub const CHECK_INTERVAL_SECS: u64 = 300;
const CHECK_JITTER_SECS: i64 = 60;
/// Failure backoff ladder (network down, GitHub error): quick
/// first retry so a network return is picked up, then backing off.
const BACKOFF_SECS: [u64; 4] = [300, 900, 1800, 3600];
const MAX_RETRY_AFTER_SECS: u64 = 6 * 3600;

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub tag: String,
    pub is_newer: bool,
    pub offer: bool,
    pub installer_url: String,
    pub size: u64,
    pub fingerprint: String,
    pub digest: String,
    /// Plain-text summary of the release notes, for the
    /// after-update changelog toast.
    pub changelog: String,
    /// This exact build was rolled back after crashing on
    /// launch; do not auto-install it again. A newer patch
    /// (different fingerprint) or a hand-pressed Reinstall
    /// still goes through.
    pub suppressed_rollback: bool,
}

pub enum CheckOutcome {
    Info { info: UpdateInfo, not_modified: bool },
    Failed { reason: String, retry_after: Option<Duration> },
}

/// A downloaded, verified installer waiting for a safe restart
/// (or the next launch). Persisted so a deferral across a game
/// session, a lock, or a reboot still applies untouched.
#[derive(Clone, Debug)]
pub struct StagedUpdate {
    pub tag: String,
    pub fingerprint: String,
    pub size: u64,
    pub digest: String,
    pub installer: PathBuf,
    /// Reinstall pressed by hand: apply even though the
    /// fingerprint already matches the installed marker.
    pub force: bool,
}

fn marker(name: &str) -> PathBuf {
    crate::model::config_dir().join(name)
}
fn read_marker(name: &str) -> String {
    std::fs::read_to_string(marker(name)).unwrap_or_default().trim().to_string()
}

/// Always-on lifecycle log (diagnostics.log, one line per
/// check/download/install/restart event, sparse by design) so
/// an untouched auto-update can be verified after the fact
/// even with the diagnostics toggle off.
pub fn update_log(line: String) {
    use std::io::Write;
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    let path = marker("diagnostics.log");
    crate::rotate_diag_log(&path);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true).append(true).open(path) {
        let ts = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.6f");
        let _ = writeln!(f, "{ts} host {}", crate::crash::sanitize(&line));
    }
}

// ------------------------------------------- pre-update checks
//
// Before an update downloads, the log records free disk
// space (warn when it looks insufficient for the download,
// staging, backup, and install) and, from the GitHub check
// response, clock skew against the server Date header
// (warn past 5 minutes — a skewed clock breaks TLS and
// freshness checks in ways that look like network faults).
// Both are logging only: neither blocks the update, whose
// existing download/verify failure handling still decides.

/// Free space an update wants on the download/install
/// volume: the asset three times over (download, staged
/// copy, rollback backup) plus headroom for the unpacked
/// install. An unknown asset size still wants the headroom.
pub fn update_disk_needed_bytes(asset_size: u64) -> u64 {
    asset_size.saturating_mul(3) + 128 * 1024 * 1024
}

/// True when known free space covers the need. Unknown
/// free space is logged as unknown, never warned on.
pub fn disk_space_sufficient(free: Option<u64>, needed: u64) -> bool {
    free.map(|f| f >= needed).unwrap_or(false)
}

/// Clock skew warning threshold: strictly over 5 minutes
/// between the local clock and GitHub's Date header.
pub const CLOCK_SKEW_WARN_SECS: i64 = 300;

/// Signed skew in seconds (local minus server) from an
/// HTTP Date header value, or None when unparseable. Pure.
pub fn clock_skew_secs(date_header: &str, local_epoch: i64)
    -> Option<i64>
{
    let server = chrono::DateTime::parse_from_rfc2822(
        date_header.trim()).ok()?;
    Some(local_epoch - server.timestamp())
}

pub fn clock_skew_warns(skew_secs: Option<i64>) -> bool {
    skew_secs.map(|s| s.abs() > CLOCK_SKEW_WARN_SECS)
        .unwrap_or(false)
}

static CLOCK_SKEW_LOGGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// One clock-skew warning per session, from any GitHub
/// response's Date header. Logging only.
fn log_clock_skew(headers: &reqwest::header::HeaderMap) {
    use std::sync::atomic::Ordering;
    if CLOCK_SKEW_LOGGED.load(Ordering::SeqCst) {
        return;
    }
    let Some(date) = headers.get(reqwest::header::DATE)
        .and_then(|h| h.to_str().ok()) else { return };
    let local = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64).unwrap_or(0);
    let skew = clock_skew_secs(date, local);
    if clock_skew_warns(skew) {
        CLOCK_SKEW_LOGGED.store(true, Ordering::SeqCst);
        update_log(format!(
            "clock skew warning: local clock differs from \
             GitHub Date by {}s (>300s); logging only, \
             update continues",
            skew.unwrap_or(0)));
    }
}

/// Free bytes available to this user on the volume holding
/// `path`. Windows asks GetDiskFreeSpaceExW directly (no
/// child process); other platforms parse `df -kP`.
pub fn free_disk_bytes(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(
                dir: *const u16,
                free_to_caller: *mut u64,
                total: *mut u64,
                total_free: *mut u64,
            ) -> i32;
        }
        let wide: Vec<u16> = path.as_os_str().encode_wide()
            .chain(std::iter::once(0)).collect();
        let mut free: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(wide.as_ptr(), &mut free,
                std::ptr::null_mut(), std::ptr::null_mut())
        };
        if ok != 0 { return Some(free); }
        return None;
    }
    #[cfg(not(windows))]
    {
        let out = std::process::Command::new("/bin/df")
            .arg("-kP").arg(path).output().ok()?;
        if !out.status.success() { return None; }
        parse_df_available_kb(&String::from_utf8_lossy(&out.stdout))
            .map(|kb| kb.saturating_mul(1024))
    }
}

/// Available KiB from `df -kP` output (4th column). Pure.
fn parse_df_available_kb(text: &str) -> Option<u64> {
    text.lines().nth(1)?.split_whitespace().nth(3)?.parse().ok()
}

/// Log free disk space before an update download, warning
/// when it looks insufficient. Logging only.
fn log_free_disk_before_update(asset_size: u64, cache: &Path) {
    let _ = std::fs::create_dir_all(cache);
    let needed = update_disk_needed_bytes(asset_size);
    let free = free_disk_bytes(cache);
    let fmt = |v: Option<u64>| v
        .map(|b| format!("{}MiB", b / (1024 * 1024)))
        .unwrap_or_else(|| "unknown".into());
    let insufficient = free.is_some()
        && !disk_space_sufficient(free, needed);
    update_log(format!(
        "update pre-check: free disk cache={} needed~={} \
         asset={}{}",
        fmt(free), fmt(Some(needed)), fmt(Some(asset_size)),
        if insufficient {
            " WARNING insufficient free disk space for \
             update; logging only, update continues"
        } else { "" }));
}

/// Delay until the next automatic check. Success: 5 min ±
/// jitter. Failure: backoff ladder by consecutive failures.
/// A server-provided retry-after (rate limit) wins when longer,
/// clamped to [60s, 6h].
pub fn next_check_delay(failures: u32, retry_after: Option<Duration>,
                        jitter_secs: i64) -> Duration {
    if let Some(ra) = retry_after {
        let secs = ra.as_secs().clamp(60, MAX_RETRY_AFTER_SECS);
        // Still respect the ladder if it asks for longer.
        let ladder = backoff_secs(failures);
        return Duration::from_secs(secs.max(ladder.min(MAX_RETRY_AFTER_SECS)));
    }
    if failures == 0 {
        let secs = (CHECK_INTERVAL_SECS as i64
            + jitter_secs.clamp(-CHECK_JITTER_SECS, CHECK_JITTER_SECS))
            .max(60);
        Duration::from_secs(secs as u64)
    } else {
        Duration::from_secs(backoff_secs(failures))
    }
}

fn backoff_secs(failures: u32) -> u64 {
    if failures == 0 { return CHECK_INTERVAL_SECS; }
    BACKOFF_SECS[((failures - 1) as usize).min(BACKOFF_SECS.len() - 1)]
}

/// ±10min jitter from pid + wall clock; no rand dependency.
pub fn jitter_secs() -> i64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64).unwrap_or(0);
    let mix = nanos ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9);
    (mix % (2 * CHECK_JITTER_SECS as u64 + 1)) as i64 - CHECK_JITTER_SECS
}

/// Why a staged restart must wait, if it must. A fullscreen
/// game is the deferral; an active drag, a native menu, or a
/// capture-all in flight are momentary guards that would lose
/// state if cut off mid-action. No deferral —
/// otherwise the staged build installs and relaunches right
/// away. Locked/disconnected (headless server) is NOT a
/// blocker: the update installs and relaunches behind the
/// lock, pickets restore together on unlock.
pub fn restart_blocker(fullscreen: bool, mouse_down: bool,
                       menu_open: bool, capture: bool) -> Option<&'static str> {
    if fullscreen { Some("fullscreen app") }
    else if mouse_down { Some("mouse button held (drag)") }
    else if menu_open { Some("menu open") }
    else if capture { Some("capture in progress") }
    else { None }
}

pub fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Launching Reality deferral (patched 2026-12-30): when
/// Launching Reality is running it already polls GitHub for
/// the whole fleet and publishes its state.json under
/// <Documents>/Launching Reality on Windows, and under
/// ~/Library/Application Support/Launching Reality on macOS
/// (Documents there is only a fallback when the new file is
/// missing; LAUNCHING_REALITY_DIR overrides the folder and
/// is exclusive). A background
/// check that finds that state fresh — generated within
/// ~20 min, its catalog successful within ~30 min, no stale
/// reason — and Picket listed current or with an update owed
/// (Launching Reality will deliver it) skips its own GitHub
/// request entirely. Anything missing, stale, contradictory,
/// or about another install falls back to the standalone
/// check unchanged; explicit checks never defer (the host
/// enforces that). ETag/403 handling below is untouched.
const LR_STATE_MAX_AGE_SECS: i64 = 20 * 60;
const LR_CATALOG_MAX_AGE_SECS: i64 = 30 * 60;
/// Small clock skew is tolerated; a state stamped well into
/// the future is not trusted.
const LR_MAX_FUTURE_SKEW_SECS: i64 = 300;

#[derive(Clone, Debug, PartialEq)]
pub struct LrDeferral {
    pub update_state: String,
    pub latest_version: String,
    pub state_age_secs: i64,
    pub catalog_age_secs: i64,
}

/// Epoch seconds from a JSON timestamp: number (seconds or
/// milliseconds) or string (numeric, RFC 3339, or naive
/// UTC "YYYY-MM-DDTHH:MM:SS"). None for anything else.
fn parse_epoch(v: &serde_json::Value) -> Option<i64> {
    fn from_number(n: f64) -> Option<i64> {
        if !n.is_finite() || n <= 0.0 { return None; }
        let v = n as i64;
        // Milliseconds since epoch are ~1.7e12, seconds ~1.7e9.
        Some(if v.abs() > 10_000_000_000 { v / 1000 } else { v })
    }
    if let Some(n) = v.as_f64() {
        return from_number(n);
    }
    let s = v.as_str()?.trim();
    if let Ok(n) = s.parse::<f64>() {
        return from_number(n);
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.fZ", "%Y-%m-%dT%H:%M:%S%.f",
                "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s, fmt) {
            return Some(dt.and_utc().timestamp());
        }
    }
    None
}

fn fresh_age(now: i64, ts: i64, max_age: i64) -> Option<i64> {
    let age = now - ts;
    if age < -LR_MAX_FUTURE_SKEW_SECS || age > max_age {
        None
    } else {
        Some(age.max(0))
    }
}

fn version_str(v: &serde_json::Value) -> Option<String> {
    let s = match v {
        serde_json::Value::String(s) => s.trim().to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => return None,
    };
    if s.is_empty() { None } else { Some(s) }
}

/// Pure deferral decision over a parsed state.json.
pub fn lr_deferral(state: &serde_json::Value, now: i64,
                   version: &str) -> Option<LrDeferral> {
    let state_age = fresh_age(
        now, parse_epoch(&state["generated_at"])
            .or_else(|| parse_epoch(&state["generated_at_ms"]))?,
        LR_STATE_MAX_AGE_SECS)?;
    let catalog = &state["catalog"];
    // A stale reason (non-empty string / true / anything
    // else present) means Launching Reality itself does not
    // trust its catalog: check standalone.
    match &catalog["stale_reason"] {
        serde_json::Value::Null => {}
        serde_json::Value::Bool(false) => {}
        serde_json::Value::String(s)
            if matches!(s.trim().to_ascii_lowercase().as_str(),
                        "" | "none" | "null" | "ok") => {}
        _ => return None,
    }
    let catalog_age = fresh_age(
        now, parse_epoch(&catalog["last_success_at"])
            .or_else(|| parse_epoch(&catalog["last_success_epoch"]))?,
        LR_CATALOG_MAX_AGE_SECS)?;
    let app = state["apps"].as_array()?.iter().find(|a| {
        let id = a["id"].as_str().unwrap_or_default()
            .to_ascii_lowercase();
        let label = a["label"].as_str().unwrap_or_default()
            .trim().to_ascii_lowercase();
        id.contains("picket") || label == "picket"
    })?;
    // The state must describe this install, not another copy.
    let installed = version_str(&app["installed_version"])?;
    if parse_version(&installed) != parse_version(version) {
        return None;
    }
    let latest = version_str(&app["latest_version"])?;
    let update_state = app["update_state"].as_str()?
        .trim().to_ascii_lowercase()
        .replace(['-', ' '], "_");
    match update_state.as_str() {
        // Current, and the catalog agrees nothing newer
        // exists; a newer latest contradicts "current".
        "current" | "up_to_date" | "uptodate" | "latest" => {
            if is_newer(&latest, version) { return None; }
        }
        // An update is owed (newer, or a same-version patch):
        // Launching Reality delivers it, no duplicate check.
        "owed" | "update_owed" | "update_available"
        | "available" | "pending" | "update_pending"
        | "staged" => {
            if is_newer(version, &latest) { return None; }
        }
        _ => return None,
    }
    Some(LrDeferral {
        update_state,
        latest_version: latest,
        state_age_secs: state_age,
        catalog_age_secs: catalog_age,
    })
}

/// Candidate state.json paths, in order. An explicit
/// LAUNCHING_REALITY_DIR is exclusive: no default fallback.
/// Otherwise the macOS Application Support location (passed
/// only on macOS) comes first and Documents is the fallback;
/// on Windows application_support is None, so the sole
/// candidate is the Documents path, as before.
fn lr_state_candidates_from(env_dir: Option<&str>,
                            application_support: Option<PathBuf>,
                            documents: Option<PathBuf>)
    -> Vec<PathBuf> {
    if let Some(dir) = env_dir.map(str::trim)
        .filter(|d| !d.is_empty()) {
        let path = PathBuf::from(dir);
        // Accept the folder (the documented form) or a direct
        // path to the file.
        return vec![if path.extension()
            .map(|e| e.eq_ignore_ascii_case("json"))
            .unwrap_or(false) {
            path
        } else {
            path.join("state.json")
        }];
    }
    let mut candidates = Vec::new();
    if let Some(dir) = application_support {
        candidates.push(
            dir.join("Launching Reality").join("state.json"));
    }
    if let Some(dir) = documents {
        candidates.push(
            dir.join("Launching Reality").join("state.json"));
    }
    candidates
}

/// First candidate that exists. Short-circuits: when the
/// Application Support file exists, the Documents fallback
/// is never stat'ed (Documents is TCC-protected on macOS).
fn lr_first_existing(candidates: Vec<PathBuf>,
                     exists: impl Fn(&Path) -> bool)
    -> Option<PathBuf> {
    candidates.into_iter().find(|p| exists(p))
}

/// Deferral from the state file on disk, if it currently
/// qualifies. Any read/parse problem = standalone check.
pub fn lr_deferral_now() -> Option<LrDeferral> {
    let env_dir = std::env::var("LAUNCHING_REALITY_DIR").ok();
    // dirs::data_dir() is ~/Library/Application Support on
    // macOS; elsewhere it is a different folder entirely, so
    // only macOS gets that candidate.
    let application_support = if cfg!(target_os = "macos") {
        dirs::data_dir()
    } else {
        None
    };
    let path = lr_first_existing(
        lr_state_candidates_from(env_dir.as_deref(),
                                 application_support,
                                 dirs::document_dir()),
        |p| p.exists())?;
    let text = std::fs::read_to_string(path).ok()?;
    let state: serde_json::Value =
        serde_json::from_str(&text).ok()?;
    lr_deferral(&state, now_epoch(), VERSION)
}

/// Re-check delay after a deferral: the usual 5 min plus up
/// to ~5 min of spread, so a fleet that all deferred to
/// Launching Reality does not re-read (or, when it goes
/// stale, re-check GitHub) in lockstep.
pub fn lr_defer_delay_secs(mix: u64) -> u64 {
    CHECK_INTERVAL_SECS + mix % 301
}

pub fn lr_defer_delay() -> Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64).unwrap_or(0);
    let mix = nanos
        ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9);
    Duration::from_secs(lr_defer_delay_secs(mix))
}

/// Fleet status line: version + last check/result,
/// persisted for the log/About and greppable across machines.
pub fn write_status(last_result: &str, tag: &str,
                    next_check_in_secs: u64) {
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    // A failed check must not erase when the catalog last
    // answered: last_success_epoch only moves on success, so
    // "how stale is what we know" survives a rate-limit or
    // offline stretch instead of reading as freshly checked.
    let prev: Option<serde_json::Value> =
        serde_json::from_str(&read_marker("update-status.json")).ok();
    let prev_success = prev.as_ref()
        .and_then(|v| v["last_success_epoch"].as_i64()).unwrap_or(0);
    // A Launching Reality deferral is not a catalog success
    // of our own either; it preserves the epoch the same way.
    let last_success = if last_result == "check-failed"
        || last_result == "lr-deferred" {
        prev_success
    } else {
        now_epoch()
    };
    let _ = std::fs::write(marker("update-status.json"),
        serde_json::json!({
            "version": VERSION,
            "last_check_epoch": now_epoch(),
            "last_success_epoch": last_success,
            "last_result": last_result, "tag": tag,
            "next_check_in_secs": next_check_in_secs,
        }).to_string());
}

/// When the release catalog last answered successfully
/// (epoch seconds, 0 = never / unknown).
pub fn last_success_epoch() -> i64 {
    serde_json::from_str::<serde_json::Value>(
        &read_marker("update-status.json")).ok()
        .and_then(|v| v["last_success_epoch"].as_i64())
        .unwrap_or(0)
}

/// Age of the cached release catalog, if one was ever fetched.
pub fn catalog_age_secs() -> Option<i64> {
    let fetched = read_cache()?.fetched_epoch;
    if fetched <= 0 { return None; }
    Some((now_epoch() - fetched).max(0))
}

/// Short fingerprint (name@updated digest=prefix) for log
/// lines: identifies the exact build without a huge line.
pub fn fingerprint_short(fp: &str) -> String {
    let parts: Vec<&str> = fp.split('|').collect();
    if parts.len() == 4 {
        let digest = parts[3].trim_start_matches("sha256:");
        format!("{}@{} digest={}", parts[0], parts[2],
            &digest[..digest.len().min(12)])
    } else if fp.is_empty() {
        "none recorded".to_string()
    } else {
        fp.chars().take(80).collect()
    }
}

pub fn status_line() -> String {
    let text = read_marker("update-status.json");
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
        return format!(
            "fleet status version=v{} build={} fingerprint={} \
             last_result={} tag={} last_check_epoch={} \
             last_success_epoch={}",
            v["version"].as_str().unwrap_or(VERSION),
            crate::crash::BUILD_STAMP,
            fingerprint_short(&read_marker("installed-update.txt")),
            v["last_result"].as_str().unwrap_or("?"),
            v["tag"].as_str().unwrap_or("?"),
            v["last_check_epoch"].as_i64().unwrap_or(0),
            v["last_success_epoch"].as_i64().unwrap_or(0));
    }
    format!("fleet status version=v{VERSION} last_result=never-checked")
}

/// Release-notes body -> short plain text for the toast:
/// first meaningful lines, markdown stripped, capped.
pub fn changelog_summary(body: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for raw in body.lines() {
        let line = raw.trim()
            .trim_start_matches('#').trim()
            .trim_start_matches("- ").trim_start_matches("* ")
            .replace("**", "").replace('`', "");
        if line.is_empty() { continue; }
        lines.push(line);
        if lines.len() >= 4 { break; }
    }
    let mut text = lines.join(" ");
    if text.chars().count() > 420 {
        text = text.chars().take(417).collect::<String>() + "...";
    }
    text
}

pub fn write_pending_toast(tag: &str, changelog: &str) {
    let text = if changelog.trim().is_empty() {
        format!("Picket updated to {tag}.")
    } else {
        changelog.to_string()
    };
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    let _ = std::fs::write(marker("pending-toast.json"),
        serde_json::json!({ "tag": tag, "text": text }).to_string());
}

pub fn load_pending_toast() -> Option<(String, String)> {
    let v: serde_json::Value =
        serde_json::from_str(&read_marker("pending-toast.json")).ok()?;
    Some((v["tag"].as_str()?.to_string(),
          v["text"].as_str()?.to_string()))
}

/// Toast shows once, only for the build now running (a staged
/// toast waits through deferral/rollback), and only after the
/// new build has proven healthy — a crashing build rolls back
/// instead of toasting.
pub fn toast_should_show(toast_tag: &str, healthy: bool) -> bool {
    healthy && toast_tag.trim_start_matches('v') == VERSION
}

pub fn clear_pending_toast() {
    let _ = std::fs::remove_file(marker("pending-toast.json"));
}

pub fn record_last_changelog(tag: &str, text: &str) {
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    let _ = std::fs::write(marker("last-changelog.json"),
        serde_json::json!({ "tag": tag, "text": text }).to_string());
}

pub fn last_changelog() -> Option<(String, String)> {
    let v: serde_json::Value =
        serde_json::from_str(&read_marker("last-changelog.json")).ok()?;
    Some((v["tag"].as_str()?.to_string(),
          v["text"].as_str()?.to_string()))
}

pub fn check_async() -> Receiver<CheckOutcome> {
    let (tx, rx) = channel();
    std::thread::spawn(move || { let _ = tx.send(check()); });
    rx
}

struct CachedRelease {
    fetched_epoch: i64,
    etag: String,
    tag: String,
    installer_url: String,
    size: u64,
    fingerprint: String,
    digest: String,
    changelog: String,
}

fn read_cache() -> Option<CachedRelease> {
    let v: serde_json::Value =
        serde_json::from_str(&read_marker("update-check-cache.json")).ok()?;
    Some(CachedRelease {
        fetched_epoch: v["fetched_epoch"].as_i64().unwrap_or(0),
        etag: v["etag"].as_str()?.to_string(),
        tag: v["tag"].as_str()?.to_string(),
        installer_url: v["installer_url"].as_str()?.to_string(),
        size: v["size"].as_u64().unwrap_or(0),
        fingerprint: v["fingerprint"].as_str()?.to_string(),
        digest: v["digest"].as_str().unwrap_or_default().to_string(),
        changelog: v["changelog"].as_str().unwrap_or_default().to_string(),
    })
}

fn write_cache(c: &CachedRelease) {
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    let _ = std::fs::write(marker("update-check-cache.json"),
        serde_json::json!({
            "fetched_epoch": c.fetched_epoch,
            "etag": c.etag, "tag": c.tag,
            "installer_url": c.installer_url, "size": c.size,
            "fingerprint": c.fingerprint, "digest": c.digest,
            "changelog": c.changelog,
        }).to_string());
}

/// Offer decision for one release asset against the installed
/// fingerprint marker. Pure apart from the baseline write.
fn evaluate(tag: &str, installer_url: String, size: u64,
            fingerprint: String, digest: String,
            changelog: String) -> UpdateInfo {
    let mut installed = read_marker("installed-update.txt");
    let newer = is_newer(tag, VERSION);
    let same = !newer && !is_newer(VERSION, tag.trim_start_matches('v'));
    if needs_baseline(VERSION, tag, &installed) {
        // First run with patch detection, or this version was
        // installed by hand (marker still describes the old
        // version): record the current asset as the baseline
        // instead of offering it as a phantom patch. This is
        // what makes the one manual v1.2.0 install settle.
        let _ = std::fs::create_dir_all(crate::model::config_dir());
        let _ = std::fs::write(marker("installed-update.txt"), &fingerprint);
        installed = fingerprint.clone();
    }
    let patch = same && !installed.is_empty() && fingerprint != installed;
    let suppressed_rollback = !fingerprint.is_empty()
        && fingerprint == read_marker("rolled-back.txt");
    UpdateInfo {
        is_newer: newer,
        offer: (newer || patch) && !suppressed_rollback,
        tag: tag.to_string(),
        installer_url,
        size,
        fingerprint,
        digest,
        changelog,
        suppressed_rollback,
    }
}

fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    if let Some(secs) = headers.get(reqwest::header::RETRY_AFTER)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok()) {
        return Some(Duration::from_secs(secs));
    }
    // X-RateLimit-Reset: epoch seconds when the quota refills.
    let reset = headers.get("x-ratelimit-reset")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(Duration::from_secs(reset.saturating_sub(now)))
}

fn check() -> CheckOutcome {
    let fail = |reason: String, retry_after: Option<Duration>| {
        CheckOutcome::Failed { reason, retry_after }
    };
    let client = match reqwest::blocking::Client::builder()
        .user_agent("Picket").timeout(Duration::from_secs(15)).build() {
        Ok(c) => c,
        Err(e) => return fail(format!("client: {e}"), None),
    };
    let cache = read_cache();
    let mut req = client.get(LATEST)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json");
    if let Some(c) = &cache {
        if !c.etag.is_empty() {
            req = req.header(reqwest::header::IF_NONE_MATCH, &c.etag);
        }
    }
    let resp = match req.send() {
        Ok(r) => r,
        // Offline / DNS / TLS: reason + backoff, retry picks up
        // the network return without any press.
        Err(e) => return fail(format!("network: {}", trim_err(&e)), None),
    };
    log_clock_skew(resp.headers());
    let status = resp.status();
    if status.as_u16() == 304 {
        // Unchanged release; a 304 does not count against the
        // GitHub rate limit. Re-evaluate the cached asset so a
        // pending patch offer survives.
        return match cache {
            Some(c) => {
                // A 304 is the catalog confirming itself current
                // just now: refresh its age, keep the ETag.
                write_cache(&CachedRelease {
                    fetched_epoch: now_epoch(),
                    etag: c.etag.clone(), tag: c.tag.clone(),
                    installer_url: c.installer_url.clone(),
                    size: c.size, fingerprint: c.fingerprint.clone(),
                    digest: c.digest.clone(),
                    changelog: c.changelog.clone(),
                });
                CheckOutcome::Info {
                    info: evaluate(&c.tag, c.installer_url, c.size,
                                   c.fingerprint, c.digest, c.changelog),
                    not_modified: true,
                }
            }
            None => fail(
                "HTTP 304 without cache catalog_state=unknown".into(),
                None),
        };
    }
    if status.as_u16() == 403 || status.as_u16() == 429 {
        let ra = retry_after(resp.headers());
        // No Retry-After / X-RateLimit-Reset means the reset
        // time is unknown (and a bare 403 may not be a rate
        // limit at all): say so instead of implying a known
        // wait; the failure backoff ladder still applies.
        return fail(format!(
            "GitHub HTTP {} catalog_state=unknown \
             rate_limit_reset={}",
            status.as_u16(),
            ra.map(|d| format!("{}s", d.as_secs()))
                .unwrap_or_else(|| "unknown".into())), ra);
    }
    if !status.is_success() {
        return fail(format!("GitHub HTTP {}", status.as_u16()),
                    retry_after(resp.headers()));
    }
    let etag = resp.headers().get(reqwest::header::ETAG)
        .and_then(|h| h.to_str().ok()).unwrap_or_default().to_string();
    let v: serde_json::Value = match resp.json() {
        Ok(v) => v,
        Err(e) => return fail(format!("bad release JSON: {}", trim_err(&e)), None),
    };
    if v["draft"].as_bool().unwrap_or(false)
        || v["prerelease"].as_bool().unwrap_or(false) {
        // /releases/latest should never return these; if it
        // ever does, a draft/prerelease is never installed.
        return fail(format!(
            "release {} is draft/prerelease, refused",
            v["tag_name"].as_str().unwrap_or("?")), None);
    }
    let Some(tag) = v["tag_name"].as_str().map(|s| s.to_string()) else {
        return fail("release has no tag".into(), None);
    };
    // Exact asset only: an any-.exe fallback could fingerprint (and
    // install) some other file attached to the release.
    let expected = format!("Picket-Setup-{}.exe", tag);
    let Some(asset) = v["assets"].as_array()
        .and_then(|a| a.iter().find(|a| a["name"].as_str() == Some(expected.as_str())))
    else {
        return fail(format!("release {tag} has no {expected} asset"), None);
    };
    let name = asset["name"].as_str().unwrap_or_default();
    let size = asset["size"].as_u64().unwrap_or(0);
    let updated = asset["updated_at"].as_str().unwrap_or_default();
    let digest = asset["digest"].as_str().unwrap_or_default().to_string();
    let fingerprint = format!("{name}|{size}|{updated}|{digest}");
    let Some(url) = asset["browser_download_url"].as_str().map(|s| s.to_string())
    else {
        return fail("asset has no download URL".into(), None);
    };
    let changelog = changelog_summary(
        v["body"].as_str().unwrap_or_default());
    write_cache(&CachedRelease {
        fetched_epoch: now_epoch(),
        etag, tag: tag.clone(), installer_url: url.clone(),
        size, fingerprint: fingerprint.clone(), digest: digest.clone(),
        changelog: changelog.clone(),
    });
    CheckOutcome::Info {
        info: evaluate(&tag, url, size, fingerprint, digest, changelog),
        not_modified: false,
    }
}

fn trim_err(e: &reqwest::Error) -> String {
    // reqwest errors can carry the full URL chain; keep the
    // log line short and free of query strings.
    let s = e.to_string();
    let s = s.split(" (").next().unwrap_or(&s);
    s.chars().take(120).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Fail-closed: a release that provides no size or no usable
/// SHA-256 digest is refused, never waved through unverified
/// (same rule as Homestead desktop).
fn verify_bytes(bytes: &[u8], size: u64, digest: &str) -> Result<(), String> {
    if bytes.len() < 2 || &bytes[..2] != b"MZ" {
        return Err("not a Windows executable (no MZ header)".into());
    }
    if size == 0 {
        return Err("verification failed: release provides no size".into());
    }
    if bytes.len() as u64 != size {
        return Err(format!("size mismatch: got {} want {size}", bytes.len()));
    }
    let lowered = digest.to_lowercase();
    let hex = lowered.strip_prefix("sha256:")
        .filter(|h| h.len() == 64
            && h.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or("verification failed: release provides no SHA-256 digest")?;
    if sha256_hex(bytes) != hex {
        return Err("SHA-256 digest mismatch".into());
    }
    Ok(())
}

/// Download + verify + stage on a background thread; the host
/// loop (pickets, menus, server-mode idle) never blocks on it.
/// Runs below normal priority with no window/focus steal, so
/// it proceeds even mid-fullscreen-game; only the restart
/// (attempt_staged_restart) waits for the game to end.
pub fn stage_async(info: UpdateInfo, force: bool)
    -> Receiver<Result<StagedUpdate, String>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        lower_download_thread_priority();
        let _ = tx.send(download_and_stage(&info, force));
    });
    rx
}

#[cfg(windows)]
fn lower_download_thread_priority() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn SetThreadPriority(thread: *mut std::ffi::c_void, priority: i32) -> i32;
    }
    unsafe { SetThreadPriority(GetCurrentThread(), -1); } // BELOW_NORMAL
}
#[cfg(not(windows))]
fn lower_download_thread_priority() {}

/// One bounded delta attempt. Ok = reconstructed installer
/// bytes, already hash-verified against the release digest;
/// Err = fallback reason for the log, caller downloads full.
fn try_delta_download(
    client: &reqwest::blocking::Client,
    info: &UpdateInfo,
) -> Result<Vec<u8>, String> {
    const PREFIX: &str =
        "https://github.com/shawnrodis/Picket/releases/download/";
    if !info.installer_url.starts_with(PREFIX) {
        return Err("installer URL is not this repo's release".into());
    }
    let (base, asset_name) = info.installer_url
        .rsplit_once('/')
        .ok_or("installer URL has no asset name")?;
    let full_sha = info.digest.to_lowercase();
    let full_sha = full_sha.strip_prefix("sha256:")
        .ok_or("release provides no SHA-256 digest")?;
    let manifest_url = format!("{base}/delta-manifest.json");
    let resp = client.get(&manifest_url).send()
        .map_err(|e| format!("manifest fetch: {}", trim_err(&e)))?;
    if !resp.status().is_success() {
        return Err(format!("manifest HTTP {}", resp.status().as_u16()));
    }
    let manifest_bytes = resp.bytes()
        .map_err(|e| format!("manifest fetch: {}", trim_err(&e)))?;
    if manifest_bytes.len() > 1024 * 1024 {
        return Err("manifest over 1 MB".into());
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&manifest_bytes)
            .map_err(|_| "manifest is not valid JSON".to_string())?;
    let cache = update_cache_dir();
    let _ = std::fs::create_dir_all(&cache);
    let plan = crate::delta::plan(
        &manifest, "picket", &info.tag, "windows", asset_name,
        full_sha, info.size, &cache, "Picket-Setup-")?;
    let delta_url = format!("{base}/{}", plan.delta_asset);
    let resp = client.get(&delta_url).send()
        .map_err(|e| format!("delta fetch: {}", trim_err(&e)))?;
    if !resp.status().is_success() {
        return Err(format!("delta HTTP {}", resp.status().as_u16()));
    }
    let delta_bytes = resp.bytes()
        .map_err(|e| format!("delta fetch: {}", trim_err(&e)))?;
    let from_bytes = std::fs::read(&plan.from_path)
        .map_err(|e| format!("cached installer unreadable: {e}"))?;
    let bytes = crate::delta::reconstruct(
        &from_bytes, &delta_bytes, &plan, full_sha, info.size)?;
    update_log(format!(
        "delta: path=delta asset={asset_name} delta_bytes={} \
         full_bytes={} saved_bytes={} from_sha256={}",
        plan.delta_size, info.size,
        info.size.saturating_sub(plan.delta_size),
        &plan.from_sha256[..12]));
    Ok(bytes)
}

fn download_and_stage(info: &UpdateInfo, force: bool)
    -> Result<StagedUpdate, String> {
    log_free_disk_before_update(info.size, &update_cache_dir());
    let client = reqwest::blocking::Client::builder()
        .user_agent("Picket").timeout(Duration::from_secs(180)).build()
        .map_err(|e| e.to_string())?;
    // Delta first (patched 2026-12-31): when the cached
    // previous installer matches the release manifest, only
    // the bsdiff delta downloads. Any failure falls back to
    // the full download; reconstructed bytes go through the
    // same verify_bytes gate either way.
    let bytes = match try_delta_download(&client, info) {
        Ok(bytes) => bytes,
        Err(reason) => {
            update_log(format!(
                "delta: path=full fallback_reason={}",
                reason.chars().take(160).collect::<String>()));
            let resp = client.get(&info.installer_url).send()
                .map_err(|e| format!("download: {}", trim_err(&e)))?;
            log_clock_skew(resp.headers());
            if !resp.status().is_success() {
                return Err(format!(
                    "download HTTP {}", resp.status().as_u16()));
            }
            resp.bytes()
                .map_err(|e| format!("download: {}", trim_err(&e)))?
                .to_vec()
        }
    };
    verify_bytes(&bytes, info.size, &info.digest)?;
    // Stage via .download + rename so a crash mid-write can never
    // leave a truncated installer that looks staged. Cache
    // lives in LocalAppData under the installer's real release
    // name (patched 2026-12-28; was Temp\\Picket-Setup-update
    // .exe — download-and-exec from Temp under a made-up name
    // is a Defender heuristic staple).
    let cache = update_cache_dir();
    let _ = std::fs::create_dir_all(&cache);
    let installer = cache.join(format!("Picket-Setup-{}.exe", info.tag));
    let part = cache.join(format!("Picket-Setup-{}.exe.download", info.tag));
    update_log(format!(
        "update installer cache dir=LocalAppData\\Picket\\updates \
         file=Picket-Setup-{}.exe bytes={}", info.tag, bytes.len()));
    std::fs::write(&part, &bytes).map_err(|e| format!("stage write: {e}"))?;
    let _ = std::fs::remove_file(&installer);
    std::fs::rename(&part, &installer)
        .map_err(|e| format!("stage rename: {e}"))?;
    // Rollback insurance before anything is replaced: snapshot
    // the running install (exe + window/) so a failed install
    // or a crash-on-first-launch can restore it untouched.
    match backup_current_install() {
        Ok(dir) => update_log(format!(
            "update backup ready dir={} version=v{VERSION}",
            dir.display())),
        Err(e) => update_log(format!(
            "update backup FAILED: {e}; continuing without rollback \
             snapshot for this update")),
    }
    write_pending_toast(&info.tag, &info.changelog);
    let staged = StagedUpdate {
        tag: info.tag.clone(),
        fingerprint: info.fingerprint.clone(),
        size: info.size,
        digest: info.digest.clone(),
        installer,
        force,
    };
    write_staged(&staged)?;
    Ok(staged)
}

fn write_staged(staged: &StagedUpdate) -> Result<(), String> {
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    std::fs::write(marker("pending-update.txt"), &staged.fingerprint)
        .map_err(|e| e.to_string())?;
    std::fs::write(marker("staged-update.json"), serde_json::json!({
        "tag": staged.tag, "fingerprint": staged.fingerprint,
        "size": staged.size, "digest": staged.digest,
        "installer": staged.installer.to_string_lossy(),
        "force": staged.force,
    }).to_string()).map_err(|e| e.to_string())
}

pub fn clear_staged() {
    let _ = std::fs::remove_file(marker("staged-update.json"));
    let _ = std::fs::remove_file(marker("pending-update.txt"));
}

/// Decide what a persisted staged update means for the running
/// build. Pure; the file checks live in `load_staged`.
#[derive(Debug, PartialEq)]
pub enum StagedDecision {
    Apply,
    Clear(&'static str),
}

pub fn staged_decision(tag: &str, fingerprint: &str,
                       installed: &str, force: bool) -> StagedDecision {
    if is_newer(VERSION, tag) {
        // A newer build was installed by hand meanwhile.
        return StagedDecision::Clear("staged release is older than running build");
    }
    if !force && !installed.is_empty() && fingerprint == installed {
        return StagedDecision::Clear("staged fingerprint already installed");
    }
    StagedDecision::Apply
}

/// Load + re-verify a staged update (installer still present,
/// size/MZ/digest still good). Returns the staged update, or
/// None plus a log reason when a stale/invalid one was cleared.
pub fn load_staged() -> (Option<StagedUpdate>, Option<String>) {
    let text = read_marker("staged-update.json");
    if text.is_empty() { return (None, None); }
    let parsed = serde_json::from_str::<serde_json::Value>(&text).ok()
        .and_then(|v| Some(StagedUpdate {
            tag: v["tag"].as_str()?.to_string(),
            fingerprint: v["fingerprint"].as_str()?.to_string(),
            size: v["size"].as_u64().unwrap_or(0),
            digest: v["digest"].as_str().unwrap_or_default().to_string(),
            installer: PathBuf::from(v["installer"].as_str()?),
            force: v["force"].as_bool().unwrap_or(false),
        }));
    let Some(staged) = parsed else {
        clear_staged();
        return (None, Some("staged update record unreadable, cleared".into()));
    };
    if let StagedDecision::Clear(why) = staged_decision(
        &staged.tag, &staged.fingerprint,
        &read_marker("installed-update.txt"), staged.force) {
        clear_staged();
        return (None, Some(format!(
            "staged update {} cleared: {why}", staged.tag)));
    }
    match std::fs::read(&staged.installer) {
        Ok(bytes) => match verify_bytes(&bytes, staged.size, &staged.digest) {
            Ok(()) => (Some(staged), None),
            Err(e) => {
                clear_staged();
                (None, Some(format!(
                    "staged update {} failed re-verify ({e}), cleared; \
                     next check re-downloads", staged.tag)))
            }
        },
        Err(_) => {
            clear_staged();
            (None, Some(format!(
                "staged installer for {} missing, cleared; \
                 next check re-downloads", staged.tag)))
        }
    }
}

/// Spawn the --apply-update helper for a staged update.
/// Caller saves config, then exits; the helper waits for this
/// process, installs silently, and relaunches with
/// `relaunch_arg` ("--tray", or "--settings" when Settings was
/// open, so the restart restores the same surface).
pub fn launch_install(staged: &StagedUpdate, relaunch_arg: &str)
    -> Result<(), String> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let install_dir = exe.parent().ok_or("no install dir")?.to_path_buf();
        // No batch helper: a self-deleting .bat made cmd print
        // "The batch file cannot be found." and left a console
        // window open (field failure 2026-12-19). Instead copy
        // this exe to temp and relaunch it in --apply-update
        // mode; it waits for us, installs, relaunches.
        let cache = update_cache_dir();
        let _ = std::fs::create_dir_all(&cache);
        let helper = cache.join("PicketUpdateHelper.exe");
        std::fs::copy(&exe, &helper).map_err(|e| e.to_string())?;
        let mut cmd = std::process::Command::new(&helper);
        cmd.arg("--apply-update")
            .arg(std::process::id().to_string())
            .arg(&staged.installer).arg(&install_dir).arg(&exe)
            .arg(marker("pending-update.txt"))
            .arg(marker("installed-update.txt"))
            .arg(marker("staged-update.json"))
            .arg(relaunch_arg)
            .arg(backup_dir())
            .current_dir(&cache)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let child = cmd.spawn().map_err(|e| e.to_string())?;
        crate::spawnlog::log_spawn(Some(child.id()),
            &helper.to_string_lossy(),
            &["--apply-update", &std::process::id().to_string(),
              "<path>/installer", "<path>", "<path>/Picket.exe",
              relaunch_arg],
            "create_no_window", "update-helper-spawn", false);
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let _ = (staged, relaunch_arg);
        Err("silent install is Windows-only".into())
    }
}

fn parse_version(v: &str) -> Vec<u64> {
    v.trim_start_matches('v').split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().unwrap_or(0)).collect()
}

pub fn is_newer(tag: &str, current: &str) -> bool {
    parse_version(tag) > parse_version(current)
}

/// Version named by a fingerprint's asset name
/// ("Picket-Setup-v1.1.0.exe|size|updated|digest" -> "1.1.0").
fn fingerprint_version(fingerprint: &str) -> Option<String> {
    let name = fingerprint.split('|').next()?;
    let v = name.strip_prefix("Picket-Setup-v")?.strip_suffix(".exe")?;
    if v.is_empty() { None } else { Some(v.to_string()) }
}

/// True when the recorded installed fingerprint cannot describe the
/// running build (never recorded, or recorded for another version —
/// e.g. the update was installed by hand), so the current release
/// asset becomes the new baseline instead of a phantom "patch".
/// Same pattern as Utility Closet.
fn needs_baseline(current: &str, latest: &str, installed: &str) -> bool {
    parse_version(current) == parse_version(latest)
        && fingerprint_version(installed)
            .map(|v| parse_version(&v) != parse_version(current))
            .unwrap_or(true)
}


// ---- Rollback: backup snapshot + crash-on-first-launch ----

pub fn backup_dir() -> PathBuf {
    marker("update-backup")
}

/// Where downloaded installers and the update helper live:
/// %LOCALAPPDATA%\Picket\updates (real names, not Temp).
pub fn update_cache_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| crate::model::config_dir())
        .join("Picket").join("updates")
}

fn copy_dir_recursive(src: &std::path::Path, dst: &std::path::Path)
    -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let to = dst.join(entry.file_name());
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            copy_dir_recursive(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn backup_manifest() -> Option<serde_json::Value> {
    serde_json::from_str(
        &std::fs::read_to_string(backup_dir().join("manifest.json"))
            .ok()?).ok()
}

/// Snapshot the running install before an update replaces it.
/// Manifest written last: a snapshot interrupted mid-copy has
/// no manifest and is never trusted for rollback.
pub fn backup_current_install() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let instdir = exe.parent().ok_or("no install dir")?;
        let fingerprint = read_marker("installed-update.txt");
        if let Some(m) = backup_manifest() {
            if m["version"].as_str() == Some(VERSION)
                && m["fingerprint"].as_str() == Some(fingerprint.as_str())
                && backup_dir().join("Picket.exe").exists() {
                return Ok(backup_dir());
            }
        }
        let staging = marker("update-backup.new");
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
        std::fs::copy(&exe, staging.join("Picket.exe"))
            .map_err(|e| e.to_string())?;
        let window = instdir.join("window");
        if window.exists() {
            copy_dir_recursive(&window, &staging.join("window"))?;
        }
        let license = instdir.join("LICENSE");
        if license.exists() {
            let _ = std::fs::copy(&license, staging.join("LICENSE"));
        }
        std::fs::write(staging.join("manifest.json"),
            serde_json::json!({
                "version": VERSION, "fingerprint": fingerprint,
                "created_epoch": now_epoch(),
            }).to_string()).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(backup_dir());
        std::fs::rename(&staging, backup_dir())
            .map_err(|e| e.to_string())?;
        Ok(backup_dir())
    }
    #[cfg(not(windows))]
    { Ok(backup_dir()) }
}

fn backup_available_for(bad_fingerprint: &str) -> bool {
    backup_manifest()
        .map(|m| m["fingerprint"].as_str()
            .map(|fp| fp != bad_fingerprint).unwrap_or(false))
        .unwrap_or(false)
        && backup_dir().join("Picket.exe").exists()
}

/// Restore a backup snapshot over the install dir. Used by
/// the helper after a failed install and by crash rollback.
fn restore_backup(backup: &std::path::Path,
                  instdir: &std::path::Path) -> Result<(), String> {
    std::fs::copy(backup.join("Picket.exe"),
                  instdir.join("Picket.exe"))
        .map_err(|e| e.to_string())?;
    let window_src = backup.join("window");
    if window_src.exists() {
        let window_dst = instdir.join("window");
        let _ = std::fs::remove_dir_all(&window_dst);
        copy_dir_recursive(&window_src, &window_dst)?;
    }
    let license = backup.join("LICENSE");
    if license.exists() {
        let _ = std::fs::copy(&license, instdir.join("LICENSE"));
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
pub enum HealthAction {
    /// Already proven healthy on an earlier launch.
    Healthy,
    /// New build (or retry): prove healthy by staying up.
    Pending { attempts: u32 },
    /// Repeated launches died before proving healthy and a
    /// previous-version backup exists: roll back untouched.
    Rollback { attempts: u32 },
}

pub fn health_decision(same_build: bool, healthy: bool,
                       attempts: u32,
                       backup_available: bool) -> HealthAction {
    if same_build && healthy { return HealthAction::Healthy; }
    if same_build && attempts >= 3 && backup_available {
        return HealthAction::Rollback { attempts };
    }
    HealthAction::Pending { attempts }
}

fn write_health(attempts: u32, healthy: bool) {
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    let _ = std::fs::write(marker("update-health.json"),
        serde_json::json!({
            "version": VERSION,
            "fingerprint": read_marker("installed-update.txt"),
            "attempts": attempts, "healthy": healthy,
        }).to_string());
}

/// Call once per fresh opening, before any window spawns. A
/// build that keeps dying before `mark_healthy` (host stays
/// up 20s with windows spawned) rolls back on the 3rd launch.
pub fn health_on_launch() -> HealthAction {
    let fingerprint = read_marker("installed-update.txt");
    let existing: Option<serde_json::Value> =
        serde_json::from_str(&read_marker("update-health.json")).ok();
    let (same_build, healthy, prev_attempts) = match &existing {
        Some(v) => (
            v["version"].as_str() == Some(VERSION)
                && v["fingerprint"].as_str() == Some(fingerprint.as_str()),
            v["healthy"].as_bool().unwrap_or(false),
            v["attempts"].as_u64().unwrap_or(0) as u32,
        ),
        None => (false, false, 0),
    };
    let attempts = if same_build { prev_attempts + 1 } else { 1 };
    let action = health_decision(
        same_build, healthy, attempts,
        backup_available_for(&fingerprint));
    if action != HealthAction::Healthy
        && !matches!(action, HealthAction::Rollback { .. }) {
        write_health(attempts, false);
    }
    action
}

pub fn mark_healthy() {
    let attempts = serde_json::from_str::<serde_json::Value>(
        &read_marker("update-health.json")).ok()
        .and_then(|v| v["attempts"].as_u64()).unwrap_or(1) as u32;
    write_health(attempts, true);
}

/// Spawn the rollback helper; caller exits after Ok.
pub fn launch_rollback(relaunch_arg: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let install_dir = exe.parent().ok_or("no install dir")?.to_path_buf();
        let cache = update_cache_dir();
        let _ = std::fs::create_dir_all(&cache);
        let helper = cache.join("PicketUpdateHelper.exe");
        std::fs::copy(&exe, &helper).map_err(|e| e.to_string())?;
        let mut cmd = std::process::Command::new(&helper);
        cmd.arg("--apply-rollback")
            .arg(std::process::id().to_string())
            .arg(backup_dir()).arg(&install_dir).arg(&exe)
            .arg(crate::model::config_dir())
            .arg(relaunch_arg)
            .current_dir(&cache)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let child = cmd.spawn().map_err(|e| e.to_string())?;
        crate::spawnlog::log_spawn(Some(child.id()),
            &helper.to_string_lossy(),
            &["--apply-rollback", &std::process::id().to_string(),
              "<path>", "<path>", "<path>/Picket.exe", relaunch_arg],
            "create_no_window", "update-rollback-helper-spawn", false);
        return Ok(());
    }
    #[cfg(not(windows))]
    {
        let _ = relaunch_arg;
        Err("rollback is Windows-only".into())
    }
}

fn helper_log(config_dir: &std::path::Path, line: String) {
    use std::io::Write;
    let path = config_dir.join("diagnostics.log");
    crate::rotate_diag_log(&path);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true).append(true).open(path) {
        let ts = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.6f");
        let _ = writeln!(f, "{ts} host {}", crate::crash::sanitize(&line));
    }
}

fn wait_for_pid(pid: &str) -> bool {
    if let Ok(pid) = pid.parse::<u32>() {
        for _ in 0..120 {
            if !process_alive(pid) { return true; }
            std::thread::sleep(Duration::from_millis(500));
        }
        return false;
    }
    true
}

fn spawn_relaunch(exe: &str, relaunch: &str,
                  config_dir: &std::path::Path) {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(relaunch);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    match cmd.spawn() {
        Ok(child) => {
            crate::spawnlog::log_spawn(Some(child.id()), exe,
                &[relaunch], "create_no_window",
                "update-helper-relaunch", false);
            helper_log(config_dir,
                format!("update relaunch spawned pid={} arg={relaunch}",
                    child.id()));
        }
        Err(e) => helper_log(config_dir,
            format!("update relaunch FAILED: {e}")),
    }
}

/// --apply-rollback <pid> <backupdir> <instdir> <exe>
/// <configdir> <relaunch-arg>
/// Restores the previous version after crash-on-first-launch,
/// records the bad fingerprint so it is never auto-installed
/// again, and relaunches. Returns true if handled.
pub fn apply_rollback_mode() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|a| a.as_str()) != Some("--apply-rollback") {
        return false;
    }
    let (Some(pid), Some(backup), Some(instdir), Some(exe),
         Some(configdir), Some(relaunch)) =
        (args.get(2), args.get(3), args.get(4), args.get(5),
         args.get(6), args.get(7)) else { return true };
    let config = PathBuf::from(configdir);
    helper_log(&config, format!(
        "helper start app=Picket pid={} parent_pid={pid} \
         exe=PicketUpdateHelper.exe args=[--apply-rollback] \
         flags=create_no_window trigger=update-rollback-helper",
        std::process::id()));
    if !wait_for_pid(pid) {
        helper_log(&config,
            "update rollback aborted: host still running after 60s".into());
        return true;
    }
    std::thread::sleep(Duration::from_secs(1));
    let manifest: Option<serde_json::Value> = std::fs::read_to_string(
        PathBuf::from(backup).join("manifest.json")).ok()
        .and_then(|t| serde_json::from_str(&t).ok());
    let bad = std::fs::read_to_string(
        config.join("installed-update.txt"))
        .unwrap_or_default().trim().to_string();
    match restore_backup(&PathBuf::from(backup),
                         &PathBuf::from(instdir)) {
        Ok(()) => {
            if let Some(fp) = manifest.as_ref()
                .and_then(|m| m["fingerprint"].as_str()) {
                let _ = std::fs::write(
                    config.join("installed-update.txt"), fp);
            }
            if !bad.is_empty() {
                let _ = std::fs::write(
                    config.join("rolled-back.txt"), &bad);
            }
            for name in ["staged-update.json", "pending-update.txt",
                         "update-health.json", "pending-toast.json"] {
                let _ = std::fs::remove_file(config.join(name));
            }
            helper_log(&config, format!(
                "update ROLLBACK ok restored_version={} bad_fingerprint={} \
                 (suppressed until a newer build); relaunch={relaunch}",
                manifest.as_ref()
                    .and_then(|m| m["version"].as_str())
                    .unwrap_or("?"),
                bad.chars().take(60).collect::<String>()));
        }
        Err(e) => helper_log(&config, format!(
            "update ROLLBACK FAILED: {e}; relaunching as-is")),
    }
    spawn_relaunch(exe, relaunch, &config);
    helper_log(&config, format!(
        "helper exit app=Picket pid={} mode=rollback",
        std::process::id()));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fingerprint_short_names_asset_and_digest() {
        assert_eq!(
            fingerprint_short(
                "Picket-Setup-v1.3.0.exe|123|2026-12-27T00:00:00Z|sha256:abcdef0123456789"),
            "Picket-Setup-v1.3.0.exe@2026-12-27T00:00:00Z digest=abcdef012345");
        assert_eq!(fingerprint_short(""), "none recorded");
    }

    #[test]
    fn pre_update_disk_and_clock_skew() {
        assert_eq!(update_disk_needed_bytes(0), 128 * 1024 * 1024);
        assert_eq!(update_disk_needed_bytes(10_000_000),
            30_000_000 + 128 * 1024 * 1024);
        assert!(!disk_space_sufficient(None, 1));
        assert!(disk_space_sufficient(Some(100), 100));
        assert!(!disk_space_sufficient(Some(99), 100));
        // Wed, 30 Dec 2026 12:00:00 GMT = epoch below.
        let server = chrono::DateTime::parse_from_rfc2822(
            "Wed, 30 Dec 2026 12:00:00 GMT").unwrap().timestamp();
        assert_eq!(clock_skew_secs(
            "Wed, 30 Dec 2026 12:00:00 GMT", server), Some(0));
        assert_eq!(clock_skew_secs(
            "Wed, 30 Dec 2026 12:00:00 GMT", server + 301),
            Some(301));
        assert!(!clock_skew_warns(Some(300)));
        assert!(clock_skew_warns(Some(301)));
        assert!(clock_skew_warns(Some(-301)));
        assert!(!clock_skew_warns(None));
        assert_eq!(clock_skew_secs("not a date", server), None);
        let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n                  /dev/disk1 1000000 400000 600000 40% /\n";
        assert_eq!(parse_df_available_kb(df), Some(600000));
        assert_eq!(parse_df_available_kb(""), None);
    }

    #[test]
    fn version_compare() {
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(is_newer("v0.1.1", "0.1.0"));
        assert!(!is_newer("v0.1.0", "0.2.0"));
        // Downgrade guard used by the reinstall handler.
        assert!(is_newer("1.1.0", "v1.0.0"));
        assert!(!is_newer("1.1.0", "v1.1.0"));
    }

    #[test]
    fn baseline_rules() {
        // No record yet, junk record, or a record from another
        // version (hand-installed update): baseline, no phantom
        // patch offer.
        assert!(needs_baseline("1.1.0", "v1.1.0", ""));
        assert!(needs_baseline("1.1.0", "v1.1.0", "junk"));
        assert!(needs_baseline("1.1.0", "v1.1.0",
            "Picket-Setup-v1.0.0.exe|1|t|sha256:a"));
        // Same-version record: a changed fingerprint is a real
        // patch, not a baseline reset.
        assert!(!needs_baseline("1.1.0", "v1.1.0",
            "Picket-Setup-v1.1.0.exe|1|t|sha256:a"));
        // A newer (or older) latest release is never baselined.
        assert!(!needs_baseline("1.1.0", "v1.2.0", ""));
        assert!(!needs_baseline("1.1.0", "v1.0.0", ""));
        assert_eq!(
            fingerprint_version("Picket-Setup-v1.1.0.exe|1|t|sha256:a")
                .as_deref(),
            Some("1.1.0"));
        assert_eq!(fingerprint_version("Other.exe|1|t|sha256:a"), None);
    }

    #[test]
    fn scheduling_periodic_jitter_and_backoff() {
        // Success: 5 min, jitter clamped to ±1min — a patch
        // lands in the tray without Settings being opened.
        assert_eq!(next_check_delay(0, None, 0).as_secs(), 300);
        assert_eq!(next_check_delay(0, None, 60).as_secs(), 360);
        assert_eq!(next_check_delay(0, None, -60).as_secs(), 240);
        assert_eq!(next_check_delay(0, None, 99999).as_secs(), 360);
        // Failures: 5m, 15m, 30m, then hourly cap.
        assert_eq!(next_check_delay(1, None, 0).as_secs(), 300);
        assert_eq!(next_check_delay(2, None, 0).as_secs(), 900);
        assert_eq!(next_check_delay(3, None, 0).as_secs(), 1800);
        assert_eq!(next_check_delay(4, None, 0).as_secs(), 3600);
        assert_eq!(next_check_delay(99, None, 0).as_secs(), 3600);
        // Rate limit: retry-after wins, clamped [60s, 6h], and
        // never shorter than the backoff ladder.
        assert_eq!(next_check_delay(1,
            Some(Duration::from_secs(1200)), 0).as_secs(), 1200);
        assert_eq!(next_check_delay(1,
            Some(Duration::from_secs(10)), 0).as_secs(), 300);
        assert_eq!(next_check_delay(1,
            Some(Duration::from_secs(999999)), 0).as_secs(), 6 * 3600);
        assert!(jitter_secs().abs() <= 60);
    }

    #[test]
    fn restart_deferral() {
        assert_eq!(restart_blocker(false, false, false, false), None);
        assert_eq!(restart_blocker(true, false, false, false),
                   Some("fullscreen app"));
        assert_eq!(restart_blocker(false, true, false, false),
                   Some("mouse button held (drag)"));
        assert_eq!(restart_blocker(false, false, true, false),
                   Some("menu open"));
        assert_eq!(restart_blocker(false, false, false, true),
                   Some("capture in progress"));
        // Fullscreen outranks the rest for the log line.
        assert_eq!(restart_blocker(true, true, true, true),
                   Some("fullscreen app"));
    }

    #[test]
    fn health_and_rollback_decision() {
        assert_eq!(health_decision(true, true, 5, true),
                   HealthAction::Healthy);
        assert_eq!(health_decision(false, false, 1, true),
                   HealthAction::Pending { attempts: 1 });
        assert_eq!(health_decision(true, false, 2, true),
                   HealthAction::Pending { attempts: 2 });
        assert_eq!(health_decision(true, false, 3, true),
                   HealthAction::Rollback { attempts: 3 });
        // No backup: never roll back into nothing.
        assert_eq!(health_decision(true, false, 9, false),
                   HealthAction::Pending { attempts: 9 });
    }

    #[test]
    fn changelog_and_toast_once_rules() {
        let body = "- **v1.2.0** - automatic updates.\n\
                    - Quiet restart during shifts.\n\nMore text.";
        let summary = changelog_summary(body);
        assert!(summary.starts_with("v1.2.0 - automatic updates."));
        assert!(!summary.contains("**"));
        assert!(changelog_summary(&"x ".repeat(500)).chars().count() <= 420);
        // Toast only for the running build, only once healthy.
        assert!(toast_should_show(&format!("v{VERSION}"), true));
        assert!(!toast_should_show(&format!("v{VERSION}"), false));
        assert!(!toast_should_show("v9.9.9", true));
    }

    #[test]
    fn backup_restore_round_trip() {
        let root = std::env::temp_dir()
            .join(format!("picket-backup-test-{}", std::process::id()));
        let backup = root.join("backup");
        let inst = root.join("inst");
        std::fs::create_dir_all(backup.join("window/data")).unwrap();
        std::fs::create_dir_all(inst.join("window")).unwrap();
        std::fs::write(backup.join("Picket.exe"), b"MZ-old").unwrap();
        std::fs::write(backup.join("window/picket_window.exe"),
                       b"MZ-win-old").unwrap();
        std::fs::write(backup.join("window/data/app.so"), b"old").unwrap();
        std::fs::write(inst.join("Picket.exe"), b"MZ-broken").unwrap();
        std::fs::write(inst.join("window/stale.dll"), b"stale").unwrap();
        restore_backup(&backup, &inst).unwrap();
        assert_eq!(std::fs::read(inst.join("Picket.exe")).unwrap(),
                   b"MZ-old");
        assert_eq!(std::fs::read(
            inst.join("window/picket_window.exe")).unwrap(),
            b"MZ-win-old");
        assert!(inst.join("window/data/app.so").exists());
        // Stale files from the broken build are gone.
        assert!(!inst.join("window/stale.dll").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn staged_decisions() {
        let fp = "Picket-Setup-v1.2.0.exe|10|t|sha256:a";
        // Newer release staged: apply.
        assert_eq!(staged_decision("v9.9.9", fp, "old", false),
                   StagedDecision::Apply);
        // Same-version patch (fingerprint moved): apply. This
        // is the untouched-patch path after v1.2.0.
        assert_eq!(staged_decision(
            &format!("v{VERSION}"), fp, "different", false),
            StagedDecision::Apply);
        // Already installed (helper promoted, staged record
        // left behind): clear, never loop.
        assert!(matches!(staged_decision(
            &format!("v{VERSION}"), fp, fp, false),
            StagedDecision::Clear(_)));
        // Hand-pressed reinstall of the same build: apply once.
        assert_eq!(staged_decision(
            &format!("v{VERSION}"), fp, fp, true),
            StagedDecision::Apply);
        // Older than the running build: never downgrade.
        assert!(matches!(staged_decision("v0.0.1", fp, "", true),
            StagedDecision::Clear(_)));
    }

    #[test]
    fn launching_reality_deferral() {
        let now = 1_800_000_000i64;
        let make = |gen_age: i64, cat_age: i64,
                    stale: serde_json::Value, state: &str,
                    installed: &str, latest: &str| {
            serde_json::json!({
                "generated_at": now - gen_age,
                "catalog": {
                    "last_success_at": now - cat_age,
                    "stale_reason": stale,
                },
                "apps": [{
                    "id": "picket", "label": "Picket",
                    "installed_version": installed,
                    "latest_version": latest,
                    "update_state": state,
                }],
            })
        };
        let ok = |v: &serde_json::Value| {
            lr_deferral(v, now, "1.3.0")
        };
        // Fresh + current defers, with ages for the log line.
        let d = ok(&make(60, 120, serde_json::Value::Null,
                         "current", "1.3.0", "v1.3.0")).unwrap();
        assert_eq!((d.state_age_secs, d.catalog_age_secs), (60, 120));
        // Fresh + owed defers (newer, and same-version patch).
        assert!(ok(&make(60, 120, serde_json::Value::Null,
                         "owed", "1.3.0", "1.4.0")).is_some());
        assert!(ok(&make(60, 120, serde_json::Value::Null,
                         "update-owed", "v1.3.0", "1.3.0")).is_some());
        // Freshness bounds: state ~20 min, catalog ~30 min.
        assert!(ok(&make(1200, 1800, serde_json::Value::Null,
                         "current", "1.3.0", "1.3.0")).is_some());
        assert!(ok(&make(1201, 120, serde_json::Value::Null,
                         "current", "1.3.0", "1.3.0")).is_none());
        assert!(ok(&make(60, 1801, serde_json::Value::Null,
                         "current", "1.3.0", "1.3.0")).is_none());
        // A stale reason, an unknown state, another install,
        // or "current" contradicted by a newer latest all
        // fall back to the standalone check.
        assert!(ok(&make(60, 120, "rate limited".into(),
                         "current", "1.3.0", "1.3.0")).is_none());
        assert!(ok(&make(60, 120, "".into(),
                         "current", "1.3.0", "1.3.0")).is_some());
        for state in ["checking", "error", "unknown", "stale"] {
            assert!(ok(&make(60, 120, serde_json::Value::Null,
                             state, "1.3.0", "1.3.0")).is_none(),
                    "{state}");
        }
        assert!(ok(&make(60, 120, serde_json::Value::Null,
                         "current", "1.2.0", "1.3.0")).is_none());
        assert!(ok(&make(60, 120, serde_json::Value::Null,
                         "current", "1.3.0", "1.4.0")).is_none());
        assert!(ok(&make(60, 120, serde_json::Value::Null,
                         "owed", "1.3.0", "1.2.0")).is_none());
        // No Picket entry, empty/garbage state: standalone.
        assert!(ok(&serde_json::json!({})).is_none());
        let mut other = make(60, 120, serde_json::Value::Null,
                             "current", "1.3.0", "1.3.0");
        other["apps"][0]["id"] = "homestead".into();
        other["apps"][0]["label"] = "Homestead".into();
        assert!(ok(&other).is_none());
        // Timestamp forms: RFC 3339 and epoch milliseconds.
        let mut rfc = make(60, 120, serde_json::Value::Null,
                           "current", "1.3.0", "1.3.0");
        rfc["generated_at"] = chrono::DateTime::from_timestamp(
            now - 60, 0).unwrap().to_rfc3339().into();
        rfc["catalog"]["last_success_at"] =
            ((now - 120) * 1000).into();
        assert!(ok(&rfc).is_some());
        // Well into the future is not trusted; small skew is.
        assert!(ok(&make(-301, 120, serde_json::Value::Null,
                         "current", "1.3.0", "1.3.0")).is_none());
        assert!(ok(&make(-60, 120, serde_json::Value::Null,
                         "current", "1.3.0", "1.3.0")).is_some());
        // Paths: env folder/file is exclusive, even with the
        // defaults available.
        let app_support = || Some(PathBuf::from("AppSupport"));
        let docs = || Some(PathBuf::from("Docs"));
        let docs_state = PathBuf::from("Docs")
            .join("Launching Reality").join("state.json");
        let support_state = PathBuf::from("AppSupport")
            .join("Launching Reality").join("state.json");
        assert_eq!(
            lr_state_candidates_from(
                Some("D:\\LR"), app_support(), docs()),
            vec![PathBuf::from("D:\\LR").join("state.json")]);
        assert_eq!(
            lr_state_candidates_from(
                Some("D:\\LR\\state.json"), app_support(), docs()),
            vec![PathBuf::from("D:\\LR\\state.json")]);
        // Windows (no Application Support candidate): the
        // Documents path alone, unchanged.
        assert_eq!(
            lr_state_candidates_from(Some("  "), None, docs()),
            vec![docs_state.clone()]);
        // macOS: Application Support first, Documents fallback.
        assert_eq!(
            lr_state_candidates_from(None, app_support(), docs()),
            vec![support_state.clone(), docs_state.clone()]);
        assert_eq!(
            lr_state_candidates_from(None, app_support(), None),
            vec![support_state.clone()]);
        assert!(lr_state_candidates_from(None, None, None)
            .is_empty());
        // First existing wins and short-circuits: with the new
        // file present the Documents fallback is never checked.
        let checked = std::cell::RefCell::new(Vec::new());
        let picked = lr_first_existing(
            vec![support_state.clone(), docs_state.clone()],
            |p| {
                checked.borrow_mut().push(p.to_path_buf());
                p == support_state.as_path()
            });
        assert_eq!(picked, Some(support_state.clone()));
        assert_eq!(*checked.borrow(), vec![support_state.clone()]);
        // New file missing: Documents fallback; both missing:
        // standalone check.
        assert_eq!(
            lr_first_existing(
                vec![support_state.clone(), docs_state.clone()],
                |p| p == docs_state.as_path()),
            Some(docs_state));
        assert_eq!(
            lr_first_existing(vec![support_state], |_| false),
            None);
        // Deferral re-look: 5 min + up to ~5 min spread.
        assert_eq!(lr_defer_delay_secs(0), 300);
        assert_eq!(lr_defer_delay_secs(300), 600);
        assert_eq!(lr_defer_delay_secs(301), 300);
    }

    #[test]
    fn verify_download() {
        let good = b"MZ....".to_vec();
        let digest = format!("sha256:{}", sha256_hex(&good));
        assert!(verify_bytes(&good, 6, &digest).is_ok());
        // Fail-closed: missing size or digest never installs.
        assert!(verify_bytes(&good, 0, &digest).is_err());
        assert!(verify_bytes(&good, 6, "").is_err());
        assert!(verify_bytes(&good, 6, "sha256:short").is_err());
        assert!(verify_bytes(&good, 7, &digest).is_err());
        assert!(verify_bytes(b"PK....", 6, &digest).is_err());
        assert!(verify_bytes(&good, 6,
            "sha256:0000000000000000000000000000000000000000000000000000000000000000")
            .is_err());
    }
}

/// --apply-update <pid> <installer> <instdir> <exe> <pending>
/// <marker> [staged] [relaunch-arg]
/// Runs from a temp copy of the exe. Returns true if handled.
pub fn apply_update_mode() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|a| a.as_str()) != Some("--apply-update") {
        return false;
    }
    let (Some(pid), Some(installer), Some(instdir), Some(exe),
         Some(pending), Some(marker)) =
        (args.get(2), args.get(3), args.get(4), args.get(5),
         args.get(6), args.get(7)) else { return true };
    let staged = args.get(8);
    let relaunch = args.get(9).map(|s| s.as_str()).unwrap_or("--tray");
    let backup = args.get(10);
    // Helper log lives beside the markers (config dir) so the
    // install result is recorded even though this process is a
    // temp copy with no config loaded.
    let log = |line: String| {
        use std::io::Write;
        if let Some(dir) = PathBuf::from(marker).parent() {
            let path = dir.join("diagnostics.log");
            crate::rotate_diag_log(&path);
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true).append(true).open(path) {
                let ts = chrono::Local::now()
                    .format("%Y-%m-%dT%H:%M:%S%.6f");
                let _ = writeln!(f, "{ts} host {}", crate::crash::sanitize(&line));
            }
        }
    };
    log(format!(
        "helper start app=Picket pid={} parent_pid={pid} \
         exe=PicketUpdateHelper.exe args=[--apply-update] \
         flags=create_no_window trigger=update-helper",
        std::process::id()));
    // Wait for the old host to exit (max 60s). Its shutdown
    // kills the picket/settings window processes first, so the
    // install folder is unlocked when we get here.
    let mut host_gone = true;
    if let Ok(pid) = pid.parse::<u32>() {
        host_gone = false;
        for _ in 0..120 {
            if !process_alive(pid) { host_gone = true; break; }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    if !host_gone {
        // Never overwrite a running exe. Keep the staged
        // record: it applies on next launch instead.
        log("update install aborted: old host still running after 60s; \
             staged update kept for next launch".into());
        return true;
    }
    std::thread::sleep(Duration::from_secs(1));
    let ok = {
        let mut cmd = std::process::Command::new(installer);
        cmd.arg("/S").arg(format!("/D={instdir}"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        match cmd.spawn() {
            Ok(mut child) => {
                crate::spawnlog::log_spawn(Some(child.id()), installer,
                    &["/S", "/D=<path>"], "create_no_window",
                    "update-helper-installer", false);
                // Heartbeat while it runs: a hang shows as
                // heartbeats with no exit line, naming the pid.
                let started = std::time::Instant::now();
                let mut last_beat = started;
                loop {
                    match child.try_wait() {
                        Ok(Some(st)) => {
                            log(format!(
                                "installer exit code={:?} pid={}",
                                st.code(), child.id()));
                            break st.success();
                        }
                        Ok(None) => {
                            if last_beat.elapsed().as_secs() >= 15 {
                                last_beat = std::time::Instant::now();
                                log(format!(
                                    "heartbeat installer pid={} elapsed_s={}",
                                    child.id(),
                                    started.elapsed().as_secs()));
                            }
                            std::thread::sleep(
                                Duration::from_millis(200));
                        }
                        Err(e) => {
                            log(format!("installer wait FAILED: {e}"));
                            break false;
                        }
                    }
                }
            }
            Err(e) => {
                log(format!("installer spawn FAILED: {e}"));
                false
            }
        }
    };
    if ok {
        let _ = std::fs::rename(pending, marker);
        let _ = std::fs::remove_file(installer);
        if let Some(s) = staged { let _ = std::fs::remove_file(s); }
        log(format!(
            "update install ok installer={installer} relaunch={relaunch}"));
    } else {
        // Clear pending+staged so the relaunched host does not
        // loop on a broken installer; its next check (backoff
        // ladder) re-downloads and retries untouched.
        let _ = std::fs::remove_file(pending);
        if let Some(s) = staged { let _ = std::fs::remove_file(s); }
        let _ = std::fs::remove_file(installer);
        // A failed NSIS run may have half-overwritten the
        // install: restore the pre-update snapshot so the
        // relaunched build is the intact previous version.
        let mut restored = false;
        if let Some(backup) = backup {
            let backup_path = PathBuf::from(backup);
            if backup_path.join("manifest.json").exists() {
                match restore_backup(&backup_path,
                                     &PathBuf::from(instdir)) {
                    Ok(()) => {
                        restored = true;
                        if let Ok(text) = std::fs::read_to_string(
                            backup_path.join("manifest.json")) {
                            if let Ok(m) = serde_json::from_str::<
                                serde_json::Value>(&text) {
                                if let Some(fp) =
                                    m["fingerprint"].as_str() {
                                    let _ = std::fs::write(marker, fp);
                                }
                            }
                        }
                    }
                    Err(e) => log(format!(
                        "update rollback-after-failed-install FAILED: {e}")),
                }
            }
        }
        let _ = crate::crash::export_diagnostics(
            "update-failure", true);
        log(format!(
            "update install FAILED installer={installer}; staged cleared, \
             backup_restored={restored}, relaunching previous build, \
             next check will retry"));
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(relaunch);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    match cmd.spawn() {
        Ok(child) => {
            crate::spawnlog::log_spawn(Some(child.id()), exe,
                &[relaunch], "create_no_window",
                "update-helper-relaunch", false);
            log(format!("update relaunch spawned pid={} arg={relaunch}",
                child.id()));
        }
        Err(e) => log(format!("update relaunch FAILED: {e}")),
    }
    log(format!("helper exit app=Picket pid={} mode=update ok={ok}",
        std::process::id()));
    true
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => {
                let mut code = 0u32;
                let alive = GetExitCodeProcess(h, &mut code).is_ok()
                    && code == 259; // STILL_ACTIVE
                let _ = CloseHandle(h);
                alive
            }
            Err(_) => false,
        }
    }
}
#[cfg(not(windows))]
fn process_alive(_pid: u32) -> bool { false }
