//! Fully automatic updates. Checked on fresh opening, hourly
//! (jittered) while running, and brought forward on wake/unlock;
//! failures back off and GitHub rate limits are honoured (ETag
//! conditional requests, Retry-After / X-RateLimit-Reset). A
//! newer release — or a same-version patched asset, detected by
//! fingerprint (name|size|updated_at|digest) — is downloaded in
//! the background, verified by size + MZ + SHA-256 when GitHub
//! provides a digest, and staged. The host then restarts itself
//! at the next safe moment (never mid-fullscreen-game or
//! mid-drag; a staged update also applies on next launch): a
//! helper copy of this exe waits for this process to exit, runs
//! the per-user NSIS installer silently (/S, no UAC) into the
//! current install folder, promotes the pending marker, and
//! relaunches. No button press anywhere in the loop; the manual
//! Check / Reinstall buttons in About remain as extras.
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/shawnrodis/Picket/releases/latest";

/// Steady-state check cadence: hourly, jittered ±10 minutes so
/// a fleet of installs (main PC + server) does not hit GitHub
/// in lockstep. Same in server mode — no special handling.
pub const CHECK_INTERVAL_SECS: u64 = 3600;
const CHECK_JITTER_SECS: i64 = 600;
/// Failure backoff ladder (network down, GitHub error): quick
/// first retry so a network return is picked up, then hourly.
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
    /// Asset upload time (epoch): the rollout clock starts
    /// when the build was published, so a main PC that first
    /// checks hours later does not wait a second hour.
    pub asset_updated_epoch: i64,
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
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true).append(true).open(path) {
        let ts = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.6f");
        let _ = writeln!(f, "{ts} host {line}");
    }
}

/// Delay until the next automatic check. Success: hourly ±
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

/// Why a staged restart must wait, if it must. Fullscreen game
/// and an active drag are the destructive interruptions; a
/// native menu or capture-all in flight would lose state too.
/// Locked/disconnected (headless server) is NOT a blocker: the
/// update installs and relaunches behind the lock, pickets
/// restore together on unlock.
pub fn restart_blocker(fullscreen: bool, shift: bool, mouse_down: bool,
                       menu_open: bool, capture: bool) -> Option<&'static str> {
    if fullscreen { Some("fullscreen app") }
    else if shift { Some("TriMedx shift (Tue-Sat 12:30-21:00 ET)") }
    else if mouse_down { Some("mouse button held (drag)") }
    else if menu_open { Some("menu open") }
    else if capture { Some("capture in progress") }
    else { None }
}

/// Quiet-restart window: Shawn's TriMedx shift, Tue-Sat
/// 12:30-21:00 America/New_York. Downloads still happen; only
/// the restart waits for the next idle moment. US DST rules
/// computed directly (2nd Sunday of March 07:00 UTC to 1st
/// Sunday of November 06:00 UTC), no tz database needed.
pub fn in_trimedx_shift_utc(epoch_secs: i64) -> bool {
    use chrono::{Datelike, TimeZone, Timelike, Weekday};
    let Some(utc) = chrono::Utc.timestamp_opt(epoch_secs, 0).single()
    else { return false };
    let year = utc.year();
    let nth_sunday = |month: u32, n: u32| -> u32 {
        // Day-of-month of the n-th Sunday.
        let first = chrono::NaiveDate::from_ymd_opt(year, month, 1)
            .unwrap();
        let offset = (7 - first.weekday().num_days_from_sunday()) % 7;
        1 + offset + 7 * (n - 1)
    };
    let dst_start = chrono::Utc.with_ymd_and_hms(
        year, 3, nth_sunday(3, 2), 7, 0, 0).unwrap().timestamp();
    let dst_end = chrono::Utc.with_ymd_and_hms(
        year, 11, nth_sunday(11, 1), 6, 0, 0).unwrap().timestamp();
    let offset_hours = if epoch_secs >= dst_start
        && epoch_secs < dst_end { -4 } else { -5 };
    let et = utc + chrono::Duration::hours(offset_hours);
    matches!(et.weekday(),
        Weekday::Tue | Weekday::Wed | Weekday::Thu
        | Weekday::Fri | Weekday::Sat)
        && (et.hour() * 60 + et.minute()) >= 12 * 60 + 30
        && (et.hour() * 60 + et.minute()) < 21 * 60
}

pub fn in_trimedx_shift_now() -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64).unwrap_or(0);
    in_trimedx_shift_utc(now)
}

/// Machine role for staged rollout: the server takes a build
/// first, the main PC about an hour later, so a bad build
/// never lands on both at once. Detected, never a toggle:
/// Server mode on, a hostname containing "SERVER"
/// (SERVER-SHAWNR), or a machine-role.txt in the config dir
/// containing "server"/"main" as an explicit override.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Role { Server, Main }

