#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod import;
mod model;
mod scroll;
mod updater;
mod win;

use model::{Config, Fence, FenceKind, Rule, RuleKind, SortMode, Tab};
use scroll::SmoothScroll;
use std::collections::{HashMap, HashSet};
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
            // Transparent root: eframe's wgpu integration reads
            // transparent-backbuffer support from the ROOT viewport
            // only. Without this, fence viewports got an opaque
            // alpha mode and rendered solid black. Settings panel
            // fills its own background, so it stays opaque-looking.
            .with_transparent(true)
            .with_inner_size([980.0, 680.0])
            .with_min_inner_size([720.0, 520.0]),
        // Wgpu, not the default Glow renderer: Homestead learned
        // Glow flashes black and stutters dragging/resizing on
        // Windows + NVIDIA; Wgpu is the native DirectX path.
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    // One frame in flight: fewer swapchain buffers per picket
    // viewport (RAM), still vsync-paced.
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
    scrolls: HashMap<u64, SmoothScroll>,
    icons: HashMap<PathBuf, Option<egui::TextureHandle>>,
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
    last_pin: Instant,
    last_update_check: Instant,
    last_icon_hide: Instant,
    peek_key_was_down: bool,
    hover_expanded: HashSet<u64>,
    hover_seen: HashMap<u64, Instant>,
    anim_h: HashMap<u64, f32>,
    settings_tab: &'static str,
    selected: Option<PathBuf>,
    editing_title: Option<u64>,
    edit_text: String,
    drag_item: Option<(u64, PathBuf)>,
    pending_fences: Vec<Fence>,
    dragging_fence: Option<u64>,
    resizing_fence: Option<u64>,
    menu_open: Option<u64>,
    typeahead: String,
    typeahead_at: Option<Instant>,
    typeahead_fence: Option<u64>,
    fling_vel: f32,
    first_launch: bool,
    page_key_was_down: bool,
    portal_nav: HashMap<u64, PathBuf>,
    portal_filter: HashMap<u64, String>,
    last_screen: String,
    win_d_was_down: bool,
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
                let (nx, ny) = resolve_overlap(f.x, f.y, f.w, vh,
                    &areas, &placed);
                f.x = nx; f.y = ny;
                placed.push((f.x, f.y, f.w, vh));
            }
        }
        // Create the snap-preview overlay now, hidden: creating
        // any window mid-drag breaks the OS drag (see win.rs).
        win::snap_preview_init();
        win::set_start_with_windows(cfg.start_with_windows);
        cfg.daily_backup();
        if cfg.hide_desktop_icons {
            win::set_desktop_icons_visible(false);
        }
        let (tray, tray_rx) = make_tray();
        Self {
            cfg,
            scrolls: HashMap::new(),
            icons: HashMap::new(),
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
            last_pin: Instant::now(),
            last_update_check: Instant::now(),
            last_icon_hide: Instant::now(),
            peek_key_was_down: false,
            hover_expanded: HashSet::new(),
            hover_seen: HashMap::new(),
            anim_h: HashMap::new(),
            settings_tab: "Welcome",
            selected: None,
            editing_title: None,
            edit_text: String::new(),
            drag_item: None,
            pending_fences: Vec::new(),
            dragging_fence: None,
            resizing_fence: None,
            menu_open: None,
            typeahead: String::new(),
            typeahead_at: None,
            typeahead_fence: None,
            fling_vel: 0.0,
            first_launch,
            page_key_was_down: false,
            portal_nav: HashMap::new(),
            portal_filter: HashMap::new(),
            last_screen: String::new(),
            win_d_was_down: false,
        }
    }
    fn save(&mut self) {
        // Never write config / toggle the desktop icon layer
        // mid-drag: sync_pos marked dirty every frame, so this
        // ran per frame and flickered Explorer under the drag.
        if self.dragging_fence.is_some() { return; }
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
        win::set_desktop_icons_visible(true);
    }
    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] { [0.0, 0.0, 0.0, 0.0] } // fence viewports are transparent; opaque clear made them solid black

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // Settings X hides to tray; pickets stay. Only tray
        // Quit (or the updater) actually exits.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.show_settings = false;
        }
        let dt = self.last_frame.elapsed().as_secs_f32().clamp(0.0001, 0.1);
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
                        self.editing_title = Some(f.id);
                        self.edit_text = f.title.clone();
                        self.cfg.fences.push(f);
                        self.dirty = true;
                    }
                }
            }
        }
        // Icon drag between fences / to desktop completes on release.
        if self.drag_item.is_some() {
            ctx.request_repaint_after(Duration::from_millis(30));
            if !win::key_down(win::VK_LBUTTON) {
                let (src_id, path) = self.drag_item.take().unwrap();
                let (cx, cy) = win::cursor_pos();
                let target = self.cfg.fences.iter().find(|f| {
                    let h = if f.rolled_up
                        && !self.hover_expanded.contains(&f.id) { 34.0 } else { f.h };
                    cx >= f.x && cx <= f.x + f.w && cy >= f.y && cy <= f.y + h
                }).map(|f| f.id);
                self.drop_item(src_id, target, path);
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
        if self.dragging_fence.is_some() {
            self.last_scan = Instant::now();
        } else if self.last_scan.elapsed() > Duration::from_secs(2) {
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

        // Fence viewports.
        if !self.cfg.hidden {
            let page = self.cfg.page;
            let fence_ids: Vec<u64> = self.cfg.fences.iter()
                .filter(|f| f.page == page).map(|f| f.id).collect();
            for id in fence_ids {
                self.show_fence(&ctx, id, dt, peeking);
            }
            // Live snap preview: ghost outline where the dragged
            // picket will land (corner/edge/neighbour), so the
            // snap is visible before release. Native layered
            // overlay (win::snap_preview_*), NOT an egui viewport:
            // spawning a viewport mid-OS-drag broke drag capture
            // and painted an opaque white bar. The overlay is
            // pre-created, colour-key transparent, mouse-
            // passthrough and never activates.
            let mut preview_shown = false;
            if let Some(drag_id) = self.dragging_fence {
                if self.cfg.snap_enabled && !win::key_down(win::VK_SHIFT) {
                    if let Some(f) = self.cfg.fences.iter()
                        .find(|f| f.id == drag_id).cloned() {
                        let cur_h = if f.rolled_up { 34.0 } else { f.h };
                        let others: Vec<(f32, f32, f32, f32)> = self.cfg.fences.iter()
                            .filter(|o| o.id != drag_id)
                            .map(|o| (o.x, o.y, o.w,
                                if o.rolled_up { 34.0 } else { o.h }))
                            .collect();
                        let (nx, ny) = snap_target(f.x, f.y, f.w, cur_h,
                            &win::work_areas(), &others);
                        let (nx, ny) = resolve_overlap(nx, ny, f.w, cur_h,
                            &win::work_areas(), &others);
                        if (nx - f.x).abs() > 1.0 || (ny - f.y).abs() > 1.0 {
                            win::snap_preview_show(nx, ny, f.w, cur_h);
                            preview_shown = true;
                        }
                    }
                }
                ctx.request_repaint();
            }
            if !preview_shown {
                win::snap_preview_hide();
            }
            // Re-pin to desktop bottom periodically (Explorer restarts,
            // focus changes can raise windows).
            // Time-based, not frame-count: % 120 frames at high
            // refresh was under a second, and SetWindowPos that
            // often made small pickets wobble. 30 s is plenty.
            if self.dragging_fence.is_some() {
                // No re-pin SetWindowPos anywhere near a drag,
                // and none immediately on release either.
                self.last_pin = Instant::now();
                self.last_icon_hide = Instant::now();
            }
            if self.last_pin.elapsed() > Duration::from_secs(30)
                && self.dragging_fence.is_none()
                && self.resizing_fence.is_none() {
                self.last_pin = Instant::now();
                for f in &self.cfg.fences {
                    win::pin_to_desktop(&format!("Picket picket {}", f.id));
                }
            }
            if self.cfg.hide_desktop_icons
                && self.last_icon_hide.elapsed() > Duration::from_secs(2) {
                self.last_icon_hide = Instant::now();
                win::set_desktop_icons_visible(false);
            }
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
    fn show_fence(&mut self, ctx: &egui::Context, id: u64, dt: f32, peeking: bool) {
        let Some(idx) = self.cfg.fences.iter().position(|f| f.id == id) else { return };
        let fence = self.cfg.fences[idx].clone();
        let expanded = !fence.rolled_up || !self.cfg.rollup_enabled
            || self.hover_expanded.contains(&fence.id)
            || self.resizing_fence == Some(fence.id);
        let target_h = if expanded { fence.h } else { 34.0 };
        let any_drag = self.dragging_fence.is_some();
        let cur = self.anim_h.entry(fence.id).or_insert(target_h);
        if any_drag {
            // Height frozen for every picket during a drag: no
            // animation step, no size change, nothing for the
            // OS drag to fight.
        } else if self.resizing_fence == Some(fence.id) {
            // No height animation fighting a drag/resize: lagging
            // height lets the pointer outrun the bottom edge,
            // which read as hover-leave and rolled the picket up.
            *cur = target_h;
        }
        if !any_drag {
            let k = 1.0 - (-dt / 0.09).exp();
            *cur += (target_h - *cur) * k;
            if (target_h - *cur).abs() < 1.0 { *cur = target_h; }
            else { ctx.request_repaint(); }
        }
        let height = *cur;
        let mut builder = egui::ViewportBuilder::default()
            .with_title(format!("Picket picket {}", fence.id));
        if !any_drag {
            // Position, size and window level are only asserted
            // when nothing is being dragged. Re-applying them
            // every frame during an OS drag (SetWindowPos for
            // every picket, HWND_BOTTOM for the dragged one)
            // fought the drag and wobbled, worst at fractional
            // DPI where logical->physical rounding oscillates.
            // During a drag the builder carries no geometry at
            // all: pure OS drag, zero app repositioning until
            // release, when snap/overlap apply once.
            builder = builder
                .with_position([fence.x, fence.y])
                .with_inner_size([fence.w, height])
                .with_window_level(if peeking {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::AlwaysOnBottom
                });
        }
        let builder = builder
            .with_decorations(false)
            .with_transparent(true)
            .with_taskbar(false)
            .with_resizable(false)
            .with_has_shadow(false);
        let vid = egui::ViewportId::from_hash_of(("picket", fence.id));
        let mut action = FenceAction::default();
        ctx.show_viewport_immediate(vid, builder, |ui, _class| {
            action = self.fence_ui(ui, &fence, dt, expanded);
        });
        self.apply_fence_action(idx, action);
    }

    fn fence_ui(&mut self, ui: &mut egui::Ui, fence: &Fence, dt: f32, expanded: bool) -> FenceAction {
        let mut act = FenceAction::default();
        let mut opacity = fence.opacity.unwrap_or(self.cfg.opacity);
        if self.cfg.fade_until_mouseover
            && !ui.rect_contains_pointer(ui.max_rect()) {
            opacity *= 0.3;
        }
        let tint = fence.tint.unwrap_or(self.cfg.tint);
        let panel = egui::Color32::from_rgba_unmultiplied(
            tint[0], tint[1], tint[2], (opacity * 255.0) as u8);
        let rect = ui.max_rect();
        // Rolled-up pickets expand on hover, collapse after the
        // pointer leaves (small grace so it doesn't flicker).
        // Resize drag owns the picket: never hover-collapse
        // mid-resize (pointer can leave the rect while pulling
        // an edge past the current bounds).
        if self.resizing_fence == Some(fence.id)
            && !ui.input(|i| i.pointer.primary_down()) {
            self.resizing_fence = None;
            self.hover_seen.insert(fence.id, Instant::now());
        }
        if fence.rolled_up && self.cfg.rollup_enabled
            && self.dragging_fence != Some(fence.id) {
            if self.resizing_fence == Some(fence.id) {
                self.hover_seen.insert(fence.id, Instant::now());
                self.hover_expanded.insert(fence.id);
            } else if ui.rect_contains_pointer(rect) {
                self.hover_seen.insert(fence.id, Instant::now());
                if self.hover_expanded.insert(fence.id) {
                    ui.ctx().request_repaint();
                }
            } else if self.hover_expanded.contains(&fence.id) {
                let seen = self.hover_seen.get(&fence.id).copied()
                    .unwrap_or_else(Instant::now);
                if hover_should_collapse(false, seen.elapsed()) {
                    self.hover_expanded.remove(&fence.id);
                    ui.ctx().request_repaint();
                } else {
                    ui.ctx().request_repaint_after(Duration::from_millis(60));
                }
            }
        }
        ui.painter().rect_filled(rect, self.cfg.corner_radius, panel);
        ui.painter().rect_stroke(rect, self.cfg.corner_radius,
            egui::Stroke::new(1.0, egui::Color32::from_white_alpha(36)),
            egui::StrokeKind::Inside);

        // Dark titlebar strip (not grey): slightly more opaque
        // than the panel, same family.
        let tb = self.cfg.titlebar_tint;
        ui.painter().rect_filled(
            egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), 30.0)),
            self.cfg.corner_radius,
            egui::Color32::from_rgba_unmultiplied(tb[0], tb[1], tb[2],
                ((opacity + 0.3).min(1.0) * 255.0) as u8));
        // Title bar: drag to move, double-click to roll up.
        let title_rect = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), 30.0));
        let title_resp = ui.interact(title_rect, ui.id().with("title"),
            egui::Sense::click_and_drag());
        if self.editing_title == Some(fence.id) {
            let edit_rect = egui::Rect::from_min_size(
                rect.min + egui::vec2(6.0, 4.0), egui::vec2(rect.width() - 12.0, 22.0));
            let resp = ui.put(edit_rect,
                egui::TextEdit::singleline(&mut self.edit_text));
            resp.request_focus();
            if resp.lost_focus()
                || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                act.rename_to = Some(self.edit_text.trim().to_string());
                self.editing_title = None;
            }
        } else if self.cfg.show_titles {
            ui.painter().with_clip_rect(egui::Rect::from_min_max(
                rect.min + egui::vec2(34.0, 0.0),
                egui::pos2(rect.max.x - 30.0, rect.min.y + 30.0)))
                .text(rect.min + egui::vec2(40.0, 15.0),
                egui::Align2::LEFT_CENTER, &fence.title,
                egui::FontId::proportional(14.0), egui::Color32::from_white_alpha(220));
        }
        // Hamburger menu (top-left) and X remove (top-right).
        let burger = egui::Rect::from_min_size(rect.min + egui::vec2(4.0, 0.0), egui::vec2(26.0, 30.0));
        let burger_resp = ui.interact(burger, ui.id().with("burger"),
            egui::Sense::click());
        // Drawn hamburger (the glyph is tofu in the bundled font).
        for dy in [-4.0, 0.0, 4.0] {
            let c = burger.center() + egui::vec2(0.0, dy);
            ui.painter().line_segment(
                [c - egui::vec2(6.0, 0.0), c + egui::vec2(6.0, 0.0)],
                egui::Stroke::new(1.6, egui::Color32::from_white_alpha(200)));
        }
        burger_resp.context_menu(|ui| {
            if ui.button("Rename picket").clicked() {
                self.editing_title = Some(fence.id);
                self.edit_text = fence.title.clone();
                ui.close();
            }
            ui.menu_button("View", |ui| {
                if ui.selectable_label(!fence.list_view, "Icons").clicked() {
                    act.list_view = Some(false); ui.close();
                }
                if ui.selectable_label(fence.list_view, "List").clicked() {
                    act.list_view = Some(true); ui.close();
                }
            });
            ui.menu_button("Sort by", |ui| {
                for (label, mode) in [("Name", SortMode::Name),
                                      ("Type", SortMode::Type),
                                      ("Date modified", SortMode::Date)] {
                    if ui.selectable_label(fence.sort == mode, label).clicked() {
                        act.sort = Some(mode); ui.close();
                    }
                }
            });
            if ui.button(if fence.rolled_up { "Unroll" } else { "Roll up" }).clicked() {
                act.toggle_rollup = true; ui.close();
            }
            if ui.button("Configure Picket...").clicked() {
                act.configure = true; ui.close();
            }
        });
        if burger_resp.clicked() {
            self.menu_open = if self.menu_open == Some(fence.id) {
                None
            } else { Some(fence.id) };
        }
        if self.menu_open == Some(fence.id) {
            let pos = rect.min + egui::vec2(4.0, 32.0);
            egui::Area::new(ui.id().with("burger-menu"))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_min_width(170.0);
                        if ui.button(if fence.rolled_up { "Unroll" }
                                     else { "Roll up" }).clicked() {
                            act.toggle_rollup = true;
                            self.menu_open = None;
                        }
                        if ui.button(if fence.locked { "Unlock position" }
                                     else { "Lock position" }).clicked() {
                            act.toggle_lock = true;
                            self.menu_open = None;
                        }
                        if ui.button("Configure Picket...").clicked() {
                            act.configure = true;
                            self.menu_open = None;
                        }
                        if ui.button("Delete picket").clicked() {
                            act.delete = true;
                            self.menu_open = None;
                        }
                    });
                });
            if ui.input(|i| i.pointer.primary_pressed())
                && !burger_resp.hovered()
                && ui.input(|i| i.pointer.hover_pos())
                    .is_some_and(|p| p.x > rect.min.x + 190.0
                                  || p.y > rect.min.y + 170.0) {
                self.menu_open = None;
            }
        }
        let x_rect = egui::Rect::from_min_size(
            egui::pos2(rect.max.x - 26.0, rect.min.y), egui::vec2(26.0, 30.0));
        let x_resp = ui.interact(x_rect, ui.id().with("close"),
            egui::Sense::click());
        // Drawn X (same tofu risk as the hamburger).
        let xc = x_rect.center();
        let xcol = if x_resp.hovered() { egui::Color32::from_rgb(255, 120, 120) }
            else { egui::Color32::from_white_alpha(170) };
        for (a, b) in [(-4.5, -4.5), (4.5, -4.5)] {
            ui.painter().line_segment(
                [xc + egui::vec2(a, b), xc - egui::vec2(a, b)],
                egui::Stroke::new(1.6, xcol));
        }
        if x_resp.clicked() { act.delete = true; }
        if title_resp.drag_started() && !fence.locked && !self.cfg.lock_all {
            self.dragging_fence = Some(fence.id);
            // OS window drag (WM_NCLBUTTONDOWN/HTCAPTION via
            // winit): the OS moves the window with the pointer.
            // Per-frame drag_delta + SetWindowPos fed back on
            // itself (window moves -> pointer-relative delta
            // flips) and wobbled.
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        // Sync stored position from the real window rect (the OS
        // owns it during drag); snap once the pointer releases.
        if let Some(outer) = ui.input(|i| i.viewport().outer_rect) {
            act.sync_pos = Some(outer.min);
        }
        if self.dragging_fence == Some(fence.id)
            && !ui.input(|i| i.pointer.primary_down()) {
            self.dragging_fence = None;
            act.snap = true;
        }
        // Touch tap on titlebar toggles open/closed.
        let touch_tap = ui.input(|i| i.events.iter().any(|e| matches!(e,
            egui::Event::Touch { phase: egui::TouchPhase::End, pos, .. }
            if title_rect.contains(*pos))));
        if touch_tap {
            act.toggle_rollup = true;
            if fence.rolled_up { self.hover_expanded.insert(fence.id); }
        } else if title_resp.double_clicked() && self.cfg.rollup_double_click {
            act.toggle_rollup = true;
        }
        // Left-click title = drag only. Rename lives in the
        // right-click menu so it never fights dragging.
        title_resp.context_menu(|ui| {
            if ui.button("Rename picket").clicked() {
                self.editing_title = Some(fence.id);
                self.edit_text = fence.title.clone();
                ui.close();
            }
            ui.menu_button("View", |ui| {
                for (label, size) in [("Small icons", 32.0),
                                      ("Medium icons", 40.0),
                                      ("Large icons", 56.0)] {
                    if ui.selectable_label(self.cfg.icon_size == size, label).clicked() {
                        act.icon_size = Some(size);
                        ui.close();
                    }
                }
                if ui.selectable_label(self.cfg.show_titles, "Show title").clicked() {
                    act.toggle_titles = true;
                    ui.close();
                }
            });
            ui.menu_button("Sort by", |ui| {
                for (label, mode) in [("Name", SortMode::Name),
                                      ("Type", SortMode::Type),
                                      ("Date modified", SortMode::Date)] {
                    if ui.selectable_label(fence.sort == mode, label).clicked() {
                        act.sort = Some(mode);
                        ui.close();
                    }
                }
            });
            ui.menu_button("Opacity / color", |ui| {
                let mut op = fence.opacity.unwrap_or(self.cfg.opacity);
                if ui.add(egui::Slider::new(&mut op, 0.2..=1.0)
                    .text("Opacity")).changed() {
                    act.opacity = Some(op);
                }
                let t = fence.tint.unwrap_or(self.cfg.tint);
                let mut col = egui::Color32::from_rgb(t[0], t[1], t[2]);
                if ui.color_edit_button_srgba(&mut col).changed() {
                    act.tint = Some([col.r(), col.g(), col.b()]);
                }
                if ui.button("Reset to global").clicked() {
                    act.opacity = Some(-1.0);
                    ui.close();
                }
            });
            ui.separator();
            if ui.button(if fence.rolled_up { "Unroll" } else { "Roll up" }).clicked() {
                act.toggle_rollup = true; ui.close();
            }
            if self.cfg.tabs_enabled && ui.button("Add tab (group)").clicked() {
                act.add_tab = true; ui.close();
            }
            if ui.button(if fence.locked { "Unlock position" }
                         else { "Lock position" }).clicked() {
                act.toggle_lock = true; ui.close();
            }
            if ui.button("Delete picket").clicked() { act.delete = true; ui.close(); }
            ui.separator();
            if ui.button("Configure Picket...").clicked() {
                act.configure = true; ui.close();
            }
        });
        if !expanded {
            if !fence.locked && !self.cfg.lock_all { self.resize_zones(ui, rect, fence.id, &mut act); }
            return act;
        }

        // Tabs.
        let mut top = rect.min.y + 32.0;
        if fence.tabs.len() > 1 {
            let mut x = rect.min.x + 8.0;
            for (i, tab) in fence.tabs.iter().enumerate() {
                let w = 14.0 + tab.title.len() as f32 * 7.0;
                let r = egui::Rect::from_min_size(egui::pos2(x, top), egui::vec2(w, 20.0));
                let resp = ui.interact(r, ui.id().with(("tab", i)),
                    egui::Sense::click_and_drag());
                if resp.drag_started() && win::key_down(win::VK_SHIFT) {
                    act.detach_tab = Some(i);
                }
                let col = if i == fence.active_tab {
                    egui::Color32::from_white_alpha(60)
                } else { egui::Color32::from_white_alpha(24) };
                ui.painter().rect_filled(r, 4.0, col);
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, &tab.title,
                    egui::FontId::proportional(12.0), egui::Color32::from_white_alpha(220));
                if resp.clicked() || (self.cfg.tabs_mouseover && resp.hovered()) {
                    act.set_tab = Some(i);
                }
                x += w + 4.0;
            }
            top += 24.0;
        }

        if matches!(fence.kind(), FenceKind::Portal { .. }) {
            let root = match fence.kind() {
                FenceKind::Portal { path } => path.clone(),
                _ => PathBuf::new(),
            };
            let cur = self.portal_nav.get(&fence.id).cloned()
                .unwrap_or_else(|| root.clone());
            let bar = egui::Rect::from_min_size(
                egui::pos2(rect.min.x + 6.0, top), egui::vec2(rect.width() - 12.0, 22.0));
            let mut bar_ui = ui.new_child(egui::UiBuilder::new()
                .max_rect(bar).layout(egui::Layout::left_to_right(egui::Align::Center)));
            if cur != root && bar_ui.button("< Back").clicked() {
                if let Some(parent) = cur.parent() {
                    if parent.starts_with(&root) {
                        self.portal_nav.insert(fence.id, parent.to_path_buf());
                    } else {
                        self.portal_nav.remove(&fence.id);
                    }
                }
            }
            bar_ui.label(cur.file_name().map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default());
            let filter = self.portal_filter.entry(fence.id).or_default();
            bar_ui.add(egui::TextEdit::singleline(filter)
                .hint_text("Filter...").desired_width(110.0));
            if bar_ui.button("Open folder").clicked() {
                win::open_path(&cur);
            }
            top += 26.0;
        }
        // Icon grid with smooth scrolling.
        let mut items = match fence.kind() {
            FenceKind::Portal { .. } => {
                let dir = self.portal_nav.get(&fence.id).cloned()
                    .unwrap_or_else(|| match fence.kind() {
                        FenceKind::Portal { path } => path.clone(),
                        _ => PathBuf::new(),
                    });
                model::list_dir(&dir)
            }
            _ => fence.items(&self.desktop_items, &self.cfg.rules),
        };
        if let Some(f) = self.portal_filter.get(&fence.id) {
            if !f.is_empty() {
                let needle = f.to_lowercase();
                items.retain(|p| display_name(p).to_lowercase().contains(&needle));
            }
        }
        let icon = fence.icon_size.unwrap_or(self.cfg.icon_size);
        let view = egui::Rect::from_min_max(
            egui::pos2(rect.min.x + 10.0, top),
            egui::pos2(rect.max.x - 10.0, rect.max.y - 8.0));
        let cols = if fence.list_view { 1 } else {
            ((view.width() / (icon + 56.0).max(96.0)).floor() as usize).max(1)
        };
        let (cell_w, cell_h) = if fence.list_view {
            (view.width(), 26.0)
        } else {
            (view.width() / cols as f32, icon + 50.0)
        };
        let rows = items.len().div_ceil(cols);
        let content_h = rows as f32 * cell_h + 8.0; // bottom padding
        // Type-ahead: typing jumps selection+scroll to first item
        // with that prefix; same letter cycles; buffer resets ~1 s.
        {
            let typed: String = ui.input(|i| i.events.iter().filter_map(|e| {
                if let egui::Event::Text(t) = e { Some(t.clone()) } else { None }
            }).collect());
            let focused = ui.rect_contains_pointer(rect)
                || self.selected.as_ref().is_some_and(|sel| items.contains(sel));
            if focused && !typed.is_empty()
                && self.editing_title.is_none() {
                let now = Instant::now();
                if self.typeahead_fence != Some(fence.id)
                    || self.typeahead_at.is_none_or(|t| {
                        now.duration_since(t) > Duration::from_millis(1000)
                    }) {
                    self.typeahead.clear();
                }
                self.typeahead_fence = Some(fence.id);
                self.typeahead_at = Some(now);
                for ch in typed.chars().filter(|c| c.is_alphanumeric()) {
                    let c = ch.to_ascii_lowercase();
                    // Single-letter only: each press cycles to
                    // the next item starting with that letter.
                    self.typeahead = c.to_string();
                    let prefix = self.typeahead.clone();
                    let cur = self.selected.as_ref()
                        .and_then(|sel| items.iter().position(|p| p == sel));
                    let start = cur.map(|i| i + 1).unwrap_or(0);
                    let found = (0..items.len()).map(|k| (start + k) % items.len())
                        .find(|&i| display_name(&items[i])
                            .to_lowercase().starts_with(&prefix));
                    if let Some(i) = found {
                        self.selected = Some(items[i].clone());
                        let row = (i / cols) as f32;
                        let scroll = self.scrolls.entry(fence.id).or_default();
                        scroll.max = (content_h - view.height()).max(0.0);
                        scroll.target = (row * cell_h).clamp(0.0, scroll.max);
                        ui.ctx().request_repaint();
                    }
                }
            }
        }
        let hovered = ui.rect_contains_pointer(view);
        let (offset, scroll_max) = {
            let scroll = self.scrolls.entry(fence.id).or_default();
            scroll.max = (content_h - view.height()).max(0.0);
            if hovered {
                let delta = ui.input(|i| i.smooth_scroll_delta.y);
                if delta != 0.0 { scroll.wheel(delta); }
            }
            if scroll.tick(dt) {
                ui.ctx().request_repaint(); // vsync-paced while moving
            }
            (scroll.offset, scroll.max)
        };

        // Touch/mouse drag on grid scrolls with fling momentum
        // (app-drawer feel for Moonlight/Parsec streaming).
        {
            let drag = ui.interact(view, ui.id().with("grid-drag"),
                egui::Sense::drag());
            if drag.dragged() {
                let dy = drag.drag_delta().y;
                let scroll = self.scrolls.entry(fence.id).or_default();
                scroll.max = scroll_max;
                scroll.jump_to(scroll.offset - dy);
                self.fling_vel = -dy / dt.max(0.001);
            }
            if drag.drag_stopped() && self.fling_vel.abs() > 50.0 {
                let scroll = self.scrolls.entry(fence.id).or_default();
                scroll.max = scroll_max;
                scroll.target = (scroll.offset + self.fling_vel * 0.35)
                    .clamp(0.0, scroll_max);
                self.fling_vel = 0.0;
                ui.ctx().request_repaint();
            }
        }
        let painter = ui.painter().with_clip_rect(view);
        for (i, path) in items.iter().enumerate() {
            let (col, row) = (i % cols, i / cols);
            let cell = grid_cell(view, col, row, cell_w, cell_h, offset);
            if cell.max.y < view.min.y || cell.min.y > view.max.y { continue; }
            let resp = ui.interact(cell, ui.id().with(("item", i)),
                egui::Sense::click_and_drag());
            if self.selected.as_deref() == Some(path.as_path()) {
                painter.rect_filled(cell.shrink(2.0), 6.0,
                    egui::Color32::from_rgba_unmultiplied(80, 140, 255, 90));
            } else if resp.hovered() {
                painter.rect_filled(cell.shrink(2.0), 6.0,
                    egui::Color32::from_white_alpha(28));
            }
            if resp.clicked() {
                self.selected = Some(path.clone());
            }
            if resp.drag_started() {
                self.drag_item = Some((fence.id, path.clone()));
                self.selected = Some(path.clone());
            }
            if resp.double_clicked() {
                if path.is_dir()
                    && matches!(fence.kind(), FenceKind::Portal { .. }) {
                    self.portal_nav.insert(fence.id, path.clone());
                } else {
                    win::open_path(path);
                }
            }
            // Icon texture (cached).
            let tex = self.icon_texture(ui.ctx(), path);
            let icon_rect = if fence.list_view {
                egui::Rect::from_min_size(cell.min + egui::vec2(4.0, 3.0),
                    egui::vec2(20.0, 20.0))
            } else {
                egui::Rect::from_center_size(
                    egui::pos2(cell.center().x, cell.min.y + icon / 2.0 + 4.0),
                    egui::vec2(icon, icon))
            };
            match tex {
                Some(t) => {
                    painter.image(t.id(), icon_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE);
                }
                None => {
                    painter.rect_filled(icon_rect.shrink(6.0), 4.0,
                        egui::Color32::from_white_alpha(70));
                }
            }
            let label = display_name(path);
            let mut job = egui::text::LayoutJob::single_section(
                label,
                egui::TextFormat {
                    font_id: egui::FontId::proportional(12.0),
                    color: egui::Color32::from_white_alpha(225),
                    ..Default::default()
                },
            );
            job.wrap = egui::text::TextWrapping {
                max_width: (cell_w - 16.0).max(40.0),
                max_rows: 2,
                break_anywhere: false, // word-wrap, never mid-word
                overflow_character: Some('\u{2026}'),
            };
            job.halign = if fence.list_view { egui::Align::LEFT }
                else { egui::Align::Center };
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            painter.galley(
                if fence.list_view {
                    egui::pos2(cell.min.x + 30.0, cell.center().y - 7.0)
                } else {
                    // halign=Center: galley is centered ON this
                    // point, so anchor at the cell center.
                    egui::pos2(cell.center().x,
                               cell.min.y + icon + 6.0)
                },
                galley,
                egui::Color32::from_white_alpha(225),
            );
        }
        // Scrollbar.
        if scroll_max > 0.0 && (!self.cfg.hide_scrollbars || hovered) {
            let track = egui::Rect::from_min_max(
                egui::pos2(view.max.x - 4.0, view.min.y),
                egui::pos2(view.max.x, view.max.y));
            let frac = view.height() / content_h.max(1.0);
            let thumb_h = (track.height() * frac).max(24.0);
            let thumb_y = track.min.y
                + (track.height() - thumb_h) * (offset / scroll_max);
            painter.rect_filled(
                egui::Rect::from_min_size(egui::pos2(track.min.x, thumb_y),
                    egui::vec2(4.0, thumb_h)),
                2.0, egui::Color32::from_white_alpha(90));
        }
        let dropped: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter()
            .filter_map(|f| Some(f.path().to_path_buf())).collect());
        if !dropped.is_empty() { act.dropped = dropped; }
        if !fence.locked && !self.cfg.lock_all { self.resize_zones(ui, rect, fence.id, &mut act); }
        act
    }

    /// Drag any edge or corner to resize, with matching cursors.
    fn resize_zones(&mut self, ui: &mut egui::Ui, rect: egui::Rect, fence_id: u64, act: &mut FenceAction) {
        use egui::CursorIcon as C;
        let e = 8.0;   // edge hit zone
        let c = 16.0;  // corner hit zone
        let (x0, y0, x1, y1) = (rect.min.x, rect.min.y, rect.max.x, rect.max.y);
        let zones: [(egui::Rect, i8, i8, C); 8] = [
            (egui::Rect::from_min_max(egui::pos2(x0 + c, y0), egui::pos2(x1 - c, y0 + e)), 0, -1, C::ResizeNorth),
            (egui::Rect::from_min_max(egui::pos2(x0 + c, y1 - e), egui::pos2(x1 - c, y1)), 0, 1, C::ResizeSouth),
            (egui::Rect::from_min_max(egui::pos2(x0, y0 + c), egui::pos2(x0 + e, y1 - c)), -1, 0, C::ResizeWest),
            (egui::Rect::from_min_max(egui::pos2(x1 - e, y0 + c), egui::pos2(x1, y1 - c)), 1, 0, C::ResizeEast),
            (egui::Rect::from_min_size(rect.min, egui::vec2(c, c)), -1, -1, C::ResizeNorthWest),
            (egui::Rect::from_min_size(egui::pos2(x1 - c, y0), egui::vec2(c, c)), 1, -1, C::ResizeNorthEast),
            (egui::Rect::from_min_size(egui::pos2(x0, y1 - c), egui::vec2(c, c)), -1, 1, C::ResizeSouthWest),
            (egui::Rect::from_min_size(egui::pos2(x1 - c, y1 - c), egui::vec2(c, c)), 1, 1, C::ResizeSouthEast),
        ];
        for (zone, dx, dy, cursor) in zones {
            let resp = ui.interact(zone, ui.id().with(("resize", dx, dy)),
                egui::Sense::drag());
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(cursor);
            }
            if resp.drag_started() {
                self.resizing_fence = Some(fence_id);
                self.hover_expanded.insert(fence_id);
                self.hover_seen.insert(fence_id, Instant::now());
            }
            if resp.dragged() {
                self.resizing_fence = Some(fence_id);
                self.hover_seen.insert(fence_id, Instant::now());
                act.resize_edge = Some((dx, dy, resp.drag_delta()));
            }
            if resp.drag_stopped() {
                self.resizing_fence = None;
                // Grace period restarts at release, not at the
                // last frame the pointer was inside the rect.
                self.hover_seen.insert(fence_id, Instant::now());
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

    fn icon_texture(&mut self, ctx: &egui::Context, path: &PathBuf)
        -> Option<egui::TextureHandle> {
        if let Some(t) = self.icons.get(path) {
            return t.clone();
        }
        if self.icons.len() > 256 { self.icons.clear(); }
        let tex = win::file_icon_rgba(path).map(|(w, h, px)| {
            // Downscale to display size (<=64px) before upload.
            let (w, h, px) = downscale_rgba(w, h, px, 64);
            let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &px);
            ctx.load_texture(path.to_string_lossy(), image, egui::TextureOptions::LINEAR)
        });
        self.icons.insert(path.clone(), tex.clone());
        tex
    }

    fn apply_fence_action(&mut self, idx: usize, act: FenceAction) {

        if act.toggle_titles {
            self.cfg.show_titles = !self.cfg.show_titles;
            self.dirty = true;
        }
        if act.configure {
            self.show_settings = true;
            self.settings_tab = "Welcome";
        }
        if act.delete {
            self.cfg.fences.remove(idx);
            self.dirty = true;
            return;
        }
        // Drag-release is owned here (fence_ui clears
        // dragging_fence and sets act.snap). The root UI used
        // to also watch for button-up and clear dragging_fence
        // first, re-enabling builder positioning while the OS
        // drag was still finishing — a jump/wobble on release,
        // and snap sometimes never fired.
        if act.snap && self.cfg.tabs_enabled {
            let (cx, cy) = win::cursor_pos();
            let target = self.cfg.fences.iter().enumerate()
                .find(|(i, o)| *i != idx
                    && cx >= o.x && cx <= o.x + o.w
                    && cy >= o.y && cy <= o.y + 34.0)
                .map(|(_, o)| o.id);
            if let Some(tid) = target {
                let src = self.cfg.fences.remove(idx);
                if let Some(dst) = self.cfg.fences.iter_mut()
                    .find(|f| f.id == tid) {
                    dst.tabs.extend(src.tabs);
                    dst.active_tab = dst.tabs.len() - 1;
                }
                self.dirty = true;
                return;
            }
        }
        let others: Vec<(f32, f32, f32, f32)> = self.cfg.fences.iter().enumerate()
            .filter(|(i, _)| *i != idx)
            .map(|(_, f)| (f.x, f.y, f.w,
                if f.rolled_up && !self.hover_expanded.contains(&f.id)
                    { 34.0 } else { f.h }))
            .collect();
        let f = &mut self.cfg.fences[idx];
        if act.toggle_rollup { f.rolled_up = !f.rolled_up; self.dirty = true; }
        if act.toggle_lock { f.locked = !f.locked; self.dirty = true; }
        if let Some(t) = act.set_tab { f.active_tab = t; self.dirty = true; }
        if let Some(ti) = act.detach_tab {
            if f.tabs.len() > 1 && ti < f.tabs.len() {
                let tab = f.tabs.remove(ti);
                f.active_tab = 0;
                let mut nf = Fence::group(&tab.title, f.x + 40.0, f.y + 40.0, f.w, f.h);
                nf.tabs = vec![tab];
                nf.page = f.page;
                // push after borrow ends via pending list
                self.pending_fences.push(nf);
                self.dirty = true;
            }
        }
        if act.add_tab {
            let n = f.tabs.len() + 1;
            f.tabs.push(Tab { title: format!("Tab {n}"),
                kind: FenceKind::Group { items: vec![] } });
            f.active_tab = f.tabs.len() - 1;
            self.dirty = true;
        }
        if let Some(pos) = act.sync_pos {
            if (f.x - pos.x).abs() > 0.5 || (f.y - pos.y).abs() > 0.5 {
                f.x = pos.x;
                f.y = pos.y;
                // In-memory only mid-drag (snap preview reads
                // it); dirty/save happens once on release.
                if self.dragging_fence.is_none() {
                    self.dirty = true;
                }
            }
        }
        if act.snap {
            // Snap on release (OS drag owns the window live):
            // screen edges/corners + adjacent picket edges,
            // 12 px threshold, Shift disables snapping.
            // Overlap resolution always applies: a picket stops
            // at its neighbour's edge, titlebars never overlap,
            // and it is clamped back on-screen (a picket partly
            // off the left edge clipped its title).
            let cur_h = if f.rolled_up { 34.0 } else { f.h };
            if self.cfg.snap_enabled && !win::key_down(win::VK_SHIFT) {
                let (nx, ny) = snap_target(f.x, f.y, f.w, cur_h,
                    &win::work_areas(), &others);
                f.x = nx; f.y = ny;
            }
            let (nx, ny) = resolve_overlap(f.x, f.y, f.w, cur_h,
                &win::work_areas(), &others);
            f.x = nx; f.y = ny;
            self.dirty = true;
        }
        if let Some((dx, dy, d)) = act.resize_edge {
            if dx < 0 {
                let nw = (f.w - d.x).max(220.0);
                f.x += f.w - nw;
                f.w = nw;
            } else if dx > 0 {
                f.w = (f.w + d.x).max(220.0);
            }
            if dy < 0 {
                let nh = (f.h - d.y).max(120.0);
                f.y += f.h - nh;
                f.h = nh;
            } else if dy > 0 {
                f.h = (f.h + d.y).max(120.0);
            }
            // Growing into a neighbour stops at its edge
            // instead of overlapping it.
            // Stop at the work-area edge (taskbar), not the
            // raw screen edge: growing under the taskbar made
            // Windows shove the window back up every frame
            // while the builder re-applied the stored rect —
            // the lower-screen wobble.
            let areas = win::work_areas();
            if let Some((ax, ay, aw, ah)) = areas.iter().copied()
                .max_by(|a, b| {
                    let ov = |r: &(f32, f32, f32, f32)|
                        ((f.x + f.w).min(r.0 + r.2) - f.x.max(r.0)).max(0.0)
                        * ((f.y + f.h).min(r.1 + r.3) - f.y.max(r.1)).max(0.0);
                    ov(a).partial_cmp(&ov(b)).unwrap()
                }) {
                f.w = f.w.min((ax + aw - f.x).max(220.0));
                f.h = f.h.min((ay + ah - f.y).max(120.0));
            }
            for (ox, oy, ow, oh) in &others {
                let x_overlap = f.x < ox + ow && f.x + f.w > *ox;
                let y_overlap = f.y < oy + oh && f.y + f.h > *oy;
                if x_overlap && y_overlap {
                    if dx > 0 && *ox >= f.x {
                        f.w = (ox - f.x).max(220.0);
                    }
                    if dy > 0 && *oy >= f.y {
                        f.h = (oy - f.y).max(120.0);
                    }
                    if dx < 0 && ox + ow <= f.x + f.w {
                        let right = f.x + f.w;
                        f.x = (ox + ow).min(right - 220.0);
                        f.w = right - f.x;
                    }
                    if dy < 0 && oy + oh <= f.y + f.h {
                        let bottom = f.y + f.h;
                        f.y = (oy + oh).min(bottom - 120.0);
                        f.h = bottom - f.y;
                    }
                }
            }
            self.dirty = true;
        }
        if !act.dropped.is_empty() {
            let ti = f.active_tab.min(f.tabs.len() - 1);
            let tab = &mut f.tabs[ti];
            match &mut tab.kind {
                FenceKind::Group { items } => {
                    for p in act.dropped {
                        f.excluded.retain(|e| e != &p);
                        if !items.contains(&p) { items.push(p); }
                    }
                }
                FenceKind::Portal { path: folder } => {
                    for p in act.dropped {
                        if let Some(name) = p.file_name() {
                            let dest = folder.join(name);
                            if dest != p && !dest.exists() {
                                let _ = std::fs::rename(&p, &dest);
                            }
                        }
                    }
                }
            }
            if self.cfg.snap_enabled && self.cfg.snap_even_multiples
                && !win::key_down(win::VK_SHIFT) {
                let cell = self.cfg.icon_size + 48.0;
                f.w = ((f.w / cell).round() * cell).max(220.0);
            }
            self.dirty = true;
        }
        if let Some(name) = act.rename_to {
            if !name.is_empty() {
                f.title = name;
                self.dirty = true;
            }
        }
        if let Some(mode) = act.sort {
            f.sort = mode;
            self.dirty = true;
        }
        if let Some(size) = act.icon_size {
            f.icon_size = Some(size);
            self.dirty = true;
        }
        if let Some(op) = act.opacity {
            if op < 0.0 { f.opacity = None; f.tint = None; }
            else { f.opacity = Some(op); }
            self.dirty = true;
        }
        if let Some(lv) = act.list_view {
            f.list_view = lv;
            self.dirty = true;
        }
        if let Some(t) = act.tint {
            f.tint = Some(t);
            self.dirty = true;
        }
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

#[derive(Default)]
struct FenceAction {
    sync_pos: Option<egui::Pos2>,
    snap: bool,
    resize_edge: Option<(i8, i8, egui::Vec2)>,
    toggle_rollup: bool,
    toggle_lock: bool,
    delete: bool,
    add_tab: bool,
    set_tab: Option<usize>,
    rename_to: Option<String>,
    sort: Option<SortMode>,
    icon_size: Option<f32>,
    toggle_titles: bool,
    configure: bool,
    opacity: Option<f32>,
    tint: Option<[u8; 3]>,
    detach_tab: Option<usize>,
    dropped: Vec<PathBuf>,
    list_view: Option<bool>,
}

/// Hover-leave collapse decision: never while a resize drag
/// is active, however long the pointer has been outside.
fn hover_should_collapse(resizing: bool, since_seen: Duration) -> bool {
    !resizing && since_seen > Duration::from_millis(350)
}

/// Cell rect for (col,row) in the icon grid. Origin is the
/// view's top-left (already inset from the fence edge); scroll
/// offset shifts rows up only, never columns.
fn grid_cell(view: egui::Rect, col: usize, row: usize,
             cell_w: f32, cell_h: f32, offset: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(view.min.x + col as f32 * cell_w,
                   view.min.y + row as f32 * cell_h - offset),
        egui::vec2(cell_w, cell_h))
}

fn display_name(p: &std::path::Path) -> String {
    let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
    for ext in [".lnk", ".url"] {
        if let Some(stripped) = name.to_lowercase().strip_suffix(ext) {
            return name[..stripped.len()].to_string();
        }
    }
    name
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


/// Snap a picket position to screen edges/corners and adjacent
/// picket edges within 12 px. Pure for testing.
fn snap_pos(x: f32, y: f32, w: f32, h: f32, sw: f32, sh: f32,
            others: &[(f32, f32, f32, f32)]) -> (f32, f32) {
    const T: f32 = 28.0;
    let mut xs = vec![0.0, sw - w];
    let mut ys = vec![0.0, sh - h];
    for (ox, oy, ow, oh) in others {
        xs.extend([*ox, ox + ow, ox - w, ox + ow - w]);
        ys.extend([*oy, oy + oh, oy - h, oy + oh - h]);
    }
    let snap = |v: f32, cands: &[f32]| cands.iter().copied()
        .filter(|c| (v - c).abs() <= T)
        .min_by(|a, b| (v - a).abs().partial_cmp(&(v - b).abs()).unwrap())
        .unwrap_or(v);
    (snap(x, &xs), snap(y, &ys))
}

/// Snap target against every monitor work area (corners = both
/// edges, top = highest point of that monitor) plus neighbour
/// edges. Dragging to a corner lands in the corner; dragging
/// to the top lands at the top without overlapping neighbours
/// (resolve_overlap runs after).
fn snap_target(x: f32, y: f32, w: f32, h: f32,
               areas: &[(f32, f32, f32, f32)],
               others: &[(f32, f32, f32, f32)]) -> (f32, f32) {
    const T: f32 = 28.0;
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for (ax, ay, aw, ah) in areas {
        xs.extend([*ax, ax + aw - w]);
        ys.extend([*ay, ay + ah - h]);
    }
    for (ox, oy, ow, oh) in others {
        xs.extend([*ox, ox + ow, ox - w, ox + ow - w]);
        ys.extend([*oy, oy + oh, oy - h, oy + oh - h]);
    }
    let snap = |v: f32, cands: &[f32]| cands.iter().copied()
        .filter(|c| (v - c).abs() <= T)
        .min_by(|a, b| (v - a).abs().partial_cmp(&(v - b).abs()).unwrap())
        .unwrap_or(v);
    (snap(x, &xs), snap(y, &ys))
}

/// Clamp a rect fully inside one monitor work area: the one
/// it overlaps most (crossing to an adjacent monitor works —
/// majority overlap picks the destination; straddling the
/// taskbar/off-screen does not). No areas = unchanged.
fn clamp_to_work_areas(x: f32, y: f32, w: f32, h: f32,
                       areas: &[(f32, f32, f32, f32)]) -> (f32, f32) {
    let mut best: Option<((f32, f32, f32, f32), f32)> = None;
    for a in areas {
        let ix = ((x + w).min(a.0 + a.2) - x.max(a.0)).max(0.0);
        let iy = ((y + h).min(a.1 + a.3) - y.max(a.1)).max(0.0);
        let area = ix * iy;
        if best.is_none_or(|(_, ba)| area > ba) { best = Some((*a, area)); }
    }
    match best {
        Some(((ax, ay, aw, ah), _)) => (
            x.clamp(ax, (ax + aw - w).max(ax)),
            y.clamp(ay, (ay + ah - h).max(ay)),
        ),
        None => (x, y),
    }
}

/// Push a rect out of any overlap with `others` along the
/// smallest penetration axis (stops at the adjacent edge),
/// then clamp fully on-screen. Iterates for chains.
fn resolve_overlap(x: f32, y: f32, w: f32, h: f32,
                   areas: &[(f32, f32, f32, f32)],
                   others: &[(f32, f32, f32, f32)]) -> (f32, f32) {
    let (mut x, mut y) = (x, y);
    for _ in 0..8 {
        let mut moved = false;
        for (ox, oy, ow, oh) in others {
            let pen_x = (x + w).min(ox + ow) - x.max(*ox);
            let pen_y = (y + h).min(oy + oh) - y.max(*oy);
            if pen_x > 0.0 && pen_y > 0.0 {
                moved = true;
                if pen_x < pen_y {
                    x = if x + w / 2.0 < ox + ow / 2.0 { ox - w } else { ox + ow };
                } else {
                    y = if y + h / 2.0 < oy + oh / 2.0 { oy - h } else { oy + oh };
                }
            }
        }
        let (cx, cy) = clamp_to_work_areas(x, y, w, h, areas);
        x = cx; y = cy;
        if !moved { break; }
    }
    (x, y)
}

#[cfg(test)]
mod grid_tests {
    use super::{grid_cell, hover_should_collapse, resolve_overlap, snap_pos};
    use std::time::Duration;

    #[test]
    fn snap_edges_and_neighbors() {
        // screen corner
        assert_eq!(snap_pos(8.0, 5.0, 300.0, 34.0, 2560.0, 1440.0, &[]), (0.0, 0.0));
        // right/bottom screen edge
        assert_eq!(snap_pos(2255.0, 1400.0, 300.0, 34.0, 2560.0, 1440.0, &[]),
                   (2260.0, 1406.0));
        // adjacent picket right edge
        assert_eq!(snap_pos(505.0, 100.0, 300.0, 200.0, 2560.0, 1440.0,
                            &[(200.0, 0.0, 300.0, 200.0)]).0, 500.0);
        // out of range: unchanged
        assert_eq!(snap_pos(100.0, 100.0, 300.0, 200.0, 2560.0, 1440.0, &[]),
                   (100.0, 100.0));
    }
    #[test]
    fn overlap_pushed_to_adjacent_edge_and_onscreen() {
        // Files & Documents dropped over Programs titlebar:
        // pushed below it, no overlap.
        let others = [(0.0, 0.0, 760.0, 34.0)];
        let areas = [(0.0, 0.0, 2560.0, 1392.0)];
        let (x, y) = resolve_overlap(700.0, 10.0, 520.0, 34.0,
                                     &areas, &others);
        assert!(y >= 34.0 || x >= 760.0, "still overlapping: {x},{y}");
        // Partly off left edge (clipped title) clamps on-screen.
        assert_eq!(resolve_overlap(-30.0, 5.0, 300.0, 34.0,
                                   &areas, &[]), (0.0, 5.0));
        // Below work area (into taskbar) clamps up.
        assert_eq!(resolve_overlap(100.0, 1400.0, 300.0, 34.0,
                                   &areas, &[]), (100.0, 1358.0));
        // No overlap: unchanged.
        assert_eq!(resolve_overlap(800.0, 100.0, 300.0, 34.0,
                                   &areas, &others), (800.0, 100.0));
        // Crossing to adjacent monitor: majority overlap wins.
        let two = [(0.0, 0.0, 2560.0, 1392.0),
                   (2560.0, 0.0, 1440.0, 2512.0)];
        assert_eq!(resolve_overlap(2700.0, 100.0, 300.0, 34.0,
                                   &two, &[]), (2700.0, 100.0));
        assert_eq!(resolve_overlap(3900.0, 100.0, 300.0, 34.0,
                                   &two, &[]), (3700.0, 100.0));
    }
    #[test]
    fn resize_drag_never_hover_collapses() {
        assert!(!hover_should_collapse(true, Duration::from_secs(10)));
        assert!(!hover_should_collapse(false, Duration::from_millis(100)));
        assert!(hover_should_collapse(false, Duration::from_millis(400)));
    }
    #[test]
    fn first_column_inside_view() {
        // Fence 1000 wide, view inset 10 each side, 10 cols.
        let view = egui::Rect::from_min_max(
            egui::pos2(10.0, 32.0), egui::pos2(990.0, 600.0));
        let cell_w = view.width() / 10.0;
        for col in 0..10 {
            let c = grid_cell(view, col, 0, cell_w, 90.0, 0.0);
            assert!(c.min.x >= view.min.x, "col {col} starts left of view");
            assert!(c.max.x <= view.max.x + 0.01, "col {col} past view");
            // Label anchor (cell center) inside the view.
            assert!(c.center().x > view.min.x && c.center().x < view.max.x);
        }
        let first = grid_cell(view, 0, 0, cell_w, 90.0, 0.0);
        assert_eq!(first.min.x, view.min.x);
    }

    #[test]
    fn scroll_offset_never_shifts_columns() {
        let view = egui::Rect::from_min_max(
            egui::pos2(10.0, 32.0), egui::pos2(990.0, 600.0));
        let a = grid_cell(view, 0, 2, 98.0, 90.0, 0.0);
        let b = grid_cell(view, 0, 2, 98.0, 90.0, 137.0);
        assert_eq!(a.min.x, b.min.x);
        assert_eq!(a.min.y - b.min.y, 137.0);
    }
}

/// Box-downscale RGBA to at most `max` px per side.
fn downscale_rgba(w: usize, h: usize, px: Vec<u8>, max: usize)
    -> (usize, usize, Vec<u8>) {
    if w <= max && h <= max { return (w, h, px); }
    let scale = max as f32 / w.max(h) as f32;
    let nw = ((w as f32 * scale) as usize).max(1);
    let nh = ((h as f32 * scale) as usize).max(1);
    let mut out = vec![0u8; nw * nh * 4];
    for y in 0..nh { for x in 0..nw {
        let sx = x * w / nw; let sy = y * h / nh;
        out[(y * nw + x) * 4..(y * nw + x) * 4 + 4]
            .copy_from_slice(&px[(sy * w + sx) * 4..(sy * w + sx) * 4 + 4]);
    } }
    (nw, nh, out)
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
