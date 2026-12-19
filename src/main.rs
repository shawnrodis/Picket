#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod import;
mod model;
mod native;
mod scroll;
mod updater;
mod win;

use model::{Config, Fence, FenceKind, Rule, RuleKind, Tab};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn main() -> eframe::Result {
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Picket")
            .with_icon(egui::IconData {
                rgba: include_bytes!("../assets/icon2-64.rgba").to_vec(),
                width: 64,
                height: 64,
            })
            // Settings is a normal opaque window; pickets
            // are native layered windows (see native.rs).
            .with_inner_size([980.0, 680.0])
            .with_min_inner_size([720.0, 520.0]),
        // Wgpu, not the default Glow renderer: Homestead learned
        // Glow flashes black and stutters dragging/resizing on
        // Windows + NVIDIA; Wgpu is the native DirectX path.
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    // One frame in flight for the settings window.
    options.wgpu_options.surface.desired_maximum_frame_latency = Some(1);
    // PdfCraft's proven Windows wgpu setup: Direct3D 12 only
    // (never load Vulkan drivers), presenting through a
    // DirectComposition visual so resize/drag doesn't stretch
    // the old swap chain (the shimmer/ghosting).
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) =
        &mut options.wgpu_options.wgpu_setup
    {
        if cfg!(windows) && std::env::var_os("WGPU_BACKEND").is_none() {
            setup.instance_descriptor.backends =
                eframe::wgpu::Backends::DX12 | eframe::wgpu::Backends::GL;
        }
        if cfg!(windows) {
            setup.instance_descriptor.backend_options.dx12.presentation_system =
                eframe::wgpu::Dx12SwapchainKind::from_env()
                    .unwrap_or(eframe::wgpu::Dx12SwapchainKind::DxgiFromVisual);
        }
    }
    eframe::run_native("Picket", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

/// Mini fence mockup preview drawn per settings tab.
fn preview_mockup(ui: &mut egui::Ui, tab: &str) {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width().min(560.0), 120.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    let accent = egui::Color32::from_rgb(124, 92, 255);
    p.rect_filled(rect, 10.0, egui::Color32::from_rgb(18, 16, 34));
    // wallpaper glow
    p.circle_filled(rect.center() + egui::vec2(120.0, 0.0), 70.0,
        egui::Color32::from_rgba_unmultiplied(124, 92, 255, 40));
    let fence = |p: &egui::Painter, r: egui::Rect, title: &str, rolled: bool| {
        p.rect_filled(r, 8.0, egui::Color32::from_rgba_unmultiplied(10, 10, 16, 200));
        p.rect_stroke(r, 8.0, egui::Stroke::new(1.0, accent), egui::StrokeKind::Inside);
        p.text(r.center_top() + egui::vec2(0.0, 12.0), egui::Align2::CENTER_CENTER,
            title, egui::FontId::proportional(12.0), egui::Color32::WHITE);
        if !rolled {
            for i in 0..8 {
                let x = r.left() + 18.0 + (i % 4) as f32 * 34.0;
                let y = r.top() + 36.0 + (i / 4) as f32 * 34.0;
                p.rect_filled(egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(20.0, 20.0)),
                    5.0, [egui::Color32::from_rgb(96,165,250),egui::Color32::from_rgb(244,114,182),egui::Color32::from_rgb(52,211,153),egui::Color32::from_rgb(251,191,36)][i%4]);
            }
        }
    };
    match tab {
        "Rollup" => {
            fence(&p, egui::Rect::from_min_size(rect.min + egui::vec2(30.0, 14.0), egui::vec2(170.0, 26.0)), "Files & Documents", true);
            fence(&p, egui::Rect::from_min_size(rect.min + egui::vec2(230.0, 14.0), egui::vec2(170.0, 96.0)), "Programs", false);
        }
        "Tabs" => {
            fence(&p, egui::Rect::from_min_size(rect.min + egui::vec2(60.0, 18.0), egui::vec2(220.0, 92.0)), "General  |  Archive", false);
        }
        "Pages" => {
            for i in 0..3 {
                fence(&p, egui::Rect::from_min_size(rect.min + egui::vec2(30.0 + i as f32 * 150.0, 24.0), egui::vec2(130.0, 80.0)),
                    ["Home", "Work", "Games"][i], false);
            }
        }
        "Hide" | "Peek" => {
            fence(&p, egui::Rect::from_min_size(rect.min + egui::vec2(60.0, 18.0), egui::vec2(180.0, 92.0)), "Programs", false);
            p.text(rect.center() + egui::vec2(120.0, 0.0), egui::Align2::CENTER_CENTER,
                if tab == "Peek" { "Win + Space" } else { "double-click desktop" },
                egui::FontId::proportional(15.0), egui::Color32::WHITE);
        }
        _ => {
            fence(&p, egui::Rect::from_min_size(rect.min + egui::vec2(30.0, 16.0), egui::vec2(190.0, 92.0)), "Programs", false);
            fence(&p, egui::Rect::from_min_size(rect.min + egui::vec2(250.0, 16.0), egui::vec2(190.0, 26.0)), "Folders", true);
        }
    }
}

struct App {
    cfg: Config,
    desktop_items: Vec<PathBuf>,
    last_scan: Instant,
    dblclick_rx: std::sync::mpsc::Receiver<win::DesktopEvent>,
    update_rx: Option<std::sync::mpsc::Receiver<Option<updater::UpdateInfo>>>,
    update: Option<updater::UpdateInfo>,
    status: String,
    peek_until: Option<Instant>,
    show_settings: bool,
    settings_visible: bool,
    quitting: bool,
    new_fence_title: String,
    new_portal_path: String,
    rule_name: String,
    rule_fence: String,
    tray: Option<tray_icon::TrayIcon>,
    tray_rx: Option<std::sync::mpsc::Receiver<String>>,
    dirty: bool,
    last_frame: Instant,
    last_update_check: Instant,
    last_icon_hide: Instant,
    peek_key_was_down: bool,
    settings_tab: &'static str,
    pending_fences: Vec<Fence>,
    first_launch: bool,
    page_key_was_down: bool,
    portal_nav: HashMap<u64, PathBuf>,
    portal_filter: HashMap<u64, String>,
    last_screen: String,
    win_d_was_down: bool,
    native: native::Manager,
}