impl Role {
    pub fn label(&self) -> &'static str {
        match self { Role::Server => "server", Role::Main => "main" }
    }
}

pub fn role_from(server_mode: bool, hostname: &str,
                 marker: &str) -> Role {
    match marker.trim().to_lowercase().as_str() {
        "server" => return Role::Server,
        "main" => return Role::Main,
        _ => {}
    }
    if server_mode
        || hostname.to_uppercase().contains("SERVER") {
        Role::Server
    } else {
        Role::Main
    }
}

pub fn detect_role(server_mode: bool) -> Role {
    let hostname = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    role_from(server_mode, &hostname, &read_marker("machine-role.txt"))
}

/// Seconds the main PC still waits before downloading a build
/// first seen at `first_seen_epoch`. Server: never waits.
/// Hand-pressed update/reinstall bypasses staging entirely.
pub fn rollout_wait_secs(role: Role, first_seen_epoch: i64,
                         now_epoch: i64, manual: bool) -> u64 {
    if manual || role == Role::Server { return 0; }
    let ready = first_seen_epoch + 3600;
    (ready - now_epoch).max(0) as u64
}

/// Record (or recall) when this fingerprint was first offered
/// here. A superseding patch resets the clock.
pub fn rollout_first_seen(fingerprint: &str,
                          asset_updated_epoch: i64) -> i64 {
    let now = now_epoch();
    // Clock starts at publication or first sight, whichever
    // is earlier: the server has had its head start either way.
    let effective = if asset_updated_epoch > 0 {
        asset_updated_epoch.min(now)
    } else { now };
    let text = read_marker("update-rollout.json");
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
        if v["fingerprint"].as_str() == Some(fingerprint) {
            if let Some(t) = v["first_seen"].as_i64() {
                return t.min(effective);
            }
        }
    }
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    let _ = std::fs::write(marker("update-rollout.json"),
        serde_json::json!({
            "fingerprint": fingerprint, "first_seen": effective,
        }).to_string());
    effective
}

pub fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Fleet status line: version + role + last check/result,
/// persisted for the log/About and greppable across machines.
pub fn write_status(role: Role, last_result: &str, tag: &str,
                    next_check_in_secs: u64) {
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    let _ = std::fs::write(marker("update-status.json"),
        serde_json::json!({
            "version": VERSION, "role": role.label(),
            "last_check_epoch": now_epoch(),
            "last_result": last_result, "tag": tag,
            "next_check_in_secs": next_check_in_secs,
        }).to_string());
}

pub fn status_line() -> String {
    let text = read_marker("update-status.json");
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
        return format!(
            "fleet status version=v{} role={} last_result={} tag={} \
             last_check_epoch={}",
            v["version"].as_str().unwrap_or(VERSION),
            v["role"].as_str().unwrap_or("?"),
            v["last_result"].as_str().unwrap_or("?"),
            v["tag"].as_str().unwrap_or("?"),
            v["last_check_epoch"].as_i64().unwrap_or(0));
    }
    format!("fleet status version=v{VERSION} role=? last_result=never-checked")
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
    etag: String,
    tag: String,
    installer_url: String,
    size: u64,
    fingerprint: String,
    digest: String,
    changelog: String,
    asset_updated_epoch: i64,
}

fn read_cache() -> Option<CachedRelease> {
    let v: serde_json::Value =
        serde_json::from_str(&read_marker("update-check-cache.json")).ok()?;
    Some(CachedRelease {
        etag: v["etag"].as_str()?.to_string(),
        tag: v["tag"].as_str()?.to_string(),
        installer_url: v["installer_url"].as_str()?.to_string(),
        size: v["size"].as_u64().unwrap_or(0),
        fingerprint: v["fingerprint"].as_str()?.to_string(),
        digest: v["digest"].as_str().unwrap_or_default().to_string(),
        changelog: v["changelog"].as_str().unwrap_or_default().to_string(),
        asset_updated_epoch: v["asset_updated_epoch"].as_i64().unwrap_or(0),
    })
}

fn write_cache(c: &CachedRelease) {
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    let _ = std::fs::write(marker("update-check-cache.json"),
        serde_json::json!({
            "etag": c.etag, "tag": c.tag,
            "installer_url": c.installer_url, "size": c.size,
            "fingerprint": c.fingerprint, "digest": c.digest,
            "changelog": c.changelog,
            "asset_updated_epoch": c.asset_updated_epoch,
        }).to_string());
}

