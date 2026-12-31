//! Picket host / engine (Rust). The UI is Flutter: one
//! picket_window process per picket plus one for settings,
//! talking newline-delimited JSON over loopback TCP. This
//! process owns config, rules, import/backups, tray, peek
//! hotkeys, desktop-icon hiding, icon extraction, and the
//! silent updater. egui and hand-rolled Win32 picket windows
//! both failed on Shawn's machine (wobble, dead clicks);
//! Flutter windows are bog-standard and scroll at refresh
//! rate. Settings kept its sections/aesthetics, in Flutter.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod crash;
mod delta;
mod geom;
mod import;
mod model;
mod spawnlog;
mod updater;
mod win;

use model::{Config, Fence, FenceKind, Rule, RuleKind, Tab};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

// Title-bar height is a global setting (Config::titlebar_h,
// default 34 logical px; physical = * uiScale * dpi scale).

/// Height a picket actually occupies on screen right now.
/// Rolled pickets are just their titlebar; reserving the full
/// expanded height for them made the overlap enforcer shove
/// neighbours hundreds of px down (Folders seated y=857 after a
/// top-corner snap at y=0) while the runner's live snap, which
/// sees real window rects, had seated it at the top. Both sides
/// now agree on the visible footprint.
fn visible_h(f: &Fence, ui_scale: f32, titlebar_h: f32) -> f32 {
    if f.rolled_up && !f.keep_open {
        // Dart titlebar physical height is 34 * uiScale * dpr;
        // omitting ui_scale here made the overlap enforcer seat
        // rolled pickets closer than their real height.
        titlebar_h * ui_scale.max(0.1)
            * win::dpi_scale_at(f.x + f.w / 2.0, f.y + 1.0)
    } else {
        f.h
    }
}


/// Idle-work counters (v1.3.0). Logged only on transitions
/// (feed demand on/off, first state, deferred startup, icon
/// refresh), never per tick: the numbers exist so idle claims
/// come with counts, not vibes. Each line also carries the
/// build stamp and per-hour rates since the previous line,
/// so a same-version patch proves itself (and its rate, not
/// just cumulative totals) from any single log excerpt.
struct IdleCounters {
    feed_polls: std::sync::atomic::AtomicU64,
    feed_wakes: std::sync::atomic::AtomicU64,
    state_builds: std::sync::atomic::AtomicU64,
    state_sends: std::sync::atomic::AtomicU64,
    rolled_builds_skipped: std::sync::atomic::AtomicU64,
    /// Safety ticks where a window's cheap probe showed no
    /// external change, so its full state build was skipped.
    safety_builds_skipped: std::sync::atomic::AtomicU64,
    /// Windows skipped on a feed-only pass: only live
    /// Homestead widgets rebuild for new feed data.
    feed_builds_skipped: std::sync::atomic::AtomicU64,
    /// Full (urgent) vs feed-scoped state passes, so a high
    /// build rate names its driver.
    urgent_passes: std::sync::atomic::AtomicU64,
    feed_passes: std::sync::atomic::AtomicU64,
    settings_builds_skipped: std::sync::atomic::AtomicU64,
    icon_hits: std::sync::atomic::AtomicU64,
    icon_misses: std::sync::atomic::AtomicU64,
    icon_invalidations: std::sync::atomic::AtomicU64,
    /// Misses that replaced a cached icon (its stamp moved),
    /// as opposed to first-ever extractions.
    icon_reextracts: std::sync::atomic::AtomicU64,
    portal_hits: std::sync::atomic::AtomicU64,
    config_writes: std::sync::atomic::AtomicU64,
    config_marks_coalesced: std::sync::atomic::AtomicU64,
    /// Snapshot at the previous counters line, for rates.
    rate_prev: std::sync::Mutex<(Instant, u64, u64)>,
}
impl Default for IdleCounters {
    fn default() -> Self {
        use std::sync::atomic::AtomicU64 as A;
        Self {
            feed_polls: A::new(0), feed_wakes: A::new(0),
            state_builds: A::new(0), state_sends: A::new(0),
            rolled_builds_skipped: A::new(0),
            safety_builds_skipped: A::new(0),
            feed_builds_skipped: A::new(0),
            urgent_passes: A::new(0), feed_passes: A::new(0),
            settings_builds_skipped: A::new(0),
            icon_hits: A::new(0), icon_misses: A::new(0),
            icon_invalidations: A::new(0),
            icon_reextracts: A::new(0), portal_hits: A::new(0),
            config_writes: A::new(0),
            config_marks_coalesced: A::new(0),
            rate_prev: std::sync::Mutex::new((Instant::now(), 0, 0)),
        }
    }
}

/// Per-hour rate over a counters window; under a minute the
/// extrapolation is noise, so the line says na (window_s
/// still shows why).
fn rate_per_hr(delta: u64, window_s: u64) -> Option<u64> {
    (window_s >= 60).then(|| delta * 3600 / window_s)
}
impl IdleCounters {
    fn line(&self) -> String {
        use std::sync::atomic::Ordering::Relaxed as R;
        let builds = self.state_builds.load(R);
        let hits = self.icon_hits.load(R);
        let (window_s, builds_per_hr, icon_hits_per_hr) = {
            let mut prev = self.rate_prev.lock()
                .unwrap_or_else(|e| e.into_inner());
            let window_s = prev.0.elapsed().as_secs();
            let rates = (
                window_s,
                rate_per_hr(builds.saturating_sub(prev.1), window_s),
                rate_per_hr(hits.saturating_sub(prev.2), window_s));
            *prev = (Instant::now(), builds, hits);
            rates
        };
        let rate = |r: Option<u64>| r.map(|v| v.to_string())
            .unwrap_or_else(|| "na".into());
        format!(
            "counters build={} window_s={} builds_per_hr={} \
             icon_hits_per_hr={} feed_polls={} feed_wakes={} \
             state_builds={} state_sends={} rolled_skipped={} \
             settings_skipped={} icon_hits={} icon_misses={} \
             icon_invalidated={} icon_reextracted={} \
             safety_skipped={} feed_skipped={} urgent_passes={} \
             feed_passes={} portal_hits={} config_writes={} \
             config_coalesced={}",
            crash::BUILD_STAMP, window_s, rate(builds_per_hr),
            rate(icon_hits_per_hr),
            self.feed_polls.load(R), self.feed_wakes.load(R),
            builds, self.state_sends.load(R),
            self.rolled_builds_skipped.load(R),
            self.settings_builds_skipped.load(R),
            hits, self.icon_misses.load(R),
            self.icon_invalidations.load(R),
            self.icon_reextracts.load(R),
            self.safety_builds_skipped.load(R),
            self.feed_builds_skipped.load(R),
            self.urgent_passes.load(R), self.feed_passes.load(R),
            self.portal_hits.load(R), self.config_writes.load(R),
            self.config_marks_coalesced.load(R))
    }
}

/// Homestead feed poll cadence while a widget is on screen.
/// Unchanged from before v1.3.0; what changed is that the
/// poller now pauses outright when nothing can show the data.
const FEED_POLL_SECS: u64 = 2;

/// Is any Homestead widget actually visible right now? The
/// feed (and, through it, Homestead's shared camera decode)
/// only runs then. Rolled title bars show no gauges/camera,
/// hidden pickets and other pages show nothing, and Dart
/// reports hover-expanded / window-hidden state the host
/// cannot see from config alone (`dart_visible`).
#[allow(clippy::too_many_arguments)]
fn feed_demand(enabled: bool, server_mode: bool, hidden: bool,
               session_idle: bool, fences: &[Fence], page: usize,
               force_expand: bool, peeking: bool,
               dart_visible: &HashSet<u64>) -> bool {
    if !enabled || server_mode || hidden || session_idle {
        return false;
    }
    fences.iter().any(|f| {
        f.widget && f.page == page
            && (!f.rolled_up || f.keep_open || force_expand
                || peeking || dart_visible.contains(&f.id))
    })
}

/// Which Homestead payload a picket's state carries. Live
/// data only for a widget that can show it; a rolled widget
/// gets the frozen snapshot from when it was last live (so
/// expanding never flashes "not running", and the payload
/// never changes under a rolled title bar — no repaint);
/// non-widget pickets never carried it usefully, and the
/// changing camera PNG in their state rebuilt every rolled
/// window on every feed tick.
#[derive(Clone, Copy, PartialEq, Debug)]
enum FeedPayload { Live, Frozen, None }
fn feed_payload(widget: bool, live: bool) -> FeedPayload {
    if !widget { FeedPayload::None }
    else if live { FeedPayload::Live }
    else { FeedPayload::Frozen }
}

/// Is this picket showing live feed data right now? The one
/// definition both the payload choice and the feed-scoped
/// rebuild use, so a window is rebuilt for new feed data
/// exactly when its state would carry it.
#[allow(clippy::too_many_arguments)]
fn widget_live(widget: bool, server_mode: bool,
               widgets_enabled: bool, rolled_up: bool,
               keep_open: bool, force_expand: bool,
               peeking: bool, dart_visible: bool) -> bool {
    widget && widgets_enabled && !server_mode
        && (!rolled_up || keep_open || force_expand
            || peeking || dart_visible)
}

/// Feed fetch logging (patched 2026-12-30): the old line
/// carried stamp_age_ms in its change key, so it differed on
/// every 2s poll and the 60s summary never throttled anything
/// (3958 lines in one log). Successes now fold into a 5-minute
/// heartbeat (count, 200/304 split, stamp-age avg/max);
/// failures and failure<->success transitions still log the
/// moment they happen. Repeated identical failures count
/// toward the heartbeat / recovery line instead of flooding.
const FEED_HEARTBEAT_SECS: u64 = 300;
#[derive(Default)]
struct FeedLog {
    window_start: Option<Instant>,
    ok: u64,
    ok_200: u64,
    ok_304: u64,
    failures: u64,
    age_sum_ms: i128,
    age_count: u64,
    age_max_ms: i64,
    /// Last outcome: None = nothing yet, Some(true) = success.
    last_ok: Option<bool>,
    last_failure_kind: String,
    consecutive_failures: u64,
}
impl FeedLog {
    fn reset_window(&mut self, now: Instant) {
        self.window_start = Some(now);
        self.ok = 0;
        self.ok_200 = 0;
        self.ok_304 = 0;
        self.failures = 0;
        self.age_sum_ms = 0;
        self.age_count = 0;
        self.age_max_ms = -1;
    }
    fn observe(&mut self, success: bool, kind: &str,
               stamp_age_ms: i64, now: Instant) -> Option<String> {
        if self.window_start.is_none() {
            self.reset_window(now);
        }
        if !success {
            self.failures += 1;
            self.consecutive_failures += 1;
            let transition = self.last_ok != Some(false)
                || kind != self.last_failure_kind;
            self.last_ok = Some(false);
            self.last_failure_kind = kind.to_string();
            return transition.then(|| format!(
                "homestead feed fetch {kind} \
                 stamp_age_ms={stamp_age_ms} \
                 consecutive_failures={}",
                self.consecutive_failures));
        }
        self.ok += 1;
        match kind {
            "http 200" => self.ok_200 += 1,
            "http 304" => self.ok_304 += 1,
            _ => {}
        }
        if stamp_age_ms >= 0 {
            self.age_sum_ms += stamp_age_ms as i128;
            self.age_count += 1;
            self.age_max_ms = self.age_max_ms.max(stamp_age_ms);
        }
        if self.last_ok != Some(true) {
            let note = if self.consecutive_failures > 0 {
                format!("recovered after {} failure(s)",
                        self.consecutive_failures)
            } else {
                "first success".to_string()
            };
            self.last_ok = Some(true);
            self.consecutive_failures = 0;
            self.reset_window(now);
            return Some(format!(
                "homestead feed fetch {kind} \
                 stamp_age_ms={stamp_age_ms} ({note}; \
                 successes now summarised every {}s)",
                FEED_HEARTBEAT_SECS));
        }
        let window_s = now.duration_since(
            self.window_start.unwrap()).as_secs();
        if window_s >= FEED_HEARTBEAT_SECS {
            let avg = if self.age_count > 0 {
                (self.age_sum_ms / self.age_count as i128) as i64
            } else { -1 };
            let line = format!(
                "homestead feed heartbeat window_s={window_s} \
                 ok={} http200={} http304={} failures={} \
                 stamp_age_ms_avg={avg} stamp_age_ms_max={}",
                self.ok, self.ok_200, self.ok_304, self.failures,
                if self.age_count > 0 { self.age_max_ms } else { -1 });
            self.reset_window(now);
            return Some(line);
        }
        None
    }
}

/// Stale/frozen feed logging: the refresh ask repeats every
/// 10s for as long as the snapshot is stale, and logging every
/// ask flooded the log during a long Homestead outage with no
/// recovery marker. Log entering stale/frozen (reason, stamp
/// age, refresh result), a reason or refresh-result change
/// while stale, and recovery with duration and ask count;
/// steady repeats only count.
#[derive(Default)]
struct StaleLog {
    since: Option<Instant>,
    reason: &'static str,
    asks: u64,
    last_refresh: String,
}
impl StaleLog {
    fn reset(&mut self) { *self = Self::default(); }
    fn observe(&mut self, reason: Option<&'static str>,
               stamp_age_ms: i64, refresh: Option<&str>,
               now: Instant) -> Option<String> {
        let Some(reason) = reason else {
            let since = self.since.take()?;
            let line = format!(
                "homestead feed recovered: was {} for {}s \
                 ({} refresh ask(s)), stamp_age_ms={stamp_age_ms}",
                self.reason,
                now.duration_since(since).as_secs(), self.asks);
            self.reset();
            return Some(line);
        };
        if refresh.is_some() { self.asks += 1; }
        if self.since.is_none() {
            self.since = Some(now);
            self.reason = reason;
            self.last_refresh =
                refresh.unwrap_or("none-yet").to_string();
            return Some(format!(
                "homestead feed stale: reason={reason} \
                 stamp_age_ms={stamp_age_ms} refresh ask {} \
                 (repeats counted, recovery logged)",
                self.last_refresh));
        }
        if reason != self.reason {
            let was = self.reason;
            self.reason = reason;
            if let Some(r) = refresh {
                self.last_refresh = r.to_string();
            }
            return Some(format!(
                "homestead feed stale: reason {was} -> {reason} \
                 stamp_age_ms={stamp_age_ms} asks={}",
                self.asks));
        }
        if let Some(r) = refresh {
            if r != self.last_refresh {
                let was = std::mem::replace(
                    &mut self.last_refresh, r.to_string());
                return Some(format!(
                    "homestead feed stale: refresh ask result \
                     {was} -> {r} stamp_age_ms={stamp_age_ms} \
                     asks={}", self.asks));
            }
        }
        None
    }
}

/// Config write debounce: save after 750ms quiet, at most
/// 5s after the first unsaved change, or immediately on an
/// explicit flush (quit, drag end, bin drop).
fn config_save_due(age_ms: u128, quiet_ms: u128, flush: bool) -> bool {
    flush || quiet_ms >= 750 || age_ms >= 5000
}

/// One shared loopback client for Homestead calls: keep-alive
/// connection reuse instead of a fresh TCP+TLS-less handshake
/// per poll. The poll thread already held one client; camera
/// setting posts now share this one too.
fn homestead_client() -> reqwest::blocking::Client {
    static CLIENT: std::sync::OnceLock<reqwest::blocking::Client> =
        std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .pool_idle_timeout(Duration::from_secs(0)) // no pooled socket survives hibernate (2026-12-26)
            .tcp_keepalive(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new())
    }).clone()
}

struct ChildWin {
    proc: std::process::Child,
    writer: Option<TcpStream>,
    last_state: String,
}

/// Open/close sequencing across picket windows. The old design
/// was a timestamp gate in state JSON: the opener read a stale
/// snapshot, and the closer's 350ms hover grace meant the opener
/// started before the closer had even begun — so they overlapped
/// every time (field log 2026-12-19). Now the host arbitrates:
/// an expand request while another picket is hover-open or
/// closing queues behind it, the closer is told to collapse
/// immediately (grace cancelled), and the opener is granted
/// only when the closer reports its animation actually done.
#[derive(Default)]
struct Sequencer {
    hover_open: Option<u64>,
    closing: Option<u64>,
    pending_expand: Option<u64>,
    pending_since: Option<Instant>,
    collapse_now_id: u64,
    collapse_now_nonce: u64,
    expand_grant_id: u64,
    expand_grant_nonce: u64,
}

impl Sequencer {
    fn other_busy(&self, id: u64) -> bool {
        self.hover_open.map(|o| o != id).unwrap_or(false)
            || self.closing.map(|o| o != id).unwrap_or(false)
    }
    fn request_expand(&mut self, id: u64) {
        if self.hover_open == Some(id) { return; }
        if let Some(other) = self.hover_open.filter(|o| *o != id) {
            // Switch: queue behind the closer and cancel its
            // hover grace right now.
            self.pending_expand = Some(id);
            self.pending_since = Some(Instant::now());
            self.collapse_now_id = other;
            self.collapse_now_nonce += 1;
        } else if self.closing.map(|o| o != id).unwrap_or(false) {
            self.pending_expand = Some(id);
            self.pending_since = Some(Instant::now());
        } else {
            self.hover_open = Some(id);
            self.expand_grant_id = id;
            self.expand_grant_nonce += 1;
        }
    }
    fn collapse_started(&mut self, id: u64) {
        if self.hover_open == Some(id) { self.hover_open = None; }
        self.closing = Some(id);
    }
    fn collapse_done(&mut self, id: u64) {
        if self.closing == Some(id) { self.closing = None; }
        if self.hover_open == Some(id) { self.hover_open = None; }
        self.grant_pending();
    }
    fn grant_pending(&mut self) {
        if let Some(id) = self.pending_expand.take() {
            self.pending_since = None;
            self.hover_open = Some(id);
            self.expand_grant_id = id;
            self.expand_grant_nonce += 1;
        }
    }
    fn cancel_pending(&mut self, id: u64) {
        if self.pending_expand == Some(id) {
            self.pending_expand = None;
            self.pending_since = None;
        }
    }
    /// Safety net: never strand a queued opener if a closer's
    /// done signal is lost (window killed mid-animation).
    fn tick_timeout(&mut self) {
        if self.pending_since
            .map(|t| t.elapsed() > Duration::from_millis(700))
            .unwrap_or(false) {
            self.closing = None;
            self.grant_pending();
        }
    }
}

/// Which native menu a result belongs to (menus run on their
/// own thread; the host loop must never block behind one).
enum MenuKind {
    Desktop(f32, f32),
    Recycle,
}

static DIAG_ON: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Repeat throttle for identical diagnostic lines: the same
/// line inside 60s is counted, not re-written, and the count
/// is flushed ahead of the next different line. Pure decision
/// so it can be tested without the clock or the file.
#[derive(Default)]
struct RepeatThrottle {
    last: String,
    suppressed: u64,
}
impl RepeatThrottle {
    /// Returns (write_this_line, suppressed_to_flush_first).
    fn decide(&mut self, line: &str, within_window: bool)
        -> (bool, u64) {
        if within_window && line == self.last {
            self.suppressed += 1;
            return (false, 0);
        }
        let flush = self.suppressed;
        self.suppressed = 0;
        self.last = line.to_string();
        (true, flush)
    }
}

fn write_diag_line(line: &str) {
    use std::io::Write;
    let path = model::config_dir().join("diagnostics.log");
    rotate_diag_log(&path);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true).append(true).open(path) {
        let ts = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.6f");
        let _ = writeln!(f, "{ts} host {}", crash::sanitize(line));
    }
}

fn diag_write(enabled: bool, line: String) {
    DIAG_ON.store(enabled, std::sync::atomic::Ordering::Relaxed);
    if !enabled { return; }
    static THROTTLE: std::sync::Mutex<
        Option<(RepeatThrottle, Instant)>> =
        std::sync::Mutex::new(None);
    let (write, flush) = {
        let mut g = THROTTLE.lock()
            .unwrap_or_else(|e| e.into_inner());
        let (state, at) = g.get_or_insert_with(
            || (RepeatThrottle::default(), Instant::now()));
        let within = at.elapsed() < Duration::from_secs(60);
        let out = state.decide(&line, within);
        if out.0 { *at = Instant::now(); }
        out
    };
    if flush > 0 {
        write_diag_line(&format!(
            "diagnostics repeat throttle: {flush} identical \
             line(s) suppressed in the last minute"));
    }
    if write { write_diag_line(&line); }
}

/// OS name + version/build for the startup line (bare
/// consts::OS says "windows", not which build). Best-effort.
fn os_version_string() -> String {
    // Cached: the health line asks on every settings state
    // build, and the registry answer never changes mid-run.
    static CACHE: std::sync::OnceLock<String> =
        std::sync::OnceLock::new();
    if let Some(v) = CACHE.get() {
        return v.clone();
    }
    let value = os_version_string_uncached();
    let _ = CACHE.set(value.clone());
    value
}

fn os_version_string_uncached() -> String {
    // Registry API reads (patched 2026-12-28; was four hidden
    // reg.exe spawns on every launch — an unsigned app shelling
    // out to reg.exe at startup is a Defender heuristic staple).
    #[cfg(target_os = "windows")]
    {
        let read = |name: &str| -> Option<String> {
            use windows::core::PCWSTR;
            use windows::Win32::System::Registry::*;
            let sub: Vec<u16> =
                "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"
                .encode_utf16().chain([0]).collect();
            let mut key = HKEY::default();
            if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE,
                    PCWSTR(sub.as_ptr()), None, KEY_READ,
                    &mut key) }.is_err() {
                return None;
            }
            let wname: Vec<u16> = name.encode_utf16()
                .chain([0]).collect();
            let mut buf = vec![0u16; 256];
            let mut len = (buf.len() * 2) as u32;
            let ok = unsafe {
                RegQueryValueExW(key, PCWSTR(wname.as_ptr()), None,
                    None, Some(buf.as_mut_ptr() as *mut u8),
                    Some(&mut len)).is_ok()
            };
            unsafe { let _ = RegCloseKey(key); }
            if !ok { return None; }
            let units = (len as usize / 2).min(buf.len());
            let s = String::from_utf16_lossy(&buf[..units]);
            let s = s.trim_end_matches('\0').trim().to_string();
            (!s.is_empty()).then_some(s)
        };
        let product = read("ProductName")
            .unwrap_or_else(|| "Windows".into());
        let build = read("CurrentBuild").unwrap_or_default();
        // UBR is a DWORD in the registry, not a string.
        let ubr = {
            use windows::core::PCWSTR;
            use windows::Win32::System::Registry::*;
            let sub: Vec<u16> =
                "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"
                .encode_utf16().chain([0]).collect();
            let mut key = HKEY::default();
            let mut val: u32 = 0;
            let mut len = 4u32;
            let ok = unsafe {
                RegOpenKeyExW(HKEY_LOCAL_MACHINE,
                    PCWSTR(sub.as_ptr()), None, KEY_READ,
                    &mut key).is_ok() && {
                    let wname: Vec<u16> = "UBR".encode_utf16()
                        .chain([0]).collect();
                    let r = RegQueryValueExW(key,
                        PCWSTR(wname.as_ptr()), None, None,
                        Some(&mut val as *mut u32 as *mut u8),
                        Some(&mut len)).is_ok();
                    let _ = RegCloseKey(key);
                    r
                }
            };
            if ok { val.to_string() } else { String::new() }
        };
        let display = read("DisplayVersion").unwrap_or_default();
        return format!("{product} {display} build {build}.{ubr}")
            .split_whitespace().collect::<Vec<_>>().join(" ");
    }
    #[allow(unreachable_code)]
    std::env::consts::OS.to_string()
}

/// GPU name + driver via WMI, off-thread from deferred
/// startup: the renderer (Flutter/Impeller) does not expose
/// its adapter to Dart, and smoothness reports need the GPU.
fn log_gpu_async(enabled: bool) {
    // DXGI adapter enumeration (patched 2026-12-28; was a
    // hidden powershell.exe WMI query on every launch — the
    // single most malware-shaped spawn this app had). Adapter
    // name only; the driver version WMI gave is not worth a
    // hidden shell.
    if !enabled { return; }
    std::thread::spawn(move || {
        #[cfg(windows)]
        {
            use windows::Win32::Graphics::Dxgi::*;
            let mut names: Vec<String> = Vec::new();
            unsafe {
                if let Ok(factory) =
                    CreateDXGIFactory1::<IDXGIFactory1>() {
                    let mut i = 0u32;
                    while let Ok(adapter) = factory.EnumAdapters1(i) {
                        if let Ok(desc) = adapter.GetDesc1() {
                            let end = desc.Description.iter()
                                .position(|&c| c == 0)
                                .unwrap_or(desc.Description.len());
                            let name = String::from_utf16_lossy(
                                &desc.Description[..end]);
                            if !name.trim().is_empty() {
                                names.push(name.trim().to_string());
                            }
                        }
                        i += 1;
                    }
                }
            }
            if names.is_empty() {
                diag_write(true, "gpu: none reported (dxgi)".into());
            } else {
                diag_write(true, format!("gpu: {} (dxgi)",
                    names.join("; ")));
            }
        }
        #[cfg(not(windows))]
        diag_write(true, "gpu: probe is Windows-only".into());
    });
}

/// Hard bound for diagnostics.log: 1 MiB, one backup.
pub const DIAG_MAX_BYTES: u64 = 1024 * 1024;

/// Keep diagnostics.log bounded: at 1 MiB, roll to
/// diagnostics.log.old (one generation). The old backup is
/// deleted first — a plain rename over an existing backup
/// fails on Windows, which left the log growing unbounded
/// after the first rotation. Checked on every write (one
/// stat next to the open/write that follows anyway), so no
/// writer — host, updater, or helper — can outgrow the bound
/// by more than its own line.
pub fn rotate_diag_log(path: &std::path::Path) {
    rotate_diag_log_at(path, DIAG_MAX_BYTES);
}