impl App {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let first_launch = !model::config_path().exists();
        let mut cfg = Config::load();
        migrate(&mut cfg);
        // Clean imported titles saved by earlier builds.
        for f in &mut cfg.fences {
            f.title = f.title.replace("$DEFAULT$", "")
                .replace('&', " & ")
                .split_whitespace().collect::<Vec<_>>().join(" ");
        }
        // Existing layouts may already overlap (or sit partly
        // off-screen, clipping titles): push pickets apart to
        // adjacent edges, titlebar height when rolled.
        {
            let areas = win::work_areas();
            let mut placed: Vec<(f32, f32, f32, f32)> = Vec::new();
            for f in &mut cfg.fences {
                let vh = if f.rolled_up { 34.0 } else { f.h };
                let (nx, ny) = native::resolve_overlap(f.x, f.y, f.w, vh,
                    &areas, &placed);
                f.x = nx; f.y = ny;
                placed.push((f.x, f.y, f.w, vh));
            }
        }
        win::set_start_with_windows(cfg.start_with_windows);
        cfg.daily_backup();
        if cfg.hide_desktop_icons {
            win::set_desktop_icons_visible(false);
        }
        let (tray, tray_rx) = make_tray();
        Self {
            cfg,
            desktop_items: model::desktop_items(),
            last_scan: Instant::now(),
            dblclick_rx: win::desktop_events(),
            update_rx: Some(updater::check_async()),
            update: None,
            status: String::new(),
            peek_until: None,
            show_settings: true,
            settings_visible: true,
            quitting: false,
            new_fence_title: String::new(),
            new_portal_path: String::new(),
            rule_name: String::new(),
            rule_fence: String::new(),
            tray,
            tray_rx,
            dirty: false,
            last_frame: Instant::now(),
            last_update_check: Instant::now(),
            last_icon_hide: Instant::now(),
            peek_key_was_down: false,
            settings_tab: "Welcome",
            pending_fences: Vec::new(),
            first_launch,
            page_key_was_down: false,
            portal_nav: HashMap::new(),
            portal_filter: HashMap::new(),
            last_screen: String::new(),
            win_d_was_down: false,
            native: native::Manager::new(),
        }
    }
    fn save(&mut self) {
        if self.dirty {
            win::set_desktop_icons_visible(!self.cfg.hide_desktop_icons);
            self.cfg.save();
            self.dirty = false;
        }
    }
}

#[cfg(windows)]
fn make_tray() -> (Option<tray_icon::TrayIcon>, Option<std::sync::mpsc::Receiver<String>>) {
    use tray_icon::menu::{Menu, MenuItem};
    let menu = Menu::new();
    let _ = menu.append(&MenuItem::with_id("peek", "Peek", true, None));
    let _ = menu.append(&MenuItem::with_id("toggle", "Hide / show pickets", true, None));
    let _ = menu.append(&MenuItem::with_id("settings", "Settings", true, None));
    let _ = menu.append(&MenuItem::with_id("quit", "Quit Picket", true, None));
    let rgba = include_bytes!("../assets/icon2-32.rgba").to_vec();
    let icon = tray_icon::Icon::from_rgba(rgba, 32, 32).ok();
    let tray = icon.and_then(|icon| tray_icon::TrayIconBuilder::new()
        .with_menu(Box::new(menu)).with_tooltip("Picket").with_icon(icon).build().ok());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(ev) = tray_icon::menu::MenuEvent::receiver().recv() {
            let _ = tx.send(ev.id.0.clone());
        }
    });
    (tray, Some(rx))
}
#[cfg(not(windows))]
fn make_tray() -> (Option<tray_icon::TrayIcon>, Option<std::sync::mpsc::Receiver<String>>) {
    (None, None)
}
// tray-icon only exists on Windows in our deps; stub type elsewhere.
#[cfg(not(windows))]
mod tray_icon {
    pub struct TrayIcon;
}

impl eframe::App for App {
    fn on_exit(&mut self) {
        self.native.shutdown();
        win::set_desktop_icons_visible(true);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Settings X hides to tray; pickets stay. Only tray
        // Quit (or the updater) actually exits.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.show_settings = false;
        }
        self.last_frame = Instant::now();

