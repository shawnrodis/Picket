use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub fences: Vec<Fence>,
    pub rules: Vec<Rule>,
    pub opacity: f32,      // 0.3..=1.0 panel opacity
    pub tint: [u8; 3],
    pub icon_size: f32,
    pub show_titles: bool,
    pub hidden: bool,
    pub page: usize,
    pub last_backup_day: String,
    pub quick_hide_enabled: bool,
    pub peek_hotkeys: bool,
    pub hide_scrollbars: bool,
    pub pages_enabled: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            fences: vec![
                Fence::portal("Programs", desktop_dir(), 40.0, 40.0, 760.0, 520.0),
                Fence::group("Files & Documents", 840.0, 40.0, 520.0, 420.0),
                Fence::group("Folders", 840.0, 500.0, 520.0, 300.0),
            ],
            rules: default_rules(),
            opacity: 0.55,
            tint: [18, 18, 24],
            icon_size: 40.0,
            show_titles: true,
            hidden: false,
            page: 0,
            last_backup_day: String::new(),
            quick_hide_enabled: false,
            peek_hotkeys: true,
            hide_scrollbars: true,
            pages_enabled: false,
        }
    }
}

pub fn desktop_dir() -> PathBuf {
    dirs::desktop_dir().unwrap_or_else(|| PathBuf::from("."))
}
pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("Picket")
}
pub fn config_path() -> PathBuf { config_dir().join("config.json") }

