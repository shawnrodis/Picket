use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub fences: Vec<Fence>,
    pub rules: Vec<Rule>,
    pub opacity: f32,      // 0.3..=1.0 panel opacity
    pub tint: [u8; 3],
    #[serde(default = "default_titlebar_tint")]
    pub titlebar_tint: [u8; 3],
    #[serde(default)]
    pub lock_all: bool,
    pub icon_size: f32,
    pub show_titles: bool,
    pub hidden: bool,
    pub page: usize,
    pub last_backup_day: String,
    pub quick_hide_enabled: bool,
    pub peek_hotkeys: bool,
    pub hide_scrollbars: bool,
    pub pages_enabled: bool,
    pub hide_desktop_icons: bool,
    pub create_gesture: bool,
    pub inherit_portal_view: bool,
    pub peek_taskbar_icon: bool,
    pub peek_hot_corner: bool,
    pub rollup_enabled: bool,
    pub rollup_double_click: bool,
    pub rollup_edge_dock: bool,
    pub tabs_enabled: bool,
    pub tabs_confirm: bool,
    pub tabs_mouseover: bool,
    pub daily_backups: bool,
    pub snap_enabled: bool,
    pub snap_spacing: bool,
    pub snap_spacing_px: f32,
    pub snap_even_multiples: bool,
    pub snap_align_edges: bool,
    pub icon_spacing_same: bool,
    pub fade_until_mouseover: bool,
    pub hide_shortcut_arrows: bool,
    pub blur_background: bool,
    pub corner_radius: f32,
    /// Global title-bar height, logical px (all pickets).
    #[serde(default = "default_titlebar_height")]
    pub titlebar_height: f32,
    pub light_theme: bool,
    pub win_d_hide: bool,
    #[serde(default = "default_true")]
    pub start_with_windows: bool,
    #[serde(default = "default_true")]
    pub diagnostics_enabled: bool,
    /// Server mode (tray toggle, like Homestead): low-power
    /// behaviour only — slower polling, no animations, widget
    /// data paused, near-idle while locked/disconnected. The
    /// underlying prefs are untouched and restored when off.
    #[serde(default)]
    pub server_mode: bool,
    /// Homestead widgets: poll the local Homestead app for
    /// weather/car/thermostat/camera/device data. On by
    /// default; harmless when Homestead is not running.
    #[serde(default)]
    pub homestead_widgets: bool,
    /// Homestead camera frame rate, same options/default as Homestead: "low" (12 fps, default) or "native".
    #[serde(default = "default_cam_fps_mode")]
    pub homestead_camera_fps_mode: String,
    pub layouts: std::collections::HashMap<String, Vec<Fence>>,
    /// UI scale for the current resolution (1.0 at the
    /// resolution the layout was authored at). Resolution
    /// changes scale geometry and UI together so title bars
    /// and widgets keep their screen fraction (Parsec client
    /// resolution vs the local display, same 96 dpi).
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f32,
    #[serde(default)]
    pub layout_scales: std::collections::HashMap<String, f32>,
    /// Screen key the current fences were authored at, persisted
    /// so a restart after a resolution change (update relaunch
    /// under Parsec) still scales instead of adopting the new
    /// resolution as-is.
    #[serde(default)]
    pub layout_screen: String,
    /// Saved per-resolution layouts from before the scaling
    /// repairs are poisoned (wrong proportions restore forever);
    /// cleared once when this flips true.
    #[serde(default)]
    pub layout_memory_v2: bool,
    /// Loose Recycle Bin top-left (physical px) after the
    /// user drags it; None = default bottom-left. Snapped
    /// to the bin grid and clamped inside a work area on
    /// every placement, so a stale spot from another
    /// resolution/DPI settles instead of stranding.
    #[serde(default)]
    pub recycle_pos: Option<[f32; 2]>,
    pub migrated: bool,
}
impl Config {
    /// Global title-bar height, clamped to the slider range.
    pub fn titlebar_h(&self) -> f32 {
        if self.titlebar_height.is_finite() && self.titlebar_height > 0.0 {
            self.titlebar_height.clamp(28.0, 72.0)
        } else {
            34.0
        }
    }
}
fn default_true() -> bool { true }
fn default_titlebar_height() -> f32 { 72.0 }
fn default_ui_scale() -> f32 { 1.0 }
fn default_cam_fps_mode() -> String { "low".to_string() }
impl Default for Config {
    fn default() -> Self {
        Self {
            // Fresh start is empty. Fences come from the auto-group
            // offer or importing a Fences backup — never hardcoded.
            fences: vec![],
            rules: default_rules(),
            // Defaults match my own setup (from my exported
            // backup): fully opaque black bars, 72px title bars,
            // Homestead widgets on.
            opacity: 1.0,
            tint: [0, 0, 0],
            titlebar_tint: [0, 0, 0],
            lock_all: false,
            icon_size: 40.0,
            show_titles: true,
            hidden: false,
            page: 0,
            last_backup_day: String::new(),
            quick_hide_enabled: false,
            peek_hotkeys: true,
            hide_scrollbars: true,
            pages_enabled: false,
            hide_desktop_icons: true,
            create_gesture: true,
            inherit_portal_view: true,
            peek_taskbar_icon: false,
            peek_hot_corner: false,
            rollup_enabled: true,
            rollup_double_click: true,
            rollup_edge_dock: true,
            tabs_enabled: true,
            tabs_confirm: true,
            tabs_mouseover: false,
            daily_backups: true,
            snap_enabled: true,
            snap_spacing: false,
            snap_spacing_px: 6.0,
            snap_even_multiples: true,
            snap_align_edges: true,
            icon_spacing_same: false,
            fade_until_mouseover: false,
            hide_shortcut_arrows: false,
            blur_background: false,
            corner_radius: 8.0,
            titlebar_height: 72.0,
            light_theme: false,
            win_d_hide: false,
            start_with_windows: true,
            diagnostics_enabled: true,
            server_mode: false,
            homestead_widgets: true,
            homestead_camera_fps_mode: default_cam_fps_mode(),
            layouts: std::collections::HashMap::new(),
            ui_scale: 1.0,
            layout_scales: std::collections::HashMap::new(),
            layout_screen: String::new(),
            layout_memory_v2: false,
            recycle_pos: None,
            migrated: false,
        }
    }
}