        // Desktop double-click toggles fences; left+right drag
        // draws a new fence.
        while let Ok(ev) = self.dblclick_rx.try_recv() {
            match ev {
                win::DesktopEvent::DoubleClick => {
                    if self.cfg.quick_hide_enabled {
                        self.cfg.hidden = !self.cfg.hidden;
                        self.dirty = true;
                    }
                }
                win::DesktopEvent::CreateRect(x, y, w, h) => {
                    if self.cfg.create_gesture {
                        let mut f = Fence::group("New picket", x, y, w, h);
                        f.page = self.cfg.page;
                        self.cfg.fences.push(f);
                        self.dirty = true;
                    }
                }
            }
        }
        // Peek hotkeys: Win+Space toggles peek, Win+Ctrl+Space holds.
        if self.cfg.peek_hotkeys {
            let win_key = win::key_down(win::VK_LWIN) || win::key_down(win::VK_RWIN);
            let space = win::key_down(win::VK_SPACE);
            let ctrl = win::key_down(win::VK_CONTROL);
            if win_key && ctrl && space {
                self.peek_until = Some(Instant::now() + Duration::from_millis(300));
            } else if win_key && space && !self.peek_key_was_down {
                self.peek_until = if self.peek_until.map(|t| Instant::now() < t).unwrap_or(false) {
                    None
                } else {
                    Some(Instant::now() + Duration::from_secs(3600))
                };
            }
            self.peek_key_was_down = win_key && space;
            if win_key { ctx.request_repaint_after(Duration::from_millis(50)); }
        }
        if let Some(rx) = &self.tray_rx {
            while let Ok(id) = rx.try_recv() {
                match id.as_str() {
                    "peek" => self.peek_until = Some(Instant::now() + Duration::from_secs(3)),
                    "toggle" => { self.cfg.hidden = !self.cfg.hidden; self.dirty = true; }
                    "settings" => self.show_settings = true,
                    "quit" => { self.quitting = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close); }
                    _ => {}
                }
            }
        }
        if let Some(rx) = &self.update_rx {
            if let Ok(u) = rx.try_recv() {
                self.update = u;
                self.update_rx = None;
            }
        }
        // Picket runs in the tray for days: re-check periodically so
        // patched builds are noticed without a restart.
        if self.update_rx.is_none()
            && self.last_update_check.elapsed() > Duration::from_secs(600) {
            self.last_update_check = Instant::now();
            self.update_rx = Some(updater::check_async());
        }
        if self.last_scan.elapsed() > Duration::from_secs(2) {
            self.desktop_items = model::desktop_items();
            self.last_scan = Instant::now();
        }

        if !self.pending_fences.is_empty() {
            let pending = std::mem::take(&mut self.pending_fences);
            self.cfg.fences.extend(pending);
        }
        // Pages: Alt+Left / Alt+Right.
        if self.cfg.pages_enabled {
            let alt = win::key_down(win::VK_MENU);
            let left = alt && win::key_down(win::VK_LEFT);
            let right = alt && win::key_down(win::VK_RIGHT);
            if (left || right) && !self.page_key_was_down {
                self.cfg.page = if right { 1 } else { 0 };
                self.dirty = true;
            }
            self.page_key_was_down = left || right;
        }
        if self.cfg.win_d_hide {
            let win_key = win::key_down(win::VK_LWIN) || win::key_down(win::VK_RWIN);
            let d = win_key && win::key_down(win::VK_D);
            if d && !self.win_d_was_down {
                self.cfg.hidden = !self.cfg.hidden;
                self.dirty = true;
            }
            self.win_d_was_down = d;
        }
        // Per-resolution layout memory.
        let (sw, sh) = win::screen_size();
        if sw > 0 {
            let key = format!("{sw}x{sh}");
            if self.last_screen.is_empty() {
                self.last_screen = key;
            } else if key != self.last_screen {
                self.cfg.layouts.insert(self.last_screen.clone(),
                    self.cfg.fences.clone());
                if let Some(saved) = self.cfg.layouts.get(&key).cloned() {
                    // Exact layout returns with its resolution.
                    self.cfg.fences = saved;
                } else if let Some((ow, oh)) = self.last_screen
                    .split_once('x')
                    .and_then(|(a, b)| Some((a.parse::<f32>().ok()?,
                                             b.parse::<f32>().ok()?))) {
                    // New resolution: scale proportionally,
                    // anchored to the nearest corner.
                    for f in &mut self.cfg.fences {
                        let (x, y, w, h) = scale_rect(f.x, f.y, f.w, f.h,
                            ow, oh, sw as f32, sh as f32);
                        f.x = x; f.y = y; f.w = w; f.h = h;
                    }
                }
                self.last_screen = key;
                self.dirty = true;
            }
        }
        let peeking = self.peek_until.map(|t| Instant::now() < t).unwrap_or(false);
        if peeking { ctx.request_repaint(); }

        // Picket windows are native Win32 layered windows;
        // egui only runs settings. Sync state out, drain
        // events back in.
        self.sync_native(peeking);
        if self.cfg.hide_desktop_icons
            && self.last_icon_hide.elapsed() > Duration::from_secs(2) {
            self.last_icon_hide = Instant::now();
            win::set_desktop_icons_visible(false);
        }

        // Settings in the root window.
        self.apply_visuals(&ctx);
        egui::CentralPanel::default().show(ui, |ui| self.settings_ui(ui));
        if self.show_settings != self.settings_visible {
            self.settings_visible = self.show_settings;
            ctx.send_viewport_cmd(
                egui::ViewportCommand::Visible(self.show_settings));
            if self.show_settings {
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        self.save();
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

impl App {
    /// Push picket state to the native windows and apply the
    /// events they send back (drag/resize finished, menus,
    /// rename, drops...).
    fn sync_native(&mut self, peeking: bool) {
        for ev in self.native.drain() {
            self.apply_native_event(ev);
        }
        let style = native::Style {
            opacity: self.cfg.opacity,
            tint: self.cfg.tint,
            titlebar_tint: self.cfg.titlebar_tint,
            icon_size: self.cfg.icon_size,
            show_titles: self.cfg.show_titles,
            hide_scrollbars: self.cfg.hide_scrollbars,
            corner_radius: self.cfg.corner_radius,
            fade_until_mouseover: self.cfg.fade_until_mouseover,
            rollup_enabled: self.cfg.rollup_enabled,
            tabs_enabled: self.cfg.tabs_enabled,
            tabs_mouseover: self.cfg.tabs_mouseover,
            lock_all: self.cfg.lock_all,
            snap_enabled: self.cfg.snap_enabled,
            snap_even_multiples: self.cfg.snap_even_multiples,
        };
        let page = self.cfg.page;
        let data: Vec<native::PicketData> = self.cfg.fences.iter()
            .filter(|f| f.page == page)
            .map(|f| {
                let (portal_root, portal_dir) = match f.kind() {
                    FenceKind::Portal { path } => {
                        let dir = self.portal_nav.get(&f.id).cloned()
                            .unwrap_or_else(|| path.clone());
                        (Some(path.clone()), dir)
                    }
                    _ => (None, PathBuf::new()),
                };
                let mut items = match f.kind() {
                    FenceKind::Portal { .. } => model::list_dir(&portal_dir),
                    _ => f.items(&self.desktop_items, &self.cfg.rules),
                };
                let filter = self.portal_filter.get(&f.id)
                    .cloned().unwrap_or_default();
                if !filter.is_empty() {
                    let needle = filter.to_lowercase();
                    items.retain(|p| p.file_name()
                        .map(|n| n.to_string_lossy().to_lowercase()
                            .contains(&needle))
                        .unwrap_or(false));
                }
                native::PicketData {
                    fence: f.clone(), items, portal_root, portal_dir,
                    filter,
                }
            }).collect();
        self.native.sync(data, style, !self.cfg.hidden, peeking);
    }

    fn apply_native_event(&mut self, ev: native::Event) {
        use native::Event as E;
        match ev {
            E::Geometry { id, x, y, w, h } => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    f.x = x; f.y = y; f.w = w; f.h = h;
                    self.dirty = true;
                }
            }
            E::Combine { src, dst } => {
                if let Some(pos) = self.cfg.fences.iter()
                    .position(|f| f.id == src) {
                    let src_f = self.cfg.fences.remove(pos);
                    if let Some(dst_f) = self.cfg.fences.iter_mut()
                        .find(|f| f.id == dst) {
                        dst_f.tabs.extend(src_f.tabs);
                        dst_f.active_tab = dst_f.tabs.len() - 1;
                    }
                    self.dirty = true;
                }
            }
            E::Delete(id) => {
                self.cfg.fences.retain(|f| f.id != id);
                self.dirty = true;
            }
            E::ToggleRollup(id) => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    f.rolled_up = !f.rolled_up;
                    self.dirty = true;
                }
            }
            E::ToggleLock(id) => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    f.locked = !f.locked;
                    self.dirty = true;
                }
            }
            E::Configure => {
                self.show_settings = true;
                self.settings_tab = "Welcome";
            }
            E::Rename { id, title } => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    f.title = title;
                    self.dirty = true;
                }
            }
            E::SetTab { id, tab } => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    f.active_tab = tab.min(f.tabs.len().saturating_sub(1));
                    self.dirty = true;
                }
            }
            E::AddTab(id) => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    let n = f.tabs.len() + 1;
                    f.tabs.push(Tab { title: format!("Tab {n}"),
                        kind: FenceKind::Group { items: vec![] } });
                    f.active_tab = f.tabs.len() - 1;
                    self.dirty = true;
                }
            }
            E::DetachTab { id, tab } => {
                let mut detached = None;
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    if f.tabs.len() > 1 && tab < f.tabs.len() {
                        let t = f.tabs.remove(tab);
                        f.active_tab = 0;
                        let mut nf = Fence::group(&t.title,
                            f.x + 40.0, f.y + 40.0, f.w, f.h);
                        nf.tabs = vec![t];
                        nf.page = f.page;
                        detached = Some(nf);
                    }
                }
                if let Some(nf) = detached {
                    self.pending_fences.push(nf);
                    self.dirty = true;
                }
            }
            E::Sort { id, mode } => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    f.sort = mode;
                    self.dirty = true;
                }
            }
            E::IconSize { id, size } => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    f.icon_size = Some(size);
                    self.dirty = true;
                }
            }
            E::ToggleTitles => {
                self.cfg.show_titles = !self.cfg.show_titles;
                self.dirty = true;
            }
            E::Opacity { id, opacity } => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    f.opacity = opacity;
                    self.dirty = true;
                }
            }
            E::Tint { id, tint } => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    f.tint = tint;
                    self.dirty = true;
                }
            }
            E::ListView { id, list } => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
                    f.list_view = list;
                    self.dirty = true;
                }
            }
            E::Dropped { id, files } => {
                if let Some(f) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == id) {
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
                    self.dirty = true;
                }
            }
            E::DropItem { src, path, cursor } => {
                let target = self.cfg.fences.iter().find(|f| {
                    let h = if f.rolled_up { 34.0 } else { f.h };
                    cursor.0 >= f.x && cursor.0 <= f.x + f.w
                        && cursor.1 >= f.y && cursor.1 <= f.y + h
                }).map(|f| f.id);
                self.drop_item(src, target, path);
            }
            E::PortalNav { id, dir } => {
                self.portal_nav.insert(id, dir);
            }
            E::PortalFilter { id, filter } => {
                self.portal_filter.insert(id, filter);
            }
        }
    }

    fn drop_item(&mut self, src_id: u64, target: Option<u64>, path: PathBuf) {
        if target == Some(src_id) { return; }
        // Remove from source group / exclude from its rules.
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
                    let tab = &mut dst.tabs[ti];
                    match &mut tab.kind {
                        FenceKind::Group { items } => {
                            if !items.contains(&path) { items.push(path); }
                        }
                        FenceKind::Portal { path: folder } => {
                            // Move the file into the portal folder.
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
            None => {
                // Dropped on the desktop: portal files move out to
                // the Desktop; group items just leave the fence
                // (excluded above) and live on the desktop again.
                let desktop = model::desktop_dir();
                if path.parent() != Some(desktop.as_path()) {
                    if let Some(name) = path.file_name() {
                        let dest = desktop.join(name);
                        if !dest.exists() {
                            let _ = std::fs::rename(&path, &dest);
                        }
                    }
                }
            }
        }
        self.dirty = true;
    }

    fn apply_visuals(&self, ctx: &egui::Context) {
        // Dark like Fences by default; set theme AND visuals with
        // explicit fills (system theme was washing it light grey).
        // Must run BEFORE CentralPanel picks its fill, and in
        // App::new so the first frame is dark too.
        let mut visuals = if self.cfg.light_theme {
            egui::Visuals::light()
        } else {
            let mut v = egui::Visuals::dark();
            v.panel_fill = egui::Color32::from_rgb(30, 30, 36);
            v.window_fill = egui::Color32::from_rgb(30, 30, 36);
            v.extreme_bg_color = egui::Color32::from_rgb(20, 20, 24);
            v.faint_bg_color = egui::Color32::from_rgb(38, 38, 44);
            v
        };
        visuals.override_text_color = None;
        visuals.selection.bg_fill = egui::Color32::from_rgb(124, 92, 255);
        visuals.hyperlink_color = egui::Color32::from_rgb(167, 139, 250);
        visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(124, 92, 255));
        ctx.set_theme(if self.cfg.light_theme {
            egui::Theme::Light
        } else {
            egui::Theme::Dark
        });
        ctx.set_visuals(visuals);
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        // Fences-style settings: left sidebar tabs.
        const TABS: [(&str, &str, &str); 11] = [
            ("Welcome", "", "Group icons on your desktop, access folders from your desktop, and scroll them smoothly."),
            ("Personalization", "", "Customize your picket groups' background color & style."),
            ("Folder Portals", "", "Access the contents of any folder directly from the desktop."),
            ("Peek", "", "Bring pickets to the top instantly with hotkeys."),
            ("Hide", "", "Quickly hide & show desktop icons by double-clicking blank space."),
            ("Rollup", "", "Collapse a picket into its titlebar; hover to reveal."),
            ("Tabs", "", "Combine multiple picket groups into one tabbed group."),
            ("Pages", "", "Multiple screens of icons, like pages on a phone."),
            ("Rules", "", "Automatically sort icons into groups by type, name, or criteria."),
            ("Layout", "", "Backups, snapping, and layout settings."),
            ("About", "", "Picket — free forever, smooth scrolling."),
        ];
        egui::Panel::left("settings-nav").exact_size(190.0)
            .frame(egui::Frame::new().fill(egui::Color32::from_rgb(24, 24, 30))
                .inner_margin(egui::Margin::same(8)))
            .show_inside(ui, |ui| {
                ui.add_space(6.0);
                for (tab, _icon, _) in TABS {
                    let selected = self.settings_tab == tab;
                    let label = egui::RichText::new(tab.to_string())
                        .size(14.0)
                        .color(if selected { egui::Color32::WHITE }
                               else { egui::Color32::from_rgb(190, 190, 200) });
                    if ui.add_sized([ui.available_width(), 30.0],
                        egui::Button::selectable(selected, label)).clicked() {
                        self.settings_tab = tab;
                    }
                    ui.add_space(2.0);
                }
            });
        egui::CentralPanel::default().show_inside(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading(egui::RichText::new(self.settings_tab).size(26.0));
                if let Some((_, _, desc)) = TABS.iter().find(|t| t.0 == self.settings_tab) {
                    ui.label(egui::RichText::new(*desc)
                        .color(egui::Color32::from_rgb(160, 160, 175)));
                }
                if let Some(u) = self.update.clone().filter(|u| u.offer) {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(if u.is_newer {
                            format!("Update available: {}", u.tag)
                        } else { "Patched build available".into() })
                            .color(egui::Color32::from_rgb(140, 220, 160)));
                        if ui.button("Update now").clicked() {
                            match updater::download_and_install(&u) {
                                Ok(()) => { self.quitting = true;
                                    ui.ctx().send_viewport_cmd(
                                        egui::ViewportCommand::Close); }
                                Err(e) => self.status = e,
                            }
                        }
                    });
                    ui.add_space(4.0);
                }
                ui.add_space(6.0);
                preview_mockup(ui, self.settings_tab);
                ui.add_space(10.0);
                match self.settings_tab {
                    "Welcome" => self.tab_welcome(ui),
                    "Personalization" => self.tab_personalization(ui),
                    "Folder Portals" => self.tab_portals(ui),
                    "Peek" => self.tab_peek(ui),
                    "Hide" => self.tab_hide(ui),
                    "Rollup" => self.tab_rollup(ui),
                    "Tabs" => self.tab_tabs(ui),
                    "Pages" => self.tab_pages(ui),
                    "Rules" => self.tab_rules(ui),
                    "Layout" => self.tab_layout(ui),
                    _ => self.tab_about(ui),
                }
                if !self.status.is_empty() {
                    ui.add_space(8.0);
                    ui.label(&self.status);
                }
            });
        });
    }

    fn check(ui: &mut egui::Ui, flag: &mut bool, dirty: &mut bool, label: &str) {
        if ui.checkbox(flag, label).changed() { *dirty = true; }
    }

    fn import_from_picker(&mut self) {
        if let Some(path) = win::pick_backup_file(false,
            &import::fences_backup_dir()) {
            match std::fs::read_to_string(&path) {
                Ok(xml) => {
                    let notes = import::apply_import(&mut self.cfg,
                        import::import_any_xml(&xml));
                    self.desktop_items = model::desktop_items();
                    self.status = notes.join(" ");
                    self.first_launch = false;
                    self.dirty = true;
                }
                Err(e) => self.status = format!("Could not read that file: {e}"),
            }
        }
    }

    fn tab_welcome(&mut self, ui: &mut egui::Ui) {
        ui.label("Group icons on your desktop, access folders from your \
                  desktop, and scroll them smoothly.");
        ui.add_space(8.0);
        ui.strong("Getting started");
        ui.label("• Draw a rectangle on your desktop holding left + right \
                  mouse to create a picket.");
        ui.label("• Mouse over a picket title to expand it.");
        ui.label("• Drag a picket by its titlebar; drag any edge or corner \
                  to resize.");
        ui.label("• Right-click a picket title for Rename, View, Sort by, \
                  and Configure.");
        ui.label("• Drag icons between pickets, or out to the desktop.");
        ui.add_space(8.0);
        ui.strong("Basic options");
        let mut enabled = !self.cfg.hidden;
        if ui.checkbox(&mut enabled, "Enable Picket").changed() {
            self.cfg.hidden = !enabled;
            self.dirty = true;
        }
        Self::check(ui, &mut self.cfg.create_gesture, &mut self.dirty,
            "Create pickets by drawing with left + right mouse");
        let mut hide_icons = self.cfg.hide_desktop_icons;
        if ui.checkbox(&mut hide_icons,
            "Hide desktop icons (icons live in pickets)").changed() {
            self.cfg.hide_desktop_icons = hide_icons;
            self.dirty = true;
        }
        Self::check(ui, &mut self.cfg.win_d_hide, &mut self.dirty,
            "Win+D hides/shows pickets instantly");
        let mut start_win = self.cfg.start_with_windows;
        if ui.checkbox(&mut start_win, "Start with Windows").changed() {
            self.cfg.start_with_windows = start_win;
            win::set_start_with_windows(start_win);
            self.dirty = true;
        }
        // Obvious import path: if a Fences backup exists, offer it
        // right here (first launch or leftover starter layout).
        if import::has_backup() {
            ui.add_space(8.0);
            ui.strong("Backup file found");
            ui.label("Import a layout from a backup file - picket \
                      positions, titles, and which icons go where. \
                      This replaces the current pickets.");
            if ui.button("Import from a backup file").clicked() {
                let notes = import::apply_import(&mut self.cfg,
                    import::import_latest_backup());
                self.desktop_items = model::desktop_items();
                self.status = notes.join(" ");
                self.first_launch = false;
                self.dirty = true;
            }
        }
        if ui.button("Choose backup file...").clicked() {
            self.import_from_picker();
        }
        if self.first_launch {
            ui.add_space(8.0);
            ui.strong("First launch");
            ui.label("Auto-group your desktop icons into Programs, \
                      Documents, and Folders?");
            if ui.button("Auto-group my desktop icons").clicked() {
                self.cfg.fences = model::auto_group_fences();
                self.desktop_items = model::desktop_items();
                self.first_launch = false;
                self.status = "Desktop icons grouped by the default rules.".into();
                self.dirty = true;
            }
            if ui.button("No thanks").clicked() {
                self.first_launch = false;
            }
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Hide / show pickets").clicked() {
                self.cfg.hidden = !self.cfg.hidden;
                self.dirty = true;
            }
            if ui.button("Peek").clicked() {
                self.peek_until = Some(Instant::now() + Duration::from_secs(3));
            }
            if ui.button("Screenshot").clicked() {
                ui.ctx().request_screenshot(|image| save_screenshot(&image));
                self.status = "Screenshot saved to Downloads.".into();
            }
        });
    }

    fn tab_personalization(&mut self, ui: &mut egui::Ui) {
        ui.label("Customize your picket groups' background color & style.");
        ui.add_space(8.0);
        ui.strong("Background color");
        let mut tint = egui::Color32::from_rgb(
            self.cfg.tint[0], self.cfg.tint[1], self.cfg.tint[2]);
        if ui.color_edit_button_srgba(&mut tint).changed() {
            self.cfg.tint = [tint.r(), tint.g(), tint.b()];
            self.dirty = true;
        }
        if ui.add(egui::Slider::new(&mut self.cfg.opacity, 0.2..=1.0)
            .text("Transparency")).changed() {
            self.dirty = true;
        }
        ui.add_space(8.0);
        ui.strong("Icons");
        if ui.add(egui::Slider::new(&mut self.cfg.icon_size, 24.0..=64.0)
            .text("Icon size")).changed() {
            self.dirty = true;
        }
        ui.add_space(8.0);
        ui.strong("Titlebars");
        Self::check(ui, &mut self.cfg.show_titles, &mut self.dirty, "Always visible");
        ui.label("Titlebar color");
        let mut tb = egui::Color32::from_rgb(
            self.cfg.titlebar_tint[0], self.cfg.titlebar_tint[1],
            self.cfg.titlebar_tint[2]);
        if ui.color_edit_button_srgba(&mut tb).changed() {
            self.cfg.titlebar_tint = [tb.r(), tb.g(), tb.b()];
            self.dirty = true;
        }
        ui.add_space(8.0);
        ui.strong("Additional tweaks");
        Self::check(ui, &mut self.cfg.hide_scrollbars, &mut self.dirty,
            "Hide scrollbars until mouseover");
        Self::check(ui, &mut self.cfg.fade_until_mouseover, &mut self.dirty,
            "Fade pickets until mouseover");
        Self::check(ui, &mut self.cfg.blur_background, &mut self.dirty,
            "Blur / frosted background");
        Self::check(ui, &mut self.cfg.light_theme, &mut self.dirty,
            "Light theme");
        if ui.add(egui::Slider::new(&mut self.cfg.corner_radius, 0.0..=24.0)
            .text("Corner radius")).changed() {
            self.dirty = true;
        }
        let mut arrows = self.cfg.hide_shortcut_arrows;
        if ui.checkbox(&mut arrows,
            "Hide shortcut arrows (needs Explorer restart)").changed() {
            self.cfg.hide_shortcut_arrows = arrows;
            win::set_shortcut_arrows_hidden(arrows);
            self.dirty = true;
        }
    }

    fn tab_portals(&mut self, ui: &mut egui::Ui) {
        ui.label("Access the contents of any folder directly from the \
                  desktop in a live view.");
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label("Folder:");
            ui.text_edit_singleline(&mut self.new_portal_path);
            if ui.button("Add folder portal").clicked()
                && !self.new_portal_path.is_empty() {
                let p = PathBuf::from(std::mem::take(&mut self.new_portal_path));
                let title = p.file_name().map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "Portal".into());
                let mut f = Fence::portal(&title, p, 160.0, 160.0, 640.0, 440.0);
                f.page = self.cfg.page;
                self.cfg.fences.push(f);
                self.dirty = true;
            }
        });
        ui.add_space(8.0);
        ui.strong("Settings");
        Self::check(ui, &mut self.cfg.inherit_portal_view, &mut self.dirty,
            "Inherit view mode from parent");
        ui.add_space(8.0);
        ui.strong("Pickets");
        for f in self.cfg.fences.clone() {
            ui.label(format!("{} — {}x{} at {},{}",
                f.title, f.w as i32, f.h as i32, f.x as i32, f.y as i32));
        }
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.new_fence_title);
            if ui.button("Add group picket").clicked()
                && !self.new_fence_title.is_empty() {
                let t = std::mem::take(&mut self.new_fence_title);
                let mut f = Fence::group(&t, 120.0, 120.0, 520.0, 380.0);
                f.page = self.cfg.page;
                self.cfg.fences.push(f);
                self.dirty = true;
            }
        });
    }

    fn tab_peek(&mut self, ui: &mut egui::Ui) {
        ui.label("Peek brings your pickets to the top instantly, \
                  using hotkeys.");
        ui.add_space(8.0);
        ui.strong("Taskbar icon");
        Self::check(ui, &mut self.cfg.peek_taskbar_icon, &mut self.dirty,
            "Add \"Show pickets\" icon to my taskbar");
        ui.add_space(8.0);
        ui.strong("Hot corner");
        Self::check(ui, &mut self.cfg.peek_hot_corner, &mut self.dirty,
            "Show pickets by clicking the lower right corner of your screen");
        ui.add_space(8.0);
        ui.strong("Hot keys");
        Self::check(ui, &mut self.cfg.peek_hotkeys, &mut self.dirty, "Show pickets with hotkeys");
        ui.label("Show pickets (toggle):        Win + Space");
        ui.label("Show pickets (press & hold):  Win + Control + Space");
    }

    fn tab_hide(&mut self, ui: &mut egui::Ui) {
        ui.label("Quickly hide & show your desktop icons by \
                  double-clicking blank space on your desktop.");
        ui.add_space(8.0);
        ui.strong("Settings");
        Self::check(ui, &mut self.cfg.quick_hide_enabled, &mut self.dirty, "Enabled");
        ui.label("Hide all desktop icons and picket groups");
    }

    fn tab_rollup(&mut self, ui: &mut egui::Ui) {
        ui.label("Collapse a picket into its titlebar to keep your icons \
                  tucked away. Rolled-up pickets expand on mouseover.");
        ui.add_space(8.0);
        ui.label("• Double-click a picket titlebar to roll it up");
        ui.label("• Pickets at the top edge of the screen start rolled up");
        ui.label("• Move mouse over the titlebar to reveal");
        ui.add_space(8.0);
        ui.strong("Settings");
        Self::check(ui, &mut self.cfg.rollup_enabled, &mut self.dirty, "Enabled");
        Self::check(ui, &mut self.cfg.rollup_double_click, &mut self.dirty,
            "Double-click picket titlebar to enable/disable roll-up");
        Self::check(ui, &mut self.cfg.rollup_edge_dock, &mut self.dirty,
            "Roll up picket groups placed on edge of screen");
    }

    fn tab_tabs(&mut self, ui: &mut egui::Ui) {
        ui.label("Tabs help keep your desktop tidy, organized and \
                  quickly accessible.");
        ui.add_space(8.0);
        ui.label("• Right-click a picket title and choose Add tab");
        ui.add_space(8.0);
        ui.strong("Settings");
        Self::check(ui, &mut self.cfg.tabs_enabled, &mut self.dirty, "Enable creating new tabs");
        Self::check(ui, &mut self.cfg.tabs_confirm, &mut self.dirty,
            "Require confirmation before creating new tabs");
        Self::check(ui, &mut self.cfg.tabs_mouseover, &mut self.dirty, "Switch tabs on mouseover");
    }

    fn tab_pages(&mut self, ui: &mut egui::Ui) {
        ui.label("Access multiple screens of icons, like on your mobile \
                  phone. Keep different parts of your computing life separate.");
        ui.add_space(8.0);
        ui.strong("Settings");
        Self::check(ui, &mut self.cfg.pages_enabled, &mut self.dirty, "Enable pages");
        if self.cfg.pages_enabled {
            ui.horizontal(|ui| {
                ui.label("Page:");
                for p in 0..2 {
                    if ui.selectable_label(self.cfg.page == p,
                        format!("{}", p + 1)).clicked() {
                        self.cfg.page = p;
                        self.dirty = true;
                    }
                }
            });
        }
    }

    fn tab_rules(&mut self, ui: &mut egui::Ui) {
        ui.label("Automatically sort icons into groups based on their \
                  name, file type, or other criteria.");
        ui.add_space(8.0);
        ui.strong("Type-based rules");
        for rule in &mut self.cfg.rules {
            let label = format!("{} go to {}", rule_label(&rule.kind),
                rule.fence_title);
            if ui.checkbox(&mut rule.enabled, label).changed() {
                self.dirty = true;
            }
        }
        ui.label("Rules are evaluated in order; new desktop icons are                   sorted immediately.");
        if ui.button("Apply rules now").clicked() {
            for f in &mut self.cfg.fences {
                f.excluded.clear();
            }
            self.desktop_items = model::desktop_items();
            self.dirty = true;
            self.status = "Rules applied.".into();
        }
        ui.add_space(8.0);
        ui.strong("Name-based rules");
        ui.horizontal(|ui| {
            ui.label("Icons whose name contains:");
            ui.text_edit_singleline(&mut self.rule_name);
            ui.label("go to picket:");
            ui.text_edit_singleline(&mut self.rule_fence);
            if ui.button("Add rule").clicked()
                && !self.rule_name.is_empty() && !self.rule_fence.is_empty() {
                self.cfg.rules.insert(0, Rule {
                    kind: RuleKind::NameContains(std::mem::take(&mut self.rule_name)),
                    fence_title: std::mem::take(&mut self.rule_fence),
                    enabled: true,
                });
                self.dirty = true;
            }
        });
    }

    fn tab_layout(&mut self, ui: &mut egui::Ui) {
        ui.label("Maintain backups, adjust layout snapping, and other \
                  layout settings.");
        ui.add_space(8.0);
        Self::check(ui, &mut self.cfg.lock_all, &mut self.dirty,
            "Lock all pickets in place");
        ui.add_space(8.0);
        ui.strong("Layout backups");
        Self::check(ui, &mut self.cfg.daily_backups, &mut self.dirty,
            "Maintain daily backups (most recent 7 days will be kept)");
        ui.horizontal(|ui| {
            if ui.button("Import from a backup file").clicked() {
                let notes = import::apply_import(&mut self.cfg,
                    import::import_latest_backup());
                self.status = notes.join(" ");
                self.dirty = true;
            }
            if ui.button("Choose backup file...").clicked() {
                self.import_from_picker();
            }
            if ui.button("Export backup...").clicked() {
                if let Some(path) = win::pick_backup_file(true,
                    &model::config_dir().join("Backups")) {
                    match std::fs::write(&path, import::export_xml(&self.cfg)) {
                        Ok(()) => self.status = format!("Backup exported to {}.", path.display()),
                        Err(e) => self.status = format!("Export failed: {e}"),
                    }
                }
            }
        });
        ui.label(format!("Backups: {}",
            model::config_dir().join("Backups").display()));
        for b in list_backups() {
            let name = b.file_name().unwrap_or_default()
                .to_string_lossy().to_string();
            if ui.button(format!("Restore {name}")).clicked() {
                if let Ok(s) = std::fs::read_to_string(&b) {
                    if s.contains("<PicketBackup") || s.contains("<Groups>") {
                        let notes = import::apply_import(&mut self.cfg,
                            import::import_any_xml(&s));
                        self.status = notes.join(" ");
                        self.dirty = true;
                    } else if let Ok(cfg) = serde_json::from_str::<Config>(&s) {
                        self.cfg = cfg;
                        self.dirty = true;
                        self.status = "Layout restored.".into();
                    }
                }
            }
        }
        if ui.button("Clear all pickets (fresh start)").clicked() {
            self.cfg.fences.clear();
            self.dirty = true;
            self.status = "All pickets cleared.".into();
        }
        ui.add_space(8.0);
        ui.strong("Group spacing & layout snapping");
        Self::check(ui, &mut self.cfg.snap_enabled, &mut self.dirty, "Enable snapping");
        ui.horizontal(|ui| {
            Self::check(ui, &mut self.cfg.snap_spacing, &mut self.dirty, "Keep groups spaced");
            if ui.add(egui::DragValue::new(&mut self.cfg.snap_spacing_px)
                .range(0.0..=40.0)).changed() {
                self.dirty = true;
            }
            ui.label("pixels apart when moving");
        });
        Self::check(ui, &mut self.cfg.snap_even_multiples, &mut self.dirty,
            "Keep groups sized to even multiples (1x1, 2x2, 3x2, etc) when resizing");
        Self::check(ui, &mut self.cfg.snap_align_edges, &mut self.dirty,
            "Keep group edges lined up when moving");
        ui.label("Disable snapping at any time by holding shift");
        ui.add_space(8.0);
        ui.strong("Icon spacing");
        Self::check(ui, &mut self.cfg.icon_spacing_same, &mut self.dirty,
            "Use same spacing inside and outside of picket groups");
    }

    fn tab_about(&mut self, ui: &mut egui::Ui) {
        let tex = ui.ctx().load_texture("picket-icon",
            egui::ColorImage::from_rgba_unmultiplied([64, 64],
                include_bytes!("../assets/icon2-64.rgba")),
            egui::TextureOptions::LINEAR);
        ui.horizontal(|ui| {
            ui.image((tex.id(), egui::vec2(72.0, 72.0)));
            ui.vertical(|ui| {
                ui.heading(egui::RichText::new("Picket").size(28.0));
                ui.label(format!("Version {}", updater::VERSION));
                ui.label("Free and open source, and staying that way.");
            });
        });
        ui.add_space(8.0);
        if let Some(u) = self.update.clone().filter(|u| u.offer) {
            ui.horizontal(|ui| {
                ui.label(if u.is_newer { format!("Update available: {}", u.tag) } else { "Patched build available".into() });
                if ui.button("Update now").clicked() {
                    match updater::download_and_install(&u) {
                        Ok(()) => { self.quitting = true; ui.ctx()
                            .send_viewport_cmd(egui::ViewportCommand::Close); }
                        Err(e) => self.status = e,
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            if ui.button("Check for updates").clicked() {
                self.update_rx = Some(updater::check_async());
                self.status = "Checking...".into();
            }
            if ui.button("Reinstall / patch").clicked() {
                match &self.update {
                    Some(u) => {
                        let u = u.clone();
                        match updater::download_and_install(&u) {
                            Ok(()) => { self.quitting = true; ui.ctx()
                                .send_viewport_cmd(egui::ViewportCommand::Close); }
                            Err(e) => self.status = e,
                        }
                    }
                    None => {
                        self.update_rx = Some(updater::check_async());
                        self.status = "Checking for latest build...".into();
                    }
                }
            }
        });
        ui.add_space(8.0);
        ui.label("Free and open source, and staying that way. Donations \
                  are optional, any amount, none expected.");
        ui.horizontal(|ui| {
            if ui.button("Venmo @Shawn-Rodis").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab("https://venmo.com/u/Shawn-Rodis"));
            }
            if ui.button("Cash App $ShawnRodis").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab("https://cash.app/$ShawnRodis"));
            }
        });
    }

}