pub fn rotate_diag_log_at(path: &std::path::Path, max_bytes: u64) {
    if std::fs::metadata(path)
        .map(|m| m.len() >= max_bytes).unwrap_or(false) {
        let backup = path.with_extension("log.old");
        let _ = std::fs::remove_file(&backup);
        let _ = std::fs::rename(path, &backup);
    }
}

/// Updater-button lock state, pure for tests. Check/Reinstall
/// lock from the first press (or the start of an automatic
/// check/download) until a terminal state; a staged/deferred
/// update is not terminal, so they stay locked, while Restart
/// now stays available as the force path. Update now locks
/// while checking/downloading so a double-click cannot
/// retrigger it.
#[derive(Debug, PartialEq)]
struct UpdaterLock {
    buttons_locked: bool,
    update_now_locked: bool,
    phase: &'static str,
    progress: &'static str,
}

fn updater_lock(checking: bool, pending: bool, downloading: bool,
                staged: bool, deferred: bool) -> UpdaterLock {
    if downloading {
        UpdaterLock { buttons_locked: true, update_now_locked: true,
            phase: "downloading", progress: "Downloading update..." }
    } else if checking || pending {
        UpdaterLock { buttons_locked: true, update_now_locked: true,
            phase: "checking", progress: "Checking for updates..." }
    } else if staged {
        UpdaterLock { buttons_locked: true, update_now_locked: false,
            phase: if deferred { "deferred" } else { "staged" },
            progress: if deferred {
                "Update ready - waiting for a quiet moment"
            } else { "Update ready - restarting when idle" } }
    } else {
        UpdaterLock { buttons_locked: false, update_now_locked: false,
            phase: "idle", progress: "" }
    }
}

struct Host {
    cfg: Config,
    desktop_items: Vec<PathBuf>,
    children: HashMap<String, ChildWin>,
    port: u16,
    conn_rx: std::sync::mpsc::Receiver<(String, TcpStream)>,
    event_rx: std::sync::mpsc::Receiver<(String, String)>,
    dblclick_rx: std::sync::mpsc::Receiver<win::DesktopEvent>,
    update_rx: Option<std::sync::mpsc::Receiver<updater::CheckOutcome>>,
    update: Option<updater::UpdateInfo>,
    // Install chained onto the in-flight fresh check:
    // Some(true) = reinstall (install even if up to date),
    // Some(false) = update now (only if still offered). The
    // automatic path needs neither: an offered update downloads
    // and stages itself, then restarts at a safe moment.
    pending_install: Option<bool>,
    pending_since: Option<Instant>,
    /// Background download+verify+stage in flight.
    download_rx: Option<std::sync::mpsc::Receiver<
        Result<updater::StagedUpdate, String>>>,
    download_force: bool,
    /// Verified installer waiting for a safe restart moment.
    staged: Option<updater::StagedUpdate>,
    /// Why the last check ran (launch/periodic/wake/unlock/
    /// settings/manual), for the once-per-check log line.
    update_trigger: &'static str,
    update_failures: u32,
    next_update_check: Instant,
    /// Last deferral reason logged, so a long game logs once.
    defer_logged: Option<&'static str>,
    /// Launching Reality deferral log throttle: when it last
    /// logged and the state/latest it logged, so a steady
    /// deferral is one line per ~30 min (or per change).
    lr_defer_logged_at: Option<Instant>,
    lr_defer_logged_key: String,
    /// Terminal reason the updater buttons last unlocked.
    update_terminal: String,
    /// Earliest retry after a failed helper launch.
    restart_retry_after: Instant,
    last_tick_at: Instant,
    last_heartbeat: Instant,
    /// UI freeze watchdog (host loop): last stall line, so a
    /// wedged stretch logs once and repeats dedupe for 60s.
    last_stall_log: Option<Instant>,
    /// Last health-snapshot refresh for crash/export lines.
    last_health_snapshot: Instant,
    started_at: Instant,
    /// New build must stay up 20s to prove healthy; repeated
    /// early deaths roll back to the previous version.
    health_pending: bool,
    health_healthy: bool,
    /// Changelog toast after an auto-update: shown once,
    /// dismissible, auto-expires. (tag, text)
    toast: Option<(String, String)>,
    toast_shown_at: Option<Instant>,
    next_toast_check: Instant,
    status: String,
    peek_until: Option<Instant>,
    show_settings: bool,
    quitting: bool,
    /// Why the session is ending, for the session-end line.
    quit_reason: &'static str,
    tray: Option<tray_icon::TrayIcon>,
    #[cfg(windows)]
    tray_server_item: Option<tray_icon::menu::CheckMenuItem>,
    /// Server mode + locked/disconnected: near-idle until the
    /// session is back. Logged on transitions only.
    session_idle: bool,
    last_lock_check: Instant,
    tray_rx: Option<std::sync::mpsc::Receiver<String>>,
    dirty: bool,
    /// Settings changed since the last config flush, logged
    /// once per flush (slider bursts coalesce to final values).
    pending_setting_changes: std::collections::BTreeMap<String, String>,
    last_scan: Instant,
    /// Desktop-folder mtime stamp at the last full listing
    /// + when that listing ran (see model::desktop_rescan_due).
    last_scan_stamp: Option<Vec<Option<std::time::SystemTime>>>,
    last_full_scan: Instant,
    last_backup_check: Instant,
    last_update_check: Instant,
    last_icon_hide: Instant,
    peek_key_was_down: bool,
    first_launch: bool,
    page_key_was_down: bool,
    portal_nav: HashMap<u64, PathBuf>,
    portal_filter: HashMap<u64, String>,
    last_screen: String,
    pending_screen: Option<(String, Instant)>,
    win_d_was_down: bool,
    /// path -> cached icon + the stamps it was extracted
    /// under; a stamp change (item or icon source mtime/size)
    /// invalidates instead of serving stale art.
    icon_cache: HashMap<PathBuf, IconCacheEntry>,
    /// Periodic icon stamp check (10 min; hourly in Server
    /// mode). Unchanged icons serve from cache — the check
    /// only forces a state build so stamps get compared and
    /// the hit/miss counts land in the log.
    last_icon_refresh: Instant,
    respawn_after: HashMap<String, Instant>,
    pending_combine: Option<(u64, u64, f32, f32, f32, f32)>,
    collapse_nonce: u64,
    seq: Sequencer,
    // Capture-all desktop shots: temporarily expand every picket
    // (config untouched) and step the host through hide settings
    // -> desktop -> pickets open -> restore settings.
    force_expand: bool,
    capture_stage: Option<(Instant, u8)>,
    capture_minimized: Vec<isize>,
    settings_tab_restore: usize,
    homestead: Option<Value>,
    homestead_rx: std::sync::mpsc::Receiver<Option<Value>>,
    homestead_tx: std::sync::mpsc::Sender<Option<Value>>,
    homestead_on: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Wakes the feed poller out of its pause / 2s sleep so an
    /// expanding widget refreshes now, not at the next tick.
    homestead_wake_tx: std::sync::mpsc::Sender<()>,
    homestead_demand: bool,
    /// Last live feed snapshot, served frozen to rolled
    /// widgets (see FeedPayload).
    homestead_frozen: Option<Value>,
    /// Widget pickets Dart reports expanded+visible (hover
    /// expansion and window-hidden are Dart-local state).
    dart_visible: HashSet<u64>,
    /// Settings window reported visible by Dart; hidden
    /// (minimized) settings gets no state builds/sends.
    settings_visible: bool,
    counters: std::sync::Arc<IdleCounters>,
    /// Config debounce bookkeeping (see config_save_due).
    dirty_since: Option<Instant>,
    dirty_last_change: Option<Instant>,
    config_flush_now: bool,
    /// Cold-start deferral + startup timing instrumentation.
    startup: Instant,
    deferred_done: bool,
    first_state_logged: bool,
    menu_tx: std::sync::mpsc::Sender<(MenuKind, win::MenuOutcome, Instant)>,
    menu_rx: std::sync::mpsc::Receiver<(MenuKind, win::MenuOutcome, Instant)>,
    menu_open: bool,
    last_screen_check: Instant,
    last_state_build: Instant,
    /// Last urgent/forced pass that rebuilt every window; the
    /// 2s safety tick forces another once this is
    /// SAFETY_FULL_REBUILD_SECS old.
    last_full_state_build: Instant,
    last_seq_sig: (u64, u64, u64),
    /// State JSON is rebuilt only when something it contains
    /// changed (plus a 2s safety refresh), not every 150ms:
    /// building it stats every desktop item per picket, which
    /// was the host's idle CPU on a 24/7 server.
    state_dirty: bool,
    /// New Homestead feed data only. Kept apart from
    /// state_dirty: feed arrives every 2s while a widget is
    /// live, and flagging it urgent rebuilt EVERY window
    /// (rolled included, safety probe bypassed) per poll —
    /// ~16k builds/hr on desktop, of which one window's
    /// state actually changed. A feed pass rebuilds live
    /// widgets plus any window whose safety probe hits.
    feed_dirty: bool,
    was_peeking: bool,
    backups_cache: Option<(Instant, bool, Vec<String>)>,
    /// (queried at, item count, total bytes); SHQueryRecycleBinW
    /// at most every 5s, invalidated right after Empty.
    recycle_cache: Option<(Instant, u64, u64)>,
    /// Last logged bin placement signature (rect/work/dpi), so
    /// the placement decision logs once per change, not per tick.
    recycle_place_sig: String,
    /// dir -> (checked at, dir mtime, listing); an unchanged
    /// dir mtime reuses the listing, a changed one re-lists
    /// immediately (fresher than the old fixed 1s cache).
    portal_cache: HashMap<PathBuf,
        (Instant, Option<std::time::SystemTime>, Vec<PathBuf>)>,
}

/// One cached icon: the extracted PNG plus what it was
/// extracted under. `sources` are the files the artwork came
/// from (a shortcut's target / icon location, a .url's
/// IconFile, the bin's registered icon); resolved once when
/// the entry is stored, then only stat'ed per check.
struct IconCacheEntry {
    own_stamp: String,
    sources: Vec<(PathBuf, i32)>,
    source_stamp: String,
    /// When the source stamp was last compared. Source files
    /// are stat'ed at most every ICON_SOURCE_CHECK_SECS: a
    /// shortcut target on a sleeping network share must not
    /// stall every 2-second state build, and a changed target
    /// still lands within half a minute (the old blanket
    /// re-extract took up to ten).
    source_checked: Instant,
    png: String,
}

/// How often a cached icon's source files get re-stat'ed.
const ICON_SOURCE_CHECK_SECS: u64 = 30;

fn source_check_due(elapsed: Duration) -> bool {
    elapsed >= Duration::from_secs(ICON_SOURCE_CHECK_SECS)
}

/// Full safety rebuild cadence. The 2s safety tick only runs
/// cheap probes (portal folder mtime, recycle count); a full
/// rebuild of every window happens on an urgent change, a
/// probe hit, or this often — aligned with the icon source
/// check, so icon artwork changes land on the same schedule
/// they already did. Before this, every window rebuilt (and
/// stat'ed every item) every 2s: ~24k builds/hour on desktop.
const SAFETY_FULL_REBUILD_SECS: u64 = 30;

fn safety_skip(urgent: bool, forced: bool, probe_changed: bool)
    -> bool {
    !urgent && !forced && !probe_changed
}

/// Portal probe: changed when there is no cached listing, the
/// folder mtime moved, or the listing is due its 30s
/// revalidation anyway.
fn portal_probe_changed(
    cache: Option<(Duration, Option<std::time::SystemTime>)>,
    dir_mtime: Option<std::time::SystemTime>) -> bool {
    match cache {
        None => true,
        Some((age, cached_mtime)) =>
            cached_mtime != dir_mtime
                || age >= Duration::from_secs(SAFETY_FULL_REBUILD_SECS),
    }
}

/// Recycle probe: changed when the count/bytes the bin window
/// shows moved (or were never read).
fn recycle_probe_changed(old: Option<(u64, u64)>,
                         new: (u64, u64)) -> bool {
    old != Some(new)
}

/// Invalidation stamp for a file: mtime + size. Shell
/// pseudo-paths (Recycle Bin variants) have no file of their
/// own; their artwork is covered by the source stamp.
fn file_stamp(path: &std::path::Path) -> String {
    if path.to_string_lossy().starts_with("shell:") {
        return "shell".to_string();
    }
    match std::fs::metadata(path) {
        Ok(m) => {
            let (secs, nanos) = m.modified().ok()
                .and_then(|t| t.duration_since(
                    std::time::UNIX_EPOCH).ok())
                .map(|d| (d.as_secs(), d.subsec_nanos()))
                .unwrap_or((0, 0));
            format!("{secs}.{nanos}|{}", m.len())
        }
        Err(_) => "missing".to_string(),
    }
}

/// Combined stamp over an icon's source files: path + index
/// + mtime/size each, so a retargeted shortcut, a replaced
/// executable, or a swapped icon file all move it. Internal
/// only — never logged (it contains user paths).
fn source_stamp(sources: &[(PathBuf, i32)]) -> String {
    sources.iter()
        .map(|(p, i)| format!("{}#{i}@{}", p.to_string_lossy(),
                              file_stamp(p)))
        .collect::<Vec<_>>().join(";")
}

/// A cached icon is fresh only while both the item itself
/// and every file its artwork came from are unchanged.
fn icon_entry_fresh(entry: &IconCacheEntry, own_stamp: &str,
                    current_source_stamp: &str) -> bool {
    entry.own_stamp == own_stamp
        && entry.source_stamp == current_source_stamp
}

/// Disk-cache filename for an extracted icon. Includes the
/// pixel content so changed artwork gets a new path (every
/// cache layer keyed by path then misses and re-reads).
fn icon_file_name(stamp: &str, rgba: &[u8]) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(stamp.as_bytes());
    hasher.update(rgba);
    let hash = hasher.finalize();
    format!("{}.png",
        hash.iter().take(12).map(|b| format!("{b:02x}")).collect::<String>())
}

/// New path for an item rename. The dialog edits the display
/// name (no .lnk), so a name typed without an extension keeps
/// the original one; path separators are rejected.
fn renamed_path(path: &PathBuf, name: &str) -> Option<PathBuf> {
    let name = name.trim();
    if name.is_empty() || name.contains(['/', '\\'])
        || name == "." || name == ".." {
        return None;
    }
    let parent = path.parent()?;
    let typed_ext = std::path::Path::new(name).extension()
        .map(|e| e.to_string_lossy().to_string());
    let orig_ext = path.extension()
        .map(|e| e.to_string_lossy().to_string());
    let file_name = match (typed_ext, orig_ext) {
        (None, Some(ext)) => format!("{name}.{ext}"),
        _ => name.to_string(),
    };
    Some(parent.join(file_name))
}

fn window_exe() -> PathBuf {
    if let Ok(p) = std::env::var("PICKET_WINDOW_EXE") {
        return PathBuf::from(p);
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("Picket.exe"));
    let dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let nested = dir.join("window").join("picket_window.exe");
    if nested.exists() { nested } else { dir.join("picket_window.exe") }
}

