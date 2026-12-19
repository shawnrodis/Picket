//! Smooth silent updates, same pattern as File Namer AI v1.4.12:
//! patch detection via asset fingerprint (name|size|updated_at|
//! digest), download verified by size + MZ + SHA-256 when GitHub
//! provides a digest, then a helper copy of this exe waits for this process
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
    // Exact asset only: an any-.exe fallback could fingerprint (and
    // install) some other file attached to the release.
    let expected = format!("Picket-Setup-{}.exe", tag);
    let asset = v["assets"].as_array()?.iter()
        .find(|a| a["name"].as_str() == Some(expected.as_str()))?;
    let name = asset["name"].as_str().unwrap_or_default();
    let size = asset["size"].as_u64().unwrap_or(0);
    let updated = asset["updated_at"].as_str().unwrap_or_default();
    let digest = asset["digest"].as_str().unwrap_or_default().to_string();
    let fingerprint = format!("{name}|{size}|{updated}|{digest}");
    let mut installed = read_marker("installed-update.txt");
    let newer = is_newer(&tag, VERSION);
    let same = !newer && !is_newer(VERSION, tag.trim_start_matches('v'));
    if needs_baseline(VERSION, &tag, &installed) {
        // First run with patch detection, or this version was
        // installed by hand (marker still describes the old
        // version): record the current asset as the baseline
        // instead of offering it as a phantom patch.
        let _ = std::fs::create_dir_all(crate::model::config_dir());
        let _ = std::fs::write(marker("installed-update.txt"), &fingerprint);
        installed = fingerprint.clone();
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
            .arg(&installer).arg(&install_dir).arg(&exe)
            .arg(&pending).arg(&installed)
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
    Err("Update staged but could not start silently".into())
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

#[cfg(test)]
mod tests {
    use super::{fingerprint_version, is_newer, needs_baseline};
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
}

/// --apply-update <pid> <installer> <instdir> <exe> <pending> <marker>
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
    // Wait for the old host to exit (max 60s).
    if let Ok(pid) = pid.parse::<u32>() {
        for _ in 0..120 {
            if !process_alive(pid) { break; }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
    std::thread::sleep(std::time::Duration::from_secs(1));
    let ok = std::process::Command::new(installer)
        .arg("/S").arg(format!("/D={instdir}"))
        .status().map(|s| s.success()).unwrap_or(false);
    if ok {
        let _ = std::fs::rename(pending, marker);
        let _ = std::fs::remove_file(installer);
    } else {
        let _ = std::fs::remove_file(pending);
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--tray");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let _ = cmd.spawn();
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