fn rolled(mut f: Fence) -> Fence { f.rolled_up = true; f }

/// Starter fences offered on first launch: three rolled,
/// locked bars edge-to-edge across the top (Programs /
/// Files & Documents / Folders, proportions from a 2560-wide
/// reference; fraction scaling adapts them to other
/// resolutions). Icons arrive via the default rules.
pub fn auto_group_fences() -> Vec<Fence> {
    let bar = |title: &str, x: f32, w: f32, h: f32| {
        let mut f = rolled(Fence::group(title, x, 0.0, w, h));
        f.locked = true;
        f.icon_size = Some(56.0);
        f
    };
    vec![
        bar("Programs", 0.0, 1044.0, 518.0),
        bar("Files & Documents", 1044.0, 756.0, 368.0),
        bar("Folders", 1804.0, 756.0, 368.0),
    ]
}

pub fn desktop_dir() -> PathBuf {
    dirs::desktop_dir().unwrap_or_else(|| PathBuf::from("."))
}
/// The folders desktop_items() lists: user Desktop plus
/// Public Desktop.
pub fn desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![desktop_dir()];
    if let Ok(public) = std::env::var("PUBLIC") {
        dirs.push(PathBuf::from(public).join("Desktop"));
    }
    dirs
}
/// Cheap change stamp for the desktop folders: each dir's
/// mtime. Creating/deleting/renaming an entry updates the
/// parent dir's mtime on NTFS, so an unchanged stamp means
/// the listing cannot have changed. Two stat calls instead
/// of two full directory listings (patched 2026-12-24:
/// the old 2 s rescan listed both desktops 43,200x/day).
pub fn desktop_stamp() -> Vec<Option<std::time::SystemTime>> {
    desktop_dirs().iter()
        .map(|d| std::fs::metadata(d)
            .and_then(|m| m.modified()).ok())
        .collect()
}
/// Full rescan decision: stamp changed, or the safety
/// interval elapsed (dir-mtime granularity / a filesystem
/// that does not bump it must not hide a new icon forever).
/// At the 2 s check cadence with a 5 min safety interval,
/// full listings drop from 43,200/day to at most 288/day
/// plus one per real desktop change (~99% fewer).
pub fn desktop_rescan_due(
    prev: Option<&Vec<Option<std::time::SystemTime>>>,
    now: &Vec<Option<std::time::SystemTime>>,
    since_full_secs: u64,
) -> bool {
    prev.map(|p| p != now).unwrap_or(true)
        || since_full_secs >= 300
}
/// Desktop items from the user Desktop plus the Public Desktop,
/// where most installed program shortcuts actually live.
pub fn desktop_items() -> Vec<PathBuf> {
    // Dedupe by name: installers recreate shortcuts in Public
    // Desktop while the user's copy sits in their Desktop (the
    // XnConvert duplicate Fences shows after updates). One icon.
    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for d in desktop_dirs() {
        for p in list_dir(&d) {
            let key = p.file_name().unwrap_or_default()
                .to_string_lossy().to_lowercase();
            // Recycle Bin stays loose on the desktop, never
            // swallowed into a picket.
            if key == "recycle bin.lnk" || key == "recycle bin" {
                continue;
            }
            if !seen.contains(&key) {
                seen.push(key);
                out.push(p);
            }
        }
    }
    out
}
pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("Picket")
}
pub fn config_path() -> PathBuf { config_dir().join("config.json") }