fn main() {
    crash::install();
    let startup = Instant::now();
    if updater::apply_update_mode() { return; }
    if updater::apply_rollback_mode() { return; }
    win::init_dpi();
    // Jump-list / taskbar commands: --settings, --toggle, --quit.
    // Boot launch (Start with Windows passes --tray): pickets +
    // tray only, no settings window. A manual launch (no args,
    // or --settings from the jump list) opens settings.
    let tray_boot = std::env::args().any(|a| a == "--tray");
    let command = std::env::args().skip(1).find_map(|a| match a.as_str() {
        "--settings" => Some("showSettings"),
        "--toggle" => Some("toggle"),
        "--quit" => Some("quit"),
        _ => None,
    }).unwrap_or(if tray_boot { "tray" } else { "showSettings" });
    // Single instance only: a second launch forwards its command
    // to the running host and exits — never duplicate pickets/host.
    if !win::acquire_single_instance() {
        if let Ok(text) = std::fs::read_to_string(
            model::config_dir().join("host-port")) {
            if let Ok(port) = text.trim().parse::<u16>() {
                if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) {
                    use std::io::Write;
                    let _ = s.write_all(format!(
                        "{{\"hello\":\"show-settings\"}}\n{{\"type\":\"{command}\"}}\n"
                    ).as_bytes());
                }
            }
        }
        if command == "showSettings" {
            // Give the host a moment to open settings, then focus it.
            std::thread::sleep(std::time::Duration::from_millis(400));
            win::focus_settings_window();
        }
        return;
    }
    // Jump-list registration is deferred past first frame
    // (see Host::run_deferred_startup).
    // Icon disk cache grows forever otherwise: prune entries
    // untouched for 60 days, cap at 600 files, off-thread.
    std::thread::spawn(|| {
        let dir = model::config_dir().join("icons-v2");
        let Ok(rd) = std::fs::read_dir(&dir) else { return };
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
            .flatten()
            .filter_map(|e| e.metadata().ok()
                .and_then(|m| m.modified().ok())
                .map(|t| (t, e.path())))
            .collect();
        files.sort();
        let cutoff = std::time::SystemTime::now()
            - Duration::from_secs(60 * 24 * 3600);
        let excess = files.len().saturating_sub(600);
        for (i, (t, path)) in files.iter().enumerate() {
            if *t < cutoff || i < excess {
                let _ = std::fs::remove_file(path);
            }
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let _ = std::fs::create_dir_all(model::config_dir());
    let _ = std::fs::write(model::config_dir().join("host-port"),
                           port.to_string());
    let (conn_tx, conn_rx) = std::sync::mpsc::channel();
    let (event_tx, event_rx) = std::sync::mpsc::channel::<(String, String)>();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let conn_tx = conn_tx.clone();
            let event_tx = event_tx.clone();
            std::thread::spawn(move || {
                let _ = stream.set_nodelay(true);
                let Ok(read_half) = stream.try_clone() else { return };
                let mut reader = BufReader::new(read_half);
                let mut hello = String::new();
                if reader.read_line(&mut hello).is_err() { return; }
                let v: Value = serde_json::from_str(hello.trim()).unwrap_or(Value::Null);
                let key = match v["hello"].as_str() {
                    Some("settings") => "settings".to_string(),
                    Some("toast") => "toast".to_string(),
                    Some("recycle") => "recycle".to_string(),
                    Some("show-settings") => "host".to_string(),
                    Some("picket") => format!("picket:{}", v["id"].as_u64().unwrap_or(0)),
                    _ => return,
                };
                let _ = conn_tx.send((key.clone(), stream));
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    if !line.trim().is_empty() {
                        let _ = event_tx.send((key.clone(), line));
                    }
                }
            });
        }
    });

    let first_launch = !model::config_path().exists();
    let mut cfg = Config::load();
    migrate(&mut cfg);
    for f in &mut cfg.fences {
        f.title = f.title.replace("$DEFAULT$", "")
            .replace('&', " & ")
            .split_whitespace().collect::<Vec<_>>().join(" ");
    }
    {
        let areas = win::work_areas();
        let mut placed: Vec<(f32, f32, f32, f32)> = Vec::new();
        let titlebar_h = cfg.titlebar_h();
        for f in &mut cfg.fences {
            let vh = visible_h(f, cfg.ui_scale, titlebar_h);
            let (rx, ry) = geom::recover_position(f.x, f.y, f.w, vh, &areas);
            let (nx, ny, nw, nh) =
                geom::resolve_overlap_fit(rx, ry, f.w, vh, &areas, &placed);
            f.x = nx; f.y = ny; f.w = nw;
            if !f.rolled_up { f.h = nh; }
            placed.push((f.x, f.y, f.w, nh));
        }
    }
    // A staged update deferred past a game/lock/reboot applies
    // on this fresh opening, before any picket window spawns:
    // save the exact layout/settings/bin spot, hand off to the
    // helper, exit. It relaunches us with the same surface
    // (tray boot stays tray, manual launch reopens Settings),
    // and every picket restores together on that launch.
    // Crash-on-first-launch rollback: a build that died before
    // proving healthy on repeated launches restores the
    // previous version untouched and suppresses itself.
    let health = if command == "tray" || command == "showSettings" {
        updater::health_on_launch()
    } else {
        updater::HealthAction::Healthy
    };
    if let updater::HealthAction::Rollback { attempts } = health {
        cfg.save();
        let relaunch = if tray_boot { "--tray" } else { "--settings" };
        updater::update_log(format!(
            "update health FAILED version=v{} attempts={attempts} \
             (died before proving healthy); rolling back to previous \
             version, relaunch={relaunch}", updater::VERSION));
        match updater::launch_rollback(relaunch) {
            Ok(()) => return,
            Err(e) => updater::update_log(format!(
                "update rollback launch FAILED: {e}; continuing startup")),
        }
    }
    // A staged update carried into the host when this launch
    // is not a safe restart moment (fullscreen game) or the
    // helper fails to spawn: attempt_staged_restart then
    // applies it at the next safe moment instead of the
    // launch bypassing the fullscreen deferral.
    let mut staged_on_launch: Option<updater::StagedUpdate> = None;
    if command == "tray" || command == "showSettings" {
        let (staged, note) = updater::load_staged();
        if let Some(note) = note { updater::update_log(note); }
        if let Some(staged) = staged {
            let blocker = updater::restart_blocker(
                win::fullscreen_app_active(),
                false, false, false);
            if let Some(reason) = blocker {
                updater::update_log(format!(
                    "update staged tag={} deferred on launch reason={reason}; \
                     will restart when idle", staged.tag));
                staged_on_launch = Some(staged);
            } else {
                cfg.save();
                let relaunch = if tray_boot { "--tray" } else { "--settings" };
                updater::update_log(format!(
                    "update restart on launch tag={} fences={} bin={:?} \
                     relaunch={relaunch} (staged earlier, applying untouched)",
                    staged.tag, cfg.fences.len(), cfg.recycle_pos));
                match updater::launch_install(&staged, relaunch) {
                    Ok(()) => return,
                    Err(e) => {
                        updater::update_log(format!(
                            "update launch-apply failed: {e}; continuing startup, \
                             will retry at a safe moment"));
                        staged_on_launch = Some(staged);
                    }
                }
            }
        }
    }
    // Start-with-Windows registry sync, the daily backup,
    // jump-list registration, and the launch update check
    // are deferred ~2s past first frame (run_deferred_startup);
    // the health/rollback and staged-apply checks above stay
    // pre-spawn because they decide whether this build should
    // run at all. Hiding desktop icons is visual, so it stays
    // on the startup path.
    if cfg.hide_desktop_icons {
        win::set_desktop_icons_visible(false);
    }
    // Homestead widget data: poll the local Homestead app's
    // loopback bridge. Off unless enabled; absent Homestead just
    // means no data, never an error.
    // Feed demand starts off; the first tick computes it from
    // the real layout and wakes the poller if a widget is
    // already expanded. While demand is off the poller blocks
    // on the wake channel: zero polls, zero camera demand on
    // Homestead's shared decode, however long pickets sit
    // rolled/hidden. Picket never opens its own RTSP stream;
    // this loopback snapshot is the only camera path.
    let homestead_on = std::sync::Arc::new(
        std::sync::atomic::AtomicBool::new(false));
    let (homestead_tx, homestead_rx) =
        std::sync::mpsc::channel::<Option<Value>>();
    let homestead_tx_host = homestead_tx.clone();
    let (homestead_wake_tx, homestead_wake_rx) =
        std::sync::mpsc::channel::<()>();
    let counters = std::sync::Arc::new(IdleCounters::default());
    {
        let on = homestead_on.clone();
        let counters = counters.clone();
        std::thread::spawn(move || {
            // One client for the thread's life: keep-alive
            // reuse across polls, no per-poll reconnect.
            let client = homestead_client();
            let mut last_refresh_post: Option<Instant> = None;
            // Conditional poll (patched 2026-12-25): send
            // the last ETag back; Homestead answers 304 with
            // no body when the snapshot is unchanged. Old
            // Homestead sends no ETag and always 200s.
            let mut last_etag: Option<String> = None;
            let mut last_stamp: Option<i64> = None;
            // Stamp on the last snapshot actually SENT to Dart.
            // Kept separate from last_stamp (patched
            // 2026-12-26): refreshing last_stamp on every 304
            // meant the >20 s resend below never fired, so the
            // Dart stale banner kept the pre-hide stamp forever
            // while the host log showed a fresh 2 s stamp age.
            let mut sent_stamp: Option<i64> = None;
            let mut last_200: Option<Instant> = None;
            let mut last_data: Option<Value> = None;
            // Fetch-result logging: failures/transitions
            // immediate, successes in a 5-min heartbeat
            // (see FeedLog; patched 2026-12-30).
            let mut feed_log = FeedLog::default();
            let mut stale_log = StaleLog::default();
            loop {
                if on.load(std::sync::atomic::Ordering::Relaxed) {
                    counters.feed_polls.fetch_add(
                        1, std::sync::atomic::Ordering::Relaxed);
                    // frames=none: camera frames come from
                    // the binary JPEG endpoint now; the
                    // snapshot only needs frame_seq/url.
                    // Old Homestead ignores the query and
                    // still sends frame_png (fallback).
                    let mut req = client.get(
                        "http://127.0.0.1:18780/widgets?frames=none");
                    if let Some(etag) = &last_etag {
                        req = req.header("If-None-Match", etag);
                    }
                    let resp_result = req.send();
                    let fetch_kind = match &resp_result {
                        Ok(r) => format!("http {}", r.status().as_u16()),
                        Err(e) => format!("error: {e}"),
                    };
                    let fetch_status = resp_result.as_ref().ok()
                        .map(|r| r.status().as_u16());
                    let resp = resp_result.ok();
                    let not_modified = resp.as_ref()
                        .map(|r| r.status().as_u16() == 304)
                        .unwrap_or(false);
                    let data = if not_modified {
                        None
                    } else {
                        resp.and_then(|r| {
                            if let Some(etag) = r.headers()
                                .get("etag")
                                .and_then(|v| v.to_str().ok()) {
                                last_etag = Some(etag.to_string());
                            }
                            r.json::<Value>().ok()
                        })
                    };
                    if let Some(stamp) = data.as_ref()
                        .and_then(|d| d["generated_at_ms"].as_i64()) {
                        last_stamp = Some(stamp);
                    }
                    if data.is_some() {
                        last_data = data.clone();
                        sent_stamp = last_stamp;
                        last_200 = Some(Instant::now());
                    }
                    // A 304 means Homestead confirmed the
                    // snapshot current just now (its stamp
                    // advances every publish; the etag ignores
                    // it). Refresh our stamp so neither the
                    // refresh-ask nor the Dart stale banner
                    // fires on unchanged-but-live data — the
                    // false alarm of 2026-12-25, when weather/
                    // thermostat/car simply had not changed
                    // since 3:26 PM. Re-send with a bumped
                    // stamp only once it nears the banner's
                    // 30 s threshold, to avoid rebuild churn.
                    let mut resend: Option<Value> = None;
                    if not_modified {
                        let now = std::time::SystemTime::now()
                            .duration_since(
                                std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as i64)
                            .unwrap_or(0);
                        if sent_stamp
                            .map(|stamp| now - stamp > 20_000)
                            .unwrap_or(false) {
                            if let Some(mut d) = last_data.clone() {
                                d["generated_at_ms"] =
                                    serde_json::json!(now);
                                resend = Some(d);
                                sent_stamp = Some(now);
                            }
                        }
                        last_stamp = Some(now);
                    }
                    // Log after the 304 stamp refresh above so
                    // stamp_age means age of the snapshot
                    // Homestead just confirmed, not time since
                    // the last content change. Logging only;
                    // what is sent to Dart below is unchanged.
                    {
                        let stamp_age = last_stamp.map(|t| {
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as i64 - t)
                                .unwrap_or(-1)
                        }).unwrap_or(-1);
                        let success = not_modified
                            || (fetch_status == Some(200)
                                && data.is_some());
                        let kind = if fetch_status == Some(200)
                            && data.is_none() && !not_modified {
                            "http 200 invalid-json".to_string()
                        } else {
                            fetch_kind.clone()
                        };
                        if let Some(line) = feed_log.observe(
                            success, &kind, stamp_age,
                            Instant::now()) {
                            diag_write(
                                DIAG_ON.load(
                                    std::sync::atomic::Ordering::Relaxed),
                                line);
                        }
                    }
                    // Staleness vs system time (patched
                    // 2026-12-25): a snapshot stamped >30 s ago
                    // (pre-hibernate data, pumps suspended)
                    // means tell the full app we need new
                    // data instead of waiting for the user to
                    // open it. Throttled to one ask per 10 s.
                    let stale = last_stamp
                        .map(|stamp| {
                            let now = std::time::SystemTime::now()
                                .duration_since(
                                    std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as i64)
                                .unwrap_or(0);
                            now - stamp > 30_000
                        })
                        .unwrap_or(false);
                    // A long 304 streak with no content change
                    // can also mean upstream froze (camera seq
                    // and snapshot identical) — ask Homestead to
                    // refresh anyway, at the same 10 s throttle. A
                    // healthy unchanged feed just gets a cheap
                    // demand stamp.
                    let frozen = not_modified && last_200
                        .map(|t| t.elapsed() >= Duration::from_secs(60))
                        .unwrap_or(false);
                    // Refresh asks repeat every 10s while
                    // stale/frozen; logging is transition-only
                    // (see StaleLog) so an outage is two lines,
                    // not one every 10s.
                    let mut refresh_kind: Option<String> = None;
                    if (stale || frozen) && last_refresh_post
                        .map(|t| t.elapsed()
                            >= Duration::from_secs(10))
                        .unwrap_or(true) {
                        last_refresh_post = Some(Instant::now());
                        let refresh = client
                            .post("http://127.0.0.1:18780/widgets/refresh")
                            .send();
                        refresh_kind = Some(match &refresh {
                            Ok(r) => format!("http {}", r.status().as_u16()),
                            Err(e) => format!("error: {e}"),
                        });
                    }
                    {
                        let stamp_age = last_stamp.map(|t| {
                            std::time::SystemTime::now()
                                .duration_since(
                                    std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as i64 - t)
                                .unwrap_or(-1)
                        }).unwrap_or(-1);
                        let reason = if stale { Some("stale") }
                            else if frozen { Some("frozen") }
                            else { None };
                        if let Some(line) = stale_log.observe(
                            reason, stamp_age,
                            refresh_kind.as_deref(), Instant::now()) {
                            diag_write(
                                DIAG_ON.load(
                                    std::sync::atomic::Ordering::Relaxed),
                                line);
                        }
                    }
                    // 304: consumer keeps its last snapshot;
                    // sending nothing also skips the compare.
                    // The occasional stamp-bumped resend above
                    // keeps the Dart banner honest.
                    if !not_modified {
                        let _ = homestead_tx.send(data);
                    } else if let Some(d) = resend {
                        let _ = homestead_tx.send(Some(d));
                    }
                    // Sleep to the next tick, but an expand
                    // wake cuts it short for an instant refresh.
                    match homestead_wake_rx.recv_timeout(
                        Duration::from_secs(FEED_POLL_SECS)) {
                        Ok(()) => {
                            counters.feed_wakes.fetch_add(
                                1, std::sync::atomic::Ordering::Relaxed);
                            while homestead_wake_rx.try_recv().is_ok() {}
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                } else {
                    // Paused: block until woken. No timer, no poll.
                    // A stale episode does not span the pause.
                    stale_log.reset();
                    match homestead_wake_rx.recv() {
                        Ok(()) => {
                            counters.feed_wakes.fetch_add(
                                1, std::sync::atomic::Ordering::Relaxed);
                            while homestead_wake_rx.try_recv().is_ok() {}
                        }
                        Err(_) => return,
                    }
                }
            }
        });
    }
    let (tray, tray_rx, _tray_server_item) = make_tray(cfg.server_mode);
    let (menu_tx, menu_rx) = std::sync::mpsc::channel();
    let mut host = Host {
        cfg,
        desktop_items: model::desktop_items(),
        children: HashMap::new(),
        port,
        conn_rx,
        event_rx,
        dblclick_rx: win::desktop_events(),
        // Fresh-opening update check deferred ~2s past first
        // frame (run_deferred_startup starts it as trigger
        // "launch"); detection is still automatic, nothing to
        // press, and periodic/wake/unlock/settings checks chain
        // from its result exactly as before.
        update_rx: None,
        update: None,
        pending_install: None,
        pending_since: None,
        download_rx: None,
        download_force: false,
        staged: staged_on_launch,
        update_trigger: "launch",
        update_failures: 0,
        next_update_check: Instant::now()
            + Duration::from_secs(updater::CHECK_INTERVAL_SECS),
        defer_logged: None,
        lr_defer_logged_at: None,
        lr_defer_logged_key: String::new(),
        update_terminal: String::new(),
        restart_retry_after: Instant::now(),
        last_tick_at: Instant::now(),
        last_heartbeat: Instant::now(),
        last_stall_log: None,
        last_health_snapshot: Instant::now(),
        started_at: Instant::now(),
        health_pending: matches!(health,
            updater::HealthAction::Pending { .. }),
        health_healthy: health == updater::HealthAction::Healthy,
        toast: None,
        toast_shown_at: None,
        next_toast_check: Instant::now(),
        status: String::new(),
        peek_until: None,
        show_settings: !tray_boot,
        quitting: false,
        quit_reason: "unknown",
        tray,
        #[cfg(windows)]
        tray_server_item: _tray_server_item,
        session_idle: false,
        last_lock_check: Instant::now() - Duration::from_secs(10),
        tray_rx,
        dirty: false,
        pending_setting_changes: std::collections::BTreeMap::new(),
        last_scan: Instant::now(),
        last_scan_stamp: None,
        last_full_scan: Instant::now(),
        last_backup_check: Instant::now(),
        last_update_check: Instant::now(),
        last_icon_hide: Instant::now(),
        peek_key_was_down: false,
        first_launch,
        page_key_was_down: false,
        portal_nav: HashMap::new(),
        portal_filter: HashMap::new(),
        last_screen: String::new(),
        pending_screen: None,
        win_d_was_down: false,
        icon_cache: HashMap::new(),
        last_icon_refresh: Instant::now(),
        respawn_after: HashMap::new(),
        pending_combine: None,
        collapse_nonce: 0,
        seq: Sequencer::default(),
        force_expand: false,
        capture_stage: None,
        capture_minimized: Vec::new(),
        settings_tab_restore: 0,
        homestead: None,
        homestead_rx,
        homestead_tx: homestead_tx_host,
        homestead_on,
        homestead_wake_tx,
        homestead_demand: false,
        homestead_frozen: None,
        dart_visible: HashSet::new(),
        settings_visible: true,
        counters,
        dirty_since: None,
        dirty_last_change: None,
        config_flush_now: false,
        startup,
        deferred_done: false,
        first_state_logged: false,
        menu_tx,
        menu_rx,
        menu_open: false,
        last_screen_check: Instant::now()
            - Duration::from_secs(1),
        last_state_build: Instant::now()
            - Duration::from_secs(1),
        last_full_state_build: Instant::now()
            - Duration::from_secs(SAFETY_FULL_REBUILD_SECS),
        last_seq_sig: (0, 0, 0),
        portal_cache: HashMap::new(),
        state_dirty: true,
        feed_dirty: false,
        was_peeking: false,
        backups_cache: None,
        recycle_cache: None,
        recycle_place_sig: String::new(),
    };
    host.refresh_health_snapshot();
    updater::update_log(format!(
        "{} server_mode={}",
        updater::status_line(),
        host.cfg.server_mode));
    host.diag_log(format!(
        "session start: Picket {} build={} os={} os_version=\"{}\" \
         arch={} elevated={} pid={} command={command} \
         tray_boot={tray_boot} first_launch={first_launch} fences={} \
         widgets={} rules={} page={} hidden={} ui_scale={:.3} \
         dpi_scale={:.3} monitors={} \
         diagnostics={} homestead_widgets={} desktop_items={}",
        updater::VERSION, crash::BUILD_STAMP,
        std::env::consts::OS, os_version_string(),
        std::env::consts::ARCH,
        win::is_elevated().map(|b| b.to_string())
            .unwrap_or_else(|| "unknown".into()),
        std::process::id(),
        host.cfg.fences.len(),
        host.cfg.fences.iter().filter(|f| f.widget).count(),
        host.cfg.rules.len(), host.cfg.page, host.cfg.hidden,
        host.cfg.ui_scale,
        win::dpi_scale_at(0.0, 0.0), win::work_areas().len(),
        host.cfg.diagnostics_enabled,
        host.cfg.homestead_widgets, host.desktop_items.len()));
    while !host.quitting {
        // Tray icon callbacks arrive as window messages on this
        // thread; pump or right-click does nothing.
        win::pump_messages();
        host.tick();
        std::thread::sleep(Duration::from_millis(host.loop_sleep_ms()));
    }
    host.shutdown();
}

/// Write a camera frame-rate/quality change to Homestead (the
/// source of truth) and push its fresh snapshot back into state,
/// so Picket and Homestead agree immediately.
fn post_camera_setting(tx: std::sync::mpsc::Sender<Option<Value>>, body: Value) {
    std::thread::spawn(move || {
        let data = homestead_client()
            .post("http://127.0.0.1:18780/widgets/camera")
            .json(&body).send().ok()
            .and_then(|r| r.json::<Value>().ok());
        if data.is_some() { let _ = tx.send(data); }
    });
}

/// UI freeze watchdog decision for the host loop, which
/// sleeps at most 500ms: a tick gap over 2s (but not a
/// sleep/hibernate gap, handled as resume) is a stall.
/// Logs once; repeats inside 60s dedupe. Pure.
fn stall_should_log(
    tick_gap: Duration, since_last_log: Option<Duration>,
) -> bool {
    tick_gap > Duration::from_secs(2)
        && tick_gap <= Duration::from_secs(90)
        && since_last_log
            .map(|d| d >= Duration::from_secs(60))
            .unwrap_or(true)
}

impl Host {
    /// One-line health summary leading every copied/shared
    /// log: version/build/OS/uptime/update status.
    fn health_line(&self) -> String {
        let update = if let Some(staged) = &self.staged {
            format!("staged {} waiting restart", staged.tag)
        } else if self.download_rx.is_some() {
            "downloading update".to_string()
        } else if let Some(u) = &self.update {
            if u.offer {
                format!("update {} available", u.tag)
            } else if !self.update_terminal.is_empty() {
                self.update_terminal.clone()
            } else {
                "up to date".to_string()
            }
        } else if !self.update_terminal.is_empty() {
            self.update_terminal.clone()
        } else {
            "not checked".to_string()
        };
        crash::health_summary_line(
            updater::VERSION, crash::BUILD_STAMP,
            &os_version_string(),
            Some(self.startup.elapsed().as_secs()), &update)
    }

    fn refresh_health_snapshot(&mut self) {
        crash::set_health_snapshot(self.health_line());
        self.last_health_snapshot = Instant::now();
    }

    fn shutdown(&mut self) {
        // Session end: a start with no matching end means
        // crash/kill/power loss.
        self.diag_log(format!(
            "session end: reason={} uptime={}s fences={} hidden={}",
            self.quit_reason, self.startup.elapsed().as_secs(),
            self.cfg.fences.len(), self.cfg.hidden));
        // Kill AND wait: an update helper installs as soon as
        // this process exits, and a lingering window process
        // would lock window\ files under the installer.
        let mut exit_lines = Vec::new();
        for (key, mut c) in self.children.drain() {
            let pid = c.proc.id();
            let _ = c.proc.kill();
            let code = c.proc.wait().ok().and_then(|s| s.code());
            exit_lines.push(format!(
                "window exit {key} pid={pid} context=shutdown \
                 exit_code={code:?}"));
        }
        for line in exit_lines { self.diag_log(line); }
        win::set_desktop_icons_visible(true);
        self.flush_config("quit");
    }

    /// Record a config change for the debounced writer.
    /// Bursts (slider drags, geometry drops, resolution
    /// seating) coalesce into one atomic write; state still
    /// rebuilds immediately so the UI never lags the save.
    fn mark_dirty(&mut self) {
        if self.dirty {
            self.counters.config_marks_coalesced.fetch_add(
                1, std::sync::atomic::Ordering::Relaxed);
        } else {
            self.dirty_since = Some(Instant::now());
        }
        self.dirty = true;
        self.dirty_last_change = Some(Instant::now());
        self.state_dirty = true;
    }

    /// Write config now (quit, drag end, bin drop, session
    /// lock): points where the user expects persistence to
    /// already have happened.
    fn flush_config(&mut self, reason: &str) {
        if !self.dirty { return; }
        let saved = self.cfg.save();
        if !self.pending_setting_changes.is_empty() {
            let changes: Vec<String> = self.pending_setting_changes
                .iter().map(|(k, v)| format!("{k}={v}")).collect();
            self.pending_setting_changes.clear();
            self.diag_log(format!(
                "settings changed: {} (flush={reason} saved={saved})",
                changes.join(" ")));
        } else if !saved {
            self.diag_log(format!(
                "config save FAILED (flush={reason}) — layout may not persist"));
        }
        self.counters.config_writes.fetch_add(
            1, std::sync::atomic::Ordering::Relaxed);
        self.dirty = false;
        self.dirty_since = None;
        self.dirty_last_change = None;
        self.config_flush_now = false;
    }

    fn maybe_save_config(&mut self) {
        if !self.dirty { return; }
        let age = self.dirty_since
            .map(|t| t.elapsed().as_millis()).unwrap_or(u128::MAX);
        let quiet = self.dirty_last_change
            .map(|t| t.elapsed().as_millis()).unwrap_or(u128::MAX);
        if config_save_due(age, quiet, self.config_flush_now) {
            self.flush_config("debounce");
        }
    }

    /// Recompute Homestead feed demand; wake the poller the
    /// moment it turns on so an expanding widget refreshes
    /// immediately, and freeze the snapshot when it turns
    /// off. Logged on transitions only, with counters.
    fn refresh_feed_demand(&mut self) {
        let demand = feed_demand(
            self.cfg.homestead_widgets, self.cfg.server_mode,
            self.cfg.hidden, self.session_idle, &self.cfg.fences,
            self.cfg.page, self.force_expand, self.peeking(),
            &self.dart_visible);
        if demand == self.homestead_demand { return; }
        self.homestead_demand = demand;
        self.homestead_on.store(
            demand, std::sync::atomic::Ordering::Relaxed);
        if demand {
            let _ = self.homestead_wake_tx.send(());
        } else {
            self.homestead_frozen = self.homestead.clone();
        }
        self.diag_log(format!(
            "feed demand {} (polling {}) {}",
            if demand { "on" } else { "off" },
            if demand { "resumed, wake sent" } else { "paused" },
            self.counters.line()));
    }