/// Offer decision for one release asset against the installed
/// fingerprint marker. Pure apart from the baseline write.
fn evaluate(tag: &str, installer_url: String, size: u64,
            fingerprint: String, digest: String,
            changelog: String, asset_updated_epoch: i64) -> UpdateInfo {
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
        asset_updated_epoch,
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
    let status = resp.status();
    if status.as_u16() == 304 {
        // Unchanged release; a 304 does not count against the
        // GitHub rate limit. Re-evaluate the cached asset so a
        // pending patch offer survives.
        return match cache {
            Some(c) => CheckOutcome::Info {
                info: evaluate(&c.tag, c.installer_url, c.size,
                               c.fingerprint, c.digest, c.changelog,
                               c.asset_updated_epoch),
                not_modified: true,
            },
            None => fail("HTTP 304 without cache".into(), None),
        };
    }
    if status.as_u16() == 403 || status.as_u16() == 429 {
        let ra = retry_after(resp.headers());
        return fail(format!("GitHub rate limit (HTTP {})", status.as_u16()), ra);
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
    let asset_updated_epoch = chrono::DateTime::parse_from_rfc3339(updated)
        .map(|t| t.timestamp()).unwrap_or(0);
    write_cache(&CachedRelease {
        etag, tag: tag.clone(), installer_url: url.clone(),
        size, fingerprint: fingerprint.clone(), digest: digest.clone(),
        changelog: changelog.clone(),
        asset_updated_epoch,
    });
    CheckOutcome::Info {
        info: evaluate(&tag, url, size, fingerprint, digest, changelog,
                       asset_updated_epoch),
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

fn verify_bytes(bytes: &[u8], size: u64, digest: &str) -> Result<(), String> {
    if bytes.len() < 2 || &bytes[..2] != b"MZ" {
        return Err("not a Windows executable (no MZ header)".into());
    }
    if size > 0 && bytes.len() as u64 != size {
        return Err(format!("size mismatch: got {} want {size}", bytes.len()));
    }
    if let Some(hex) = digest.to_lowercase().strip_prefix("sha256:") {
        if hex.len() == 64 && sha256_hex(bytes) != hex {
            return Err("SHA-256 digest mismatch".into());
        }
    }
    Ok(())
}

/// Download + verify + stage on a background thread; the host
/// loop (pickets, menus, server-mode idle) never blocks on it.
pub fn stage_async(info: UpdateInfo, force: bool)
    -> Receiver<Result<StagedUpdate, String>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(download_and_stage(&info, force));
    });
    rx
}