/// Expanded height is the stored full height. A stored
/// height at/below one icon row is corruption (a rolled or
/// minimum resize height got saved as the full height), so
/// repair it to a usable default instead of expanding to
/// a single row.
pub fn expanded_height(stored: f32) -> f32 {
    if stored <= 140.0 { 420.0 } else { stored.max(240.0) }
}

/// Crash-safe write: write a sibling temp file, flush it to
/// disk, then rename over the target. A crash/power loss
/// mid-write leaves either the whole old file or the whole
/// new one, never a truncated config. (The old direct
/// fs::write truncated first and rewrote in place.)
pub fn write_atomic(path: &Path, contents: &str) -> bool {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    let ok = std::fs::File::create(&tmp)
        .and_then(|mut f| {
            f.write_all(contents.as_bytes())?;
            f.sync_all()
        })
        .is_ok();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    // std rename replaces the destination on Windows too
    // (MoveFileEx + REPLACE_EXISTING).
    if std::fs::rename(&tmp, path).is_ok() {
        true
    } else {
        let _ = std::fs::remove_file(&tmp);
        false
    }
}

impl Config {
    pub fn load() -> Self {
        let mut cfg: Self = match std::fs::read_to_string(config_path()) {
            Ok(s) => match serde_json::from_str(&s) {
                Ok(cfg) => cfg,
                Err(e) => {
                    // Never fail silently into defaults: that
                    // looks like every picket vanished.
                    crate::updater::update_log(format!(
                        "config: existing config.json did not parse ({e}) — starting from defaults, file left untouched"));
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        };
        for f in cfg.fences.iter_mut()
            .chain(cfg.layouts.values_mut().flatten()) {
            f.h = expanded_height(f.h);
        }
        cfg
    }
    pub fn save(&self) -> bool {
        match serde_json::to_string_pretty(self) {
            Ok(s) => {
                // Atomic via tmp+fsync+rename: an auto-update
                // restart (or a crash) mid-save must never
                // truncate the layout.
                write_atomic(&config_path(), &s)
            }
            Err(_) => false,
        }
    }
    /// Daily layout backup, keep most recent 7.
    pub fn daily_backup(&mut self) {
        if !self.daily_backups { return; }
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        if self.last_backup_day == today { return; }
        self.last_backup_day = today.clone();
        let dir = config_dir().join("Backups");
        let _ = std::fs::create_dir_all(&dir);
        let backup_ok = std::fs::write(
            dir.join(format!("layout-{today}.xml")),
            crate::import::export_xml(self)).is_ok();
        crate::updater::update_log(format!(
            "layout backup daily {} fences={}",
            if backup_ok { "written" } else { "FAILED" },
            self.fences.len()));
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

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub enum SortMode { #[default] Name, Type, Date }

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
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
    pub sort: SortMode,
    /// Desktop items dragged out of this fence; rules skip these.
    pub excluded: Vec<PathBuf>,
    pub icon_size: Option<f32>,
    pub list_view: bool,
    pub opacity: Option<f32>,
    pub tint: Option<[u8; 3]>,
    #[serde(default)]
    pub locked: bool,
    /// Homestead widget picket: renders live widget data instead
    /// of desktop icons. Resizable like any picket.
    #[serde(default)]
    pub widget: bool,
    /// Pin/keep-open: never hover-collapse this picket.
    #[serde(default)]
    pub keep_open: bool,
}
impl Default for Fence {
    fn default() -> Self {
        Self { id: 0, title: String::new(), x: 0.0, y: 0.0, w: 400.0, h: 300.0,
               page: 0, rolled_up: true, tabs: vec![], active_tab: 0,
               sort: SortMode::Name, excluded: vec![], icon_size: None, list_view: false, opacity: None, tint: None, locked: false, widget: false, keep_open: false }
    }
}
static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);
pub fn next_id() -> u64 { NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) }

impl Fence {
    pub fn portal(title: &str, path: PathBuf, x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { id: next_id(), title: title.into(), x, y, w, h, page: 0, rolled_up: true,
               tabs: vec![Tab { title: title.into(), kind: FenceKind::Portal { path } }], active_tab: 0, sort: SortMode::Name, excluded: vec![], icon_size: None, list_view: false, opacity: None, tint: None, locked: false, widget: false, keep_open: false }
    }
    pub fn group(title: &str, x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { id: next_id(), title: title.into(), x, y, w, h, page: 0, rolled_up: true,
               tabs: vec![Tab { title: title.into(), kind: FenceKind::Group { items: vec![] } }], active_tab: 0, sort: SortMode::Name, excluded: vec![], icon_size: None, list_view: false, opacity: None, tint: None, locked: false, widget: false, keep_open: false }
    }
    pub fn kind(&self) -> &FenceKind {
        &self.tabs[self.active_tab.min(self.tabs.len().saturating_sub(1))].kind
    }
    pub fn items(&self, desktop: &[PathBuf], rules: &[Rule]) -> Vec<PathBuf> {
        let mut out = match self.kind() {
            FenceKind::Portal { path } => list_dir(path),
            FenceKind::Group { items } => {
                let mut out: Vec<PathBuf> = items.iter()
                    .filter_map(|p| resolve_desktop(p)).collect();
                // Rule-routed desktop items for this fence title.
                for p in desktop {
                    if route(p, rules).map(|t| title_matches(&t, &self.title)).unwrap_or(false)
                        && !out.contains(p) && !self.excluded.contains(p) {
                        out.push(p.clone());
                    }
                }
                out
            }
        };
        out.retain(|p| !self.excluded.contains(p));
        // One icon per name even if membership has a stale path
        // and rules route the recreated replacement in.
        let mut seen: Vec<String> = Vec::new();
        out.retain(|p| {
            let key = p.file_name().unwrap_or_default()
                .to_string_lossy().to_lowercase();
            if seen.contains(&key) { false } else { seen.push(key); true }
        });
        match self.sort {
            // Cached keys: sort_by_key re-runs the key fn per
            // comparison (allocations, and a stat per compare
            // for Date).
            SortMode::Name => out.sort_by_cached_key(|p|
                p.file_name().unwrap_or_default().to_string_lossy().to_lowercase()),
            SortMode::Type => out.sort_by_cached_key(|p| (ext(p),
                p.file_name().unwrap_or_default().to_string_lossy().to_lowercase())),
            SortMode::Date => out.sort_by_cached_key(|p|
                std::fs::metadata(p).and_then(|m| m.modified()).ok()),
        }
        out
    }
}

fn same_item(a: &Path, b: &Path) -> bool {
    a == b || a.file_name().map(|n| n.to_string_lossy().to_lowercase())
        == b.file_name().map(|n| n.to_string_lossy().to_lowercase())
}

/// The one picket a desktop item belongs in. Explicit membership
/// plus rule routing could put the same icon in two pickets
/// (Startup: filed manually in Programs, routed to Folders once
/// folder shortcuts resolved). The rule target wins — unless the
/// item was deliberately dragged elsewhere, which records an
/// exclusion in the rule-target picket; that override is kept.
pub fn assigned_fence(p: &Path, fences: &[Fence], rules: &[Rule])
    -> Option<usize>
{
    let eligible = |f: &Fence| !f.widget
        && matches!(f.kind(), FenceKind::Group { .. });
    let manual: Vec<usize> = fences.iter().enumerate()
        .filter(|(_, f)| eligible(f)
            && !f.excluded.iter().any(|q| same_item(q, p))
            && matches!(f.kind(), FenceKind::Group { items }
                if items.iter().any(|q| same_item(q, p))))
        .map(|(i, _)| i).collect();
    let routed = route(p, rules).and_then(|t| fences.iter().position(|f|
        eligible(f) && title_matches(&t, &f.title)));
    match routed {
        Some(r) => {
            let override_holder = manual.iter().copied().find(|&i| i != r);
            let dragged_out = fences[r].excluded.iter()
                .any(|q| same_item(q, p));
            if dragged_out {
                override_holder.or(Some(r))
            } else {
                Some(r)
            }
        }
        None => manual.first().copied(),
    }
}

/// Items for one picket with single assignment enforced across
/// all pickets (see assigned_fence). Portal listings pass through.
pub fn visible_items(idx: usize, fences: &[Fence],
                     desktop: &[PathBuf], rules: &[Rule]) -> Vec<PathBuf> {
    let mut out = fences[idx].items(desktop, rules);
    if matches!(fences[idx].kind(), FenceKind::Group { .. }) {
        out.retain(|p| !desktop.iter().any(|d| same_item(d, p))
            || assigned_fence(p, fences, rules) == Some(idx));
    }
    out
}

/// Self-heal persisted membership: strip explicit membership
/// from every picket except the assigned one, and clear a stale
/// exclusion in the assigned picket that would hide the icon
/// everywhere. Runs on every desktop rescan, so duplicates and
/// misroutes from older builds fix themselves on update — no
/// Audit / Apply-rules press needed. Returns icons healed.
pub fn reconcile_assignments(fences: &mut [Fence],
                             desktop: &[PathBuf], rules: &[Rule]) -> usize {
    let mut healed = 0;
    for p in desktop {
        let Some(assigned) = assigned_fence(p, fences, rules) else {
            continue;
        };
        // Keep an exclusion only when it marks a deliberate drag
        // into the assigned picket against the rule target
        // (assigned != routed).
        let routed = route(p, rules).and_then(|t| fences.iter()
            .position(|g| !g.widget
                && matches!(g.kind(), FenceKind::Group { .. })
                && title_matches(&t, &g.title)));
        let mut changed = false;
        for (i, f) in fences.iter_mut().enumerate() {
            if i == assigned {
                let before = f.excluded.len();
                if routed == Some(assigned) || routed.is_none() {
                    f.excluded.retain(|q| !same_item(q, p));
                }
                changed |= f.excluded.len() != before;
            } else {
                for tab in &mut f.tabs {
                    if let FenceKind::Group { items } = &mut tab.kind {
                        let before = items.len();
                        items.retain(|q| !same_item(q, p));
                        changed |= items.len() != before;
                    }
                }
            }
        }
        if changed { healed += 1; }
    }
    healed
}

/// Rule targets match fence titles, with the Documents /
/// Files & Documents names treated as the same fence (the
/// first build created one name, rules used the other, and
/// the fence sat empty).
pub fn title_matches(rule_title: &str, fence_title: &str) -> bool {
    if rule_title.eq_ignore_ascii_case(fence_title) { return true; }
    let alias = |t: &str| matches!(t.to_lowercase().as_str(),
        "documents" | "files & documents" | "files and documents");
    alias(rule_title) && alias(fence_title)
}

fn resolve_desktop(p: &Path) -> Option<PathBuf> {
    if p.exists() { return Some(p.to_path_buf()); }
    // Imported membership can point at a stale profile path; fall
    // back to the same filename on either desktop.
    let name = p.file_name()?;
    let user = desktop_dir().join(name);
    if user.exists() { return Some(user); }
    if let Ok(public) = std::env::var("PUBLIC") {
        let cand = PathBuf::from(public).join("Desktop").join(name);
        if cand.exists() { return Some(cand); }
    }
    None
}

pub fn list_dir(path: &Path) -> Vec<PathBuf> {
    // DirEntry::file_type comes from the directory listing
    // itself; p.is_dir() stats every entry, and this runs on
    // the 2s desktop rescan.
    let mut v: Vec<(bool, PathBuf)> = std::fs::read_dir(path)
        .map(|rd| rd.flatten()
            .filter(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                !(n.starts_with('.')
                    || n.eq_ignore_ascii_case("desktop.ini"))
            })
            .map(|e| (e.file_type().map(|t| t.is_dir())
                .unwrap_or(false), e.path()))
            .collect())
        .unwrap_or_default();
    v.sort_by_cached_key(|(is_dir, p)| (!is_dir,
        p.file_name().unwrap_or_default()
            .to_string_lossy().to_lowercase()));
    v.into_iter().map(|(_, p)| p).collect()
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
        // Real folders and shortcuts to folders / shell-namespace
        // locations (This PC, Startup): a .lnk is not itself a
        // directory, so resolve its target.
        RuleKind::Folders => p.is_dir() || crate::win::shortcut_is_folder(p),
        RuleKind::Documents => matches!(e.as_str(),
            "doc"|"docx"|"pdf"|"txt"|"md"|"rtf"|"xls"|"xlsx"|"csv"|"ppt"|"pptx"|"odt"|"ods"|"odp"),
        RuleKind::Images => matches!(e.as_str(),
            "png"|"jpg"|"jpeg"|"gif"|"bmp"|"webp"|"svg"|"ico"|"tif"|"tiff"|"heic"),
        RuleKind::MusicVideo => matches!(e.as_str(),
            "mp3"|"wav"|"flac"|"ogg"|"m4a"|"mp4"|"mkv"|"avi"|"mov"|"webm"|"wmv"),
        RuleKind::Downloads => matches!(e.as_str(),
            "zip"|"rar"|"7z"|"tar"|"gz"|"iso"|"msi"|"crdownload"|"part"),
        RuleKind::WebLinks => e == "url",
        RuleKind::ProgramShortcuts => matches!(e.as_str(), "exe"|"bat"|"cmd")
            || (e == "lnk" && !crate::win::shortcut_is_folder(p)),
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
    fn desktop_rescan_stamp_gates_full_listing() {
        use std::time::{Duration, SystemTime};
        let t0 = SystemTime::UNIX_EPOCH;
        let stamp = vec![Some(t0), Some(t0 + Duration::from_secs(5))];
        // First check always scans; unchanged stamp within
        // the safety interval does not (the 43,200/day case).
        assert!(desktop_rescan_due(None, &stamp, 0));
        assert!(!desktop_rescan_due(Some(&stamp), &stamp, 2));
        assert!(!desktop_rescan_due(Some(&stamp), &stamp, 299));
        // Safety interval forces a listing anyway.
        assert!(desktop_rescan_due(Some(&stamp), &stamp, 300));
        // A changed dir mtime scans immediately.
        let changed = vec![Some(t0 + Duration::from_secs(9)), stamp[1]];
        assert!(desktop_rescan_due(Some(&stamp), &changed, 2));
        // A folder appearing/disappearing counts as change.
        let gone = vec![Some(t0), None];
        assert!(desktop_rescan_due(Some(&stamp), &gone, 2));
    }
    #[test]
    fn expanded_height_repairs_one_row_corruption() {
        assert_eq!(expanded_height(520.0), 520.0);
        assert_eq!(expanded_height(120.0), 420.0);
        assert_eq!(expanded_height(34.0), 420.0);
        assert_eq!(expanded_height(200.0), 240.0);
    }
    #[test]
    fn routing() {
        let rules = default_rules();
        assert_eq!(route(Path::new("C:/d/report.pdf"), &rules).as_deref(), Some("Files & Documents"));
        assert_eq!(route(Path::new("C:/d/game.lnk"), &rules).as_deref(), Some("Programs"));
        assert_eq!(route(Path::new("C:/d/site.url"), &rules).as_deref(), Some("Programs"));
        assert_eq!(route(Path::new("C:/d/pic.png"), &rules).as_deref(), Some("Files & Documents"));
        assert_eq!(route(Path::new("C:/d/thing.xyz"), &rules), None);
        assert!(title_matches("Documents", "Files & Documents"));
        assert!(title_matches("Programs", "programs"));
        assert!(!title_matches("Folders", "Programs"));
    }
    #[test]
    fn defaults_match_my_setup() {
        let cfg = Config::default();
        assert_eq!(cfg.opacity, 1.0);
        assert_eq!(cfg.tint, [0, 0, 0]);
        assert_eq!(cfg.titlebar_tint, [0, 0, 0]);
        assert_eq!(cfg.titlebar_height, 72.0);
        assert!(cfg.homestead_widgets);
        assert!(cfg.hide_desktop_icons && cfg.hide_scrollbars);
        assert!(cfg.rollup_enabled && cfg.snap_enabled);
        assert_eq!(cfg.corner_radius, 8.0);
        let fences = auto_group_fences();
        assert_eq!(fences.len(), 3);
        assert!(fences.iter().all(|f| f.locked && f.rolled_up
            && f.icon_size == Some(56.0)));
    }
    #[test]
    fn single_assignment_rule_wins_over_stale_manual() {
        // Startup-Shortcut: explicit membership in Programs from
        // before folder shortcuts routed, rule target Folders.
        let dir = std::env::temp_dir().join("picket-dedupe-test");
        std::fs::create_dir_all(&dir).unwrap();
        let item = dir.join("Startup-Shortcut");
        std::fs::create_dir_all(&item).unwrap();
        let mut programs = Fence::group("Programs", 0.0, 0.0, 100.0, 100.0);
        if let FenceKind::Group { items } = &mut programs.tabs[0].kind {
            items.push(item.clone());
        }
        let folders = Fence::group("Folders", 0.0, 0.0, 100.0, 100.0);
        let fences = vec![programs, folders];
        let rules = default_rules();
        let desktop = vec![item.clone()];
        assert_eq!(assigned_fence(&item, &fences, &rules), Some(1));
        assert!(visible_items(0, &fences, &desktop, &rules).is_empty());
        assert_eq!(visible_items(1, &fences, &desktop, &rules),
                   vec![item.clone()]);
        // Deliberate drag to Programs records an exclusion in
        // Folders; that override keeps it in Programs only.
        let mut fences = fences;
        fences[1].excluded.push(item.clone());
        assert_eq!(assigned_fence(&item, &fences, &rules), Some(0));
        assert_eq!(visible_items(0, &fences, &desktop, &rules),
                   vec![item.clone()]);
        assert!(visible_items(1, &fences, &desktop, &rules).is_empty());
        // Reconcile persists the heal: stale Programs membership
        // from the first scenario is stripped, override kept.
        let mut fences = vec![
            Fence::group("Programs", 0.0, 0.0, 100.0, 100.0),
            Fence::group("Folders", 0.0, 0.0, 100.0, 100.0)];
        if let FenceKind::Group { items } = &mut fences[0].tabs[0].kind {
            items.push(item.clone());
        }
        assert_eq!(reconcile_assignments(&mut fences, &desktop, &rules), 1);
        assert!(matches!(&fences[0].tabs[0].kind,
            FenceKind::Group { items } if items.is_empty()));
        assert_eq!(reconcile_assignments(&mut fences, &desktop, &rules), 0);
    }
    #[test]
    fn atomic_write_replaces_whole_file() {
        let dir = std::env::temp_dir().join("picket-atomic-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "{\"old\":true}").unwrap();
        assert!(write_atomic(&path, "{\"new\":1}"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(),
                   "{\"new\":1}");
        // No temp file left behind after a clean write.
        assert!(!dir.join("config.json.tmp").exists());
        // Rewriting over an existing file again also works.
        assert!(write_atomic(&path, "{}"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
    }
    #[test]
    fn name_rule_first() {
        let mut rules = vec![Rule { kind: RuleKind::NameContains("Recycle".into()),
            fence_title: "Folders".into(), enabled: true }];
        rules.extend(default_rules());
        assert_eq!(route(Path::new("C:/d/Recycle notes.pdf"), &rules).as_deref(), Some("Folders"));
    }
}

fn default_titlebar_tint() -> [u8; 3] { [0, 0, 0] }