impl Config {
    pub fn load() -> Self {
        std::fs::read_to_string(config_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) {
        let _ = std::fs::create_dir_all(config_dir());
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(config_path(), s);
        }
    }
    /// Daily layout backup, keep most recent 7.
    pub fn daily_backup(&mut self) {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        if self.last_backup_day == today { return; }
        self.last_backup_day = today.clone();
        let dir = config_dir().join("Backups");
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(dir.join(format!("layout-{today}.json")), s);
        }
        if let Ok(rd) = std::fs::read_dir(&dir) {
            let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            files.sort();
            while files.len() > 7 {
                let _ = std::fs::remove_file(files.remove(0));
            }
        }
        self.save();
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum FenceKind {
    /// Live view of a folder.
    Portal { path: PathBuf },
    /// Desktop items assigned by rules / manually.
    Group { items: Vec<PathBuf> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tab {
    pub title: String,
    pub kind: FenceKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fence {
    pub id: u64,
    pub title: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub page: usize,
    pub rolled_up: bool,
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
}
static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);
pub fn next_id() -> u64 { NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) }

impl Fence {
    pub fn portal(title: &str, path: PathBuf, x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { id: next_id(), title: title.into(), x, y, w, h, page: 0, rolled_up: false,
               tabs: vec![Tab { title: title.into(), kind: FenceKind::Portal { path } }], active_tab: 0 }
    }
    pub fn group(title: &str, x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { id: next_id(), title: title.into(), x, y, w, h, page: 0, rolled_up: false,
               tabs: vec![Tab { title: title.into(), kind: FenceKind::Group { items: vec![] } }], active_tab: 0 }
    }
    pub fn kind(&self) -> &FenceKind {
        &self.tabs[self.active_tab.min(self.tabs.len().saturating_sub(1))].kind
    }
    pub fn items(&self, desktop: &[PathBuf], rules: &[Rule]) -> Vec<PathBuf> {
        match self.kind() {
            FenceKind::Portal { path } => list_dir(path),
            FenceKind::Group { items } => {
                let mut out: Vec<PathBuf> = items.iter().filter(|p| p.exists()).cloned().collect();
                // Rule-routed desktop items for this fence title.
                for p in desktop {
                    if route(p, rules).as_deref() == Some(self.title.as_str())
                        && !out.contains(p) {
                        out.push(p.clone());
                    }
                }
                out.sort();
                out
            }
        }
    }
}

pub fn list_dir(path: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(path)
        .map(|rd| rd.flatten().map(|e| e.path())
            .filter(|p| !p.file_name().map(|n| n.to_string_lossy().starts_with('.')).unwrap_or(false))
            .collect())
        .unwrap_or_default();
    v.sort_by_key(|p| (!p.is_dir(), p.file_name().unwrap_or_default().to_string_lossy().to_lowercase()));
    v
}

// ---------- Rules ----------
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum RuleKind {
    Folders, Documents, Images, MusicVideo, Downloads, WebLinks, ProgramShortcuts,
    NameContains(String), NameStartsEnds(String, String),
    TargetContains(String), CreatedDuring(u32, u32), CreatedOnDay(u32),
    SizeGreaterThan(u64), Extension(String),
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rule {
    pub kind: RuleKind,
    pub fence_title: String,
    pub enabled: bool,
}
pub fn default_rules() -> Vec<Rule> {
    let r = |kind, fence: &str| Rule { kind, fence_title: fence.into(), enabled: true };
    vec![
        r(RuleKind::Folders, "Folders"),
        r(RuleKind::Documents, "Files & Documents"),
        r(RuleKind::Images, "Files & Documents"),
        r(RuleKind::MusicVideo, "Files & Documents"),
        r(RuleKind::Downloads, "Files & Documents"),
        r(RuleKind::WebLinks, "Programs"),
        r(RuleKind::ProgramShortcuts, "Programs"),
    ]
}
fn ext(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}
pub fn matches(p: &Path, kind: &RuleKind) -> bool {
    let e = ext(p);
    let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    match kind {
        RuleKind::Folders => p.is_dir(),
        RuleKind::Documents => matches!(e.as_str(),
            "doc"|"docx"|"pdf"|"txt"|"md"|"rtf"|"xls"|"xlsx"|"csv"|"ppt"|"pptx"|"odt"|"ods"|"odp"),
        RuleKind::Images => matches!(e.as_str(),
            "png"|"jpg"|"jpeg"|"gif"|"bmp"|"webp"|"svg"|"ico"|"tif"|"tiff"|"heic"),
        RuleKind::MusicVideo => matches!(e.as_str(),
            "mp3"|"wav"|"flac"|"ogg"|"m4a"|"mp4"|"mkv"|"avi"|"mov"|"webm"|"wmv"),
        RuleKind::Downloads => matches!(e.as_str(),
            "zip"|"rar"|"7z"|"tar"|"gz"|"iso"|"msi"|"crdownload"|"part"),
        RuleKind::WebLinks => e == "url",
        RuleKind::ProgramShortcuts => matches!(e.as_str(), "lnk"|"exe"|"bat"|"cmd"),
        RuleKind::NameContains(s) => name.contains(&s.to_lowercase()),
        RuleKind::NameStartsEnds(a, b) =>
            (!a.is_empty() && name.starts_with(&a.to_lowercase()))
            || (!b.is_empty() && name.ends_with(&b.to_lowercase())),
        RuleKind::TargetContains(s) => crate::win::shortcut_target(p)
            .map(|t| t.to_lowercase().contains(&s.to_lowercase())).unwrap_or(false),
        RuleKind::CreatedDuring(h1, h2) => created_hour(p)
            .map(|h| if h1 <= h2 { h >= *h1 && h < *h2 } else { h >= *h1 || h < *h2 })
            .unwrap_or(false),
        RuleKind::CreatedOnDay(d) => created_weekday(p) == Some(*d),
        RuleKind::SizeGreaterThan(n) =>
            std::fs::metadata(p).map(|m| m.len() > *n).unwrap_or(false),
        RuleKind::Extension(x) => e == x.trim_start_matches('.').to_lowercase(),
    }
}
fn created(p: &Path) -> Option<chrono::DateTime<chrono::Local>> {
    let t = std::fs::metadata(p).ok()?.created().ok()?;
    Some(chrono::DateTime::<chrono::Local>::from(t))
}
fn created_hour(p: &Path) -> Option<u32> {
    use chrono::Timelike;
    created(p).map(|d| d.hour())
}
fn created_weekday(p: &Path) -> Option<u32> {
    use chrono::Datelike;
    created(p).map(|d| d.weekday().num_days_from_sunday())
}
/// First matching enabled rule wins; None = general desktop.
pub fn route(p: &Path, rules: &[Rule]) -> Option<String> {
    rules.iter().filter(|r| r.enabled && matches(p, &r.kind))
        .map(|r| r.fence_title.clone()).next()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn routing() {
        let rules = default_rules();
        assert_eq!(route(Path::new("C:/d/report.pdf"), &rules).as_deref(), Some("Files & Documents"));
        assert_eq!(route(Path::new("C:/d/game.lnk"), &rules).as_deref(), Some("Programs"));
        assert_eq!(route(Path::new("C:/d/site.url"), &rules).as_deref(), Some("Programs"));
        assert_eq!(route(Path::new("C:/d/pic.png"), &rules).as_deref(), Some("Files & Documents"));
        assert_eq!(route(Path::new("C:/d/thing.xyz"), &rules), None);
    }
    #[test]
    fn name_rule_first() {
        let mut rules = vec![Rule { kind: RuleKind::NameContains("Recycle".into()),
            fence_title: "Folders".into(), enabled: true }];
        rules.extend(default_rules());
        assert_eq!(route(Path::new("C:/d/Recycle notes.pdf"), &rules).as_deref(), Some("Folders"));
    }
}