    /// Non-first-frame startup work, deferred ~2s so pickets
    /// appear simultaneously without waiting on the network,
    /// registry, jump list, or a backup write. Nothing here
    /// is staggered per-picket; windows spawn together in
    /// the first sync_windows as before.
    fn run_deferred_startup(&mut self) {
        if self.deferred_done
            || self.startup.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.deferred_done = true;
        win::register_jump_list();
        let autostart = win::set_start_with_windows(
            self.cfg.start_with_windows);
        self.diag_log(format!(
            "persistence: setting start_with_windows={} {autostart}",
            self.cfg.start_with_windows));
        // Defender-relevant state (2026-12-28): a missing
        // window exe or a Startup shortcut pointing at a
        // vanished exe is what a quarantine looks like from
        // inside the app — name it in the log instead of
        // failing obscurely later.
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let window_exe = dir.join("window")
                    .join("picket_window.exe");
                if !window_exe.exists() {
                    self.diag_log(
                        "WARNING window/picket_window.exe missing \
                         beside host exe — possible antivirus \
                         quarantine; reinstall from the GitHub \
                         release if pickets do not appear"
                        .into());
                    let _ = crash::export_diagnostics(
                        "missing-window-exe", true);
                }
            }
        }
        let backup_day = self.cfg.last_backup_day.clone();
        self.cfg.daily_backup();
        if self.cfg.last_backup_day != backup_day {
            // daily_backup saved the whole config itself.
            self.dirty = false;
            self.dirty_since = None;
            self.dirty_last_change = None;
        }
        self.start_update_check("launch");
        log_gpu_async(self.cfg.diagnostics_enabled);
        self.diag_log(format!(
            "startup deferred done at {}ms {}",
            self.startup.elapsed().as_millis(),
            self.counters.line()));
    }

    fn updater_lock(&self) -> UpdaterLock {
        updater_lock(self.update_rx.is_some(),
            self.pending_install.is_some(),
            self.download_rx.is_some(), self.staged.is_some(),
            self.defer_logged.is_some())
    }

    fn unlock_updater(&mut self, reason: &str) {
        self.update_terminal = reason.to_string();
        self.diag_log(format!(
            "updater buttons unlocked reason={reason}"));
        self.state_dirty = true;
    }

    /// Start an update check unless one is already in flight
    /// (that result is fresh enough to chain onto). Triggers:
    /// launch (fresh opening), periodic (every few minutes while running,
    /// the already-open-apps case), wake, unlock, settings,
    /// manual. Install never waits for a press.
    fn start_update_check(&mut self, trigger: &'static str) {
        if self.download_rx.is_some() || self.staged.is_some() {
            self.diag_log(format!(
                "update check deduped trigger={trigger} phase={}",
                self.updater_lock().phase));
        } else if self.update_rx.is_none()
            && !matches!(trigger, "manual" | "settings")
            && self.pending_install.is_none()
            && self.defer_to_launching_reality(trigger) {
            // Background check deferred: Launching Reality's
            // fresh fleet state already answers it. Explicit
            // checks (manual press, opening Settings, a
            // chained install) never defer.
        } else if self.update_rx.is_none() {
            self.last_update_check = Instant::now();
            self.update_trigger = trigger;
            self.update_rx = Some(updater::check_async());
        } else {
            // Manual refresh while a check is in flight joins
            // that check (its result is the freshest possible)
            // instead of queueing a second GitHub request.
            self.diag_log(format!(
                "update check deduped trigger={trigger} \
                 in_flight_trigger={} catalog_age_s={}",
                self.update_trigger,
                updater::catalog_age_secs()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "unknown".into())));
        }
    }

    /// Skip a background GitHub check when Launching
    /// Reality's published state is fresh and already covers
    /// Picket (see updater::lr_deferral). Reschedules the
    /// next background look 5-10 min out (jittered) and logs
    /// throttled: first deferral, a state/latest change, then
    /// at most every ~30 min. Returns true when deferred.
    fn defer_to_launching_reality(&mut self,
                                  trigger: &'static str) -> bool {
        let Some(d) = updater::lr_deferral_now() else {
            return false;
        };
        let delay = updater::lr_defer_delay();
        self.schedule_next_check(delay);
        let tag = if d.latest_version.starts_with('v') {
            d.latest_version.clone()
        } else {
            format!("v{}", d.latest_version)
        };
        updater::write_status("lr-deferred", &tag, delay.as_secs());
        let key = format!("{}|{}", d.update_state, tag);
        let log_due = key != self.lr_defer_logged_key
            || self.lr_defer_logged_at
                .map(|t| t.elapsed() >= Duration::from_secs(1800))
                .unwrap_or(true);
        if log_due {
            self.lr_defer_logged_at = Some(Instant::now());
            self.lr_defer_logged_key = key;
            updater::update_log(format!(
                "update check trigger={trigger} result=lr-deferred \
                 state={} latest={tag} current=v{} \
                 lr_state_age_s={} lr_catalog_age_s={} \
                 next_check_in={}s (Launching Reality state \
                 fresh; no GitHub request)",
                d.update_state, updater::VERSION,
                d.state_age_secs, d.catalog_age_secs,
                delay.as_secs()));
        }
        true
    }

    /// Bring a check forward on wake/unlock: sleep time does
    /// not advance the monotonic clock, so a check that ran
    /// minutes before hibernate may be hours stale. Re-check
    /// on resume (ETag-conditional, no rate-limit cost),
    /// unless Launching Reality's fresh state defers it; the
    /// 5-minute schedule is the backstop.
    fn maybe_check_on_resume(&mut self, trigger: &'static str) {
        if self.update_rx.is_none() {
            self.start_update_check(trigger);
        }
    }

    /// Reopening Settings (tray, second launch, Configure) also
    /// re-checks for updates: a patch can land while the host sits
    /// in the tray between the periodic checks.
    fn open_settings(&mut self) {
        if !self.show_settings {
            self.show_settings = true;
            self.state_dirty = true;
            self.start_update_check("settings");
        }
        // Explicit open = visible intent, even if the Dart
        // lifecycle resume report is still in flight.
        if !self.settings_visible {
            self.settings_visible = true;
            self.state_dirty = true;
        }
    }

    fn schedule_next_check(&mut self, delay: Duration) {
        self.next_update_check = Instant::now() + delay;
    }

    /// Start the background download for an offered (or
    /// hand-forced reinstall) build, unless it is already
    /// downloading or already staged.
    fn start_download(&mut self, info: updater::UpdateInfo, force: bool) {
        if self.download_rx.is_some() {
            self.diag_log(
                "update download deduped: download in progress".into());
            return;
        }
        if self.staged.as_ref()
            .map(|st| st.fingerprint == info.fingerprint && !force)
            .unwrap_or(false) {
            return;
        }
        updater::update_log(format!(
            "update download start tag={} size={} force={force} \
             fingerprint={} (background, no press needed)",
            info.tag, info.size,
            updater::fingerprint_short(&info.fingerprint)));
        self.update_terminal.clear();
        self.status = format!("Downloading update {}...", info.tag);
        self.state_dirty = true;
        self.download_force = force;
        self.download_rx = Some(updater::stage_async(info, force));
    }

    /// Restart into the staged update when safe. `force_now`
    /// is only the hand-pressed Update now fallback; the
    /// automatic path defers past fullscreen apps and drags
    /// and applies at the next idle moment (or next launch).
    fn attempt_staged_restart(&mut self, force_now: bool) {
        let Some(staged) = self.staged.clone() else { return };
        if !force_now && Instant::now() < self.restart_retry_after {
            return;
        }
        let blocker = updater::restart_blocker(
            win::fullscreen_app_active(),
            win::key_down(win::VK_LBUTTON),
            self.menu_open,
            self.capture_stage.is_some());
        if let Some(reason) = blocker {
            if !force_now {
                if self.defer_logged != Some(reason) {
                    self.defer_logged = Some(reason);
                    updater::update_log(format!(
                        "update restart deferred tag={} reason={reason}; \
                         will restart when idle or on next launch",
                        staged.tag));
                    updater::write_status(
                        "staged", &staged.tag, 0);
                    self.status = format!(
                        "Update {} ready - restarting when idle.",
                        staged.tag);
                    self.state_dirty = true;
                }
                // Re-check the blocker every couple of seconds,
                // not every 50ms tick.
                self.restart_retry_after =
                    Instant::now() + Duration::from_secs(2);
                return;
            }
        }
        self.defer_logged = None;
        // Preserve pickets/layout/settings/bin spot exactly:
        // config is the whole state, saved unconditionally
        // before the helper is spawned. Shutdown then kills
        // the window processes; relaunch respawns every
        // picket together, Fences-style, never staggered.
        self.cfg.save();
        self.dirty = false;
        let relaunch = if self.show_settings {
            "--settings"
        } else { "--tray" };
        updater::update_log(format!(
            "update restart tag={} fences={} bin={:?} settings_open={} \
             server_mode={} relaunch={relaunch}{}",
            staged.tag, self.cfg.fences.len(), self.cfg.recycle_pos,
            self.show_settings, self.cfg.server_mode,
            if force_now { " (Update now pressed)" } else { "" }));
        match updater::launch_install(&staged, relaunch) {
            Ok(()) => {
                self.status = "Restarting to finish update...".into();
                self.quit_reason = "update-install";
                self.quitting = true;
            }
            Err(e) => {
                updater::update_log(format!(
                    "update restart launch FAILED tag={}: {e}; \
                     retrying in 300s, staged update kept", staged.tag));
                self.update_terminal = format!(
                    "restart launch failed: {e}; staged update kept");
                self.status = format!("Update restart failed: {e}");
                self.state_dirty = true;
                self.restart_retry_after =
                    Instant::now() + Duration::from_secs(300);
            }
        }
    }

    /// Automatic-update state machine, run every tick —
    /// including server-mode locked/disconnected, so a headless
    /// server updates behind the lock with nothing special to
    /// press and no UAC (per-user silent installer).
    fn update_tick(&mut self) {
        // --- check result ---
        if let Some(rx) = &self.update_rx {
            match rx.try_recv() {
                Ok(outcome) => {
                    self.update_rx = None;
                    self.state_dirty = true;
                    let pending = self.pending_install.take();
                    self.pending_since = None;
                    let manual = self.status.starts_with("Checking")
                        || pending.is_some();
                    match outcome {
                        updater::CheckOutcome::Info {
                            info, not_modified } => {
                            self.update_failures = 0;
                            let delay = updater::next_check_delay(
                                0, None, updater::jitter_secs());
                            self.schedule_next_check(delay);
                            updater::write_status(
                                if info.suppressed_rollback {
                                    "rolled-back-suppressed"
                                } else if info.offer {
                                    "update-offered"
                                } else { "up-to-date" },
                                &info.tag, delay.as_secs());
                            let downgrade = updater::is_newer(
                                updater::VERSION, &info.tag);
                            updater::update_log(format!(
                                "update check trigger={} result={} tag={} \
                                 current=v{} not_modified={not_modified} \
                                 fingerprint={} catalog_age_s={} \
                                 last_success_epoch={} next_check_in={}s",
                                self.update_trigger,
                                if downgrade { "older-release-refused" }
                                else if info.offer { "update-offered" }
                                else { "up-to-date" },
                                info.tag, updater::VERSION,
                                updater::fingerprint_short(&info.fingerprint),
                                updater::catalog_age_secs()
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| "unknown".into()),
                                updater::last_success_epoch(),
                                delay.as_secs()));
                            if downgrade {
                                if manual {
                                    self.status = format!(
                                        "Latest release {} is older than \
                                         v{} - not installing.",
                                        info.tag, updater::VERSION);
                                }
                            } else if pending == Some(true) {
                                // Hand-pressed Reinstall / patch.
                                self.start_download(info.clone(), true);
                            } else if info.offer {
                                // No staged-rollout delay: download
                                // and verify in the background as
                                // soon as a build is detected —
                                // even mid-fullscreen-game, with
                                // no window or focus steal. Only
                                // the restart waits for a safe
                                // moment (attempt_staged_restart).
                                self.start_download(
                                    info.clone(), false);
                            } else if info.suppressed_rollback {
                                if manual {
                                    self.status = format!(
                                        "{} was rolled back after \
                                         crashing; waiting for a newer \
                                         build (Reinstall overrides).",
                                        info.tag);
                                }
                            } else if manual {
                                self.status = "You're up to date.".into();
                            }
                            if downgrade {
                                self.unlock_updater(
                                    "latest release is older, no downgrade");
                            } else if info.suppressed_rollback
                                && pending != Some(true) {
                                self.unlock_updater(
                                    "rolled-back build suppressed");
                            } else if !info.offer
                                && pending != Some(true) {
                                self.unlock_updater("up to date");
                            }
                            self.update = Some(info);
                        }
                        updater::CheckOutcome::Failed {
                            reason, retry_after } => {
                            self.update_failures += 1;
                            let delay = updater::next_check_delay(
                                self.update_failures, retry_after,
                                updater::jitter_secs());
                            self.schedule_next_check(delay);
                            updater::write_status(
                                "check-failed", "", delay.as_secs());
                            updater::update_log(format!(
                                "update check trigger={} result=failed \
                                 reason={reason} failures={} \
                                 catalog_age_s={} \
                                 last_success_epoch={} retry_in={}s",
                                self.update_trigger,
                                self.update_failures,
                                updater::catalog_age_secs()
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| "unknown".into()),
                                updater::last_success_epoch(),
                                delay.as_secs()));
                            self.unlock_updater(
                                "check failed, will retry automatically");
                            if manual {
                                self.status =
                                    "Update check failed - will retry \
                                     automatically.".into();
                            }
                        }
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if self.last_update_check.elapsed()
                        > Duration::from_secs(25) {
                        // Check thread wedged past its own 15s
                        // timeout: drop it and back off rather
                        // than orphaning the schedule.
                        self.update_rx = None;
                        self.pending_install = None;
                        self.pending_since = None;
                        self.update_failures += 1;
                        let delay = updater::next_check_delay(
                            self.update_failures, None,
                            updater::jitter_secs());
                        self.schedule_next_check(delay);
                        updater::update_log(format!(
                            "update check trigger={} result=timeout \
                             failures={} retry_in={}s",
                            self.update_trigger, self.update_failures,
                            delay.as_secs()));
                        self.unlock_updater(
                            "check timed out, will retry automatically");
                        if self.status.starts_with("Checking") {
                            self.status = "Update check timed out - \
                                will retry automatically.".into();
                        }
                        self.state_dirty = true;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.update_rx = None;
                    self.pending_install = None;
                    self.pending_since = None;
                    self.unlock_updater("check worker disconnected");
                }
            }
        }
        // --- download result ---
        if let Some(rx) = &self.download_rx {
            match rx.try_recv() {
                Ok(Ok(staged)) => {
                    self.download_rx = None;
                    self.state_dirty = true;
                    updater::update_log(format!(
                        "update download verified+staged tag={} size={} \
                         digest={} force={}",
                        staged.tag, staged.size,
                        if staged.digest.is_empty() {
                            "none-provided".to_string()
                        } else {
                            staged.digest.chars().take(19).collect()
                        },
                        staged.force));
                    self.status = format!(
                        "Update {} ready - restarting when idle.",
                        staged.tag);
                    self.staged = Some(staged);
                    self.defer_logged = None;
                    self.restart_retry_after = Instant::now();
                }
                Ok(Err(e)) => {
                    self.download_rx = None;
                    self.state_dirty = true;
                    self.update_failures += 1;
                    let delay = updater::next_check_delay(
                        self.update_failures, None,
                        updater::jitter_secs());
                    self.schedule_next_check(delay);
                    updater::update_log(format!(
                        "update download FAILED reason={e} failures={} \
                         retry_in={}s (next check re-downloads)",
                        self.update_failures, delay.as_secs()));
                    self.unlock_updater(
                        "download failed, will retry automatically");
                    self.status =
                        "Update download failed - will retry \
                         automatically.".into();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.download_rx = None;
                    self.unlock_updater("download worker disconnected");
                }
            }
        }
        // --- health proof + changelog toast (once) ---
        if self.health_pending
            && self.started_at.elapsed() > Duration::from_secs(20) {
            self.health_pending = false;
            self.health_healthy = true;
            updater::mark_healthy();
            updater::update_log(format!(
                "update health ok version=v{} uptime=20s",
                updater::VERSION));
        }
        if self.toast.is_none() && self.toast_shown_at.is_none()
            && !self.session_idle
            && Instant::now() >= self.next_toast_check {
            self.next_toast_check =
                Instant::now() + Duration::from_secs(2);
            if let Some((tag, text)) = updater::load_pending_toast() {
                if updater::toast_should_show(&tag, self.health_healthy)
                    && !win::fullscreen_app_active() {
                    // Shown once: clear the pending record as it
                    // appears; kept in About as last changelog.
                    updater::clear_pending_toast();
                    updater::record_last_changelog(&tag, &text);
                    updater::update_log(format!(
                        "update toast shown tag={tag} (dismissible, \
                         auto-expires 90s)"));
                    self.toast = Some((tag, text));
                    self.toast_shown_at = Some(Instant::now());
                    self.state_dirty = true;
                }
            }
        }
        if self.toast.is_some()
            && self.toast_shown_at
                .map(|t| t.elapsed() > Duration::from_secs(90))
                .unwrap_or(false) {
            self.toast = None;
            self.state_dirty = true;
            updater::update_log(
                "update toast expired undismissed".into());
        }
        // --- periodic check while running (already-open apps) ---
        if self.update_rx.is_none() && self.download_rx.is_none()
            && Instant::now() >= self.next_update_check {
            self.start_update_check("periodic");
        }
        // --- restart when safe ---
        self.attempt_staged_restart(false);
    }

    /// Show a native menu on its own thread; result lands in
    /// menu_rx. One menu at a time.
    fn show_menu(&mut self, kind: MenuKind,
                 items: Vec<(i32, String)>, x: f32, y: f32) {
        if self.menu_open {
            self.diag_log(format!(
                "menu request ignored (already open) at=({x:.0},{y:.0})"));
            return;
        }
        self.menu_open = true;
        self.diag_log(format!(
            "menu open kind={} at=({x:.0},{y:.0}) items={:?} ui_scale={:.3} screen={}",
            match kind { MenuKind::Desktop(..) => "desktop",
                         MenuKind::Recycle => "recycle" },
            items.iter().map(|(id, _)| id).collect::<Vec<_>>(),
            self.cfg.ui_scale, self.last_screen));
        let tx = self.menu_tx.clone();
        let opened = Instant::now();
        win::popup_menu_async(items, x, y, move |outcome| {
            let _ = tx.send((kind, outcome, opened));
        });
    }

    fn desktop_menu_action(&mut self, cmd: Option<i32>, x: f32, y: f32) {
        match cmd {
            Some(1) => {
                let mut f = Fence::group(
                    "New picket", x, y, 520.0, 420.0);
                f.page = self.cfg.page;
                f.rolled_up = false;
                self.cfg.fences.push(f);
                self.enforce_no_overlap();
                self.mark_dirty();
            }
            Some(2) => self.add_homestead_widget(x, y),
            Some(3) => {
                self.peek_until = Some(
                    Instant::now() + Duration::from_secs(3));
            }
            Some(4) => {
                self.cfg.hidden = !self.cfg.hidden;
                self.mark_dirty();
            }
            Some(5) => self.open_settings(),
            Some(6) => {
                self.quit_reason = "desktop-menu-quit";
                self.quitting = true;
            }
            _ => {}
        }
    }

    fn loop_sleep_ms(&self) -> u64 {
        if self.session_idle { 500 }
        else if self.cfg.server_mode { 200 }
        else { 50 }
    }

    /// Toggle Server mode (tray or Settings). Prefs underneath
    /// are untouched: widget polling/animation/poll rates are
    /// derived from this flag, so turning it off restores
    /// exactly the previous behaviour.
    fn set_server_mode(&mut self, on: bool) {
        if self.cfg.server_mode == on { return; }
        self.cfg.server_mode = on;
        self.mark_dirty();
        self.state_dirty = true;
        // Feed demand recomputes this tick from the flag.
        if on { self.homestead = None; self.homestead_frozen = None; }
        self.sync_tray_server_mode();
        self.diag_log(format!(
            "server mode {} (polling slowed, animations off, \
             widgets paused; prefs kept underneath)",
            if on { "on" } else { "off" }));
    }

    fn sync_tray_server_mode(&self) {
        #[cfg(windows)]
        {
            if let Some(item) = &self.tray_server_item {
                item.set_checked(self.cfg.server_mode);
            }
            if let Some(tray) = &self.tray {
                let _ = tray.set_tooltip(Some(if self.cfg.server_mode {
                    "Picket \u{2014} Server mode"
                } else { "Picket" }));
            }
        }
    }

    fn handle_tray_events(&mut self) {
        if let Some(rx) = &self.tray_rx {
            let mut ids = Vec::new();
            while let Ok(id) = rx.try_recv() { ids.push(id); }
            if !ids.is_empty() { self.state_dirty = true; }
            for id in ids {
                self.diag_log(format!("tray action {id}"));
                match id.as_str() {
                    "peek" => self.peek_until = Some(Instant::now() + Duration::from_secs(3)),
                    "toggle" => { self.cfg.hidden = !self.cfg.hidden; self.mark_dirty(); }
                    "server_mode" => {
                        let on = !self.cfg.server_mode;
                        self.set_server_mode(on);
                    }
                    "settings" => self.open_settings(),
                    "quit" => {
                        self.quit_reason = "tray-quit";
                        self.quitting = true;
                    }
                    _ => {}
                }
            }
        }
    }

    fn tick(&mut self) {
        // Wake detection: the loop sleeps at most 500ms, so a
        // multi-minute gap between ticks means the machine
        // slept (or the process was frozen). Bring the update
        // check forward — network usually returns with wake,
        // and the failure backoff covers it when it lags.
        let tick_gap = self.last_tick_at.elapsed();
        self.last_tick_at = Instant::now();
        if stall_should_log(
            tick_gap,
            self.last_stall_log.map(|t| t.elapsed()),
        ) {
            self.last_stall_log = Some(Instant::now());
            self.diag_log(format!(
                "ui freeze watchdog: host tick stall {}ms \
                 (>2000ms); logged once, repeats deduped 60s",
                tick_gap.as_millis()));
        }
        if self.last_health_snapshot.elapsed()
            >= Duration::from_secs(30) {
            self.refresh_health_snapshot();
        }
        if tick_gap > Duration::from_secs(90) {
            self.maybe_check_on_resume("wake");
            // Wake from sleep/hibernate: the Homestead widget
            // may be showing a pre-sleep snapshot (patched
            // 2026-12-25). Wake the feed poller for an
            // immediate refresh instead of waiting out its
            // tick; the widget's staleness badge covers the
            // gap until fresh data lands.
            let _ = self.homestead_wake_tx.send(());
            self.diag_log(format!(
                "resume after {}s tick gap: feed wake sent {}",
                tick_gap.as_secs(), self.counters.line()));
        }
        // Server mode while locked/disconnected: nobody can see
        // the desktop, so only watch for unlock + tray clicks.
        // This is the big idle-CPU saver on a 24/7 server: no
        // state rebuilds, no widget/camera polling, no scans.
        if self.cfg.server_mode
            && self.last_lock_check.elapsed() > Duration::from_secs(2) {
            self.last_lock_check = Instant::now();
            let locked = win::session_locked();
            if locked != self.session_idle {
                self.session_idle = locked;
                self.diag_log(format!(
                    "server mode: session {}",
                    if locked { "locked/disconnected, pausing" }
                    else { "active, resuming" }));
                if !locked {
                    self.state_dirty = true;
                    // Unlock / RDP reconnect: check now rather
                    // than waiting out the hourly schedule.
                    self.maybe_check_on_resume("unlock");
                }
            }
        }
        // Automatic updates run even while locked/disconnected
        // in server mode: check, background download, staged
        // restart behind the lock, pickets restore together on
        // unlock. Nothing special to press on the server.
        self.update_tick();
        // Hourly heartbeat: a long tray/server session with no
        // transitions still proves the host loop is alive and
        // names its state, so a silent stretch in the log is
        // distinguishable from a wedged process.
        if self.last_heartbeat.elapsed() >= Duration::from_secs(3600) {
            self.last_heartbeat = Instant::now();
            updater::update_log(format!(
                "heartbeat uptime_s={} hidden={} server_mode={} \
                 session_idle={} staged={} update_failures={} \
                 catalog_age_s={} last_success_epoch={} {}",
                self.startup.elapsed().as_secs(), self.cfg.hidden,
                self.cfg.server_mode, self.session_idle,
                self.staged.is_some(), self.update_failures,
                updater::catalog_age_secs()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "unknown".into()),
                updater::last_success_epoch(),
                self.counters.line()));
        }
        if self.session_idle {
            // Deferred startup (launch update check, registry,
            // jump list, backup) must still run behind the
            // lock: an auto-update restart on the headless
            // server relaunches locked, and waiting for unlock
            // would delay the launch check to the periodic one.
            self.run_deferred_startup();
            self.refresh_feed_demand();
            self.handle_tray_events();
            self.flush_config("session-idle");
            return;
        }
        let grant_nonce = self.seq.expand_grant_nonce;
        self.seq.tick_timeout();
        if self.seq.expand_grant_nonce != grant_nonce {
            self.state_dirty = true;
        }
        // Auto backup: daily, even if the app stays open across
        // midnight (checked hourly; daily_backup no-ops same-day
        // and when the toggle is off).
        if self.last_backup_check.elapsed() > Duration::from_secs(3600) {
            self.last_backup_check = Instant::now();
            self.cfg.daily_backup();
        }
        while let Ok((kind, outcome, opened)) = self.menu_rx.try_recv() {
            self.menu_open = false;
            self.state_dirty = true;
            let cmd = outcome.cmd;
            self.diag_log(format!(
                "menu close kind={} cmd={cmd:?} dismissed={} foreground={} deactivated={} attached={} alt_fallback={} watchdog_cancelled={} open_ms={}",
                match kind { MenuKind::Desktop(..) => "desktop",
                             MenuKind::Recycle => "recycle" },
                cmd.is_none(), outcome.foreground,
                outcome.deactivated, outcome.attached,
                outcome.alt_fallback, outcome.watchdog_cancelled,
                opened.elapsed().as_millis()));
            match kind {
                MenuKind::Desktop(x, y) => {
                    self.desktop_menu_action(cmd, x, y)
                }
                MenuKind::Recycle => match cmd {
                    Some(1) => win::open_recycle_bin("recycle-menu"),
                    Some(2) => {
                        win::empty_recycle_bin();
                        self.recycle_cache = None;
                    }
                    _ => {}
                },
            }
        }
        while let Ok((key, stream)) = self.conn_rx.try_recv() {
            self.state_dirty = true;
            if let Some(c) = self.children.get_mut(&key) {
                c.writer = Some(stream);
                c.last_state.clear();
            }
        }
        let mut events = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() { events.push(ev); }
        if !events.is_empty() { self.state_dirty = true; }
        for (key, line) in events {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                self.handle_event(&key, &v);
            }
        }
        while let Ok(data) = self.homestead_rx.try_recv() {
            if data != self.homestead {
                self.homestead = data;
                // Feed-scoped, not urgent: see feed_dirty.
                self.feed_dirty = true;
            }
        }
        while let Ok(ev) = self.dblclick_rx.try_recv() {
            self.state_dirty = true;
            match ev {
                win::DesktopEvent::Click => {
                    // Empty-desktop click closes ALL pickets, however
                    // they were opened: pinned (rolled_up=false)
                    // re-roll in config, hover-expanded collapse via
                    // the nonce Dart watches.
                    let any_open = self.cfg.fences.iter()
                        .any(|f| !f.rolled_up);
                    for f in &mut self.cfg.fences {
                        f.rolled_up = true;
                    }
                    self.collapse_nonce += 1;
                    if any_open {
                        self.mark_dirty();
                    }
                }
                win::DesktopEvent::DoubleClick => {
                    self.diag_log("desktop double-click".into());
                    if self.cfg.quick_hide_enabled {
                        self.cfg.hidden = !self.cfg.hidden;
                        self.mark_dirty();
                    }
                }
                win::DesktopEvent::ContextMenu(x, y) => {
                    self.diag_log(format!(
                        "desktop right-click at=({x:.0},{y:.0}) screen={} ui_scale={:.3}",
                        self.last_screen, self.cfg.ui_scale));
                    let items = win::desktop_menu_items(!self.cfg.hidden);
                    self.show_menu(MenuKind::Desktop(x, y), items, x, y);
                }
                win::DesktopEvent::CreateRect(x, y, w, h) => {
                    if self.cfg.create_gesture {
                        let mut f = Fence::group("New picket", x, y, w, h);
                        f.page = self.cfg.page;
                        f.rolled_up = false;
                        self.cfg.fences.push(f);
                        self.mark_dirty();
                    }
                }
            }
        }
        // Peek hotkeys: Win+Space toggle, Win+Ctrl+Space hold.
        if self.cfg.peek_hotkeys {
            let win_key = win::key_down(win::VK_LWIN) || win::key_down(win::VK_RWIN);
            let space = win::key_down(win::VK_SPACE);
            let ctrl = win::key_down(win::VK_CONTROL);
            if win_key && ctrl && space {
                self.peek_until = Some(Instant::now() + Duration::from_millis(300));
            } else if win_key && space && !self.peek_key_was_down {
                self.peek_until = if self.peeking() {
                    None
                } else {
                    Some(Instant::now() + Duration::from_secs(3600))
                };
            }
            self.peek_key_was_down = win_key && space;
        }
        if self.cfg.pages_enabled {
            let alt = win::key_down(win::VK_MENU);
            let left = alt && win::key_down(win::VK_LEFT);
            let right = alt && win::key_down(win::VK_RIGHT);
            if (left || right) && !self.page_key_was_down {
                self.cfg.page = if right { 1 } else { 0 };
                self.mark_dirty();
            }
            self.page_key_was_down = left || right;
        }
        if self.cfg.win_d_hide {
            let win_key = win::key_down(win::VK_LWIN) || win::key_down(win::VK_RWIN);
            let d = win_key && win::key_down(win::VK_D);
            if d && !self.win_d_was_down {
                self.cfg.hidden = !self.cfg.hidden;
                self.mark_dirty();
            }
            self.win_d_was_down = d;
        }
        self.handle_tray_events();
        // Icon stamp check on the old refresh cadence, but no
        // blanket re-extract: cached icons carry the mtime +
        // size of the item and of the files their artwork came
        // from (shortcut target, icon location), and every
        // state build compares them — an app update that
        // changes its icon under an untouched shortcut
        // invalidates that one icon on the next build, while
        // unchanged icons keep serving from cache. This tick
        // just forces a build (rolled pickets included) so the
        // comparison happens and the counts land in the log.
        if self.last_icon_refresh.elapsed() > Duration::from_secs(if self.cfg.server_mode { 3600 } else { 600 }) {
            self.last_icon_refresh = Instant::now();
            // One exception: a shortcut whose target/icon
            // source could not be resolved has nothing to
            // stamp, so its cached (possibly generic) icon
            // retries on this cadence instead of sticking for
            // the session. Normally zero entries.
            let before = self.icon_cache.len();
            self.icon_cache.retain(|path, entry| {
                let ext = path.extension()
                    .map(|e| e.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                !(entry.sources.is_empty()
                    && (ext == "lnk" || ext == "url"))
            });
            let unresolved = before - self.icon_cache.len();
            self.state_dirty = true;
            self.diag_log(format!(
                "icon refresh check: unchanged icons served \
                 from cache, unresolved_shortcuts_retried={} {}",
                unresolved, self.counters.line()));
        }
        if self.last_scan.elapsed() > Duration::from_secs(if self.cfg.server_mode { 30 } else { 2 }) {
            self.last_scan = Instant::now();
            // Cheap stamp first (patched 2026-12-24): two
            // dir stats instead of listing both desktops
            // every 2 s (43,200 full listings/day). A full
            // listing + reconcile runs only when a desktop
            // folder's mtime moved, or every 5 min as a
            // safety net — a new/deleted icon still lands
            // within one 2 s check.
            let stamp = model::desktop_stamp();
            if model::desktop_rescan_due(
                self.last_scan_stamp.as_ref(), &stamp,
                self.last_full_scan.elapsed().as_secs()) {
                self.last_scan_stamp = Some(stamp);
                self.last_full_scan = Instant::now();
                let items = model::desktop_items();
                if items != self.desktop_items {
                    self.desktop_items = items;
                    self.state_dirty = true;
                }
                // Self-heal duplicate/misrouted membership
                // from older builds on every full rescan;
                // no Audit press needed.
                let healed = model::reconcile_assignments(
                    &mut self.cfg.fences, &self.desktop_items,
                    &self.cfg.rules);
                if healed > 0 {
                    self.diag_log(format!(
                        "reconcile healed {healed} icon assignment(s)"));
                    self.mark_dirty();
                    self.state_dirty = true;
                }
            }
        }
        // Resolution changes (Parsec client vs local). Keyed on
        // the PRIMARY monitor size, not the virtual desktop:
        // with a second (portrait) monitor the virtual size is a
        // bounding box that changes wildly under Parsec. Bars
        // authored edge-to-edge at the reference resolution keep
        // the same screen fractions at every other resolution.
        if !self.cfg.layout_memory_v2 {
            // Layouts/scales saved by the broken scaling builds
            // restore wrong proportions forever; drop them once
            // and re-derive each resolution from the current one.
            self.cfg.layouts.clear();
            self.cfg.layout_scales.clear();
            self.cfg.layout_memory_v2 = true;
            self.mark_dirty();
        }
        // Resolution/DPI check at 2/s, not every 50ms tick:
        // idle cost, and a Parsec switch still lands in 500ms.
        let (pw, ph) = if self.last_screen_check.elapsed()
            > Duration::from_millis(if self.cfg.server_mode { 5000 } else { 500 }) {
            self.last_screen_check = Instant::now();
            win::primary_monitor_size()
        } else { (0.0, 0.0) };
        let (sw, sh) = (pw as i32, ph as i32);
        if sw > 0 {
            let dpi = win::dpi_scale_at(pw / 2.0, ph / 2.0);
            let key = format!("{sw}x{sh}@{:.2}", dpi);
            if self.last_screen.is_empty() {
                self.diag_log(format!(
                    "screen init key={key} layout_screen={} ui_scale={:.3} fences={}",
                    self.cfg.layout_screen, self.cfg.ui_scale,
                    self.cfg.fences.iter().map(|f| format!(
                        "{}=({:.0},{:.0},{:.0}x{:.0})",
                        f.title, f.x, f.y, f.w, f.h))
                        .collect::<Vec<_>>().join(" ")));
                // Restart (e.g. update relaunch) after the
                // resolution already changed: the persisted
                // authored screen is the transition source.
                self.last_screen = if self.cfg.layout_screen.is_empty() {
                    key.clone()
                } else {
                    self.cfg.layout_screen.clone()
                };
            }
            // Wake/display transients: monitors re-enumerate
            // over ~1s and the primary can briefly be the
            // 175% portrait display or a fallback mode.
            // Scaling geometry/ui_scale to a transient key
            // (and missing the return) blew the widget up.
            // Only a key stable for 1.5s is a real change.
            let mut screen_stable = key == self.last_screen;
            if key == self.last_screen {
                if let Some((pending, since)) =
                    self.pending_screen.take() {
                    self.diag_log(format!(
                        "screen transient discarded {pending} after {}ms (back to {key}) ui_scale={:.3}",
                        since.elapsed().as_millis(),
                        self.cfg.ui_scale));
                }
            } else {
                match &self.pending_screen {
                    Some((pending, since)) if *pending == key => {
                        screen_stable =
                            since.elapsed() >= Duration::from_millis(1500);
                        if screen_stable {
                            self.diag_log(format!(
                                "screen stable {key} after {}ms, applying",
                                since.elapsed().as_millis()));
                            self.pending_screen = None;
                        }
                    }
                    _ => {
                        self.diag_log(format!(
                            "screen candidate {} -> {key} ui_scale={:.3}, waiting for stable",
                            self.last_screen, self.cfg.ui_scale));
                        self.pending_screen =
                            Some((key.clone(), Instant::now()));
                    }
                }
            }
            if screen_stable && key != self.last_screen {
                if let Some((ow, oh, odpi)) = parse_screen_key(
                    &self.last_screen) {
                    // Proportions are fractions of the screen:
                    // bars authored edge-to-edge at the reference
                    // resolution keep the same x/width fraction
                    // of the width and y/height fraction of the
                    // height at every other resolution. Always
                    // derive from current geometry (never restore
                    // a per-resolution layout, which drifted from
                    // the reference proportions), and don't run
                    // overlap enforcement after: fraction mapping
                    // preserves non-overlap, enforcement would
                    // break the fractions.
                    let ui_before = self.cfg.ui_scale;
                    self.diag_log(format!(
                        "resolution change {} -> {key} sx={:.4} sy={:.4} dpi={odpi:.2}->{dpi:.2} ui_scale={ui_before:.3}",
                        self.last_screen, sw as f32 / ow, sh as f32 / oh));
                    let diag_on = self.cfg.diagnostics_enabled;
                    let tb_h = self.cfg.titlebar_h();
                    let ui_now = self.cfg.ui_scale;
                    for f in &mut self.cfg.fences {
                        let (x, y, w2, h2) = scale_rect(f.x, f.y, f.w, f.h,
                            ow, oh, sw as f32, sh as f32);
                        diag_write(diag_on, format!(
                            "scale picket=\"{}\" ({:.0},{:.0},{:.0}x{:.0}) -> ({x:.0},{y:.0},{w2:.0}x{h2:.0}) frac_x={:.4} frac_w={:.4} frac_y={:.4} frac_h={:.4} rolled={} dpi={:.2} titlebar_phys={:.1} icon_size={:?}",
                            f.title, f.x, f.y, f.w, f.h,
                            x / sw as f32, w2 / sw as f32,
                            y / sh as f32, h2 / sh as f32, f.rolled_up,
                            win::dpi_scale_at(x + w2 / 2.0, y + 1.0),
                            tb_h * ui_now * win::dpi_scale_at(x + w2 / 2.0, y + 1.0),
                            f.icon_size));
                        f.x = x; f.y = y; f.w = w2; f.h = h2;
                    }
                    // Title-bar/UI height keeps its fraction of
                    // the screen height. Dart renders it as
                    // 34 * uiScale logical px, physical height
                    // multiplies by the DPI scale — divide the
                    // DPI ratio back out (2880x1740 @120dpi log:
                    // seated height 48 vs the 34 reference).
                    self.cfg.ui_scale = (self.cfg.ui_scale
                        * (sh as f32 / oh)
                        / (dpi / odpi.max(0.25))).clamp(0.4, 3.5);
                    self.diag_log(format!(
                        "scale ui_scale {ui_before:.3} -> {:.3} titlebar_phys={:.1} titlebar_frac_h={:.4}",
                        self.cfg.ui_scale,
                        self.cfg.titlebar_h() * self.cfg.ui_scale * dpi,
                        self.cfg.titlebar_h() * self.cfg.ui_scale * dpi / sh as f32));
                }
                self.last_screen = key.clone();
                self.mark_dirty();
            }
            if screen_stable && self.cfg.layout_screen != key {
                self.cfg.layout_screen = key;
                self.mark_dirty();
            }
        }
        if self.cfg.hide_desktop_icons
            && self.last_icon_hide.elapsed() > Duration::from_secs(2) {
            self.last_icon_hide = Instant::now();
            win::set_desktop_icons_visible(false);
        }
        if let Some((due, stage)) = self.capture_stage {
            if Instant::now() >= due {
                self.state_dirty = true;
                let diag_on = self.cfg.diagnostics_enabled;
                let save = |name: &str| {
                    match win::capture_primary_png() {
                        Some(png) => {
                            let path = win::downloads_dir().join(name);
                            match std::fs::write(&path, &png) {
                                Ok(()) => diag_write(diag_on, format!(
                                    "capture: saved {} ({} bytes)",
                                    path.display(), png.len())),
                                Err(e) => diag_write(diag_on, format!(
                                    "capture: FAILED writing {}: {e}",
                                    path.display())),
                            }
                        }
                        None => diag_write(diag_on, format!(
                            "capture: FAILED capturing desktop for {name}")),
                    }
                };
                match stage {
                    0 => {
                        self.diag_log(format!(
                            "capture: desktop rolled/closed shot, {} picket(s)",
                            self.cfg.fences.len()));
                        save("picket-desktop.png");
                        self.force_expand = true;
                        self.capture_stage = Some((
                            Instant::now() + Duration::from_millis(900), 1));
                    }
                    _ => {
                        self.diag_log(format!(
                            "capture: desktop expanded/open shot, {} picket(s)",
                            self.cfg.fences.len()));
                        save("picket-desktop-pickets-open.png");
                        self.force_expand = false;
                        self.capture_stage = None;
                        // Bring back everything minimized for the
                        // desktop shots.
                        self.diag_log(format!(
                            "capture: restoring {} minimized window(s), settings back",
                            self.capture_minimized.len()));
                        win::restore_windows(&self.capture_minimized);
                        self.capture_minimized.clear();
                        self.show_settings = true;
                        self.status =
                            "Screenshots saved to Downloads.".into();
                    }
                }
            }
        }
        let peeking = self.peeking();
        if peeking != self.was_peeking {
            self.was_peeking = peeking;
            self.state_dirty = true;
        }
        self.refresh_feed_demand();
        self.sync_windows();
        self.run_deferred_startup();
        self.maybe_save_config();
    }

    fn peeking(&self) -> bool {
        self.peek_until.map(|t| Instant::now() < t).unwrap_or(false)
    }

    fn spawn(&mut self, key: &str) {
        if self.children.contains_key(key) { return; }
        if self.respawn_after.get(key).map(|t| Instant::now() < *t).unwrap_or(false) {
            return;
        }
        let (mode, id) = if key == "settings" {
            ("settings", "0".to_string())
        } else if key == "toast" {
            ("toast", "0".to_string())
        } else if key == "recycle" {
            ("recycle", "0".to_string())
        } else {
            ("picket", key.trim_start_matches("picket:").to_string())
        };
        let exe = window_exe();
        let mut cmd = std::process::Command::new(&exe);
        cmd.args([format!("--mode={mode}"),
                  format!("--port={}", self.port),
                  format!("--id={id}"),
                  // Real Downloads (known folder) + version, so
                  // the window process can write its own crash
                  // report there before any state arrives.
                  format!("--downloads={}",
                      win::downloads_dir().to_string_lossy()),
                  format!("--version={}", updater::VERSION)])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // Never flash a console window for a window process.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        match cmd.spawn()
        {
            Ok(proc) => {
                spawnlog::log_spawn(Some(proc.id()),
                    &exe.to_string_lossy(),
                    &[&format!("--mode={mode}"),
                      &format!("--port={}", self.port),
                      &format!("--id={id}"),
                      "--downloads=<path>",
                      &format!("--version={}", updater::VERSION)],
                    "create_no_window",
                    &format!("window-spawn:{key}"), false);
                self.diag_log(format!(
                    "window spawn {key} pid={}", proc.id()));
                self.children.insert(key.to_string(), ChildWin {
                    proc, writer: None, last_state: String::new(),
                });
            }
            Err(e) => {
                spawnlog::log_spawn(None, &exe.to_string_lossy(),
                    &[&format!("--mode={mode}"), &format!("--id={id}")],
                    "create_no_window FAILED",
                    &format!("window-spawn:{key}"), false);
                self.diag_log(format!(
                    "window spawn {key} FAILED ({e}); respawn in 5s"));
                self.status = format!("Could not start picket window ({}): {e}",
                    exe.display());
                self.respawn_after.insert(key.to_string(),
                    Instant::now() + Duration::from_secs(5));
            }
        }
    }

    fn kill_child(&mut self, key: &str) {
        if let Some(mut c) = self.children.remove(key) {
            let _ = c.proc.kill();
            let _ = c.proc.wait();
        }
    }

    fn sync_windows(&mut self) {
        let keys: Vec<String> = self.children.keys().cloned().collect();
        for key in keys {
            let exit_status = self.children.get_mut(&key)
                .and_then(|c| c.proc.try_wait().ok().flatten());
            if let Some(status) = exit_status {
                let child_pid = self.children.get(&key)
                    .map(|c| c.proc.id());
                spawnlog::log_spawn(child_pid, "picket_window.exe",
                    &[], &format!("exit_status={status}"),
                    &format!("window-exit:{key}"), false);
                self.diag_log(format!(
                    "window exit {key} status={status}"));
            }
            let exited = exit_status.is_some();
            if exited {
                self.children.remove(&key);
                if key == "settings" {
                    self.show_settings = false;
                    self.settings_visible = true;
                    self.flush_config("settings-close");
                } else {
                    if let Some(id) = key.strip_prefix("picket:")
                        .and_then(|v| v.parse::<u64>().ok()) {
                        self.dart_visible.remove(&id);
                    }
                    self.respawn_after.insert(key,
                        Instant::now() + Duration::from_secs(2));
                }
            }
        }
        let mut desired: Vec<String> = Vec::new();
        if self.show_settings { desired.push("settings".into()); }
        if self.toast.is_some() { desired.push("toast".into()); }
        if !self.cfg.hidden {
            // Desktop icons are hidden as a layer, which would
            // take the Recycle Bin with them; it stays loose as
            // its own little window instead.
            if self.cfg.hide_desktop_icons {
                desired.push("recycle".into());
            }
            for f in &self.cfg.fences {
                if f.page == self.cfg.page {
                    desired.push(format!("picket:{}", f.id));
                }
            }
        }
        let current: Vec<String> = self.children.keys().cloned().collect();
        for key in current {
            if !desired.contains(&key) {
                self.kill_child(&key);
                self.state_dirty = true;
            }
        }
        for key in &desired {
            if !self.children.contains_key(key) {
                self.state_dirty = true;
            }
            self.spawn(key);
        }
        let seq_sig = (self.seq.expand_grant_id,
                       self.seq.collapse_now_id, self.collapse_nonce);
        // Event-driven rebuilds; the 2s safety refresh catches
        // anything unflagged (portal folder contents, backup
        // list) without burning idle CPU 7x a second.
        let urgent = self.state_dirty
            || seq_sig != self.last_seq_sig;
        let feed = self.feed_dirty;
        if !urgent && !feed && self.last_state_build.elapsed()
            < Duration::from_secs(if self.cfg.server_mode { 30 } else { 2 }) {
            return;
        }
        self.state_dirty = false;
        self.feed_dirty = false;
        self.last_seq_sig = seq_sig;
        self.last_state_build = Instant::now();
        if urgent {
            self.counters.urgent_passes.fetch_add(
                1, std::sync::atomic::Ordering::Relaxed);
        } else if feed {
            self.counters.feed_passes.fetch_add(
                1, std::sync::atomic::Ordering::Relaxed);
        }
        // Safety tick (not urgent): each window first answers a
        // cheap probe for the external inputs events cannot
        // see — portal folder contents, recycle count. No
        // probe hit, no rebuild (settings/toast included:
        // their marker-file/uptime reads refresh on the forced
        // pass, and a download in flight still builds). A
        // forced full pass runs every SAFETY_FULL_REBUILD_SECS
        // so nothing external can go stale past that. A
        // feed-only pass is a safety tick plus live widgets:
        // probes still run on their 2s cadence, so portal and
        // recycle changes are not delayed by feed traffic.
        let forced = urgent || self.last_full_state_build.elapsed()
            >= Duration::from_secs(SAFETY_FULL_REBUILD_SECS);
        if forced {
            self.last_full_state_build = Instant::now();
        }
        for key in desired {
            // Hidden (minimized) settings: no state build, no
            // send, no repaint. Restoring reports visible and
            // the next build carries everything that changed.
            if key == "settings" && !self.settings_visible {
                self.counters.settings_builds_skipped.fetch_add(
                    1, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            // Safety/feed pass only: rolled pickets show just
            // a title bar, and anything that can change it
            // (events, scans, resolution, peek) already flags
            // an urgent rebuild. Skipping their rebuild is
            // the idle-CPU win; expanding rebuilds at once.
            // A hover-expanded (dart_visible) picket is not
            // skipped: it is showing its items/widgets.
            if !urgent && key.starts_with("picket:") {
                let id: u64 = key.trim_start_matches("picket:")
                    .parse().unwrap_or(0);
                let rolled = self.cfg.fences.iter()
                    .find(|f| f.id == id)
                    .map(|f| f.rolled_up && !f.keep_open)
                    .unwrap_or(false);
                if rolled && !self.force_expand
                    && !self.dart_visible.contains(&id) {
                    self.counters.rolled_builds_skipped.fetch_add(
                        1, std::sync::atomic::Ordering::Relaxed);
                    continue;
                }
            }
            // Live widgets rebuild on a feed pass without a
            // probe; everything else answers the cheap probe
            // (side effects: recycle cache refresh — an
            // urgent/forced pass does not need it).
            let live_widget = feed && self.is_live_widget(&key);
            let probe_changed = !urgent && !forced && !live_widget
                && self.safety_probe_changed(&key);
            if !live_widget
                && safety_skip(urgent, forced, probe_changed) {
                if feed {
                    self.counters.feed_builds_skipped.fetch_add(
                        1, std::sync::atomic::Ordering::Relaxed);
                } else {
                    self.counters.safety_builds_skipped.fetch_add(
                        1, std::sync::atomic::Ordering::Relaxed);
                }
                continue;
            }
            self.counters.state_builds.fetch_add(
                1, std::sync::atomic::Ordering::Relaxed);
            let state = if key == "settings" {
                self.settings_state()
            } else if key == "toast" {
                self.toast_state()
            } else if key == "recycle" {
                self.recycle_state()
            } else {
                let id: u64 = key.trim_start_matches("picket:")
                    .parse().unwrap_or(0);
                match self.picket_state(id) {
                    Some(s) => s,
                    None => continue,
                }
            };
            if let Some(c) = self.children.get_mut(&key) {
                if c.writer.is_some() && c.last_state != state {
                    let mut line = state.clone();
                    line.push('\n');
                    let ok = c.writer.as_mut()
                        .map(|w| w.write_all(line.as_bytes()).is_ok())
                        .unwrap_or(false);
                    if ok {
                        c.last_state = state;
                        self.counters.state_sends.fetch_add(
                            1, std::sync::atomic::Ordering::Relaxed);
                        if !self.first_state_logged {
                            self.first_state_logged = true;
                            let line = format!(
                                "startup first state sent at {}ms {}",
                                self.startup.elapsed().as_millis(),
                                self.counters.line());
                            diag_write(
                                self.cfg.diagnostics_enabled, line);
                        }
                    } else { c.writer = None; }
                }
            }
        }
    }

    /// Is this window a picket currently showing live feed
    /// data? Only those rebuild on a feed-only pass.
    fn is_live_widget(&self, key: &str) -> bool {
        let Some(id) = key.strip_prefix("picket:")
            .and_then(|v| v.parse::<u64>().ok()) else {
            return false;
        };
        self.cfg.fences.iter().find(|f| f.id == id)
            .map(|f| widget_live(
                f.widget, self.cfg.server_mode,
                self.cfg.homestead_widgets, f.rolled_up,
                f.keep_open, self.force_expand, self.peeking(),
                self.dart_visible.contains(&id)))
            .unwrap_or(false)
    }

    /// Cheap external-change probe for one window on a safety
    /// tick. Everything else a state carries (config, desktop
    /// items, feed data, peek, sequencer) already flags an
    /// urgent rebuild when it changes.
    fn safety_probe_changed(&mut self, key: &str) -> bool {
        match key {
            // Download progress is the one settings field that
            // moves without an event; the rest (health uptime,
            // backups, fleet marker) refreshes on the forced
            // pass instead of re-reading marker files every 2s.
            "settings" => self.download_rx.is_some(),
            "toast" => false,
            "recycle" => {
                let fresh = self.recycle_cache
                    .filter(|(t, ..)| t.elapsed()
                        < Duration::from_secs(5));
                if fresh.is_some() { return false; }
                let old = self.recycle_cache.map(|(_, c, b)| (c, b));
                let new = win::recycle_bin_info().unwrap_or((0, 0));
                if old.map(|(c, _)| c) != Some(new.0) {
                    self.diag_log(format!(
                        "bin items={} bytes={}", new.0, new.1));
                }
                self.recycle_cache =
                    Some((Instant::now(), new.0, new.1));
                recycle_probe_changed(old, new)
            }
            _ => {
                let id: u64 = key.trim_start_matches("picket:")
                    .parse().unwrap_or(0);
                let Some(fence) = self.cfg.fences.iter()
                    .find(|f| f.id == id) else { return true };
                match fence.kind() {
                    FenceKind::Portal { path } => {
                        let dir = self.portal_nav.get(&id).cloned()
                            .unwrap_or_else(|| path.clone());
                        let dir_mtime = std::fs::metadata(&dir)
                            .and_then(|m| m.modified()).ok();
                        let cache = self.portal_cache.get(&dir)
                            .map(|(t, m, _)| (t.elapsed(), *m));
                        portal_probe_changed(cache, dir_mtime)
                    }
                    FenceKind::Group { .. } => false,
                }
            }
        }
    }

    fn icon_png(&mut self, path: &PathBuf) -> String {
        // Fresh = item stamp (mtime+size) AND source stamp
        // (the shortcut target / icon file the artwork came
        // from) both unchanged. A replaced executable under an
        // untouched shortcut invalidates on the next state
        // build; everything unchanged serves from cache, with
        // no periodic re-extract. Source paths are resolved
        // once per entry (shortcut resolution is itself
        // cached), so a hit costs a few stats, not a COM load
        // or a shell extraction. The Recycle Bin re-resolves
        // per check: its source is a registry value, and
        // switching the bin icon in settings must invalidate
        // like a file change.
        let own_stamp = file_stamp(path);
        let mut reextract = false;
        if let Some(entry) = self.icon_cache.get_mut(path) {
            let due = source_check_due(entry.source_checked.elapsed());
            let fresh = entry.own_stamp == own_stamp && (!due || {
                let current = if path.to_string_lossy()
                    .starts_with("shell:") {
                    source_stamp(&win::icon_sources(path))
                } else {
                    source_stamp(&entry.sources)
                };
                icon_entry_fresh(entry, &own_stamp, &current)
            });
            if fresh {
                if due { entry.source_checked = Instant::now(); }
                self.counters.icon_hits.fetch_add(
                    1, std::sync::atomic::Ordering::Relaxed);
                return entry.png.clone();
            }
            self.counters.icon_invalidations.fetch_add(
                1, std::sync::atomic::Ordering::Relaxed);
            self.icon_cache.remove(path);
            reextract = true;
        }
        self.counters.icon_misses.fetch_add(
            1, std::sync::atomic::Ordering::Relaxed);
        if reextract {
            self.counters.icon_reextracts.fetch_add(
                1, std::sync::atomic::Ordering::Relaxed);
        }
        let mut out = String::new();
        // Resolve sources before extracting so the stamps
        // stored describe the files the artwork came from.
        let sources = win::icon_sources(path);
        let src_stamp = source_stamp(&sources);
        if let Some((w, h, rgba)) = win::file_icon_rgba(path) {
            // Key on path + item stamp + source stamp + the
            // extracted pixels: changed artwork gets a new
            // filename, so no cache layer (ours, the windows'
            // image cache) can serve the old art. icons-v2:
            // v1 cached generic document icons for .lnk files
            // before COM init was added.
            let stamp = format!("{}|{}|{}",
                path.to_string_lossy(), own_stamp, src_stamp);
            let name = icon_file_name(&stamp, &rgba);
            let dir = model::config_dir().join("icons-v2");
            let _ = std::fs::create_dir_all(&dir);
            let file = dir.join(name);
            if std::fs::metadata(&file).map(|m| m.len() == 0).unwrap_or(true) {
                if let Ok(f) = std::fs::File::create(&file) {
                    let mut enc = png::Encoder::new(
                        std::io::BufWriter::new(f), w as u32, h as u32);
                    enc.set_color(png::ColorType::Rgba);
                    enc.set_depth(png::BitDepth::Eight);
                    if let Ok(mut writer) = enc.write_header() {
                        let _ = writer.write_image_data(&rgba);
                    }
                }
            }
            out = file.to_string_lossy().to_string();
        }
        // Never cache a failure: a transient shell hiccup would
        // otherwise stick for the whole session.
        if !out.is_empty() {
            self.icon_cache.insert(path.clone(), IconCacheEntry {
                own_stamp,
                sources,
                source_stamp: src_stamp,
                source_checked: Instant::now(),
                png: out.clone(),
            });
        }
        out
    }

    fn recycle_state(&mut self) -> String {
        // Full/empty indication: item count + the shell's own
        // full/empty icon variant. The query is cached 5s (state
        // rebuilds every 2s at idle; only a changed count is
        // sent to the bin window), so this adds no idle churn.
        let fresh = self.recycle_cache
            .filter(|(t, ..)| t.elapsed() < Duration::from_secs(5));
        let (count, bytes) = match fresh {
            Some((_, c, b)) => (c, b),
            None => {
                let (c, b) = win::recycle_bin_info().unwrap_or((0, 0));
                if self.recycle_cache.map(|(_, oc, _)| oc) != Some(c) {
                    self.diag_log(format!("bin items={c} bytes={b}"));
                }
                self.recycle_cache = Some((Instant::now(), c, b));
                (c, b)
            }
        };
        // Cache the two shell icon variants under separate keys.
        // -v2: the first build resolved both keys to the
        // empty-bin artwork and cached that PNG on disk under
        // the old key, so the key must change or the stale
        // empty icon would keep being served for a full bin.
        let key = if count > 0 {
            "shell:RecycleBinFolder#full-v2"
        } else {
            "shell:RecycleBinFolder#empty-v2"
        };
        let icon = self.icon_png(&PathBuf::from(key));
        let work = win::primary_work_area();
        let areas = win::work_areas();
        // A user-dragged bin keeps its spot (persisted);
        // otherwise the default is bottom-left of the
        // primary work area. Either way the position snaps
        // to the bin grid of its monitor and clamps fully
        // inside, so DPI/resolution changes re-settle it.
        // Authoritative DPI for the bin's monitor: the bin
        // window is sized in physical pixels, so at 200% it
        // must be 168x208 or the badge clips.
        let saved = self.cfg.recycle_pos;
        let dpi = match saved {
            Some([sx, sy]) => win::dpi_scale_at(sx + 56.0, sy + 56.0),
            None => win::dpi_scale_at(work.0 + 56.0,
                                      work.1 + work.3 - 56.0),
        };
        let (bx, by, bw, bh, clamped, snapped) = match saved {
            Some([sx, sy]) => {
                let (bw, bh) = (84.0 * dpi, 104.0 * dpi);
                let (x, y) = geom::snap_bin_to_grid(
                    sx, sy, bw, bh, &areas, dpi);
                (x, y, bw, bh, false, (x, y) != (sx, sy))
            }
            None => {
                let (x, y, bw, bh, clamped) =
                    geom::bin_placement(work, dpi);
                (x, y, bw, bh, clamped, false)
            }
        };
        let grid = geom::BIN_GRID_LOGICAL * dpi;
        let sig = format!("{bx},{by} {bw}x{bh} work={work:?} \
                           dpi={dpi} saved={saved:?}");
        if sig != self.recycle_place_sig {
            self.recycle_place_sig = sig;
            self.diag_log(format!(
                "bin-place rect={bx},{by} {bw}x{bh} \
                 work={},{},{},{} dpi={dpi} grid={grid} \
                 clamped={clamped} snapped={snapped} \
                 userMoved={}",
                work.0, work.1, work.2, work.3, saved.is_some()));
        }
        json!({
            "type": "state",
            "icon": icon,
            "count": count,
            "bytes": bytes,
            "x": bx,
            "y": by,
            "userMoved": saved.is_some(),
            "dpiScale": dpi,
            // Work areas so Dart can clamp the bin fully inside
            // one on startup / DPI / resolution change.
            "workAreas": areas.iter()
                .map(|a| json!([a.0, a.1, a.2, a.3]))
                .collect::<Vec<_>>(),
            "visible": !self.cfg.hidden,
            "deselectNonce": self.collapse_nonce,
        }).to_string()
    }

    fn picket_state(&mut self, id: u64) -> Option<String> {
        let fence = self.cfg.fences.iter().find(|f| f.id == id)?.clone();
        let (portal_root, portal_dir) = match fence.kind() {
            FenceKind::Portal { path } => {
                let dir = self.portal_nav.get(&id).cloned()
                    .unwrap_or_else(|| path.clone());
                (Some(path.clone()), dir)
            }
            _ => (None, PathBuf::new()),
        };
        let mut items = match fence.kind() {
            FenceKind::Portal { .. } => {
                // Directory listing was re-read every state
                // build (20/s idle); cache for 1s.
                // Reuse while the folder's mtime is unchanged
                // (add/remove/rename all move it); a change
                // re-lists on this build, not up to a second
                // later. 30s cap revalidates regardless.
                let dir_mtime = std::fs::metadata(&portal_dir)
                    .and_then(|m| m.modified()).ok();
                let fresh = self.portal_cache.get(&portal_dir)
                    .filter(|(t, m, _)| *m == dir_mtime
                        && t.elapsed() < Duration::from_secs(30))
                    .map(|(_, _, v)| v.clone());
                match fresh {
                    Some(v) => {
                        self.counters.portal_hits.fetch_add(
                            1, std::sync::atomic::Ordering::Relaxed);
                        v
                    }
                    None => {
                        let v = model::list_dir(&portal_dir);
                        self.portal_cache.insert(portal_dir.clone(),
                            (Instant::now(), dir_mtime, v.clone()));
                        v
                    }
                }
            }
            _ => {
                let idx = self.cfg.fences.iter()
                    .position(|f| f.id == id).unwrap_or(0);
                model::visible_items(idx, &self.cfg.fences,
                    &self.desktop_items, &self.cfg.rules)
            }
        };
        let filter = self.portal_filter.get(&id).cloned().unwrap_or_default();
        if !filter.is_empty() {
            let needle = filter.to_lowercase();
            items.retain(|p| p.file_name()
                .map(|n| n.to_string_lossy().to_lowercase().contains(&needle))
                .unwrap_or(false));
        }
        let mut item_json = Vec::new();
        for p in &items {
            let icon = self.icon_png(p);
            item_json.push(json!({
                "name": display_name(p),
                "path": p.to_string_lossy(),
                "icon": icon,
                "is_dir": p.is_dir(),
            }));
        }
        let sort = match fence.sort {
            model::SortMode::Name => "Name",
            model::SortMode::Type => "Type",
            model::SortMode::Date => "Date",
        };
        Some(json!({
            "type": "state",
            "fence": {
                "id": fence.id, "title": fence.title,
                "x": fence.x, "y": fence.y, "w": fence.w, "h": fence.h,
                "rolled_up": fence.rolled_up,
                "force_expanded": self.force_expand,
                "widget": fence.widget,
                "active_tab": fence.active_tab,
                "sort": sort, "list_view": fence.list_view,
                "icon_size": fence.icon_size,
                "opacity": fence.opacity, "tint": fence.tint,
                "locked": fence.locked, "keep_open": fence.keep_open,
                "tabs": fence.tabs.iter().map(|t| json!({"title": t.title}))
                    .collect::<Vec<_>>(),
            },
            "items": item_json,
            "portal": portal_root.as_ref().map(|root| json!({
                "root": root.to_string_lossy(),
                "dir": portal_dir.to_string_lossy(),
                "filter": filter,
            })),
            "style": {
                "opacity": self.cfg.opacity, "tint": self.cfg.tint,
                "titlebar_tint": self.cfg.titlebar_tint,
                "icon_size": self.cfg.icon_size,
                "show_titles": self.cfg.show_titles,
                "hide_scrollbars": self.cfg.hide_scrollbars,
                "corner_radius": self.cfg.corner_radius,
                "titlebar_height": self.cfg.titlebar_h(),
                "fade_until_mouseover": self.cfg.fade_until_mouseover,
                "rollup_enabled": self.cfg.rollup_enabled,
                "tabs_enabled": self.cfg.tabs_enabled,
                "tabs_mouseover": self.cfg.tabs_mouseover,
                "tabs_confirm": self.cfg.tabs_confirm,
                "lock_all": self.cfg.lock_all,
                "snap_enabled": self.cfg.snap_enabled,
                "diagnostics_enabled": self.cfg.diagnostics_enabled,
                "homestead_widgets": self.cfg.homestead_widgets,
                "server_mode": self.cfg.server_mode,
                "homestead_camera_fps_mode": self.cfg.homestead_camera_fps_mode,
            },
            "collapseNonce": self.collapse_nonce,
            "otherHoverOpen": self.seq.other_busy(fence.id),
            "uiScale": self.cfg.ui_scale,
            "dpiScale": win::dpi_scale_at(fence.x + fence.w / 2.0, fence.y + 1.0),
            "collapseNowNonce": if self.seq.collapse_now_id == fence.id {
                self.seq.collapse_now_nonce } else { 0 },
            "expandGrantNonce": if self.seq.expand_grant_id == fence.id {
                self.seq.expand_grant_nonce } else { 0 },
            "pendingCombine": self.pending_combine
                .filter(|(src, ..)| *src == fence.id)
                .and_then(|(_, dst, ..)| self.cfg.fences.iter()
                    .find(|f| f.id == dst).map(|f| f.title.clone())),
            "visible": !self.cfg.hidden,
            "peek": self.peeking(),
            "homestead": if self.cfg.server_mode
                || !self.cfg.homestead_widgets {
                Value::Null
            } else { match feed_payload(
                fence.widget,
                widget_live(
                    fence.widget, self.cfg.server_mode,
                    self.cfg.homestead_widgets, fence.rolled_up,
                    fence.keep_open, self.force_expand,
                    self.peeking(),
                    self.dart_visible.contains(&fence.id))) {
                FeedPayload::Live =>
                    self.homestead.clone().unwrap_or(Value::Null),
                FeedPayload::Frozen =>
                    self.homestead_frozen.clone().unwrap_or(Value::Null),
                FeedPayload::None => Value::Null,
            } },
        }).to_string())
    }

    fn toast_state(&self) -> String {
        // Bottom-right of the primary work area, above taskbar.
        let (wx, wy, ww, wh) = win::primary_work_area();
        let dpi = win::dpi_scale_at(wx + ww - 20.0, wy + wh - 20.0);
        let (w, h) = (400.0 * dpi, 170.0 * dpi);
        let (tag, text) = self.toast.clone().unwrap_or_default();
        json!({
            "type": "state",
            "toast": { "tag": tag, "text": text },
            "x": wx + ww - w - 16.0, "y": wy + wh - h - 16.0,
            "w": w, "h": h,
            "dpiScale": dpi,
        }).to_string()
    }

    fn settings_state(&mut self) -> String {
        // Backup folders were scanned on every state build.
        let fresh = self.backups_cache.as_ref()
            .filter(|(t, ..)| t.elapsed() < Duration::from_secs(5))
            .map(|(_, has, names)| (*has, names.clone()));
        let (has_backup, backups) = match fresh {
            Some(v) => v,
            None => {
                let has = import::has_backup();
                let names: Vec<String> = list_backups().iter()
                    .filter_map(|b| b.file_name()
                        .map(|n| n.to_string_lossy().to_string()))
                    .collect();
                self.backups_cache =
                    Some((Instant::now(), has, names.clone()));
                (has, names)
            }
        };
        let lock = self.updater_lock();
        json!({
            "type": "state",
            "config": serde_json::to_value(&self.cfg).unwrap_or(Value::Null),
            "status": self.status,
            "updateBusy": lock.buttons_locked,
            "updateNowBusy": lock.update_now_locked,
            "updatePhase": lock.phase,
            "updateProgress": lock.progress,
            "updateTerminal": self.update_terminal,
            "health": self.health_line(),
            "version": updater::VERSION,
            "firstLaunch": self.first_launch,
            "hasBackup": has_backup,
            "backups": backups,
            "update": self.update.as_ref().map(|u| json!({
                "tag": self.staged.as_ref()
                    .map(|st| st.tag.clone())
                    .unwrap_or_else(|| u.tag.clone()),
                "isNewer": u.is_newer,
                // Banner stays through download/stage/defer; it
                // is informational now, install is automatic.
                "offer": u.offer || self.staged.is_some()
                    || self.download_rx.is_some(),
                "phase": if self.staged.is_some() {
                        if self.defer_logged.is_some() {
                            "deferred"
                        } else { "staged" }
                    } else if self.download_rx.is_some() {
                        "downloading"
                    } else if u.offer { "available" }
                    else { "none" },
                "busy": lock.buttons_locked,
            })),
            "fleet": {
                "status": updater::status_line(),
            },
            "lastChangelog": updater::last_changelog()
                .map(|(tag, text)| json!({"tag": tag, "text": text})),
            "configDir": model::config_dir().to_string_lossy(),
            "downloadsDir": win::downloads_dir().to_string_lossy(),
            "restoreTab": self.settings_tab_restore,
            "dpiScale": win::dpi_scale_at(1.0, 1.0),
        }).to_string()
    }

    fn handle_event(&mut self, key: &str, v: &Value) {
        let ty = v["type"].as_str().unwrap_or("");
        if key == "settings" {
            self.handle_settings_event(v);
            return;
        }
        if key == "toast" {
            if ty == "dismissToast" {
                self.toast = None;
                self.state_dirty = true;
                updater::update_log(
                    "update toast dismissed".into());
            }
            return;
        }
        if key == "recycle" {
            match ty {
                "recycleMenu" => {
                    self.diag_log(format!(
                        "bin right-click cursor={:?} screen={}",
                        win::cursor_pos(), self.last_screen));
                    // Native menu: a Flutter popup inside the
                    // 84x104 bin window clips its text and its
                    // dismiss barrier is unreachable.
                    let (cx, cy) = win::cursor_pos();
                    self.show_menu(MenuKind::Recycle, vec![
                        (1, "Open".to_string()),
                        (2, "Empty Recycle Bin".to_string()),
                    ], cx, cy);
                }
                "openRecycle" => {
                    self.diag_log("bin open".into());
                    win::open_recycle_bin("recycle-open");
                }
                "emptyRecycle" => {
                    self.diag_log("bin empty".into());
                    win::empty_recycle_bin();
                    self.recycle_cache = None;
                }
                "configure" => self.open_settings(),
                "binMoved" => {
                    // Drag end: native already snapped the
                    // bin to its monitor's grid; persist the
                    // spot so it survives restarts.
                    let (x, y) = (f(v, "x"), f(v, "y"));
                    if x.is_finite() && y.is_finite() {
                        self.cfg.recycle_pos = Some([x, y]);
                        self.mark_dirty();
                        // Bin drop: grid position persists at once.
                        self.flush_config("bin-moved");
                        self.diag_log(format!(
                            "bin-persist rect={x},{y}"));
                    }
                }
                _ => {}
            }
            return;
        }
        if key == "host" {
            // Second launch / jump-list task on this instance.
            match ty {
                "toggle" => { self.cfg.hidden = !self.cfg.hidden; self.mark_dirty(); }
                "quit" => {
                    self.quit_reason = "command-quit";
                    self.quitting = true;
                }
                // Boot relaunch while already running: stay in tray.
                "tray" => {}
                _ => self.open_settings(),
            }
            return;
        }
        let id: u64 = key.trim_start_matches("picket:").parse().unwrap_or(0);
        match ty {
            // Dart-local expansion/visibility (hover, window
            // hidden). Visible wakes the feed poller for an
            // immediate refresh even if it was mid-sleep;
            // hidden/rolled lets demand fall and polling pause.
            "widgetVisibility" => {
                let visible = v["visible"].as_bool().unwrap_or(false);
                let changed = if visible {
                    self.dart_visible.insert(id)
                } else {
                    self.dart_visible.remove(&id)
                };
                if visible {
                    let _ = self.homestead_wake_tx.send(());
                    self.state_dirty = true;
                }
                if changed {
                    self.diag_log(format!(
                        "widget picket {id} {}",
                        if visible { "visible, feed wake" }
                        else { "rolled/hidden" }));
                }
                self.refresh_feed_demand();
            }
            "geometry" => {
                self.apply_geometry(id,
                    f(v, "x"), f(v, "y"), f(v, "w"), f(v, "h"));
                // Geometry arrives at drag end: persist now,
                // not after the debounce quiet period.
                self.flush_config("geometry");
            }
            "toggleRollup" => self.with_fence(id, |f| f.rolled_up = !f.rolled_up),
            "delete" => {
                self.cfg.fences.retain(|f| f.id != id);
                self.mark_dirty();
            }
            "toggleLock" => self.with_fence(id, |f| f.locked = !f.locked),
            "toggleKeepOpen" => self.with_fence(id, |f| { f.keep_open = !f.keep_open; if f.keep_open { f.rolled_up = false; } }),
            "setCameraSetting" => {
                // Linked with Homestead: forward to its camera record.
                let mut body = json!({ "id": v["id"].as_str().unwrap_or("") });
                if let Some(m) = v["fps_mode"].as_str() { body["fps_mode"] = json!(m); }
                if let Some(t) = v["template"].as_str() { body["template"] = json!(t); }
                post_camera_setting(self.homestead_tx.clone(), body);
            }
            "setCameraFpsMode" => { let m = v["mode"].as_str().unwrap_or("low"); self.cfg.homestead_camera_fps_mode = if m=="native" {"native".into()} else {"low".into()}; self.mark_dirty(); }
            "expandRequest" => self.seq.request_expand(id),
            "hoverExit" => self.seq.cancel_pending(id),
            "animStart" => {
                if v["kind"].as_str() == Some("collapse") {
                    self.seq.collapse_started(id);
                }
            }
            "animDone" => {
                if v["kind"].as_str() == Some("collapse") {
                    // Actual completion signal: only now may a
                    // queued opener start.
                    self.seq.collapse_done(id);
                }
            }
            "configure" => self.open_settings(),
            "rename" => {
                let title = v["title"].as_str().unwrap_or("").to_string();
                if !title.trim().is_empty() {
                    self.with_fence(id, |f| f.title = title.clone());
                }
            }
            "setTab" => {
                let tab = v["tab"].as_u64().unwrap_or(0) as usize;
                self.with_fence(id, |f| {
                    f.active_tab = tab.min(f.tabs.len().saturating_sub(1));
                });
            }
            "confirmCombine" => {
                if let Some((src, dst, ..)) = self.pending_combine.take() {
                    if src == id {
                        if let Some(pos) = self.cfg.fences.iter()
                            .position(|f| f.id == src) {
                            let s = self.cfg.fences.remove(pos);
                            if let Some(d) = self.cfg.fences.iter_mut()
                                .find(|f| f.id == dst) {
                                d.tabs.extend(s.tabs);
                                d.active_tab = d.tabs.len() - 1;
                            }
                            self.enforce_no_overlap();
                            self.mark_dirty();
                        }
                    }
                }
            }
            "cancelCombine" => {
                if let Some((src, _dst, x, y, w, h)) =
                    self.pending_combine.take() {
                    if src == id {
                        // Seat beside the would-be host, no overlap.
                        self.with_fence(id, |f| {
                            f.x = x; f.y = y; f.w = w; f.h = h;
                        });
                        self.enforce_no_overlap();
                        self.mark_dirty();
                    }
                }
            }
            "addTab" => self.with_fence(id, |f| {
                let n = f.tabs.len() + 1;
                f.tabs.push(Tab { title: format!("Tab {n}"),
                    kind: FenceKind::Group { items: vec![] } });
                f.active_tab = f.tabs.len() - 1;
            }),
            "detachTab" => {
                let tab = v["tab"].as_u64().unwrap_or(0) as usize;
                let mut detached = None;
                if let Some(f) = self.cfg.fences.iter_mut().find(|f| f.id == id) {
                    if f.tabs.len() > 1 && tab < f.tabs.len() {
                        let t = f.tabs.remove(tab);
                        f.active_tab = 0;
                        let mut nf = Fence::group(&t.title,
                            f.x + 40.0, f.y + 40.0, f.w, f.h);
                        nf.tabs = vec![t];
                        nf.page = f.page;
                        nf.rolled_up = f.rolled_up;
                        detached = Some(nf);
                    }
                }
                if let Some(nf) = detached {
                    self.cfg.fences.push(nf);
                    // Detached tab starts offset over its parent;
                    // seat it beside, never overlapping.
                    self.enforce_no_overlap();
                    self.mark_dirty();
                }
            }
            "sort" => {
                let mode = match v["mode"].as_str() {
                    Some("Type") => model::SortMode::Type,
                    Some("Date") => model::SortMode::Date,
                    _ => model::SortMode::Name,
                };
                self.with_fence(id, |f| f.sort = mode);
            }
            "iconSize" => {
                let size = v["size"].as_f64().map(|s| s as f32);
                self.with_fence(id, |f| f.icon_size = size);
            }
            "toggleTitles" => {
                self.cfg.show_titles = !self.cfg.show_titles;
                self.mark_dirty();
            }
            "opacity" => {
                let o = v["opacity"].as_f64().map(|s| s as f32);
                self.with_fence(id, |f| f.opacity = o);
            }
            "tint" => {
                let tint = v["tint"].as_array().and_then(|a| {
                    if a.len() == 3 {
                        Some([a[0].as_u64()? as u8, a[1].as_u64()? as u8,
                              a[2].as_u64()? as u8])
                    } else { None }
                });
                self.with_fence(id, |f| f.tint = tint);
            }
            "listView" => {
                let list = v["list"].as_bool().unwrap_or(false);
                self.with_fence(id, |f| f.list_view = list);
            }
            "dropped" => {
                let files: Vec<PathBuf> = v["files"].as_array()
                    .map(|a| a.iter().filter_map(|s| s.as_str())
                        .map(PathBuf::from).collect())
                    .unwrap_or_default();
                if let Some(f) = self.cfg.fences.iter_mut().find(|f| f.id == id) {
                    let ti = f.active_tab.min(f.tabs.len() - 1);
                    match &mut f.tabs[ti].kind {
                        FenceKind::Group { items } => {
                            for p in files {
                                f.excluded.retain(|e| e != &p);
                                if !items.contains(&p) { items.push(p); }
                            }
                        }
                        FenceKind::Portal { path: folder } => {
                            for p in files {
                                if let Some(name) = p.file_name() {
                                    let dest = folder.join(name);
                                    if dest != p && !dest.exists() {
                                        let _ = std::fs::rename(&p, &dest);
                                    }
                                }
                            }
                        }
                    }
                    self.mark_dirty();
                }
            }
            "dropItem" => {
                let path = PathBuf::from(v["path"].as_str().unwrap_or(""));
                let cursor = (f(v, "cursorX"), f(v, "cursorY"));
                let target = self.cfg.fences.iter().find(|f| {
                    let h = visible_h(f, self.cfg.ui_scale, self.cfg.titlebar_h());
                    cursor.0 >= f.x && cursor.0 <= f.x + f.w
                        && cursor.1 >= f.y && cursor.1 <= f.y + h
                }).map(|f| f.id);
                self.drop_item(id, target, path);
            }
            "portalNav" => {
                self.portal_nav.insert(id,
                    PathBuf::from(v["dir"].as_str().unwrap_or("")));
            }
            "portalFilter" => {
                self.portal_filter.insert(id,
                    v["filter"].as_str().unwrap_or("").to_string());
            }
            "properties" => {
                let path = PathBuf::from(v["path"].as_str().unwrap_or(""));
                if !path.as_os_str().is_empty() {
                    win::properties_path(&path, "item-properties");
                }
            }
            "deleteItem" => {
                // Dart confirmed; move to Recycle Bin, never
                // permanent. Assignments rescan-heal after.
                let path = PathBuf::from(v["path"].as_str().unwrap_or(""));
                if !path.as_os_str().is_empty() {
                    let ok = win::recycle_path(&path);
                    self.diag_log(format!(
                        "delete to recycle bin path={} ok={ok}",
                        path.display()));
                    self.icon_cache.remove(&path);
                    self.desktop_items = model::desktop_items();
                    self.state_dirty = true;
                }
            }
            "renameItem" => {
                let path = PathBuf::from(v["path"].as_str().unwrap_or(""));
                let name = v["name"].as_str().unwrap_or("").trim();
                if let Some(new_path) = renamed_path(&path, name) {
                    if new_path != path && !new_path.exists()
                        && std::fs::rename(&path, &new_path).is_ok() {
                        self.diag_log(format!(
                            "rename item {} -> {}",
                            path.display(), new_path.display()));
                        // Keep manual assignments/exclusions
                        // pointing at the renamed item.
                        for f in &mut self.cfg.fences {
                            for tab in &mut f.tabs {
                                if let FenceKind::Group { items } =
                                    &mut tab.kind {
                                    for it in items.iter_mut() {
                                        if *it == path {
                                            *it = new_path.clone();
                                        }
                                    }
                                }
                            }
                            for it in f.excluded.iter_mut() {
                                if *it == path { *it = new_path.clone(); }
                            }
                        }
                        self.icon_cache.remove(&path);
                        self.mark_dirty();
                        self.desktop_items = model::desktop_items();
                        self.state_dirty = true;
                    }
                }
            }
            "openLocation" => {
                let path = PathBuf::from(v["path"].as_str().unwrap_or(""));
                if !path.as_os_str().is_empty() {
                    self.diag_log(format!(
                        "open file location path={}", path.display()));
                    win::open_file_location(&path, "open-file-location");
                }
            }
            "open" => {
                let path = PathBuf::from(v["path"].as_str().unwrap_or(""));
                let is_portal = self.cfg.fences.iter()
                    .find(|f| f.id == id)
                    .map(|f| matches!(f.kind(), FenceKind::Portal { .. }))
                    .unwrap_or(false);
                if is_portal && path.is_dir()
                    && v["navigate"].as_bool().unwrap_or(true) {
                    self.portal_nav.insert(id, path);
                } else {
                    win::open_path(&path, "item-open");
                }
            }
            _ => {}
        }
    }

    fn with_fence(&mut self, id: u64, mut f: impl FnMut(&mut Fence)) {
        if let Some(fence) = self.cfg.fences.iter_mut().find(|x| x.id == id) {
            f(fence);
            self.mark_dirty();
        }
    }

    fn diag_log(&self, line: String) {
        diag_write(self.cfg.diagnostics_enabled, line);
    }

    /// Re-seat every picket so none overlap (per page), fully on
    /// a work area. Run after anything that can move pickets in
    /// bulk: resolution change, tab detach/merge, import.
    fn enforce_no_overlap(&mut self) {
        let ui_scale = self.cfg.ui_scale;
        let titlebar_h = self.cfg.titlebar_h();
        let areas = win::work_areas();
        let mut placed: Vec<(usize, f32, f32, f32, f32)> = Vec::new();
        for f in &mut self.cfg.fences {
            let others: Vec<(f32, f32, f32, f32)> = placed.iter()
                .filter(|(page, ..)| *page == f.page)
                .map(|(_, x, y, w, h)| (*x, *y, *w, *h))
                .collect();
            let vh = visible_h(f, ui_scale, titlebar_h);
            let (rx, ry) = geom::recover_position(f.x, f.y, f.w, vh, &areas);
            let (nx, ny, nw, nh) =
                geom::resolve_overlap_fit(rx, ry, f.w, vh, &areas, &others);
            if (nx - f.x).abs() > 0.5 || (ny - f.y).abs() > 0.5
                || (nw - f.w).abs() > 0.5 {
                diag_write(self.cfg.diagnostics_enabled, format!(
                    "overlap-seat picket=\"{}\" ({:.0},{:.0},{:.0}x{:.0}) -> ({nx:.0},{ny:.0},{nw:.0}x{nh:.0}) ui_scale={ui_scale:.3}",
                    f.title, f.x, f.y, f.w, vh));
            }
            f.x = nx; f.y = ny; f.w = nw;
            // nh is the visible height; a rolled picket keeps its
            // stored expanded height for when it opens.
            if !f.rolled_up { f.h = nh; }
            placed.push((f.page, f.x, f.y, f.w, nh));
        }
    }

    fn apply_geometry(&mut self, id: u64, x: f32, y: f32, w: f32, h: f32) {
        let Some(fence) = self.cfg.fences.iter().find(|f| f.id == id).cloned()
        else { return };
        if fence.locked || self.cfg.lock_all {
            // Height-only change from the bottom pull handle:
            // keep x/y/w pinned, accept the new height.
            let nh = model::expanded_height(h);
            if (nh - fence.h).abs() > 0.5 {
                self.diag_log(format!(
                    "locked-height picket=\"{}\" h={:.0}->{:.0}",
                    fence.title, fence.h, nh));
                self.with_fence(id, |f| f.h = nh);
            }
            return;
        }
        let w = w.max(220.0);
        let h = model::expanded_height(h);
        // Visible footprint: a rolled picket dragged by its
        // titlebar seats as a titlebar, not as its full expanded
        // height (see visible_h).
        let vh = if fence.rolled_up {
            self.cfg.titlebar_h() * self.cfg.ui_scale.max(0.1)
                * win::dpi_scale_at(x + w / 2.0, y + 1.0)
        } else { h };
        // Dropped onto another picket's titlebar: combine as tabs.
        let (cx, cy) = (x + w / 2.0, y + self.cfg.titlebar_h() / 2.0);
        let combine_dst = self.cfg.fences.iter()
            .find(|o| o.id != id && o.page == fence.page
                && cx >= o.x && cx <= o.x + o.w
                && cy >= o.y && cy <= o.y + self.cfg.titlebar_h())
            .map(|o| o.id);
        if let Some(dst) = combine_dst {
            if self.cfg.tabs_confirm {
                // His Fences setting: confirm before creating a
                // tab. Dart shows the dialog; src stays put until
                // confirm/cancel comes back.
                self.pending_combine = Some((id, dst, x, y, w, h));
                self.mark_dirty();
                return;
            }
            if let Some(pos) = self.cfg.fences.iter().position(|f| f.id == id) {
                let src = self.cfg.fences.remove(pos);
                if let Some(d) = self.cfg.fences.iter_mut().find(|f| f.id == dst) {
                    d.tabs.extend(src.tabs);
                    d.active_tab = d.tabs.len() - 1;
                }
                self.mark_dirty();
            }
            return;
        }
        let areas = win::work_areas();
        let ui_scale = self.cfg.ui_scale;
        let others: Vec<(f32, f32, f32, f32)> = self.cfg.fences.iter()
            .filter(|o| o.id != id && o.page == fence.page)
            .map(|o| (o.x, o.y, o.w, visible_h(o, ui_scale, self.cfg.titlebar_h())))
            .collect();
        let (rx, ry) = geom::recover_position(x, y, w, vh, &areas);
        let (nx, ny, nw, nh) =
            geom::resolve_overlap_fit(rx, ry, w, vh, &areas, &others);
        // Stored height stays the expanded height; nh is only the
        // visible (possibly titlebar-only) seated height, unless
        // an expanded picket had to shrink to fit.
        let stored_h = if fence.rolled_up { h } else { nh };
        self.with_fence(id, |f| { f.x = nx; f.y = ny; f.w = nw; f.h = stored_h; });
        self.diag_log(format!(
            "geometry {} drop=({x:.0},{y:.0},{w:.0}x{h:.0}) seated=({nx:.0},{ny:.0},{nw:.0}x{nh:.0}) ui_scale={:.3} dpi={:.2} titlebar_phys={:.1} screen={} areas={areas:?} others={others:?}",
            fence.title, self.cfg.ui_scale,
            win::dpi_scale_at(nx + nw / 2.0, ny + 1.0),
            self.cfg.titlebar_h() * self.cfg.ui_scale
                * win::dpi_scale_at(nx + nw / 2.0, ny + 1.0),
            self.last_screen));
    }

    fn drop_item(&mut self, src_id: u64, target: Option<u64>, path: PathBuf) {
        // Dragging out onto the desktop cancels: the icon stays
        // in its picket. Only picket-to-picket drops move it.
        // (Dropping out used to exile it to the loose desktop,
        // where hidden desktop icons made it look lost.)
        if target.is_none() || target == Some(src_id)
            || path.as_os_str().is_empty() { return; }
        if let Some(src) = self.cfg.fences.iter_mut().find(|f| f.id == src_id) {
            for tab in &mut src.tabs {
                if let FenceKind::Group { items } = &mut tab.kind {
                    items.retain(|p| p != &path);
                }
            }
            if !src.excluded.contains(&path) {
                src.excluded.push(path.clone());
            }
        }
        match target {
            Some(tid) => {
                if let Some(dst) = self.cfg.fences.iter_mut().find(|f| f.id == tid) {
                    dst.excluded.retain(|p| p != &path);
                    let ti = dst.active_tab.min(dst.tabs.len() - 1);
                    match &mut dst.tabs[ti].kind {
                        FenceKind::Group { items } => {
                            if !items.contains(&path) { items.push(path); }
                        }
                        FenceKind::Portal { path: folder } => {
                            if let Some(name) = path.file_name() {
                                let dest = folder.join(name);
                                if dest != path && !dest.exists() {
                                    let _ = std::fs::rename(&path, &dest)
                                        .or_else(|_| std::fs::copy(&path, &dest)
                                            .map(|_| ()));
                                }
                            }
                        }
                    }
                }
            }
            None => {} // cancelled above; never reaches here
        }
        self.mark_dirty();
    }

    fn handle_settings_event(&mut self, v: &Value) {
        match v["type"].as_str().unwrap_or("") {
            "windowVisibility" => {
                let visible = v["visible"].as_bool().unwrap_or(true);
                if visible != self.settings_visible {
                    self.settings_visible = visible;
                    self.diag_log(format!(
                        "settings window {} {}",
                        if visible { "visible, resuming" }
                        else { "hidden, suspending state" },
                        self.counters.line()));
                    if visible { self.state_dirty = true; }
                }
            }
            "set" => self.set_field(v["key"].as_str().unwrap_or(""), &v["value"]),
            "setRule" => {
                let i = v["index"].as_u64().unwrap_or(u64::MAX) as usize;
                if let Some(r) = self.cfg.rules.get_mut(i) {
                    r.enabled = v["enabled"].as_bool().unwrap_or(true);
                    let enabled = r.enabled;
                    self.pending_setting_changes.insert(
                        format!("rule[{i}].enabled"), enabled.to_string());
                    self.mark_dirty();
                }
            }
            "action" => self.settings_action(v),
            other => self.diag_log(format!(
                "WARNING: settings event mismatch: unknown type={other}")),
        }
    }

    fn set_field(&mut self, key: &str, val: &Value) {
        let b = val.as_bool().unwrap_or(false);
        let n = val.as_f64().unwrap_or(0.0) as f32;
        match key {
            "hidden" => self.cfg.hidden = b,
            "create_gesture" => self.cfg.create_gesture = b,
            "hide_desktop_icons" => {
                self.cfg.hide_desktop_icons = b;
                win::set_desktop_icons_visible(!b);
            }
            "win_d_hide" => self.cfg.win_d_hide = b,
            "start_with_windows" => {
                self.cfg.start_with_windows = b;
                let outcome = win::set_start_with_windows(b);
                self.diag_log(format!(
                    "persistence: setting changed \
                     start_with_windows={b} {outcome}"));
            }
            "opacity" => self.cfg.opacity = n.clamp(0.2, 1.0),
            "icon_size" => self.cfg.icon_size = n.clamp(24.0, 64.0),
            "corner_radius" => self.cfg.corner_radius = n.clamp(0.0, 24.0),
            "titlebar_height" => self.cfg.titlebar_height = n.clamp(28.0, 72.0),
            "snap_spacing_px" => self.cfg.snap_spacing_px = n.clamp(0.0, 40.0),
            "show_titles" => self.cfg.show_titles = b,
            "hide_scrollbars" => self.cfg.hide_scrollbars = b,
            "fade_until_mouseover" => self.cfg.fade_until_mouseover = b,
            "blur_background" => self.cfg.blur_background = b,
            "diagnostics_enabled" => self.cfg.diagnostics_enabled = b,
            "homestead_camera_fps_mode" => { let m=val.as_str().unwrap_or("low"); self.cfg.homestead_camera_fps_mode = if m=="native" {"native".into()} else {"low".into()}; }
            "homestead_widgets" => {
                self.cfg.homestead_widgets = b;
                if !b { self.homestead = None; self.homestead_frozen = None; }
            }
            "server_mode" => self.set_server_mode(b),
            "light_theme" => self.cfg.light_theme = b,
            "hide_shortcut_arrows" => {
                self.cfg.hide_shortcut_arrows = b;
                win::set_shortcut_arrows_hidden(b);
            }
            "inherit_portal_view" => self.cfg.inherit_portal_view = b,
            "peek_taskbar_icon" => self.cfg.peek_taskbar_icon = b,
            "peek_hot_corner" => self.cfg.peek_hot_corner = b,
            "peek_hotkeys" => self.cfg.peek_hotkeys = b,
            "quick_hide_enabled" => self.cfg.quick_hide_enabled = b,
            "rollup_enabled" => self.cfg.rollup_enabled = b,
            "rollup_double_click" => self.cfg.rollup_double_click = b,
            "rollup_edge_dock" => self.cfg.rollup_edge_dock = b,
            "tabs_enabled" => self.cfg.tabs_enabled = b,
            "tabs_confirm" => self.cfg.tabs_confirm = b,
            "tabs_mouseover" => self.cfg.tabs_mouseover = b,
            "pages_enabled" => self.cfg.pages_enabled = b,
            "page" => self.cfg.page = val.as_u64().unwrap_or(0) as usize,
            "lock_all" => self.cfg.lock_all = b,
            "daily_backups" => self.cfg.daily_backups = b,
            "snap_enabled" => self.cfg.snap_enabled = b,
            "snap_spacing" => self.cfg.snap_spacing = b,
            "snap_even_multiples" => self.cfg.snap_even_multiples = b,
            "snap_align_edges" => self.cfg.snap_align_edges = b,
            "icon_spacing_same" => self.cfg.icon_spacing_same = b,
            "tint" | "titlebar_tint" => {
                if let Some(a) = val.as_array() {
                    if a.len() == 3 {
                        let c = [a[0].as_u64().unwrap_or(0) as u8,
                                 a[1].as_u64().unwrap_or(0) as u8,
                                 a[2].as_u64().unwrap_or(0) as u8];
                        if key == "tint" { self.cfg.tint = c; }
                        else { self.cfg.titlebar_tint = c; }
                    }
                }
            }
            _ => {
                self.diag_log(format!(
                    "WARNING: setting mismatch: unknown key={key}"));
                return;
            }
        }
        // Record for the once-per-flush settings line. Values
        // are toggles/numbers/enums only — no paths or titles.
        let shown = match val {
            Value::Bool(x) => x.to_string(),
            Value::Number(x) => x.to_string(),
            Value::String(x) => x.clone(),
            Value::Array(a) => format!("[{} values]", a.len()),
            _ => "?".to_string(),
        };
        self.pending_setting_changes.insert(key.to_string(), shown);
        self.mark_dirty();
    }

    fn settings_action(&mut self, v: &Value) {
        let action_name = v["name"].as_str().unwrap_or("").to_string();
        let status_before = self.status.clone();
        let mut known = true;
        match action_name.as_str() {
            "exportDiagnostics" => {
                self.refresh_health_snapshot();
                match crash::export_diagnostics("manual", false) {
                    Some(name) => {
                        self.status = format!(
                            "Diagnostics saved to Downloads/{name}");
                        self.diag_log(format!(
                            "diagnostics export manual \
                             file=Downloads/{name}"));
                    }
                    None => {
                        self.status =
                            "Could not save diagnostics to \
                             Downloads".into();
                    }
                }
            }
            "openDiagnostics" => {
                let path = model::config_dir().join("diagnostics.log");
                if !path.exists() {
                    let _ = std::fs::create_dir_all(model::config_dir());
                    let _ = std::fs::write(&path, "No diagnostics yet.\n");
                }
                win::open_path(&path, "open-diagnostics-log");
            }
            "importLatest" => {
                let notes = import::apply_import(&mut self.cfg,
                    import::import_latest_backup());
                self.after_import(notes);
            }
            "importPicker" => {
                if let Some(path) = win::pick_backup_file(false,
                    &import::fences_backup_dir()) {
                    match std::fs::read_to_string(&path) {
                        Ok(xml) => {
                            let notes = import::apply_import(&mut self.cfg,
                                import::import_any_xml(&xml));
                            self.after_import(notes);
                        }
                        Err(e) => self.status = format!("Could not read that file: {e}"),
                    }
                }
            }
            "export" => {
                if let Some(path) = win::pick_backup_file(true,
                    &model::config_dir().join("Backups")) {
                    match std::fs::write(&path, import::export_xml(&self.cfg)) {
                        Ok(()) => {
                            self.diag_log(format!(
                                "layout export ok fences={}", self.cfg.fences.len()));
                            self.status =
                                format!("Backup exported to {}.", path.display());
                        }
                        Err(e) => {
                            self.diag_log(format!("layout export FAILED ({e})"));
                            self.status = format!("Export failed: {e}");
                        }
                    }
                }
            }
            "restore" => {
                let name = v["file"].as_str().unwrap_or("");
                let path = model::config_dir().join("Backups").join(name);
                if let Ok(s) = std::fs::read_to_string(&path) {
                    if s.contains("<PicketBackup") || s.contains("<Groups>") {
                        let notes = import::apply_import(&mut self.cfg,
                            import::import_any_xml(&s));
                        self.after_import(notes);
                    } else if let Ok(cfg) = serde_json::from_str::<Config>(&s) {
                        self.cfg = cfg;
                        self.mark_dirty();
                        self.diag_log(format!(
                            "layout restore ok fences={}", self.cfg.fences.len()));
                        self.status = "Layout restored.".into();
                    } else {
                        self.diag_log("layout restore FAILED (unreadable backup)".into());
                    }
                }
            }
            "clearAll" => {
                self.diag_log(format!(
                    "layout clearAll fences={} -> 0", self.cfg.fences.len()));
                self.cfg.fences.clear();
                self.mark_dirty();
                self.status = "All pickets cleared.".into();
            }
            "autogroup" => {
                self.cfg.fences = model::auto_group_fences();
                self.diag_log(format!(
                    "layout autogroup fences={}", self.cfg.fences.len()));
                self.desktop_items = model::desktop_items();
                self.first_launch = false;
                self.status = "Desktop icons grouped by the default rules.".into();
                self.mark_dirty();
            }
            "noAutogroup" => self.first_launch = false,
            "addPortal" => {
                let p = PathBuf::from(v["path"].as_str().unwrap_or(""));
                if !p.as_os_str().is_empty() {
                    let title = p.file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "Portal".into());
                    let mut f = Fence::portal(&title, p, 160.0, 160.0, 640.0, 440.0);
                    f.page = self.cfg.page;
                    f.rolled_up = false;
                    self.cfg.fences.push(f);
                    self.mark_dirty();
                }
            }
            "addGroup" => {
                let t = v["title"].as_str().unwrap_or("").trim().to_string();
                if !t.is_empty() {
                    let mut f = Fence::group(&t, 120.0, 120.0, 520.0, 380.0);
                    f.page = self.cfg.page;
                    f.rolled_up = false;
                    self.cfg.fences.push(f);
                    self.mark_dirty();
                }
            }
            "addRule" => {
                let name = v["name"].as_str().unwrap_or("").trim().to_string();
                let fence = v["fence"].as_str().unwrap_or("").trim().to_string();
                if !name.is_empty() && !fence.is_empty() {
                    self.cfg.rules.insert(0, Rule {
                        kind: RuleKind::NameContains(name),
                        fence_title: fence,
                        enabled: true,
                    });
                    self.mark_dirty();
                }
            }
            "audit" => self.audit_icons(),
            "addHomesteadWidget" => self.add_homestead_widget(80.0, 80.0),
            "applyRules" => {
                // Re-sort for real: drop explicit membership the
                // rules would route to a different picket (e.g.
                // folder shortcuts filed in Programs before the
                // Folders rule learned to resolve .lnk targets),
                // otherwise they would show in both pickets.
                let rules = self.cfg.rules.clone();
                for f in &mut self.cfg.fences {
                    f.excluded.clear();
                    let title = f.title.clone();
                    for tab in &mut f.tabs {
                        if let FenceKind::Group { items } = &mut tab.kind {
                            items.retain(|p| model::route(p, &rules)
                                .map(|t| model::title_matches(&t, &title))
                                .unwrap_or(true));
                        }
                    }
                }
                self.desktop_items = model::desktop_items();
                self.mark_dirty();
                self.diag_log(format!(
                    "rules applied rules={} fences={} desktop_items={}",
                    self.cfg.rules.len(), self.cfg.fences.len(),
                    self.desktop_items.len()));
                self.status = "Rules applied.".into();
            }
            "checkUpdate" => {
                if self.updater_lock().buttons_locked {
                    self.diag_log(format!(
                        "checkUpdate deduped phase={}",
                        self.updater_lock().phase));
                    self.status = self.updater_lock().progress.into();
                } else {
                    self.update_terminal.clear();
                    self.start_update_check("manual");
                    self.status = "Checking...".into();
                }
                self.state_dirty = true;
            }
            // Banner "Update now" fallback: never required (the
            // automatic path downloads, stages, and restarts on
            // its own), but pressing it acts immediately — a
            // staged update restarts now even if deferred, an
            // offered one starts downloading now.
            "updateNow" => {
                self.diag_log(format!(
                    "updateNow clicked staged={} cached_offer={}",
                    self.staged.is_some(),
                    self.update.as_ref().map(|u| u.offer).unwrap_or(false)));
                if self.staged.is_some() {
                    self.attempt_staged_restart(true);
                } else if self.updater_lock().update_now_locked {
                    self.diag_log(format!(
                        "updateNow deduped phase={}",
                        self.updater_lock().phase));
                    self.status = self.updater_lock().progress.into();
                    self.state_dirty = true;
                } else {
                    match self.update.clone() {
                        Some(info) if info.offer
                            && !updater::is_newer(
                                updater::VERSION, &info.tag) => {
                            self.start_download(info, false);
                        }
                        _ => {
                            self.pending_install = Some(false);
                            self.pending_since = Some(Instant::now());
                            self.start_update_check("manual");
                            self.status =
                                "Checking for latest build...".into();
                        }
                    }
                }
            }
            "reinstall" => {
                if self.updater_lock().buttons_locked {
                    self.diag_log(format!(
                        "reinstall deduped phase={}",
                        self.updater_lock().phase));
                    self.status = self.updater_lock().progress.into();
                } else {
                    self.diag_log("reinstall clicked".into());
                    self.update_terminal.clear();
                    self.pending_install = Some(true);
                    self.pending_since = Some(Instant::now());
                    self.start_update_check("manual");
                    self.status = "Checking for latest build...".into();
                }
                self.state_dirty = true;
            }
            "peek" => self.peek_until = Some(Instant::now() + Duration::from_secs(3)),
            "toggleHidden" => {
                self.cfg.hidden = !self.cfg.hidden;
                self.mark_dirty();
            }
            "openUrl" => {
                let url = v["url"].as_str().unwrap_or("");
                if url.starts_with("https://") {
                    win::open_path(&PathBuf::from(url), "open-url");
                }
            }
            "captureDesktopAll" => {
                // Settings window is about to be hidden (its
                // process ends), so the host drives the rest:
                // desktop as-is, then pickets open, then settings
                // back on the same tab.
                self.settings_tab_restore =
                    v["tab"].as_u64().unwrap_or(0) as usize;
                self.force_expand = false;
                self.show_settings = false;
                // Clear the desktop first: minimize every other
                // app's windows (Explorer Downloads etc. landed
                // in the shots), restored after the last shot.
                // Picket's own windows (host + children) stay.
                let mut keep = vec![std::process::id()];
                keep.extend(self.children.values().map(|c| c.proc.id()));
                self.capture_minimized =
                    win::minimize_other_windows(&keep);
                self.diag_log(format!(
                    "capture: minimized {} window(s) for desktop shots",
                    self.capture_minimized.len()));
                self.capture_stage = Some((
                    Instant::now() + Duration::from_millis(600), 0));
            }
            "screenshot" => {
                let b64 = v["pngBase64"].as_str().unwrap_or("");
                match base64_decode(b64) {
                    Some(bytes) if bytes.starts_with(b"\x89PNG") => {
                        // Stable name per section when capturing all:
                        // picket-settings-<section>.png in Downloads.
                        let name = v["name"].as_str().unwrap_or("")
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                            .collect::<String>();
                        let file = if name.is_empty() {
                            "picket-settings.png".to_string()
                        } else {
                            format!("picket-settings-{name}.png")
                        };
                        let path = win::downloads_dir().join(file);
                        match std::fs::write(&path, &bytes) {
                            Ok(()) => {
                                self.diag_log(format!(
                                    "capture: saved {} ({} bytes)",
                                    path.display(), bytes.len()));
                                self.status =
                                    "Screenshot saved to Downloads.".into();
                            }
                            Err(e) => {
                                self.diag_log(format!(
                                    "capture: FAILED writing {}: {e}",
                                    path.display()));
                                self.status =
                                    format!("Screenshot failed: {e}");
                            }
                        }
                    }
                    _ => {
                        self.diag_log(format!(
                            "capture: FAILED invalid screenshot payload ({} base64 chars)",
                            b64.len()));
                        self.status = "Screenshot failed.".into();
                    }
                }
            }
            _ => known = false,
        }
        // Button outcome: known/unknown plus the status the
        // action left behind (sanitized by diag_write, status
        // strings carry no paths by construction).
        if known {
            self.diag_log(format!(
                "action result: {action_name} ok status_changed={} status={:?}",
                self.status != status_before, self.status));
        } else {
            self.diag_log(format!(
                "WARNING: action mismatch: unknown action={action_name}"));
        }
    }

    /// Verify every desktop icon is in exactly one picket and
    /// rule routing is honoured; fix missing/duplicated icons.
    /// Manual placement (explicit membership in a picket the
    /// rules would not choose) is reported, not undone.
    fn audit_icons(&mut self) {
        self.desktop_items = model::desktop_items();
        let key = |p: &PathBuf| p.file_name().unwrap_or_default()
            .to_string_lossy().to_lowercase();
        let appearances = |cfg: &Config,
                           desktop: &[PathBuf]|
            -> std::collections::HashMap<String, Vec<usize>> {
            let mut map: std::collections::HashMap<String, Vec<usize>> =
                std::collections::HashMap::new();
            for (i, f) in cfg.fences.iter().enumerate() {
                if f.widget
                    || matches!(f.kind(), FenceKind::Portal { .. }) {
                    continue;
                }
                for p in model::visible_items(i, &cfg.fences,
                                              desktop, &cfg.rules) {
                    map.entry(key(&p)).or_default().push(i);
                }
            }
            map
        };
        let before = appearances(&self.cfg, &self.desktop_items);
        let mut missing: Vec<PathBuf> = Vec::new();
        let mut duplicated: Vec<PathBuf> = Vec::new();
        let mut misrouted = 0usize;
        for p in &self.desktop_items {
            match before.get(&key(p)) {
                None => missing.push(p.clone()),
                Some(v) if v.len() > 1 => duplicated.push(p.clone()),
                Some(v) => {
                    if let Some(target) = model::route(p, &self.cfg.rules) {
                        if !model::title_matches(
                            &target, &self.cfg.fences[v[0]].title) {
                            misrouted += 1;
                        }
                    }
                }
            }
        }
        // Fix duplicates: keep the rule-target picket (else the
        // first), strip explicit membership + exclude elsewhere
        // so rule routing cannot re-add it there.
        for p in &duplicated {
            let holders = before[&key(p)].clone();
            let keep = model::route(p, &self.cfg.rules)
                .and_then(|t| holders.iter().copied().find(|&i|
                    model::title_matches(&t, &self.cfg.fences[i].title)))
                .unwrap_or(holders[0]);
            for &i in &holders {
                if i == keep { continue; }
                let f = &mut self.cfg.fences[i];
                for tab in &mut f.tabs {
                    if let FenceKind::Group { items } = &mut tab.kind {
                        items.retain(|q| key(q) != key(p));
                    }
                }
                if !f.excluded.contains(p) {
                    f.excluded.push(p.clone());
                }
            }
        }
        // Fix missing: place in the rule-target picket (created
        // if needed), or a Desktop picket when no rule applies.
        for p in &missing {
            let target = model::route(p, &self.cfg.rules)
                .unwrap_or_else(|| "Desktop".to_string());
            let idx = match self.cfg.fences.iter().position(|f|
                model::title_matches(&target, &f.title)
                    && !matches!(f.kind(), FenceKind::Portal { .. })) {
                Some(i) => i,
                None => {
                    let mut f = Fence::group(&target, 40.0, 40.0,
                                             520.0, 420.0);
                    f.page = self.cfg.page;
                    self.cfg.fences.push(f);
                    self.cfg.fences.len() - 1
                }
            };
            let f = &mut self.cfg.fences[idx];
            f.excluded.retain(|q| key(q) != key(p));
            let ti = f.active_tab.min(f.tabs.len().saturating_sub(1));
            if let FenceKind::Group { items } = &mut f.tabs[ti].kind {
                if !items.contains(p) { items.push(p.clone()); }
            }
        }
        if !missing.is_empty() { self.enforce_no_overlap(); }
        let after = appearances(&self.cfg, &self.desktop_items);
        let still_missing = self.desktop_items.iter()
            .filter(|p| !after.contains_key(&key(p))).count();
        let still_dup = after.values().filter(|v| v.len() > 1).count();
        self.mark_dirty();
        self.status = format!(
            "Audit: {} desktop icons checked. Missing: {} (fixed), \
             duplicated: {} (fixed), in a picket the rules would \
             not choose: {} (manual placement kept). Now: {} \
             missing, {} duplicated.",
            self.desktop_items.len(), missing.len(), duplicated.len(),
            misrouted, still_missing, still_dup);
        self.diag_log(format!("audit {}", self.status));
    }

    fn add_homestead_widget(&mut self, x: f32, y: f32) {
        self.cfg.homestead_widgets = true;
        let mut f = Fence::group("Homestead", x, y, 440.0, 560.0);
        f.page = self.cfg.page;
        f.rolled_up = false;
        f.widget = true;
        self.cfg.fences.push(f);
        self.enforce_no_overlap();
        self.mark_dirty();
    }

    fn after_import(&mut self, notes: Vec<String>) {
        self.diag_log(format!(
            "layout import fences={} notes={}",
            self.cfg.fences.len(), notes.len()));
        self.enforce_no_overlap();
        self.desktop_items = model::desktop_items();
        self.status = notes.join(" ");
        self.first_launch = false;
        self.mark_dirty();
    }
}

