//! Crash reports: a panic writes a timestamped report to the
//! user's real Downloads folder (Windows known-folder path via
//! `dirs`, so a redirected Downloads is honoured) and leaves a
//! line in diagnostics.log naming the file. Version/build,
//! panic message and location, backtrace when available, and
//! the recent diagnostics tail — sanitized, never overwriting.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

pub const BUILD_STAMP: &str = match option_env!("PICKET_BUILD_STAMP") {
    Some(s) => s,
    None => "unknown",
};

static INSTALLED: AtomicBool = AtomicBool::new(false);
static WRITING: AtomicBool = AtomicBool::new(false);

/// Latest health summary from the host (version/build/OS/
/// uptime/update status), refreshed periodically and before
/// an export, so crash reports and diagnostics exports lead
/// with it even though this module does not own that state.
static HEALTH_SNAPSHOT: std::sync::Mutex<String> =
    std::sync::Mutex::new(String::new());

pub fn set_health_snapshot(line: String) {
    if let Ok(mut slot) = HEALTH_SNAPSHOT.lock() {
        *slot = line;
    }
}

/// One-line health summary placed FIRST in every copied or
/// shared log. Pure: fields flattened and capped, missing
/// values say unknown instead of guessing.
pub fn health_summary_line(
    version: &str, build: &str, os: &str,
    uptime_secs: Option<u64>, update_status: &str,
) -> String {
    fn clean(v: &str, max: usize) -> String {
        let flat = v.split_whitespace().collect::<Vec<_>>().join(" ");
        let s = if flat.is_empty() { "unknown".to_string() } else { flat };
        if s.chars().count() > max {
            format!("{}…", s.chars().take(max - 1).collect::<String>())
        } else { s }
    }
    let uptime = match uptime_secs {
        None => "unknown".to_string(),
        Some(secs) if secs < 120 => format!("{secs}s"),
        Some(secs) if secs < 7200 => format!("{}m", secs / 60),
        Some(secs) => format!("{:.1}h", secs as f64 / 3600.0),
    };
    format!(
        "health: app=Picket version={} build={} os={} \
         uptime={} update={}",
        clean(version, 24), clean(build, 64), clean(os, 80),
        uptime, clean(update_status, 120))
}

/// The health line for a crash/export right now: the host
/// snapshot when set, else a fallback naming what this
/// module knows (uptime/update unknown, never guessed).
pub fn health_line() -> String {
    if let Ok(slot) = HEALTH_SNAPSHOT.lock() {
        if !slot.is_empty() {
            return slot.clone();
        }
    }
    health_summary_line(
        env!("CARGO_PKG_VERSION"), BUILD_STAMP,
        &format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        None, "unknown")
}