fn download_and_stage(info: &UpdateInfo, force: bool)
    -> Result<StagedUpdate, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("Picket").timeout(Duration::from_secs(180)).build()
        .map_err(|e| e.to_string())?;
    let resp = client.get(&info.installer_url).send()
        .map_err(|e| format!("download: {}", trim_err(&e)))?;
    if !resp.status().is_success() {
        return Err(format!("download HTTP {}", resp.status().as_u16()));
    }
    let bytes = resp.bytes()
        .map_err(|e| format!("download: {}", trim_err(&e)))?;
    verify_bytes(&bytes, info.size, &info.digest)?;
    // Stage via .part + rename so a crash mid-write can never
    // leave a truncated installer that looks staged.
    let installer = std::env::temp_dir().join("Picket-Setup-update.exe");
    let part = std::env::temp_dir().join("Picket-Setup-update.exe.part");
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
        let helper = std::env::temp_dir().join("picket-update-helper.exe");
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
            .current_dir(std::env::temp_dir())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd.spawn().map_err(|e| e.to_string())?;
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
        let helper = std::env::temp_dir().join("picket-update-helper.exe");
        std::fs::copy(&exe, &helper).map_err(|e| e.to_string())?;
        let mut cmd = std::process::Command::new(&helper);
        cmd.arg("--apply-rollback")
            .arg(std::process::id().to_string())
            .arg(backup_dir()).arg(&install_dir).arg(&exe)
            .arg(crate::model::config_dir())
            .arg(relaunch_arg)
            .current_dir(std::env::temp_dir())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd.spawn().map_err(|e| e.to_string())?;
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
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true).append(true)
        .open(config_dir.join("diagnostics.log")) {
        let ts = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.6f");
        let _ = writeln!(f, "{ts} host {line}");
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
        Ok(_) => helper_log(config_dir,
            format!("update relaunch spawned arg={relaunch}")),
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
    true
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn scheduling_hourly_jitter_and_backoff() {
        // Success: hourly, jitter clamped to ±10min.
        assert_eq!(next_check_delay(0, None, 0).as_secs(), 3600);
        assert_eq!(next_check_delay(0, None, 600).as_secs(), 4200);
        assert_eq!(next_check_delay(0, None, -600).as_secs(), 3000);
        assert_eq!(next_check_delay(0, None, 99999).as_secs(), 4200);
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
        assert!(jitter_secs().abs() <= 600);
    }

    #[test]
    fn restart_deferral() {
        assert_eq!(restart_blocker(false, false, false, false, false), None);
        assert_eq!(restart_blocker(true, false, false, false, false),
                   Some("fullscreen app"));
        assert_eq!(restart_blocker(false, true, false, false, false),
                   Some("TriMedx shift (Tue-Sat 12:30-21:00 ET)"));
        assert_eq!(restart_blocker(false, false, true, false, false),
                   Some("mouse button held (drag)"));
        assert_eq!(restart_blocker(false, false, false, true, false),
                   Some("menu open"));
        assert_eq!(restart_blocker(false, false, false, false, true),
                   Some("capture in progress"));
        // Fullscreen outranks the rest for the log line.
        assert_eq!(restart_blocker(true, true, true, true, true),
                   Some("fullscreen app"));
    }

    #[test]
    fn trimedx_shift_window() {
        use chrono::TimeZone;
        let utc = |y, mo, d, h, mi| chrono::Utc
            .with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap().timestamp();
        // Thu 2026-12-24, winter ET = UTC-5: 12:30 ET = 17:30 UTC.
        assert!(!in_trimedx_shift_utc(utc(2026, 12, 24, 17, 29)));
        assert!(in_trimedx_shift_utc(utc(2026, 12, 24, 17, 30)));
        assert!(in_trimedx_shift_utc(utc(2026, 12, 24, 23, 0)));
        // 21:00 ET = 02:00 UTC next day: shift over.
        assert!(!in_trimedx_shift_utc(utc(2026, 12, 25, 2, 0)));
        // Sat 2026-12-26 in, Sun 27 / Mon 28 out, Tue 29 in.
        assert!(in_trimedx_shift_utc(utc(2026, 12, 26, 18, 0)));
        assert!(!in_trimedx_shift_utc(utc(2026, 12, 27, 18, 0)));
        assert!(!in_trimedx_shift_utc(utc(2026, 12, 28, 18, 0)));
        assert!(in_trimedx_shift_utc(utc(2026, 12, 29, 18, 0)));
        // Summer DST ET = UTC-4: Thu 2026-07-02 12:30 ET = 16:30 UTC.
        assert!(!in_trimedx_shift_utc(utc(2026, 7, 2, 16, 29)));
        assert!(in_trimedx_shift_utc(utc(2026, 7, 2, 16, 30)));
    }

    #[test]
    fn staged_rollout_server_first() {
        // Server never waits; main waits ~1h from first sight;
        // manual press bypasses staging.
        assert_eq!(rollout_wait_secs(Role::Server, 1000, 1000, false), 0);
        assert_eq!(rollout_wait_secs(Role::Main, 1000, 1000, false), 3600);
        assert_eq!(rollout_wait_secs(Role::Main, 1000, 2800, false), 1800);
        assert_eq!(rollout_wait_secs(Role::Main, 1000, 4600, false), 0);
        assert_eq!(rollout_wait_secs(Role::Main, 1000, 1000, true), 0);
        // Role detection: marker wins, then server mode/hostname.
        assert_eq!(role_from(false, "DESKTOP-SHAWNR", "server"),
                   Role::Server);
        assert_eq!(role_from(true, "SERVER-SHAWNR", "main"), Role::Main);
        assert_eq!(role_from(true, "DESKTOP-SHAWNR", ""), Role::Server);
        assert_eq!(role_from(false, "SERVER-SHAWNR", ""), Role::Server);
        assert_eq!(role_from(false, "DESKTOP-SHAWNR", ""), Role::Main);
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
    fn verify_download() {
        let good = b"MZ....".to_vec();
        assert!(verify_bytes(&good, 6, "").is_ok());
        assert!(verify_bytes(&good, 7, "").is_err());
        assert!(verify_bytes(b"PK....", 6, "").is_err());
        let digest = format!("sha256:{}", sha256_hex(&good));
        assert!(verify_bytes(&good, 6, &digest).is_ok());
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
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true).append(true)
                .open(dir.join("diagnostics.log")) {
                let ts = chrono::Local::now()
                    .format("%Y-%m-%dT%H:%M:%S%.6f");
                let _ = writeln!(f, "{ts} host {line}");
            }
        }
    };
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
    let ok = std::process::Command::new(installer)
        .arg("/S").arg(format!("/D={instdir}"))
        .status().map(|s| s.success()).unwrap_or(false);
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
        Ok(_) => log(format!("update relaunch spawned arg={relaunch}")),
        Err(e) => log(format!("update relaunch FAILED: {e}")),
    }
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