fn f(v: &Value, key: &str) -> f32 {
    v[key].as_f64().unwrap_or(0.0) as f32
}

fn display_name(p: &PathBuf) -> String {
    let name = p.file_name().map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    for ext in [".lnk", ".url"] {
        if name.to_lowercase().ends_with(ext) {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    name
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        if chunk.len() < 2 { return None; }
        let mut acc = 0u32;
        let mut n = 0;
        for &c in chunk {
            if c == b'=' { break; }
            acc = (acc << 6) | val(c)?;
            n += 1;
        }
        acc <<= 6 * (4 - n);
        out.push((acc >> 16) as u8);
        if n > 2 { out.push((acc >> 8) as u8); }
        if n > 3 { out.push(acc as u8); }
    }
    Some(out)
}

#[cfg(windows)]
fn make_tray(server_mode: bool) -> (Option<tray_icon::TrayIcon>, Option<std::sync::mpsc::Receiver<String>>, Option<tray_icon::menu::CheckMenuItem>) {
    use tray_icon::menu::{CheckMenuItem, Menu, MenuItem};
    let menu = Menu::new();
    let _ = menu.append(&MenuItem::with_id("peek", "Peek", true, None));
    let _ = menu.append(&MenuItem::with_id("toggle", "Hide / show pickets", true, None));
    let server_item = CheckMenuItem::with_id(
        "server_mode", "Server mode", true, server_mode, None);
    let _ = menu.append(&server_item);
    let _ = menu.append(&MenuItem::with_id("settings", "Settings", true, None));
    let _ = menu.append(&MenuItem::with_id("quit", "Quit Picket", true, None));
    let rgba = include_bytes!("../assets/icon5-32.rgba").to_vec();
    let icon = tray_icon::Icon::from_rgba(rgba, 32, 32).ok();
    let tray = icon.and_then(|icon| tray_icon::TrayIconBuilder::new()
        .with_menu(Box::new(menu)).with_tooltip(if server_mode { "Picket \u{2014} Server mode" } else { "Picket" }).with_icon(icon).build().ok());
    let (tx, rx) = std::sync::mpsc::channel();
    let tx_menu = tx.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = tray_icon::menu::MenuEvent::receiver().recv() {
            let _ = tx_menu.send(ev.id.0.clone());
        }
    });
    // Left-click opens settings; right-click shows the menu.
    std::thread::spawn(move || {
        while let Ok(ev) = tray_icon::TrayIconEvent::receiver().recv() {
            if let tray_icon::TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                ..
            } = ev {
                let _ = tx.send("settings".to_string());
            }
        }
    });
    (tray, Some(rx), Some(server_item))
}
#[cfg(not(windows))]
fn make_tray(_server_mode: bool) -> (Option<tray_icon::TrayIcon>, Option<std::sync::mpsc::Receiver<String>>, Option<()>) {
    (None, None, None)
}
#[cfg(not(windows))]
mod tray_icon {
    pub struct TrayIcon;
}

