//! Spawn logging for console-capable processes the core
//! starts (window processes, console probes, shell opens, and the update helper): one diagnostics line
//! per spawn — app, child pid, parent pid, exe basename,
//! sanitized args, creation flags, trigger — so a stray
//! empty console window can be pinned to its spawn. Always
//! appended to diagnostics.log (like update lifecycle lines,
//! even with the diagnostics toggle off — a stray console is
//! exactly what the log must explain). Identical repeat
//! spawns can throttle to once a minute with a suppressed
//! count; the first spawn always logs.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub fn sanitize_arg(arg: &str) -> String {
    let a = arg.trim();
    if a.is_empty() { return "''".into(); }
    let lower = a.to_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return "<url>".into();
    }
    for key in ["password", "passwd", "token", "secret",
                "api_key", "api-key", "authorization"] {
        if lower.contains(key) { return "<redacted>".into(); }
    }
    if let Some(eq) = a.find('=') {
        if eq > 0 && !a[..eq].contains(['\\', ' ']) {
            return format!("{}={}", &a[..eq], sanitize_arg(&a[eq + 1..]));
        }
    }
    if a.contains('\n') || a.len() > 120 {
        return format!("<script len={}>", a.len());
    }
    if a.contains('\\') || a.contains('/') {
        let base = a.rsplit(['\\', '/']).next().unwrap_or("");
        let clean: String = base.chars()
            .filter(|c| c.is_ascii_alphanumeric()
                || matches!(c, '.' | '_' | '+' | '@' | '-'))
            .collect();
        return if clean.is_empty() { "<path>".into() }
               else { format!("<path>/{clean}") };
    }
    a.split_whitespace().collect::<Vec<_>>().join("_")
}

pub fn spawn_line(child_pid: Option<u32>, exe: &str,
                  args: &[&str], flags: &str, trigger: &str,
                  suppressed: u64) -> String {
    let base = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    let clean: String = base.chars()
        .filter(|c| c.is_ascii_alphanumeric()
            || matches!(c, '.' | '_' | '+' | '@' | '-'))
        .collect();
    let shown: Vec<String> = args.iter().map(|a| sanitize_arg(a)).collect();
    let mut line = format!(
        "spawn app=Picket pid={} parent_pid={} exe={} args=[{}] \
         flags={} trigger={}",
        child_pid.map(|p| p.to_string()).unwrap_or_else(|| "unknown".into()),
        std::process::id(),
        if clean.is_empty() { "<exe>".into() } else { clean },
        shown.join(" "), flags, trigger);
    if suppressed > 0 {
        line.push_str(&format!(" suppressed_repeats={suppressed}"));
    }
    line
}

/// Log one spawn. `throttle` collapses identical repeats for
/// a minute; sparse spawns pass false.
pub fn log_spawn(child_pid: Option<u32>, exe: &str, args: &[&str],
                 flags: &str, trigger: &str, throttle: bool) {
    static SEEN: Mutex<Option<HashMap<String, (Instant, u64)>>> =
        Mutex::new(None);
    let mut suppressed = 0u64;
    if throttle {
        let key = format!("{exe}|{}|{flags}|{trigger}", args.join(" "));
        let mut g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let map = g.get_or_insert_with(HashMap::new);
        match map.get_mut(&key) {
            Some((at, count)) if at.elapsed() < Duration::from_secs(60) => {
                *count += 1;
                return;
            }
            Some((at, count)) => {
                suppressed = *count;
                *at = Instant::now();
                *count = 0;
            }
            None => { map.insert(key, (Instant::now(), 0)); }
        }
    }
    let line = spawn_line(child_pid, exe, args, flags, trigger, suppressed);
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    let path = crate::model::config_dir().join("diagnostics.log");
    crate::rotate_diag_log(&path);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true).append(true).open(path) {
        let ts = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.6f");
        let _ = writeln!(f, "{ts} host {}", crate::crash::sanitize(&line));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sanitize_paths_urls_secrets() {
        assert_eq!(sanitize_arg(r"C:\Users\someone\Picket.exe"),
                   "<path>/Picket.exe");
        assert_eq!(sanitize_arg("https://example.com/x?y=1"), "<url>");
        assert_eq!(sanitize_arg("token=abc"), "<redacted>");
        assert_eq!(sanitize_arg(r"/D=C:\Users\someone\Picket"),
                   "/D=<path>/Picket");
        assert_eq!(sanitize_arg("--mode=settings"), "--mode=settings");
        assert_eq!(sanitize_arg(r"--downloads=C:\Users\someone\Downloads"),
                   "--downloads=<path>/Downloads");
    }
    #[test]
    fn line_names_everything() {
        let l = spawn_line(Some(42), r"C:\x\picket_window.exe",
            &["--mode=picket", "--id=3"], "create_no_window",
            "window-spawn", 0);
        assert!(l.contains("app=Picket pid=42"));
        assert!(l.contains("exe=picket_window.exe"));
        assert!(l.contains("flags=create_no_window trigger=window-spawn"));
        assert!(!l.contains("someone"));
    }
}