fn rule_label(k: &RuleKind) -> String {
    match k {
        RuleKind::Folders => "Folders".into(),
        RuleKind::Documents => "Documents".into(),
        RuleKind::Images => "Images".into(),
        RuleKind::MusicVideo => "Music & Video".into(),
        RuleKind::Downloads => "Downloads".into(),
        RuleKind::WebLinks => "Web Links".into(),
        RuleKind::ProgramShortcuts => "Program Shortcuts".into(),
        RuleKind::NameContains(s) => format!("Name contains '{s}'"),
        RuleKind::NameStartsEnds(a, b) => format!("Name starts '{a}' / ends '{b}'"),
        RuleKind::TargetContains(s) => format!("Target contains '{s}'"),
        RuleKind::CreatedDuring(a, b) => format!("Created {a}:00–{b}:00"),
        RuleKind::CreatedOnDay(d) => format!("Created on day {d}"),
        RuleKind::SizeGreaterThan(n) => format!("Size > {n} bytes"),
        RuleKind::Extension(e) => format!(".{e} files"),
    }
}
fn list_backups() -> Vec<PathBuf> {
    let dir = model::config_dir().join("Backups");
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    v.sort();
    v
}
fn save_screenshot(image: &egui::ColorImage) {
    let [w, h] = image.size;
    let path = win::downloads_dir().join("picket-settings.png");
    if let Ok(file) = std::fs::File::create(&path) {
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        if let Ok(mut writer) = enc.write_header() {
            let bytes: Vec<u8> = image.pixels.iter()
                .flat_map(|p| p.to_array()).collect();
            let _ = writer.write_image_data(&bytes);
        }
    }
}

