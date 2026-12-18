//! Update check against GitHub releases. Same pattern as the other
//! apps: check on opening, banner if a patched/newer build exists,
//! Reinstall / patch installs the latest over the current copy.
use std::sync::mpsc::{channel, Receiver};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/shawnrodis/Picket/releases/latest";

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub tag: String,
    pub is_newer: bool,
    pub installer_url: String,
    pub size: u64,
}

pub fn check_async() -> Receiver<Option<UpdateInfo>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || { let _ = tx.send(check()); });
    rx
}

fn check() -> Option<UpdateInfo> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("Picket").timeout(std::time::Duration::from_secs(15)).build().ok()?;
    let v: serde_json::Value = client.get(LATEST).send().ok()?.json().ok()?;
    let tag = v["tag_name"].as_str()?.to_string();
    let asset = v["assets"].as_array()?.iter()
        .find(|a| a["name"].as_str().map(|n| n.ends_with(".exe")).unwrap_or(false))?;
    Some(UpdateInfo {
        is_newer: is_newer(&tag, VERSION),
        tag,
        installer_url: asset["browser_download_url"].as_str()?.to_string(),
        size: asset["size"].as_u64().unwrap_or(0),
    })
}

/// Download installer, verify size + MZ header, launch it elevated
/// via a delayed script, then exit so files can be replaced.
pub fn download_and_install(info: &UpdateInfo) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("Picket").timeout(std::time::Duration::from_secs(180)).build()
        .map_err(|e| e.to_string())?;
    let bytes = client.get(&info.installer_url).send()
        .map_err(|_| "Download failed".to_string())?
        .bytes().map_err(|_| "Download failed".to_string())?;
    if bytes.len() < 2 || &bytes[..2] != b"MZ"
        || (info.size > 0 && bytes.len() as u64 != info.size) {
        return Err("Download failed".into());
    }
    let path = std::env::temp_dir().join("Picket-Setup.exe");
    std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        // Delayed launch so this process can exit first; NSIS asks
        // for elevation itself if it needs it.
        let script = format!(
            "Start-Sleep -Milliseconds 800; Start-Process '{}' -Verb RunAs",
            path.display());
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .spawn();
    }
    Ok(())
}

/// True only when `tag` is a strictly newer version than `current`.
/// Same version = patched build, offered via Reinstall / patch only.
pub fn is_newer(tag: &str, current: &str) -> bool {
    fn parse(v: &str) -> Vec<u64> {
        v.trim_start_matches('v').split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().unwrap_or(0)).collect()
    }
    parse(tag) > parse(current)
}

#[cfg(test)]
mod tests {
    use super::is_newer;
    #[test]
    fn version_compare() {
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(is_newer("v0.1.1", "0.1.0"));
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(!is_newer("v0.1.0", "0.2.0"));
    }
}
