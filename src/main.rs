#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod import;
mod model;
mod scroll;
mod updater;
mod win;

use model::{Config, Fence, FenceKind, Rule, RuleKind, Tab};
use scroll::SmoothScroll;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Picket")
            .with_inner_size([760.0, 620.0]),
        ..Default::default()
    };
    eframe::run_native("Picket", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

struct App {
    cfg: Config,
    scrolls: HashMap<u64, SmoothScroll>,
    icons: HashMap<PathBuf, Option<egui::TextureHandle>>,
    desktop_items: Vec<PathBuf>,
    last_scan: Instant,
    dblclick_rx: std::sync::mpsc::Receiver<()>,
    update_rx: Option<std::sync::mpsc::Receiver<Option<updater::UpdateInfo>>>,
    update: Option<updater::UpdateInfo>,
    status: String,
    peek_until: Option<Instant>,
    show_settings: bool,
    new_fence_title: String,
    new_portal_path: String,
    rule_name: String,
    rule_fence: String,
    tray: Option<tray_icon::TrayIcon>,
    tray_rx: Option<std::sync::mpsc::Receiver<String>>,
    dirty: bool,
    last_frame: Instant,
    pin_counter: u32,
    peek_key_was_down: bool,
}

impl App {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let mut cfg = Config::load();
        cfg.daily_backup();
        let (tray, tray_rx) = make_tray();
        Self {
            cfg,
            scrolls: HashMap::new(),
            icons: HashMap::new(),
            desktop_items: model::list_dir(&model::desktop_dir()),
            last_scan: Instant::now(),
            dblclick_rx: win::desktop_double_clicks(),
            update_rx: Some(updater::check_async()),
            update: None,
            status: String::new(),
            peek_until: None,
            show_settings: true,
            new_fence_title: String::new(),
            new_portal_path: String::new(),
            rule_name: String::new(),
            rule_fence: String::new(),
            tray,
            tray_rx,
            dirty: false,
            last_frame: Instant::now(),
            pin_counter: 0,
            peek_key_was_down: false,
        }
    }
    fn save(&mut self) {
        if self.dirty {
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
    let _ = menu.append(&MenuItem::with_id("toggle", "Hide / show fences", true, None));
    let _ = menu.append(&MenuItem::with_id("settings", "Settings", true, None));
    let _ = menu.append(&MenuItem::with_id("quit", "Quit Picket", true, None));
    // 16x16 solid icon generated in code.
    let rgba: Vec<u8> = (0..16 * 16).flat_map(|i| {
        let (x, y) = (i % 16, i / 16);
        if x % 4 == 0 || y > 12 { [240u8, 240, 240, 255] } else { [30, 30, 40, 255] }
    }).collect();
    let icon = tray_icon::Icon::from_rgba(rgba, 16, 16).ok();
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
    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] { [0.0, 0.0, 0.0, 0.0] }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dt = self.last_frame.elapsed().as_secs_f32().clamp(0.0001, 0.1);
        self.last_frame = Instant::now();

        // Desktop double-click toggles fences.
        while self.dblclick_rx.try_recv().is_ok() {
            if self.cfg.quick_hide_enabled {
                self.cfg.hidden = !self.cfg.hidden;
                self.dirty = true;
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
                    "quit" => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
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
        if self.last_scan.elapsed() > Duration::from_secs(2) {
            self.desktop_items = model::list_dir(&model::desktop_dir());
            self.last_scan = Instant::now();
        }
        // Screenshot result.
        let shot = ctx.input(|i| i.events.iter().find_map(|e| match e {
            egui::Event::Screenshot { image, .. } => Some(image.clone()),
            _ => None,
        }));
        if let Some(image) = shot {
            save_screenshot(&image);
            self.status = "Screenshot saved to Downloads.".into();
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
            // Re-pin to desktop bottom periodically (Explorer restarts,
            // focus changes can raise windows).
            self.pin_counter += 1;
            if self.pin_counter % 120 == 0 {
                for f in &self.cfg.fences {
                    win::pin_to_desktop(&format!("Picket fence {}", f.id));
                }
            }
        }

        // Settings in the root window.
        egui::CentralPanel::default().show(ui, |ui| self.settings_ui(ui));
        if !self.show_settings {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        self.save();
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

impl App {
    fn show_fence(&mut self, ctx: &egui::Context, id: u64, dt: f32, peeking: bool) {
        let Some(idx) = self.cfg.fences.iter().position(|f| f.id == id) else { return };
        let fence = self.cfg.fences[idx].clone();
        let height = if fence.rolled_up { 34.0 } else { fence.h };
        let builder = egui::ViewportBuilder::default()
            .with_title(format!("Picket fence {}", fence.id))
            .with_position([fence.x, fence.y])
            .with_inner_size([fence.w, height])
            .with_decorations(false)
            .with_transparent(true)
            .with_taskbar(false)
            .with_resizable(false)
            .with_has_shadow(false)
            .with_window_level(if peeking {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::AlwaysOnBottom
            });
        let vid = egui::ViewportId::from_hash_of(("fence", fence.id));
        let mut action = FenceAction::default();
        ctx.show_viewport_immediate(vid, builder, |ui, _class| {
            action = self.fence_ui(ui, &fence, dt);
        });
        self.apply_fence_action(idx, action);
    }

    fn fence_ui(&mut self, ui: &mut egui::Ui, fence: &Fence, dt: f32) -> FenceAction {
        let mut act = FenceAction::default();
        let opacity = self.cfg.opacity;
        let tint = self.cfg.tint;
        let panel = egui::Color32::from_rgba_unmultiplied(
            tint[0], tint[1], tint[2], (opacity * 255.0) as u8);
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 8.0, panel);
        ui.painter().rect_stroke(rect, 8.0,
            egui::Stroke::new(1.0, egui::Color32::from_white_alpha(36)),
            egui::StrokeKind::Inside);

        // Title bar: drag to move, double-click to roll up.
        let title_rect = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), 30.0));
        let title_resp = ui.interact(title_rect, ui.id().with("title"),
            egui::Sense::click_and_drag());
        if self.cfg.show_titles {
            ui.painter().text(rect.min + egui::vec2(10.0, 15.0),
                egui::Align2::LEFT_CENTER, &fence.title,
                egui::FontId::proportional(14.0), egui::Color32::from_white_alpha(220));
        }
        if title_resp.dragged() {
            act.move_by = title_resp.drag_delta();
        }
        if title_resp.double_clicked() {
            act.toggle_rollup = true;
        }
        title_resp.context_menu(|ui| {
            if ui.button(if fence.rolled_up { "Unroll" } else { "Roll up" }).clicked() {
                act.toggle_rollup = true; ui.close();
            }
            if ui.button("Add tab (group)").clicked() { act.add_tab = true; ui.close(); }
            if ui.button("Delete fence").clicked() { act.delete = true; ui.close(); }
        });
        if fence.rolled_up { return act; }

        // Tabs.
        let mut top = rect.min.y + 32.0;
        if fence.tabs.len() > 1 {
            let mut x = rect.min.x + 8.0;
            for (i, tab) in fence.tabs.iter().enumerate() {
                let w = 14.0 + tab.title.len() as f32 * 7.0;
                let r = egui::Rect::from_min_size(egui::pos2(x, top), egui::vec2(w, 20.0));
                let resp = ui.interact(r, ui.id().with(("tab", i)), egui::Sense::click());
                let col = if i == fence.active_tab {
                    egui::Color32::from_white_alpha(60)
                } else { egui::Color32::from_white_alpha(24) };
                ui.painter().rect_filled(r, 4.0, col);
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, &tab.title,
                    egui::FontId::proportional(12.0), egui::Color32::from_white_alpha(220));
                if resp.clicked() { act.set_tab = Some(i); }
                x += w + 4.0;
            }
            top += 24.0;
        }

        // Icon grid with smooth scrolling.
        let items = fence.items(&self.desktop_items, &self.cfg.rules);
        let icon = self.cfg.icon_size;
        let cell_w = icon + 34.0;
        let cell_h = icon + 34.0;
        let view = egui::Rect::from_min_max(
            egui::pos2(rect.min.x + 6.0, top),
            egui::pos2(rect.max.x - 6.0, rect.max.y - 6.0));
        let cols = ((view.width() / cell_w).floor() as usize).max(1);
        let rows = items.len().div_ceil(cols);
        let content_h = rows as f32 * cell_h;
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

        let painter = ui.painter().with_clip_rect(view);
        for (i, path) in items.iter().enumerate() {
            let (col, row) = (i % cols, i / cols);
            let pos = egui::pos2(
                view.min.x + col as f32 * cell_w,
                view.min.y + row as f32 * cell_h - offset);
            if pos.y + cell_h < view.min.y || pos.y > view.max.y { continue; }
            let cell = egui::Rect::from_min_size(pos, egui::vec2(cell_w, cell_h));
            let resp = ui.interact(cell, ui.id().with(("item", i)), egui::Sense::click());
            if resp.hovered() {
                painter.rect_filled(cell.shrink(2.0), 6.0,
                    egui::Color32::from_white_alpha(28));
            }
            if resp.double_clicked() {
                win::open_path(path);
            }
            // Icon texture (cached).
            let tex = self.icon_texture(ui.ctx(), path);
            let icon_rect = egui::Rect::from_center_size(
                egui::pos2(cell.center().x, cell.min.y + icon / 2.0 + 4.0),
                egui::vec2(icon, icon));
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
            painter.text(egui::pos2(cell.center().x, cell.min.y + icon + 14.0),
                egui::Align2::CENTER_CENTER, truncate(&label, 16),
                egui::FontId::proportional(11.0), egui::Color32::from_white_alpha(225));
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
        // Resize grip, bottom-right.
        let grip = egui::Rect::from_min_size(
            rect.max - egui::vec2(18.0, 18.0), egui::vec2(18.0, 18.0));
        let grip_resp = ui.interact(grip, ui.id().with("grip"), egui::Sense::drag());
        if grip_resp.dragged() {
            act.resize_by = grip_resp.drag_delta();
        }
        act
    }

    fn icon_texture(&mut self, ctx: &egui::Context, path: &PathBuf)
        -> Option<egui::TextureHandle> {
        if let Some(t) = self.icons.get(path) {
            return t.clone();
        }
        let tex = win::file_icon_rgba(path).map(|(w, h, px)| {
            let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &px);
            ctx.load_texture(path.to_string_lossy(), image, egui::TextureOptions::LINEAR)
        });
        self.icons.insert(path.clone(), tex.clone());
        tex
    }

    fn apply_fence_action(&mut self, idx: usize, act: FenceAction) {
        if act.delete {
            self.cfg.fences.remove(idx);
            self.dirty = true;
            return;
        }
        let others: Vec<(f32, f32, f32, f32)> = self.cfg.fences.iter().enumerate()
            .filter(|(i, _)| *i != idx).map(|(_, f)| (f.x, f.y, f.w, f.h)).collect();
        let f = &mut self.cfg.fences[idx];
        if act.toggle_rollup { f.rolled_up = !f.rolled_up; self.dirty = true; }
        if let Some(t) = act.set_tab { f.active_tab = t; self.dirty = true; }
        if act.add_tab {
            let n = f.tabs.len() + 1;
            f.tabs.push(Tab { title: format!("Tab {n}"),
                kind: FenceKind::Group { items: vec![] } });
            f.active_tab = f.tabs.len() - 1;
            self.dirty = true;
        }
        if act.move_by != egui::Vec2::ZERO {
            f.x += act.move_by.x;
            f.y += act.move_by.y;
            // Snap to screen origin and other fence edges (10 px).
            for cand in [0.0] {
                if (f.x - cand).abs() < 10.0 { f.x = cand; }
                if (f.y - cand).abs() < 10.0 { f.y = cand; }
            }
            for (ox, oy, ow, oh) in others {
                for cand in [ox, ox + ow, ox - f.w, ox + ow - f.w] {
                    if (f.x - cand).abs() < 10.0 { f.x = cand; }
                }
                for cand in [oy, oy + oh, oy - f.h, oy + oh - f.h] {
                    if (f.y - cand).abs() < 10.0 { f.y = cand; }
                }
            }
            self.dirty = true;
        }
        if act.resize_by != egui::Vec2::ZERO {
            f.w = (f.w + act.resize_by.x).max(220.0);
            f.h = (f.h + act.resize_by.y).max(160.0);
            self.dirty = true;
        }
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        ui.heading("Picket");
        ui.label(format!("v{}", updater::VERSION));
        if let Some(u) = self.update.clone() {
            ui.horizontal(|ui| {
                ui.label(format!("Update available: {}", u.tag));
                if ui.button("Update now").clicked() {
                    match updater::download_and_install(&u) {
                        Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                        Err(e) => self.status = e,
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            if ui.button("Check for updates").clicked() {
                self.update_rx = Some(updater::check_async());
                self.status = "Checking…".into();
            }
            if ui.button("Reinstall / patch").clicked() {
                match &self.update {
                    Some(u) => {
                        let u = u.clone();
                        match updater::download_and_install(&u) {
                            Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                            Err(e) => self.status = e,
                        }
                    }
                    None => {
                        self.update_rx = Some(updater::check_async());
                        self.status = "Checking for latest build…".into();
                    }
                }
            }
            if ui.button("Screenshot").clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Screenshot(
                    egui::UserData::default()));
            }
        });
        if !self.status.is_empty() { ui.label(&self.status); }
        ui.separator();

        ui.horizontal(|ui| {
            if ui.button(if self.cfg.hidden { "Show fences" } else { "Hide fences" }).clicked() {
                self.cfg.hidden = !self.cfg.hidden;
                self.dirty = true;
            }
            if ui.button("Peek").clicked() {
                self.peek_until = Some(Instant::now() + Duration::from_secs(3));
            }
            if self.cfg.pages_enabled { ui.label("Page:"); }
            for p in 0..if self.cfg.pages_enabled { 2 } else { 0 } {
                if ui.selectable_label(self.cfg.page == p, format!("{}", p + 1)).clicked() {
                    self.cfg.page = p;
                    self.dirty = true;
                }
            }
        });
        ui.label("Double-click the desktop to hide/show. Drag a title to move, \
                  double-click it to roll up, drag the corner to resize.");

        ui.separator();
        ui.heading("Look");
        if ui.add(egui::Slider::new(&mut self.cfg.opacity, 0.2..=1.0).text("Opacity")).changed() {
            self.dirty = true;
        }
        if ui.add(egui::Slider::new(&mut self.cfg.icon_size, 24.0..=64.0).text("Icon size")).changed() {
            self.dirty = true;
        }
        let mut tint = egui::Color32::from_rgb(self.cfg.tint[0], self.cfg.tint[1], self.cfg.tint[2]);
        if ui.color_edit_button_srgba(&mut tint).changed() {
            self.cfg.tint = [tint.r(), tint.g(), tint.b()];
            self.dirty = true;
        }
        if ui.checkbox(&mut self.cfg.show_titles, "Show titles").changed() {
            self.dirty = true;
        }
        for (flag, label) in [
            (&mut self.cfg.quick_hide_enabled, "Quick-hide (double-click desktop)"),
            (&mut self.cfg.peek_hotkeys, "Peek hotkeys (Win+Space / Win+Ctrl+Space)"),
            (&mut self.cfg.hide_scrollbars, "Hide scrollbars until mouseover"),
            (&mut self.cfg.pages_enabled, "Pages"),
        ] {
            if ui.checkbox(flag, label).changed() { self.dirty = true; }
        }

        ui.separator();
        ui.heading("Fences");
        for f in self.cfg.fences.clone() {
            ui.label(format!("{} — {}x{} at {},{} (page {})",
                f.title, f.w as i32, f.h as i32, f.x as i32, f.y as i32, f.page + 1));
        }
        ui.horizontal(|ui| {
            ui.text_edit_singleline(&mut self.new_fence_title);
            if ui.button("Add group fence").clicked() && !self.new_fence_title.is_empty() {
                let t = std::mem::take(&mut self.new_fence_title);
                let mut f = Fence::group(&t, 120.0, 120.0, 520.0, 380.0);
                f.page = self.cfg.page;
                self.cfg.fences.push(f);
                self.dirty = true;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Folder:");
            ui.text_edit_singleline(&mut self.new_portal_path);
            if ui.button("Add folder portal").clicked() && !self.new_portal_path.is_empty() {
                let p = PathBuf::from(std::mem::take(&mut self.new_portal_path));
                let title = p.file_name().map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "Portal".into());
                let mut f = Fence::portal(&title, p, 160.0, 160.0, 640.0, 440.0);
                f.page = self.cfg.page;
                self.cfg.fences.push(f);
                self.dirty = true;
            }
        });

        ui.separator();
        ui.heading("Rules");
        ui.label("New desktop icons are routed by the first matching rule.");
        for rule in &mut self.cfg.rules {
            let label = format!("{} → {}", rule_label(&rule.kind), rule.fence_title);
            if ui.checkbox(&mut rule.enabled, label).changed() {
                self.dirty = true;
            }
        }
        ui.horizontal(|ui| {
            ui.label("Name contains:");
            ui.text_edit_singleline(&mut self.rule_name);
            ui.label("→ fence:");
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

        ui.separator();
        ui.heading("Layout");
        if ui.button("Import from Stardock Fences backup").clicked() {
            let notes = import::apply_import(&mut self.cfg, import::import_latest_backup());
            self.status = notes.join(" ");
            self.dirty = true;
        }
        ui.label(format!("Backups: {} (daily, last 7 kept)",
            model::config_dir().join("Backups").display()));
        let backups = list_backups();
        for b in backups {
            if ui.button(format!("Restore {}", b.file_name().unwrap_or_default().to_string_lossy())).clicked() {
                if let Ok(s) = std::fs::read_to_string(&b) {
                    if let Ok(cfg) = serde_json::from_str::<Config>(&s) {
                        self.cfg = cfg;
                        self.dirty = true;
                        self.status = "Layout restored.".into();
                    }
                }
            }
        }

        ui.separator();
        ui.label("Free and open source, and staying that way. Donations are \
                  optional, any amount, none expected.");
        ui.label("Venmo @Shawn-Rodis · Cash App $ShawnRodis");
    }
}

#[derive(Default)]
struct FenceAction {
    move_by: egui::Vec2,
    resize_by: egui::Vec2,
    toggle_rollup: bool,
    delete: bool,
    add_tab: bool,
    set_tab: Option<usize>,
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
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() }
    else { format!("{}…", s.chars().take(max - 1).collect::<String>()) }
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