/// One-time fixes for configs saved by the first build: Programs was
/// a portal over the whole desktop (showing everything), and the
/// Files/Folders fences sat expanded mid-screen instead of rolled
/// up at the top edge. Edge-docked fences start rolled up.
fn migrate(cfg: &mut Config) {
    if cfg.migrated { return; } // once only: don't re-roll fences every launch
    cfg.migrated = true;
    for f in &mut cfg.fences {
        let is_desktop_portal = matches!(f.kind(),
            FenceKind::Portal { path } if *path == model::desktop_dir());
        if is_desktop_portal && f.title == "Programs" {
            f.tabs = vec![Tab { title: f.title.clone(),
                kind: FenceKind::Group { items: vec![] } }];
            f.active_tab = 0;
        }
        // Near the top edge counts as edge-docked (the first
        // build's starter fences sat at y=40, expanded).
        if f.y <= 64.0 {
            f.rolled_up = true;
        }
    }
    // Drop exact duplicate fences (same title, overlapping).
    let mut seen: Vec<(String, i32, i32)> = Vec::new();
    cfg.fences.retain(|f| {
        let key = (f.title.to_lowercase(), f.x as i32 / 40, f.y as i32 / 40);
        if seen.contains(&key) { false } else { seen.push(key); true }
    });
    // 0.38 over bright wallpaper washed out grey; with working
    // alpha, Fences-style dark at mid transparency is ~0.55.
    if (cfg.opacity - 0.38).abs() < 0.001 {
        cfg.opacity = 0.55;
    }
}


/// Scale a rect between resolutions, anchored to nearest corner
/// (right/bottom margins preserved proportionally).
fn scale_rect(x: f32, y: f32, w: f32, h: f32,
              ow: f32, oh: f32, nw: f32, nh: f32)
    -> (f32, f32, f32, f32) {
    let sx = nw / ow.max(1.0);
    let sy = nh / oh.max(1.0);
    let w2 = (w * sx).max(220.0).min(nw);
    let h2 = (h * sy).max(34.0).min(nh);
    let x2 = if x + w / 2.0 > ow / 2.0 {
        nw - (ow - x - w) * sx - w2
    } else { x * sx };
    let y2 = if y + h / 2.0 > oh / 2.0 {
        nh - (oh - y - h) * sy - h2
    } else { y * sy };
    (x2.clamp(0.0, (nw - w2).max(0.0)),
     y2.clamp(0.0, (nh - h2).max(0.0)), w2, h2)
}