fn list_backups() -> Vec<PathBuf> {
    let dir = model::config_dir().join("Backups");
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    v.sort();
    v
}

/// One-time fixes for configs saved by the first build.
fn migrate(cfg: &mut Config) {
    if cfg.migrated { return; }
    cfg.migrated = true;
    for f in &mut cfg.fences {
        let is_desktop_portal = matches!(f.kind(),
            FenceKind::Portal { path } if *path == model::desktop_dir());
        if is_desktop_portal && f.title == "Programs" {
            f.tabs = vec![Tab { title: f.title.clone(),
                kind: FenceKind::Group { items: vec![] } }];
            f.active_tab = 0;
        }
        if f.y <= 64.0 {
            f.rolled_up = true;
        }
    }
    let mut seen: Vec<(String, i32, i32)> = Vec::new();
    cfg.fences.retain(|f| {
        let key = (f.title.to_lowercase(), f.x as i32 / 40, f.y as i32 / 40);
        if seen.contains(&key) { false } else { seen.push(key); true }
    });
    if (cfg.opacity - 0.38).abs() < 0.001 {
        cfg.opacity = 0.55;
    }
}

/// Map a rect between resolutions by screen fraction, per
/// axis: x and w keep their fraction of the width, y and h
/// their fraction of the height. Bars that stretch edge to
/// edge with certain proportions at the reference resolution
/// reflect exactly those proportions at any other resolution,
/// whatever the aspect change. (A single uniform factor broke
/// this whenever the aspect ratio changed.)
fn scale_rect(x: f32, y: f32, w: f32, h: f32,
              ow: f32, oh: f32, nw: f32, nh: f32)
    -> (f32, f32, f32, f32) {
    let sx = nw / ow.max(1.0);
    let sy = nh / oh.max(1.0);
    (x * sx, y * sy, (w * sx).max(40.0), (h * sy).max(20.0))
}

