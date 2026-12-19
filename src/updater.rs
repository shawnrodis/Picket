//! Smooth silent updates, same pattern as File Namer AI v1.4.12:
//! patch detection via asset fingerprint (name|size|updated_at|
//! digest), download verified by size + MZ + SHA-256 when GitHub
//! provides a digest, then a batch helper waits for this process
//! to exit, runs the NSIS installer silently (/S) into the current
//! install folder, promotes the pending marker, and relaunches.
//! No installer UI walkthrough.
use std::sync::mpsc::{channel, Receiver};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/shawnrodis/Picket/releases/latest";

#[derive(Clone, Debug)]
pub struct UpdateInfo {
    pub tag: String,
    pub is_newer: bool,
    pub offer: bool,
    pub installer_url: String,
    pub size: u64,
    pub fingerprint: String,
    pub digest: String,
}

fn marker(name: &str) -> std::path::PathBuf {
    crate::model::config_dir().join(name)
}
fn read_marker(name: &str) -> String {
    std::fs::read_to_string(marker(name)).unwrap_or_default().trim().to_string()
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
    let expected = format!("Picket-Setup-{}.exe", tag);
    let asset = v["assets"].as_array()?.iter()
        .find(|a| a["name"].as_str() == Some(expected.as_str()))
        .or_else(|| v["assets"].as_array()?.iter()
            .find(|a| a["name"].as_str().map(|n| n.ends_with(".exe")).unwrap_or(false)))?;
    let name = asset["name"].as_str().unwrap_or_default();
    let size = asset["size"].as_u64().unwrap_or(0);
    let updated = asset["updated_at"].as_str().unwrap_or_default();
    let digest = asset["digest"].as_str().unwrap_or_default().to_string();
    let fingerprint = format!("{name}|{size}|{updated}|{digest}");
    let installed = read_marker("installed-update.txt");
    let newer = is_newer(&tag, VERSION);
    let same = !newer && !is_newer(VERSION, tag.trim_start_matches('v'));
    // First run with patch detection: record baseline, don't offer.
    if installed.is_empty() && same {
        let _ = std::fs::create_dir_all(crate::model::config_dir());
        let _ = std::fs::write(marker("installed-update.txt"), &fingerprint);
    }
    let patch = same && !installed.is_empty() && fingerprint != installed;
    Some(UpdateInfo {
        is_newer: newer,
        offer: newer || patch,
        tag,
        installer_url: asset["browser_download_url"].as_str()?.to_string(),
        size,
        fingerprint,
        digest,
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn path_safe(p: &str) -> bool {
    !p.is_empty() && !p.contains('"') && !p.contains('%')
        && !p.contains('\n') && !p.contains('\r')
}

/// Download, verify, stage silent install + relaunch helper.
/// Caller exits the app after Ok.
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
    if let Some(hex) = info.digest.to_lowercase().strip_prefix("sha256:") {
        if hex.len() == 64 && sha256_hex(&bytes) != hex {
            return Err("Download failed (checksum)".into());
        }
    }
    let installer = std::env::temp_dir().join("Picket-Setup-update.exe");
    std::fs::write(&installer, &bytes).map_err(|e| e.to_string())?;
    let _ = std::fs::create_dir_all(crate::model::config_dir());
    let pending = marker("pending-update.txt");
    let installed = marker("installed-update.txt");
    let _ = std::fs::write(&pending, &info.fingerprint);
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let install_dir = exe.parent().ok_or("no install dir")?.to_path_buf();
        let paths = [installer.to_string_lossy().to_string(),
            install_dir.to_string_lossy().to_string(),
            exe.to_string_lossy().to_string(),
            pending.to_string_lossy().to_string(),
            installed.to_string_lossy().to_string()];
        if paths.iter().all(|p| path_safe(p)) {
            let bat = format!(
                "@echo off\r\nsetlocal\r\n\
                 set \"PID={}\"\r\nset \"INSTALLER={}\"\r\nset \"INSTDIR={}\"\r\n\
                 set \"EXE={}\"\r\nset \"PENDING={}\"\r\nset \"MARKER={}\"\r\n\
                 powershell -NoProfile -Command \"try {{ Wait-Process -Id %PID% -Timeout 60 -ErrorAction Stop }} catch {{}}\" >nul 2>&1\r\n\
                 timeout /t 1 /nobreak >nul\r\n\
                 start /wait \"\" \"%INSTALLER%\" /S /D=%INSTDIR%\r\n\
                 if errorlevel 1 goto failed\r\n\
                 move /Y \"%PENDING%\" \"%MARKER%\" >nul 2>&1\r\n\
                 del \"%INSTALLER%\" >nul 2>&1\r\n\
                 goto relaunch\r\n:failed\r\n\
                 del \"%PENDING%\" >nul 2>&1\r\n:relaunch\r\n\
                 start \"\" \"%EXE%\" --tray\r\n\
                 del \"%~f0\"\r\n",
                std::process::id(), paths[0], paths[1], paths[2], paths[3], paths[4]);
            let bat_path = std::env::temp_dir().join("picket-update.bat");
            std::fs::write(&bat_path, bat).map_err(|e| e.to_string())?;
            // Hidden console: CREATE_NO_WINDOW, no `start /min`
            // wrapper (that flashed a minimized prompt).
            let mut cmd = std::process::Command::new("cmd");
            cmd.arg("/C").arg(&bat_path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            cmd.spawn().map_err(|e| e.to_string())?;
            return Ok(());
        }
    }
    Err("Update staged but could not start silently".into())
}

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
        assert!(!is_newer("v0.1.0", "0.2.0"));
    }
}