/// Redact home paths (username), IP addresses (loopback kept),
/// and credential-looking key=value pairs from a log line.
pub fn sanitize(line: &str) -> String {
    let mut s = line.to_string();
    for marker in ["/Users/", "/home/", "\\Users\\"] {
        let sep = if marker.starts_with('\\') { '\\' } else { '/' };
        let mut search = 0;
        while let Some(rel) = s[search..].find(marker) {
            let name_start = search + rel + marker.len();
            let name_end = s[name_start..].find(sep)
                .map(|i| name_start + i).unwrap_or(s.len());
            if name_end > name_start && &s[name_start..name_end] != "[user]" {
                s.replace_range(name_start..name_end, "[user]");
            }
            search = name_start + "[user]".len();
            if search >= s.len() { break; }
        }
    }
    // IPv4 (loopback / unspecified kept).
    {
        let bytes = s.as_bytes();
        let text = s.as_str();
        let mut out = String::with_capacity(s.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_digit()
                && (i == 0 || !(bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.'))
            {
                let mut parts = 0;
                let mut j = i;
                let mut ok = true;
                while parts < 4 {
                    let start = j;
                    while j < bytes.len() && bytes[j].is_ascii_digit() && j - start < 3 {
                        j += 1;
                    }
                    if j == start
                        || text[start..j].parse::<u16>().map(|v| v > 255).unwrap_or(true) {
                        ok = false;
                        break;
                    }
                    parts += 1;
                    if parts < 4 {
                        if j < bytes.len() && bytes[j] == b'.' { j += 1; } else { break; }
                    }
                }
                if ok && parts == 4
                    && (j >= bytes.len() || !(bytes[j].is_ascii_digit() || bytes[j] == b'.'))
                {
                    let ip = &text[i..j];
                    out.push_str(if ip == "127.0.0.1" || ip == "0.0.0.0" {
                        ip
                    } else {
                        "[ip]"
                    });
                    i = j;
                    continue;
                }
            }
            let ch_len = text[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            out.push_str(&text[i..i + ch_len]);
            i += ch_len;
        }
        s = out;
    }
    // credential-looking key=value
    for key in ["password", "passwd", "token", "secret", "api_key"] {
        let mut search = 0;
        // Lowercase copy refreshed each pass: replacements change
        // lengths, so offsets from a stale copy would misalign.
        while let Some(rel) = s[search..].to_ascii_lowercase()
            .find(&format!("{key}=")) {
            let value_start = search + rel + key.len() + 1;
            let value_end = s[value_start..]
                .find(|c: char| c.is_whitespace() || c == '&' || c == '"' || c == ',')
                .map(|i| value_start + i).unwrap_or(s.len());
            if value_end > value_start {
                s.replace_range(value_start..value_end, "[redacted]");
            }
            search = value_start + "[redacted]".len();
            if search >= s.len() { break; }
        }
    }
    s
}

fn report_dir() -> PathBuf {
    crate::win::downloads_dir()
}

fn unique_path(dir: &std::path::Path, stamp: &str) -> Option<PathBuf> {
    for n in 0..100u32 {
        let name = if n == 0 {
            format!("Picket-crash-{stamp}.log")
        } else {
            format!("Picket-crash-{stamp}-{n}.log")
        };
        let path = dir.join(name);
        if !path.exists() {
            return Some(path);
        }
    }
    None
}

fn log_tail() -> String {
    let path = crate::model::config_dir().join("diagnostics.log");
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(200);
    lines[start..].join("\n")
}

/// Write one crash report; returns the file name (not the full
/// path — diagnostics never carry a username).
pub fn write_report(kind: &str, detail: &str) -> Option<String> {
    if WRITING.swap(true, Ordering::SeqCst) {
        return None;
    }
    let result = std::panic::catch_unwind(|| write_report_inner(kind, detail))
        .ok().flatten();
    WRITING.store(false, Ordering::SeqCst);
    result
}

fn write_report_inner(kind: &str, detail: &str) -> Option<String> {
    let dir = report_dir();
    let _ = std::fs::create_dir_all(&dir);
    let now = chrono::Local::now();
    let stamp = format!("{}-{:03}",
        now.format("%Y%m%d-%H%M%S"), now.timestamp_subsec_millis());
    let path = unique_path(&dir, &stamp)?;
    let thread = std::thread::current();
    let mut body = String::new();
    body.push_str(&health_line());
    body.push('\n');
    body.push_str("Picket crash report\n");
    body.push_str(&format!("time: {}\n", now.format("%Y-%m-%d %H:%M:%S%.3f %:z")));
    body.push_str(&format!("version: {}\n", env!("CARGO_PKG_VERSION")));
    body.push_str(&format!("build: {BUILD_STAMP}\n"));
    body.push_str(&format!("os: {} {}\n",
        std::env::consts::OS, std::env::consts::ARCH));
    body.push_str(&format!("kind: {kind}\n"));
    body.push_str(&format!("thread: {}\n",
        thread.name().unwrap_or("(unnamed)")));
    body.push_str(&format!("detail: {}\n", sanitize(detail)));
    let backtrace = std::backtrace::Backtrace::force_capture();
    body.push_str(&format!("\nbacktrace:\n{}\n", sanitize(&backtrace.to_string())));
    body.push_str("\nrecent diagnostics log:\n");
    body.push_str(&sanitize(&log_tail()));
    body.push('\n');
    let mut f = std::fs::OpenOptions::new()
        .write(true).create_new(true).open(&path).ok()?;
    f.write_all(body.as_bytes()).ok()?;
    let _ = f.sync_all();
    let name = path.file_name()?.to_string_lossy().into_owned();
    crate::updater::update_log(format!(
        "crash: {kind} — report written to Downloads/{name}"));
    Some(name)
}

/// Export a diagnostics copy to the user's Downloads folder
/// (known folder via dirs/win::downloads_dir — never a
/// hardcoded path), treated like a crash report: timestamped
/// `Picket-diagnostics-<stamp>-<reason>.log`, sanitized,
/// bounded to the newest 500 lines, never overwriting.
/// Automatic exports (missing exe / quarantine suspected,
/// update failure) throttle to one per reason per day via a
/// marker in the config dir, so a persistent fault does not
/// fill Downloads on every launch; manual export always
/// writes. Returns the file name for the log/status line.
pub fn export_diagnostics(reason: &str, automatic: bool)
    -> Option<String>
{
    let now = chrono::Local::now();
    if automatic {
        let marker = crate::model::config_dir()
            .join(format!("diag-export-{reason}.txt"));
        if let Ok(text) = std::fs::read_to_string(&marker) {
            if let Ok(last) = text.trim().parse::<i64>() {
                if now.timestamp() - last < 24 * 3600 {
                    return None;
                }
            }
        }
        let _ = std::fs::create_dir_all(
            crate::model::config_dir());
        let _ = std::fs::write(&marker,
            now.timestamp().to_string());
    }
    let dir = report_dir();
    let _ = std::fs::create_dir_all(&dir);
    let stamp = format!("{}-{:03}",
        now.format("%Y%m%d-%H%M%S"),
        now.timestamp_subsec_millis());
    let mut path = None;
    for n in 0..100u32 {
        let name = if n == 0 {
            format!("Picket-diagnostics-{stamp}-{reason}.log")
        } else {
            format!("Picket-diagnostics-{stamp}-{reason}-{n}.log")
        };
        let candidate = dir.join(name);
        if !candidate.exists() { path = Some(candidate); break; }
    }
    let path = path?;
    let text = std::fs::read_to_string(
        crate::model::config_dir().join("diagnostics.log"))
        .unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(500);
    let mut body = String::new();
    body.push_str(&health_line());
    body.push('\n');
    body.push_str("Picket diagnostics export\n");
    body.push_str(&format!("time: {}\n",
        now.format("%Y-%m-%d %H:%M:%S%.3f %:z")));
    body.push_str(&format!("version: {}\n",
        env!("CARGO_PKG_VERSION")));
    body.push_str(&format!("build: {BUILD_STAMP}\n"));
    body.push_str(&format!("reason: {reason}\n"));
    body.push_str(&format!(
        "log: newest {} of {} lines (sanitized)\n\n",
        lines.len() - start, lines.len()));
    for line in &lines[start..] {
        body.push_str(&sanitize(line));
        body.push('\n');
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true).create_new(true).open(&path).ok()?;
    f.write_all(body.as_bytes()).ok()?;
    let _ = f.sync_all();
    let name = path.file_name()?.to_string_lossy().into_owned();
    crate::updater::update_log(format!(
        "diagnostics export reason={reason} \
         automatic={automatic} written to Downloads/{name}"));
    Some(name)
}

/// Install the panic hook once, chaining the previous hook.
pub fn install() {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info.location()
            .map(|l| format!(" at {}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_default();
        let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "panic (non-string payload)".to_string()
        };
        let _ = write_report("panic", &format!("{message}{location}"));
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_redacts_paths_and_ips() {
        assert_eq!(
            sanitize("delete C:\\Users\\someone\\Desktop\\a.lnk ok=true"),
            "delete C:\\Users\\[user]\\Desktop\\a.lnk ok=true");
        assert_eq!(sanitize("feed 127.0.0.1:18780 http 200"),
            "feed 127.0.0.1:18780 http 200");
        assert_eq!(sanitize("host 192.168.1.5 down"), "host [ip] down");
        assert_eq!(sanitize("token=abc123 done"), "token=[redacted] done");
    }

    #[test]
    fn health_line_carries_version_build_os_uptime_update() {
        let line = health_summary_line(
            "1.3.0", "abc123", "Windows 11 build 26100",
            Some(5400), "up to date");
        assert!(line.starts_with("health: app=Picket "), "{line}");
        assert!(line.contains("version=1.3.0"), "{line}");
        assert!(line.contains("build=abc123"), "{line}");
        assert!(line.contains("os=Windows 11"), "{line}");
        assert!(line.contains("uptime=1.5h"), "{line}");
        assert!(line.contains("update=up to date"), "{line}");
        assert!(!line.contains('\n'), "{line}");
    }

    #[test]
    fn unique_path_never_overwrites() {
        let dir = std::env::temp_dir()
            .join(format!("picket-crash-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let first = unique_path(&dir, "20261227-010203-004").unwrap();
        std::fs::write(&first, "x").unwrap();
        let second = unique_path(&dir, "20261227-010203-004").unwrap();
        assert_ne!(first, second);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