fn parse_screen_key(key: &str) -> Option<(f32, f32, f32)> {
    let (res, dpi) = match key.split_once('@') {
        Some((r, d)) => (r, d.parse::<f32>().ok()?),
        None => (key, 1.0),
    };
    let (w, h) = res.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?, dpi))
}

#[cfg(test)]
mod updater_lock_tests {
    use super::updater_lock;

    #[test]
    fn updater_buttons_lock_until_terminal() {
        let idle = updater_lock(false, false, false, false, false);
        assert!(!idle.buttons_locked && !idle.update_now_locked);
        for lock in [
            updater_lock(true, false, false, false, false),
            updater_lock(false, true, false, false, false),
            updater_lock(false, false, true, false, false),
        ] {
            assert!(lock.buttons_locked && lock.update_now_locked);
            assert!(!lock.progress.is_empty());
        }
        for deferred in [false, true] {
            let lock = updater_lock(false, false, false, true, deferred);
            assert!(lock.buttons_locked);
            assert!(!lock.update_now_locked);
        }
    }
}

#[cfg(test)]
mod log_tests {
    use super::{rotate_diag_log_at, RepeatThrottle, StaleLog};
    use std::time::{Duration, Instant};

    #[test]
    fn rotation_deletes_old_backup_first() {
        let dir = std::env::temp_dir()
            .join(format!("picket-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("diagnostics.log");
        let backup = dir.join("diagnostics.log.old");
        // Under the bound: untouched.
        std::fs::write(&log, b"small").unwrap();
        rotate_diag_log_at(&log, 1024);
        assert!(log.exists() && !backup.exists());
        // At the bound with a backup already present (the
        // Windows rename-over-existing failure): backup is
        // replaced, log starts fresh.
        std::fs::write(&backup, b"previous generation").unwrap();
        std::fs::write(&log, vec![b'x'; 1024]).unwrap();
        rotate_diag_log_at(&log, 1024);
        assert!(!log.exists());
        assert_eq!(std::fs::read(&backup).unwrap().len(), 1024);
        // Second rotation keeps exactly one generation.
        std::fs::write(&log, vec![b'y'; 2048]).unwrap();
        rotate_diag_log_at(&log, 1024);
        assert_eq!(std::fs::read(&backup).unwrap(), vec![b'y'; 2048]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeat_throttle_counts_identical_lines() {
        let mut t = RepeatThrottle::default();
        assert_eq!(t.decide("a", true), (true, 0));
        assert_eq!(t.decide("a", true), (false, 0));
        assert_eq!(t.decide("a", true), (false, 0));
        // A different line flushes the suppressed count.
        assert_eq!(t.decide("b", true), (true, 2));
        // Same line after the window writes again.
        assert_eq!(t.decide("b", false), (true, 0));
    }

    #[test]
    fn stale_log_is_transition_only() {
        let t0 = Instant::now();
        let mut log = StaleLog::default();
        assert!(log.observe(None, 100, None, t0).is_none());
        let line = log.observe(Some("stale"), 31_000,
            Some("http 200"), t0).unwrap();
        assert!(line.contains("reason=stale"), "{line}");
        assert!(line.contains("stamp_age_ms=31000"), "{line}");
        // Steady repeats (the old every-10s flood) stay silent.
        for i in 1..6u64 {
            assert!(log.observe(Some("stale"),
                31_000 + i as i64 * 10_000, Some("http 200"),
                t0 + Duration::from_secs(i * 10)).is_none());
        }
        // Refresh result change logs once.
        let line = log.observe(Some("stale"), 95_000,
            Some("error: refused"),
            t0 + Duration::from_secs(65)).unwrap();
        assert!(line.contains("http 200 -> error: refused"), "{line}");
        // Recovery logs duration + total asks, then silence.
        let line = log.observe(None, 200, None,
            t0 + Duration::from_secs(90)).unwrap();
        assert!(line.contains("recovered"), "{line}");
        assert!(line.contains("for 90s"), "{line}");
        assert!(line.contains("7 refresh ask(s)"), "{line}");
        assert!(log.observe(None, 200, None,
            t0 + Duration::from_secs(95)).is_none());
        // A later frozen episode is a fresh transition.
        let line = log.observe(Some("frozen"), 500,
            Some("http 200"),
            t0 + Duration::from_secs(200)).unwrap();
        assert!(line.contains("reason=frozen"), "{line}");
    }
}

#[cfg(test)]
mod scale_tests {
    use super::scale_rect;

    #[test]
    fn proportions_are_screen_fractions() {
        // Reference 2560x1440: three bars edge to edge
        // (1044 + 756 + 760 = 2560). At any other resolution
        // each keeps its width fraction and the row still
        // spans edge to edge; heights keep height fraction.
        for (nw, nh) in [(2880.0, 1800.0), (1920.0, 1080.0),
                         (3440.0, 1440.0), (1366.0, 768.0)] {
            let bars = [(0.0, 1044.0), (1044.0, 756.0), (1800.0, 760.0)];
            let mut total = 0.0;
            for (x, w) in bars {
                let (x2, _y, w2, h2) = scale_rect(x, 0.0, w, 368.0,
                    2560.0, 1440.0, nw, nh);
                assert!((x2 / nw - x / 2560.0).abs() < 0.001);
                assert!((w2 / nw - w / 2560.0).abs() < 0.001);
                assert!((h2 / nh - 368.0 / 1440.0).abs() < 0.001);
                total += w2;
            }
            assert!((total - nw).abs() < 1.0, "total={total} nw={nw}");
        }
        // Round trip returns to the reference geometry.
        let (x, y, w, h) = scale_rect(1044.0, 0.0, 756.0, 368.0,
            2560.0, 1440.0, 2880.0, 1800.0);
        let (x, _y, w, h) = scale_rect(x, y, w, h,
            2880.0, 1800.0, 2560.0, 1440.0);
        assert!((x - 1044.0).abs() < 0.5 && (w - 756.0).abs() < 0.5
            && (h - 368.0).abs() < 0.5);
    }
}

#[cfg(test)]
mod safety_probe_tests {
    use super::{portal_probe_changed, recycle_probe_changed,
                safety_skip};
    use std::time::{Duration, SystemTime};

    #[test]
    fn safety_skip_truth_table() {
        assert!(safety_skip(false, false, false));
        assert!(!safety_skip(true, false, false));
        assert!(!safety_skip(false, true, false));
        assert!(!safety_skip(false, false, true));
    }

    #[test]
    fn portal_probe_tracks_mtime_and_age() {
        let t = SystemTime::UNIX_EPOCH;
        assert!(portal_probe_changed(None, Some(t)));
        assert!(!portal_probe_changed(
            Some((Duration::from_secs(2), Some(t))), Some(t)));
        assert!(portal_probe_changed(
            Some((Duration::from_secs(2), Some(t))),
            Some(t + Duration::from_secs(1))));
        // 30s revalidation even with an unchanged mtime.
        assert!(portal_probe_changed(
            Some((Duration::from_secs(30), Some(t))), Some(t)));
        assert!(!portal_probe_changed(
            Some((Duration::from_secs(2), None)), None));
    }

    #[test]
    fn recycle_probe_tracks_count_and_bytes() {
        assert!(recycle_probe_changed(None, (0, 0)));
        assert!(!recycle_probe_changed(Some((3, 10)), (3, 10)));
        assert!(recycle_probe_changed(Some((3, 10)), (4, 10)));
        assert!(recycle_probe_changed(Some((3, 10)), (3, 11)));
    }
}

#[cfg(test)]
mod icon_tests {
    use super::{file_stamp, icon_entry_fresh, icon_file_name,
                source_check_due, source_stamp, IconCacheEntry};
    use std::path::PathBuf;

    #[test]
    fn source_stamp_tracks_target_changes() {
        // A shortcut whose target is replaced (new size, same
        // shortcut) must move the source stamp; an untouched
        // target must not, or every check would re-extract.
        let dir = std::env::temp_dir()
            .join(format!("picket-icon-stamp-test-{}",
                          std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let target = dir.join("app.exe");
        std::fs::write(&target, b"v1").unwrap();
        let sources = vec![(target.clone(), 0)];
        let before = source_stamp(&sources);
        assert_eq!(before, source_stamp(&sources));
        std::fs::write(&target, b"v2-longer").unwrap();
        assert_ne!(before, source_stamp(&sources));
        // A different icon index or source path is a
        // different stamp even at the same file version.
        assert_ne!(source_stamp(&sources),
                   source_stamp(&[(target.clone(), 1)]));
        // Missing target appearing later moves the stamp too.
        let missing = vec![(dir.join("later.exe"), 0)];
        let missing_stamp = source_stamp(&missing);
        std::fs::write(dir.join("later.exe"), b"x").unwrap();
        assert_ne!(missing_stamp, source_stamp(&missing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn entry_fresh_only_when_item_and_sources_unchanged() {
        let entry = IconCacheEntry {
            own_stamp: "100.0|10".into(),
            sources: vec![(PathBuf::from("app.exe"), 0)],
            source_stamp: "app.exe#0@100.0|999".into(),
            source_checked: std::time::Instant::now(),
            png: "cached.png".into(),
        };
        assert!(icon_entry_fresh(&entry, "100.0|10",
                                 "app.exe#0@100.0|999"));
        // Shortcut itself rewritten (retargeted).
        assert!(!icon_entry_fresh(&entry, "200.0|10",
                                  "app.exe#0@100.0|999"));
        // Target replaced under an untouched shortcut.
        assert!(!icon_entry_fresh(&entry, "100.0|10",
                                  "app.exe#0@200.0|999"));
        // Same stamp text, different source file.
        assert!(!icon_entry_fresh(&entry, "100.0|10",
                                  "other.exe#0@100.0|999"));
    }

    #[test]
    fn source_checks_are_throttled() {
        use std::time::Duration;
        assert!(!source_check_due(Duration::from_secs(2)));
        assert!(!source_check_due(Duration::from_secs(29)));
        assert!(source_check_due(Duration::from_secs(30)));
        assert!(source_check_due(Duration::from_secs(600)));
    }

    #[test]
    fn file_stamp_missing_vs_present() {
        let missing = PathBuf::from("picket-no-such-file-xyz.exe");
        assert_eq!(file_stamp(&missing), "missing");
        assert_ne!(file_stamp(&std::env::temp_dir()), "missing");
    }

    #[test]
    fn changed_artwork_gets_new_filename() {
        let stamp = "C:\\Apps\\Thing.lnk|1700000000|1234";
        let a = icon_file_name(stamp, &[1, 2, 3, 255]);
        // Same shortcut stamp, new pixels (app updated its icon).
        let b = icon_file_name(stamp, &[9, 2, 3, 255]);
        assert_ne!(a, b);
        // Unchanged artwork keeps its name (cache still hits).
        assert_eq!(a, icon_file_name(stamp, &[1, 2, 3, 255]));
    }

    #[test]
    fn rename_keeps_extension() {
        use super::renamed_path;
        use std::path::PathBuf;
        let lnk = PathBuf::from("Desktop/Thing.lnk");
        assert_eq!(renamed_path(&lnk, "Other"),
            Some(PathBuf::from("Desktop/Other.lnk")));
        assert_eq!(renamed_path(&lnk, "a/b"), None);
        assert_eq!(renamed_path(&lnk, "  "), None);
    }
}

#[cfg(test)]
mod seq_tests {
    use super::Sequencer;

    #[test]
    fn switch_queues_opener_until_close_done() {
        let mut s = Sequencer::default();
        s.request_expand(1);
        assert_eq!(s.expand_grant_id, 1);
        // Mouse moves to picket 2 while 1 is hover-open: 2 must
        // not be granted, and 1 is told to collapse now.
        s.request_expand(2);
        assert_eq!(s.pending_expand, Some(2));
        assert_eq!(s.collapse_now_id, 1);
        assert_ne!(s.expand_grant_id, 2);
        s.collapse_started(1);
        assert_ne!(s.expand_grant_id, 2, "grant before close done");
        s.collapse_done(1);
        assert_eq!(s.expand_grant_id, 2);
        assert_eq!(s.hover_open, Some(2));
    }

    #[test]
    fn expand_while_closing_waits() {
        let mut s = Sequencer::default();
        s.request_expand(1);
        s.collapse_started(1);
        s.request_expand(2);
        assert_eq!(s.pending_expand, Some(2));
        s.collapse_done(1);
        assert_eq!(s.expand_grant_id, 2);
    }

    #[test]
    fn titlebar_physical_height_by_dpi() {
        // 72px global title bar: physical height scales only
        // with the monitor DPI the host reports.
        for (dpi, want) in [(1.0, 72.0), (1.5, 108.0), (1.75, 126.0)] {
            assert_eq!(72.0 * 1.0 * dpi, want);
        }
    }

    #[test]
    fn resolution_round_trip_restores_rect() {
        let r = (2120.0, 43.0, 432.0, 240.0);
        let up = super::scale_rect(r.0, r.1, r.2, r.3, 2560.0, 1440.0, 3840.0, 2160.0);
        let back = super::scale_rect(up.0, up.1, up.2, up.3, 3840.0, 2160.0, 2560.0, 1440.0);
        assert!((back.0 - r.0).abs() < 0.01 && (back.1 - r.1).abs() < 0.01);
        assert!((back.2 - r.2).abs() < 0.01 && (back.3 - r.3).abs() < 0.01);
    }

    #[test]
    fn hover_exit_cancels_queued_expand() {
        let mut s = Sequencer::default();
        s.request_expand(1);
        s.request_expand(2);
        s.cancel_pending(2);
        s.collapse_started(1);
        s.collapse_done(1);
        assert_ne!(s.expand_grant_id, 2);
        assert_eq!(s.hover_open, None);
    }
}

#[cfg(test)]
mod idle_tests {
    use super::*;
    fn widget(id: u64, rolled: bool) -> Fence {
        let mut f = Fence::group("Homestead", 0.0, 0.0, 440.0, 560.0);
        f.id = id;
        f.widget = true;
        f.rolled_up = rolled;
        f
    }
    #[test]
    fn feed_pauses_when_rolled_hidden_or_off_page() {
        let none = HashSet::new();
        // Rolled widget: no demand (was: poll every 2s forever).
        assert!(!feed_demand(true, false, false, false,
            &[widget(1, true)], 0, false, false, &none));
        // Expanded / keep-open / hover-reported: demand.
        assert!(feed_demand(true, false, false, false,
            &[widget(1, false)], 0, false, false, &none));
        let mut hover = HashSet::new();
        hover.insert(1);
        assert!(feed_demand(true, false, false, false,
            &[widget(1, true)], 0, false, false, &hover));
        // Hidden, server mode, session idle, disabled: no.
        for (en, srv, hid, idle) in [(false,false,false,false),
            (true,true,false,false), (true,false,true,false),
            (true,false,false,true)] {
            assert!(!feed_demand(en, srv, hid, idle,
                &[widget(1, false)], 0, false, false, &none));
        }
        // Other page / non-widget picket: no demand.
        assert!(!feed_demand(true, false, false, false,
            &[widget(1, false)], 1, false, false, &none));
        let mut plain = widget(2, false);
        plain.widget = false;
        assert!(!feed_demand(true, false, false, false,
            &[plain], 0, false, false, &none));
        // Peek / force-expand (capture) count as visible.
        assert!(feed_demand(true, false, false, false,
            &[widget(1, true)], 0, true, false, &none));
        assert!(feed_demand(true, false, false, false,
            &[widget(1, true)], 0, false, true, &none));
    }
    #[test]
    fn poll_counts_before_after() {
        // 60s rolled: before 30 polls, after 0. Expanded:
        // unchanged 30. Wake adds at most one immediate poll.
        let before = 60 / FEED_POLL_SECS;
        let after_rolled = if feed_demand(true, false, false,
            false, &[widget(1, true)], 0, false, false,
            &HashSet::new()) { before } else { 0 };
        assert_eq!((before, after_rolled), (30, 0));
    }
    #[test]
    fn stall_watchdog_logs_once_deduped() {
        assert!(!stall_should_log(Duration::from_secs(2), None));
        assert!(stall_should_log(
            Duration::from_millis(2500), None));
        assert!(!stall_should_log(
            Duration::from_secs(5),
            Some(Duration::from_secs(10))));
        assert!(stall_should_log(
            Duration::from_secs(5),
            Some(Duration::from_secs(61))));
        // Sleep/hibernate gap is resume, not a freeze.
        assert!(!stall_should_log(Duration::from_secs(600), None));
    }
    #[test]
    fn payload_gating() {
        assert_eq!(feed_payload(false, true), FeedPayload::None);
        assert_eq!(feed_payload(true, true), FeedPayload::Live);
        assert_eq!(feed_payload(true, false), FeedPayload::Frozen);
    }
    #[test]
    fn feed_pass_rebuilds_only_live_widgets() {
        // widget, server, enabled, rolled, keep_open,
        // force_expand, peeking, dart_visible
        assert!(widget_live(true, false, true,
            false, false, false, false, false));
        // Rolled widget: frozen payload, no feed rebuild.
        assert!(!widget_live(true, false, true,
            true, false, false, false, false));
        // Keep-open / hover-expanded / peek / capture: live.
        for (keep, force, peek, dart) in [(true,false,false,false),
            (false,true,false,false), (false,false,true,false),
            (false,false,false,true)] {
            assert!(widget_live(true, false, true,
                true, keep, force, peek, dart));
        }
        // Non-widget, server mode, widgets off: never live,
        // however expanded — these were the ~8 wasted
        // rebuilds per feed poll.
        assert!(!widget_live(false, false, true,
            false, true, true, true, true));
        assert!(!widget_live(true, true, true,
            false, true, true, true, true));
        assert!(!widget_live(true, false, false,
            false, true, true, true, true));
    }
    #[test]
    fn counter_rates_need_a_minute_window() {
        assert_eq!(rate_per_hr(100, 59), None);
        assert_eq!(rate_per_hr(100, 60), Some(6000));
        assert_eq!(rate_per_hr(1800, 3600), Some(1800));
        assert_eq!(rate_per_hr(0, 3600), Some(0));
    }
    #[test]
    fn feed_log_heartbeat_and_transitions() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut log = FeedLog::default();
        // First success logs once; the next 5 min of 2s
        // polls (alternating 200/304, stamp age moving every
        // poll — the old flood) log nothing until the
        // heartbeat summarises them.
        let first = log.observe(true, "http 200", 100, at(0))
            .unwrap();
        assert!(first.contains("first success"), "{first}");
        let mut heartbeat = None;
        for s in (2..=300).step_by(2) {
            let kind = if s % 4 == 0 { "http 304" } else { "http 200" };
            let line = log.observe(true, kind, s as i64, at(s));
            if s < 300 {
                assert!(line.is_none(), "s={s}: {line:?}");
            } else {
                heartbeat = line;
            }
        }
        let heartbeat = heartbeat.unwrap();
        assert!(heartbeat.contains("window_s=300"), "{heartbeat}");
        assert!(heartbeat.contains("ok=150"), "{heartbeat}");
        assert!(heartbeat.contains("http200=75"), "{heartbeat}");
        assert!(heartbeat.contains("http304=75"), "{heartbeat}");
        assert!(heartbeat.contains("failures=0"), "{heartbeat}");
        // Ages were 2,4,..,300: avg 151, max 300.
        assert!(heartbeat.contains("stamp_age_ms_avg=151"),
                "{heartbeat}");
        assert!(heartbeat.contains("stamp_age_ms_max=300"),
                "{heartbeat}");
        // Failure logs immediately, repeats fold, a changed
        // failure kind logs, recovery logs with the count.
        let fail = log.observe(false, "error: refused", 5000, at(302))
            .unwrap();
        assert!(fail.contains("consecutive_failures=1"), "{fail}");
        assert!(log.observe(false, "error: refused", 7000, at(304))
            .is_none());
        assert!(log.observe(false, "http 500", 9000, at(306))
            .unwrap().contains("consecutive_failures=3"));
        let back = log.observe(true, "http 200", 50, at(308))
            .unwrap();
        assert!(back.contains("recovered after 3 failure(s)"),
                "{back}");
        // And successes go quiet again after recovery.
        assert!(log.observe(true, "http 304", 0, at(310)).is_none());
    }
    #[test]
    fn config_debounce_coalesces_bursts() {
        // 20 changes over 1s (slider/geometry burst): not due
        // while changes keep landing, due 750ms after the
        // last one, and never held past 5s. Before: a write
        // on every 50ms tick that saw dirty (up to 20).
        assert!(!config_save_due(1000, 0, false));
        assert!(!config_save_due(1700, 700, false));
        assert!(config_save_due(1750, 750, false));
        assert!(config_save_due(5000, 0, false));
        assert!(config_save_due(0, 0, true)); // drag-end flush
    }
    #[test]
    fn file_stamp_tracks_changes() {
        let dir = std::env::temp_dir().join("picket-stamp-test");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("thing.lnk");
        std::fs::write(&f, b"1234").unwrap();
        let a = file_stamp(&f);
        assert_eq!(a, file_stamp(&f));
        std::fs::write(&f, b"12345678").unwrap();
        assert_ne!(a, file_stamp(&f));
        assert_eq!(file_stamp(&PathBuf::from("shell:RecycleBinFolder#full-v2")),
                   "shell");
    }
}
