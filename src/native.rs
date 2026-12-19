//! Native Win32 picket windows.
//!
//! The egui-viewport pickets wobbled at high frequency on
//! Shawn's machine through five distinct fixes (renderer,
//! alpha root, drag loop, re-pin cadence, snap fighting the
//! drag). The architecture itself was the cause: many
//! transparent always-on-bottom egui viewports resizing
//! themselves for rollup. Pickets are now real Win32 layered
//! windows (WS_EX_LAYERED | WS_EX_TOOLWINDOW), each rendering
//! a premultiplied-alpha buffer presented with
//! UpdateLayeredWindow. Drag/resize are the OS's own
//! (HTCAPTION / edge hit-tests, WM_MOVING / WM_SIZING for
//! live snap), so nothing in the app repositions a window
//! mid-drag. Settings stays egui; everything else (rules,
//! import, backups, updater, scroll physics) is unchanged.

use crate::model::{expanded_height, Fence, SortMode};
use std::path::PathBuf;

#[derive(Clone, PartialEq)]
pub struct Style {
    pub opacity: f32,
    pub tint: [u8; 3],
    pub titlebar_tint: [u8; 3],
    pub icon_size: f32,
    pub show_titles: bool,
    pub hide_scrollbars: bool,
    pub corner_radius: f32,
    pub fade_until_mouseover: bool,
    pub rollup_enabled: bool,
    pub tabs_enabled: bool,
    pub tabs_mouseover: bool,
    pub lock_all: bool,
    pub snap_enabled: bool,
    pub snap_even_multiples: bool,
}

#[derive(Clone)]
pub struct PicketData {
    pub fence: Fence,
    pub items: Vec<PathBuf>,
    pub portal_root: Option<PathBuf>,
    pub portal_dir: PathBuf,
    pub filter: String,
}

pub enum Event {
    /// Drag/resize finished: final geometry (full height).
    Geometry { id: u64, x: f32, y: f32, w: f32, h: f32 },
    /// Dropped onto another picket's titlebar: combine as tabs.
    Combine { src: u64, dst: u64 },
    Delete(u64),
    ToggleRollup(u64),
    ToggleLock(u64),
    Configure,
    Rename { id: u64, title: String },
    SetTab { id: u64, tab: usize },
    AddTab(u64),
    DetachTab { id: u64, tab: usize },
    Sort { id: u64, mode: SortMode },
    IconSize { id: u64, size: f32 },
    ToggleTitles,
    Opacity { id: u64, opacity: Option<f32> },
    Tint { id: u64, tint: Option<[u8; 3]> },
    ListView { id: u64, list: bool },
    Dropped { id: u64, files: Vec<PathBuf> },
    DropItem { src: u64, path: PathBuf, cursor: (f32, f32) },
    PortalNav { id: u64, dir: PathBuf },
    PortalFilter { id: u64, filter: String },
}

// ---------- geometry (pure, tested) ----------

/// Snap a picket position to screen edges/corners and adjacent
/// picket edges within 28 px. Returns the snapped position and
/// which sides snapped (bitmask L=1,T=2,R=4,B=8) so the caller
/// can flash the snapped edge(s) as feedback.
pub fn snap_pos(x: f32, y: f32, w: f32, h: f32, sw: f32, sh: f32,
                others: &[(f32, f32, f32, f32)]) -> (f32, f32) {
    snap_target(x, y, w, h, &[(0.0, 0.0, sw, sh)], others).0
}

pub fn snap_target(x: f32, y: f32, w: f32, h: f32,
                   areas: &[(f32, f32, f32, f32)],
                   others: &[(f32, f32, f32, f32)])
    -> ((f32, f32), u8) {
    const T: f32 = 28.0;
    // (candidate, side bit)
    let mut xs: Vec<(f32, u8)> = Vec::new();
    let mut ys: Vec<(f32, u8)> = Vec::new();
    for (ax, ay, aw, ah) in areas {
        xs.extend([(*ax, 1), (ax + aw - w, 4)]);
        ys.extend([(*ay, 2), (ay + ah - h, 8)]);
    }
    for (ox, oy, ow, oh) in others {
        xs.extend([(*ox, 1), (ox + ow, 1), (ox - w, 4), (ox + ow - w, 4)]);
        ys.extend([(*oy, 2), (oy + oh, 2), (oy - h, 8), (oy + oh - h, 8)]);
    }
    let snap = |v: f32, cands: &[(f32, u8)]| -> (f32, u8) {
        cands.iter().copied()
            .filter(|(c, _)| (v - c).abs() <= T)
            .min_by(|a, b| (v - a.0).abs().partial_cmp(&(v - b.0).abs()).unwrap())
            .map(|(c, side)| if (c - v).abs() > 0.5 { (c, side) } else { (c, 0) })
            .unwrap_or((v, 0))
    };
    let (nx, sx) = snap(x, &xs);
    let (ny, sy) = snap(y, &ys);
    ((nx, ny), sx | sy)
}


/// Magnetic resistance at interior monitor boundaries: a
/// picket dragged toward the next monitor sticks to the
/// current screen's edge (top-right corner included, via the
/// y snap) and only slides across once pushed ~80 px past
/// the boundary. Symmetric coming back. Outer virtual edges
/// are clamp_to_virtual's job, not this.
pub fn boundary_resistance(x: f32, y: f32, w: f32, h: f32,
                           areas: &[(f32, f32, f32, f32)])
    -> ((f32, f32), u8) {
    const NEAR: f32 = 28.0;  // approach snap, matches snap_target
    const PUSH: f32 = 80.0;  // push-through distance past boundary
    let (mut nx, mut ny, mut sides) = (x, y, 0u8);
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    for a in areas {
        for b in areas {
            // Vertical boundary: a's right edge, b beyond it,
            // with vertical overlap the picket centre is in.
            let bx = a.0 + a.2;
            if (b.0 - bx).abs() <= 1.0 {
                let (oy0, oy1) = (a.1.max(b.1),
                                  (a.1 + a.3).min(b.1 + b.3));
                if cy >= oy0 && cy <= oy1 {
                    if cx < bx && x >= bx - w - NEAR
                        && x <= bx - w + PUSH {
                        nx = bx - w; sides |= 4;
                    } else if cx > bx && x >= bx - PUSH
                        && x <= bx + NEAR {
                        nx = bx; sides |= 1;
                    }
                }
            }
            // Horizontal boundary: a's bottom, b below it.
            let by = a.1 + a.3;
            if (b.1 - by).abs() <= 1.0 {
                let (ox0, ox1) = (a.0.max(b.0),
                                  (a.0 + a.2).min(b.0 + b.2));
                if cx >= ox0 && cx <= ox1 {
                    if cy < by && y >= by - h - NEAR
                        && y <= by - h + PUSH {
                        ny = by - h; sides |= 8;
                    } else if cy > by && y >= by - PUSH
                        && y <= by + NEAR {
                        ny = by; sides |= 2;
                    }
                }
            }
        }
    }
    ((nx, ny), sides)
}

/// Bounding box of all monitor work areas (virtual desktop).
/// Coordinates may be negative (monitor left of / above the
/// primary, e.g. a portrait secondary).
pub fn virtual_bounds(areas: &[(f32, f32, f32, f32)])
    -> Option<(f32, f32, f32, f32)> {
    let mut it = areas.iter();
    let first = *it.next()?;
    let (mut x0, mut y0) = (first.0, first.1);
    let (mut x1, mut y1) = (first.0 + first.2, first.1 + first.3);
    for a in it {
        x0 = x0.min(a.0); y0 = y0.min(a.1);
        x1 = x1.max(a.0 + a.2); y1 = y1.max(a.1 + a.3);
    }
    Some((x0, y0, x1 - x0, y1 - y0))
}

/// Live-drag clamp: keep the rect inside the virtual desktop
/// only, so it can straddle a monitor boundary while crossing.
/// Clamping fully inside ONE work area mid-drag pinned the
/// picket at the first monitor's edge until it was more than
/// half across, then jumped it into the next monitor (and if
/// its y missed the portrait monitor's work area entirely it
/// could end up lost off-screen).
pub fn clamp_to_virtual(x: f32, y: f32, w: f32, h: f32,
                        areas: &[(f32, f32, f32, f32)]) -> (f32, f32) {
    match virtual_bounds(areas) {
        Some((ax, ay, aw, ah)) => (
            x.clamp(ax, (ax + aw - w).max(ax)),
            y.clamp(ay, (ay + ah - h).max(ay)),
        ),
        None => (x, y),
    }
}

/// Clamp a rect fully inside one monitor work area: the one
/// containing its centre (so crossing is decided by where the
/// picket mostly is, not by stale overlap), else the nearest
/// work area to the centre. Used on drag release, never live.
pub fn clamp_to_work_areas(x: f32, y: f32, w: f32, h: f32,
                           areas: &[(f32, f32, f32, f32)]) -> (f32, f32) {
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let mut best: Option<((f32, f32, f32, f32), f32)> = None;
    for a in areas {
        // Distance from centre to this work area (0 inside).
        let dx = (a.0 - cx).max(cx - (a.0 + a.2)).max(0.0);
        let dy = (a.1 - cy).max(cy - (a.1 + a.3)).max(0.0);
        let d = dx * dx + dy * dy;
        if best.is_none_or(|(_, bd)| d < bd) { best = Some((*a, d)); }
    }
    match best {
        Some(((ax, ay, aw, ah), _)) => (
            x.clamp(ax, (ax + aw - w).max(ax)),
            y.clamp(ay, (ay + ah - h).max(ay)),
        ),
        None => (x, y),
    }
}

/// Startup / sync recovery: a picket whose stored position is
/// (mostly) off every monitor -- dragged past the far edge,
/// monitor unplugged, resolution changed -- is pulled back
/// fully onto the nearest work area instead of staying lost.
/// A picket at least half visible (e.g. straddling two
/// monitors on purpose) is left exactly where it is.
pub fn recover_position(x: f32, y: f32, w: f32, h: f32,
                        areas: &[(f32, f32, f32, f32)]) -> (f32, f32) {
    if areas.is_empty() || w <= 0.0 || h <= 0.0 { return (x, y); }
    let visible: f32 = areas.iter().map(|a| {
        let ix = ((x + w).min(a.0 + a.2) - x.max(a.0)).max(0.0);
        let iy = ((y + h).min(a.1 + a.3) - y.max(a.1)).max(0.0);
        ix * iy
    }).sum();
    if visible >= 0.5 * w * h { return (x, y); }
    clamp_to_work_areas(x, y, w, h, areas)
}

/// Push a rect out of any overlap with `others` along the
/// smallest penetration axis, then clamp on-screen.
pub fn resolve_overlap(x: f32, y: f32, w: f32, h: f32,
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

/// Hover-leave collapse decision: never while a resize drag
/// is active, however long the pointer has been outside.
pub fn hover_should_collapse(resizing: bool, since_seen: std::time::Duration) -> bool {
    !resizing && since_seen > std::time::Duration::from_millis(350)
}

/// Is this grab point on a resize edge/corner (mirrors the
/// WM_NCHITTEST zones)? A rolled picket is 34 px tall with a
/// 30 px titlebar, so classifying grabs by titlebar alone
/// mistook bottom-edge drags for titlebar drags and the
/// resize was thrown away on release.
pub fn resize_grab(x: f32, y: f32, w: f32, h: f32) -> bool {
    let (e, c) = (8.0, 16.0);
    (x < c && y < c) || (x > w - c && y < c)
        || (x < c && y > h - c) || (x > w - c && y > h - c)
        || y < e || y > h - e || x < e || x > w - e
}

/// Grid cell origin: view inset, scroll shifts rows only.
pub fn grid_cell(view: (f32, f32), col: usize, row: usize,
                 cell_w: f32, cell_h: f32, offset: f32)
    -> (f32, f32, f32, f32) {
    (view.0 + col as f32 * cell_w,
     view.1 + row as f32 * cell_h - offset, cell_w, cell_h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn snap_edges_and_neighbors() {
        assert_eq!(snap_pos(8.0, 5.0, 300.0, 34.0, 2560.0, 1440.0, &[]), (0.0, 0.0));
        assert_eq!(snap_pos(2255.0, 1400.0, 300.0, 34.0, 2560.0, 1440.0, &[]),
                   (2260.0, 1406.0));
        assert_eq!(snap_pos(505.0, 100.0, 300.0, 200.0, 2560.0, 1440.0,
                            &[(200.0, 0.0, 300.0, 200.0)]).0, 500.0);
        assert_eq!(snap_pos(100.0, 100.0, 300.0, 200.0, 2560.0, 1440.0, &[]),
                   (100.0, 100.0));
    }

    #[test]
    fn snap_reports_sides_for_feedback() {
        // Corner: left + top bits.
        let ((x, y), sides) = snap_target(10.0, 8.0, 300.0, 34.0,
            &[(0.0, 0.0, 2560.0, 1392.0)], &[]);
        assert_eq!((x, y), (0.0, 0.0));
        assert_eq!(sides, 1 | 2);
        // Bottom edge only.
        let ((_, y), sides) = snap_target(500.0, 1340.0, 300.0, 34.0,
            &[(0.0, 0.0, 2560.0, 1392.0)], &[]);
        assert_eq!(y, 1358.0);
        assert_eq!(sides, 8);
        // No snap: no sides.
        let (_, sides) = snap_target(500.0, 500.0, 300.0, 34.0,
            &[(0.0, 0.0, 2560.0, 1392.0)], &[]);
        assert_eq!(sides, 0);
    }

    #[test]
    fn overlap_pushed_to_adjacent_edge_and_onscreen() {
        let others = [(0.0, 0.0, 760.0, 34.0)];
        let areas = [(0.0, 0.0, 2560.0, 1392.0)];
        let (x, y) = resolve_overlap(700.0, 10.0, 520.0, 34.0, &areas, &others);
        assert!(y >= 34.0 || x >= 760.0, "still overlapping: {x},{y}");
        assert_eq!(resolve_overlap(-30.0, 5.0, 300.0, 34.0, &areas, &[]), (0.0, 5.0));
        assert_eq!(resolve_overlap(100.0, 1400.0, 300.0, 34.0, &areas, &[]),
                   (100.0, 1358.0));
        assert_eq!(resolve_overlap(800.0, 100.0, 300.0, 34.0, &areas, &others),
                   (800.0, 100.0));
        let two = [(0.0, 0.0, 2560.0, 1392.0), (2560.0, 0.0, 1440.0, 2512.0)];
        assert_eq!(resolve_overlap(2700.0, 100.0, 300.0, 34.0, &two, &[]),
                   (2700.0, 100.0));
        assert_eq!(resolve_overlap(3900.0, 100.0, 300.0, 34.0, &two, &[]),
                   (3700.0, 100.0));
    }

    #[test]
    fn monitor_crossing_and_recovery() {
        // Main 2560 wide + portrait right; portrait-left layout
        // has negative coordinates.
        let right = [(0.0, 0.0, 2560.0, 1392.0),
                     (2560.0, 0.0, 1440.0, 2512.0)];
        let left = [(-1440.0, 0.0, 1440.0, 2512.0),
                    (0.0, 0.0, 2560.0, 1392.0)];
        // Live drag may straddle the boundary...
        assert_eq!(clamp_to_virtual(2400.0, 100.0, 520.0, 34.0, &right),
                   (2400.0, 100.0));
        assert_eq!(clamp_to_virtual(-200.0, 100.0, 520.0, 34.0, &left),
                   (-200.0, 100.0));
        // ...but never leaves the virtual desktop.
        assert_eq!(clamp_to_virtual(9000.0, 100.0, 520.0, 34.0, &right),
                   (3480.0, 100.0));
        assert_eq!(clamp_to_virtual(-9000.0, 100.0, 520.0, 34.0, &left),
                   (-1440.0, 100.0));
        // Release clamp: centre decides the monitor.
        assert_eq!(clamp_to_work_areas(2400.0, 100.0, 520.0, 34.0, &right),
                   (2560.0, 100.0)); // centre 2660: portrait, seated in
        assert_eq!(clamp_to_work_areas(2200.0, 100.0, 520.0, 34.0, &right),
                   (2040.0, 100.0)); // centre 2460: main, pulled in
        // Recovery: lost pickets come back; visible ones stay.
        assert_eq!(recover_position(9000.0, 100.0, 520.0, 34.0, &right),
                   (3480.0, 100.0));
        assert_eq!(recover_position(-9000.0, 100.0, 520.0, 34.0, &left),
                   (-1440.0, 100.0));
        assert_eq!(recover_position(-1200.0, 100.0, 520.0, 34.0, &left),
                   (-1200.0, 100.0));
        assert_eq!(recover_position(2400.0, 100.0, 520.0, 34.0, &right),
                   (2400.0, 100.0)); // straddle, half visible
        // Far below both: nearest work area (portrait) wins.
        assert_eq!(recover_position(100.0, 9000.0, 520.0, 34.0, &right),
                   (2560.0, 2478.0));
    }

    #[test]
    fn boundary_resistance_sticks_then_pushes_through() {
        let right = [(0.0, 0.0, 2560.0, 1392.0),
                     (2560.0, 0.0, 1440.0, 2512.0)];
        // Dragging right: right edge sticks at 2560 (x=2040)
        // even 60 px past, releases after 80 px push.
        assert_eq!(boundary_resistance(2100.0, 0.0, 520.0, 34.0, &right),
                   ((2040.0, 0.0), 4));
        assert_eq!(boundary_resistance(2150.0, 0.0, 520.0, 34.0, &right).0,
                   (2150.0, 0.0));
        // Coming back left: left edge sticks at 2560.
        assert_eq!(boundary_resistance(2500.0, 0.0, 520.0, 34.0, &right),
                   ((2560.0, 0.0), 1));
        assert_eq!(boundary_resistance(2450.0, 0.0, 520.0, 34.0, &right).0,
                   (2450.0, 0.0));
        // Portrait on the left (negative coords), boundary x=0.
        let left = [(-1440.0, 0.0, 1440.0, 2512.0),
                    (0.0, 0.0, 2560.0, 1392.0)];
        assert_eq!(boundary_resistance(-60.0, 0.0, 520.0, 34.0, &left),
                   ((0.0, 0.0), 1));
        assert_eq!(boundary_resistance(-100.0, 0.0, 520.0, 34.0, &left).0,
                   (-100.0, 0.0));
        // No interior boundary on a single monitor.
        assert_eq!(boundary_resistance(2100.0, 0.0, 520.0, 34.0,
                   &[(0.0, 0.0, 2560.0, 1392.0)]).0, (2100.0, 0.0));
    }

    #[test]
    fn rolled_bottom_edge_is_a_resize_grab() {
        // Rolled picket: 520x34, titlebar 30. Bottom edge and
        // bottom corners resize; titlebar centre drags.
        assert!(resize_grab(260.0, 30.0, 520.0, 34.0));
        assert!(resize_grab(260.0, 33.0, 520.0, 34.0));
        assert!(resize_grab(4.0, 30.0, 520.0, 34.0));
        assert!(resize_grab(516.0, 30.0, 520.0, 34.0));
        assert!(!resize_grab(260.0, 15.0, 520.0, 34.0));
        // Expanded picket edges.
        assert!(resize_grab(260.0, 416.0, 520.0, 420.0));
        assert!(!resize_grab(260.0, 200.0, 520.0, 420.0));
    }

    #[test]
    fn resize_drag_never_hover_collapses() {
        assert!(!hover_should_collapse(true, Duration::from_secs(10)));
        assert!(!hover_should_collapse(false, Duration::from_millis(100)));
        assert!(hover_should_collapse(false, Duration::from_millis(400)));
    }

    #[test]
    fn grid_columns_inside_view_and_scroll_stable() {
        let cell_w = 980.0 / 10.0;
        for col in 0..10 {
            let c = grid_cell((10.0, 32.0), col, 0, cell_w, 90.0, 0.0);
            assert!(c.0 >= 10.0 && c.0 + c.2 <= 990.01);
        }
        let a = grid_cell((10.0, 32.0), 0, 2, 98.0, 90.0, 0.0);
        let b = grid_cell((10.0, 32.0), 0, 2, 98.0, 90.0, 137.0);
        assert_eq!(a.0, b.0);
        assert_eq!(a.1 - b.1, 137.0);
    }
}

#[cfg(windows)]
pub use imp::Manager;
#[cfg(not(windows))]
pub use stub::Manager;

#[cfg(not(windows))]
mod stub {
    use super::*;
    pub struct Manager;
    impl Manager {
        pub fn new() -> Self { Manager }
        pub fn sync(&mut self, _data: Vec<PicketData>, _style: Style,
                    _visible: bool, _peeking: bool) {}
        pub fn drain(&mut self) -> Vec<Event> { Vec::new() }
        pub fn shutdown(&mut self) {}
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::model::SortMode;
    use crate::scroll::{is_drag, is_drag_slop, scroll_gesture,
        suppress_promoted_mouse, SmoothScroll, VelocityTracker, MOUSE_SLOP};
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::time::{Duration, Instant};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::Shell::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    const TITLE_H: f32 = 30.0;
    const ROLLED_H: f32 = 34.0;
    const TIMER_ID: usize = 1;

    fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }
    fn lo(v: isize) -> i32 { (v & 0xffff) as i16 as i32 }
    fn hi(v: isize) -> i32 { ((v >> 16) & 0xffff) as i16 as i32 }

    // ---------- canvas (premultiplied BGRA) ----------
    struct Canvas { w: i32, h: i32, px: Vec<u8> }
    impl Canvas {
        fn new(w: i32, h: i32) -> Self {
            Self { w, h, px: vec![0; (w.max(1) * h.max(1) * 4) as usize] }
        }
        /// Src-over blend one pixel; color is straight RGBA.
        fn blend(&mut self, x: i32, y: i32, c: [u8; 4]) {
            if x < 0 || y < 0 || x >= self.w || y >= self.h || c[3] == 0 { return; }
            let i = ((y * self.w + x) * 4) as usize;
            let sa = c[3] as u32;
            let inv = 255 - sa;
            // stored premultiplied BGRA
            self.px[i]     = ((c[2] as u32 * sa + self.px[i] as u32 * inv) / 255) as u8;
            self.px[i + 1] = ((c[1] as u32 * sa + self.px[i + 1] as u32 * inv) / 255) as u8;
            self.px[i + 2] = ((c[0] as u32 * sa + self.px[i + 2] as u32 * inv) / 255) as u8;
            self.px[i + 3] = (sa + self.px[i + 3] as u32 * inv / 255) as u8;
        }
        fn fill_rounded(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: [u8; 4]) {
            // Row-span fill: only corner rows need the circle
            // inset; middle rows are full width. (Per-pixel SDF
            // over the whole panel at 165 Hz was too heavy.)
            let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
            let y0 = y.floor() as i32;
            let y1 = (y + h).ceil() as i32;
            for py in y0..y1 {
                let cy = py as f32 + 0.5;
                if cy < y || cy > y + h { continue; }
                let dy = if cy < y + r { y + r - cy }
                    else if cy > y + h - r { cy - (y + h - r) }
                    else { 0.0 };
                let inset = if dy > 0.0 {
                    r - (r * r - dy * dy).max(0.0).sqrt()
                } else { 0.0 };
                let xa = (x + inset).floor() as i32;
                let xb = (x + w - inset).ceil() as i32;
                for px in xa..xb {
                    self.blend(px, py, c);
                }
            }
        }
        fn stroke_rounded(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32,
                          width: f32, c: [u8; 4]) {
            // Only the border band, not the whole rect.
            let band = (width + 2.0).ceil() as i32;
            let (x0, y0) = (x.floor() as i32, y.floor() as i32);
            let (x1, y1) = ((x + w).ceil() as i32, (y + h).ceil() as i32);
            for py in y0..y1 {
                let edge_row = py - y0 < band || y1 - py <= band;
                let (xa, xb) = if edge_row { (x0, x1) }
                    else { (x0, x0 + band) };
                let ranges = if edge_row { [(xa, xb), (0, 0)] }
                    else { [(x0, x0 + band), (x1 - band, x1)] };
                for (ra, rb) in ranges {
                    for px in ra..rb {
                        let d = rounded_sdf(px as f32 + 0.5,
                            py as f32 + 0.5, x, y, w, h, r).abs();
                        if d < width / 2.0 + 0.5 {
                            let cov = (width / 2.0 + 0.5 - d).clamp(0.0, 1.0);
                            self.blend(px, py, [c[0], c[1], c[2],
                                (c[3] as f32 * cov) as u8]);
                        }
                    }
                }
            }
        }
        fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: [u8; 4]) {
            self.fill_rounded(x, y, w, h, 0.0, c);
        }
        fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: [u8; 4]) {
            let steps = ((x1 - x0).abs().max((y1 - y0).abs()) * 2.0) as i32 + 1;
            for i in 0..=steps {
                let t = i as f32 / steps as f32;
                let (cx, cy) = (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
                let r = width / 2.0;
                for py in (cy - r - 1.0) as i32..=(cy + r + 1.0) as i32 {
                    for px in (cx - r - 1.0) as i32..=(cx + r + 1.0) as i32 {
                        let d = ((px as f32 + 0.5 - cx).powi(2)
                               + (py as f32 + 0.5 - cy).powi(2)).sqrt();
                        if d < r + 0.5 {
                            let cov = (r + 0.5 - d).clamp(0.0, 1.0);
                            self.blend(px, py, [c[0], c[1], c[2],
                                (c[3] as f32 * cov) as u8]);
                        }
                    }
                }
            }
        }
        fn blit_icon(&mut self, icon: &Icon, x: i32, y: i32,
                     clip: (i32, i32, i32, i32)) {
            for iy in 0..icon.h { for ix in 0..icon.w {
                let (px, py) = (x + ix, y + iy);
                if px < clip.0 || py < clip.1 || px >= clip.2 || py >= clip.3 {
                    continue;
                }
                let i = ((iy * icon.w + ix) * 4) as usize;
                let (b, g, r, a) = (icon.px[i], icon.px[i + 1],
                                    icon.px[i + 2], icon.px[i + 3]);
                if a == 0 { continue; }
                // icon stored premultiplied; un-premultiply for blend
                let un = |v: u8| ((v as u32 * 255) / a.max(1) as u32).min(255) as u8;
                self.blend(px, py, [un(r), un(g), un(b), a]);
            } }
        }
        fn blit_mask(&mut self, mask: &Mask, x: i32, y: i32, c: [u8; 4],
                     clip: (i32, i32, i32, i32)) {
            for my in 0..mask.h { for mx in 0..mask.w {
                let (px, py) = (x + mx, y + my);
                if px < clip.0 || py < clip.1 || px >= clip.2 || py >= clip.3 {
                    continue;
                }
                let a = mask.alpha[(my * mask.w + mx) as usize];
                if a == 0 { continue; }
                self.blend(px, py, [c[0], c[1], c[2],
                    (a as u32 * c[3] as u32 / 255) as u8]);
            } }
        }
    }
    fn rounded_sdf(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
        let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
        let (cx, cy) = (x + w / 2.0, y + h / 2.0);
        let qx = (px - cx).abs() - (w / 2.0 - r);
        let qy = (py - cy).abs() - (h / 2.0 - r);
        let ax = qx.max(0.0); let ay = qy.max(0.0);
        (ax * ax + ay * ay).sqrt() + qx.max(qy).min(0.0) - r
    }

    struct Icon { w: i32, h: i32, px: Vec<u8> } // premultiplied BGRA
    struct Mask { w: i32, h: i32, alpha: Vec<u8> }

    /// Render text to an alpha mask with GDI (Segoe UI). GDI
    /// text has no alpha channel, so white-on-black luminance
    /// becomes the mask; the canvas tints it while compositing.
    unsafe fn text_mask(text: &str, max_w: i32, max_h: i32, font_px: i32,
                        center: bool, wrap: bool) -> Mask {
        let (w, h) = (max_w.max(1), max_h.max(1));
        let mut alpha = vec![0u8; (w * h) as usize];
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32,
                biCompression: BI_RGB.0, ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS,
                                   &mut bits, None, 0);
        if let Ok(bmp) = bmp {
            let old_bmp = SelectObject(dc, bmp.into());
            let face = wide("Segoe UI");
            let font = CreateFontW(-font_px, 0, 0, 0, 400, 0, 0, 0,
                FONT_CHARSET(1), FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0), FONT_QUALITY(5),
                0, PCWSTR(face.as_ptr()));
            let old_font = SelectObject(dc, font.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00FF_FFFF));
            let mut rc = RECT { left: 0, top: 0, right: w, bottom: h };
            let mut text_w = wide(text);
            let mut flags = DT_NOPREFIX | DT_TOP;
            if wrap { flags |= DT_WORDBREAK | DT_EDITCONTROL; }
            else { flags |= DT_SINGLELINE | DT_END_ELLIPSIS | DT_VCENTER; }
            if center { flags |= DT_CENTER; } else { flags |= DT_LEFT; }
            DrawTextW(dc, &mut text_w, &mut rc, flags);
            if !bits.is_null() {
                let src = std::slice::from_raw_parts(
                    bits as *const u8, (w * h * 4) as usize);
                for i in 0..(w * h) as usize {
                    alpha[i] = src[i * 4].max(src[i * 4 + 1]).max(src[i * 4 + 2]);
                }
            }
            SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            SelectObject(dc, old_bmp);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        Mask { w, h, alpha }
    }

    fn load_icon(path: &std::path::Path, size: i32) -> Option<Icon> {
        let (w, h, rgba) = crate::win::file_icon_rgba(path)?;
        let (w, h) = (w as i32, h as i32);
        let mut px = vec![0u8; (size * size * 4) as usize];
        for y in 0..size { for x in 0..size {
            // bilinear sample
            let sx = (x as f32 + 0.5) * w as f32 / size as f32 - 0.5;
            let sy = (y as f32 + 0.5) * h as f32 / size as f32 - 0.5;
            let (x0, y0) = (sx.floor() as i32, sy.floor() as i32);
            let (fx, fy) = (sx - x0 as f32, sy - y0 as f32);
            let sample = |xx: i32, yy: i32| -> [f32; 4] {
                let xx = xx.clamp(0, w - 1); let yy = yy.clamp(0, h - 1);
                let i = ((yy * w + xx) * 4) as usize;
                [rgba[i] as f32, rgba[i + 1] as f32,
                 rgba[i + 2] as f32, rgba[i + 3] as f32]
            };
            let mut c = [0f32; 4];
            for (dx, dy, wt) in [(0, 0, (1.0 - fx) * (1.0 - fy)),
                                 (1, 0, fx * (1.0 - fy)),
                                 (0, 1, (1.0 - fx) * fy),
                                 (1, 1, fx * fy)] {
                let s = sample(x0 + dx, y0 + dy);
                for k in 0..4 { c[k] += s[k] * wt; }
            }
            let i = ((y * size + x) * 4) as usize;
            let a = c[3] / 255.0;
            px[i] = (c[2] * a) as u8;
            px[i + 1] = (c[1] * a) as u8;
            px[i + 2] = (c[0] * a) as u8;
            px[i + 3] = c[3] as u8;
        } }
        Some(Icon { w: size, h: size, px })
    }

    #[derive(PartialEq, Clone, Copy)]
    enum EditKind { Rename, Filter }

    struct Layout {
        tabs_y: Option<f32>,
        portal_y: Option<f32>,
        view: (f32, f32, f32, f32), // x,y,w,h
        cols: usize,
        cell_w: f32,
        cell_h: f32,
        icon: f32,
    }

    struct Wnd {
        hwnd: HWND,
        data: PicketData,
        style: Style,
        tx: Sender<Event>,
        scroll: SmoothScroll,
        selected: Option<PathBuf>,
        hover: bool,
        hover_seen: Instant,
        expanded: bool,
        anim_h: f32,
        dragging: bool,
        resizing: bool,
        snap_sides: u8,
        flash_until: Option<Instant>,
        areas: Vec<(f32, f32, f32, f32)>,
        others: Vec<(u64, f32, f32, f32, f32)>,
        icons: HashMap<(PathBuf, i32), Option<Rc<Icon>>>,
        masks: HashMap<(String, i32, i32, i32, bool, bool), Rc<Mask>>,
        down: Option<Down>,
        last_tick: Instant,
        edit: Option<(HWND, EditKind)>,
        touch: Option<TouchState>,
        touch_until: Option<Instant>,
        last_tap: Option<(Instant, i32, i32)>,
        dib_dc: HDC,
        dib: HBITMAP,
        dib_bits: *mut u8,
        dib_size: (i32, i32),
    }
    struct Down {
        x: i32, y: i32,
        item: Option<PathBuf>,
        mode: DownMode,
        last_y: i32,
        start_t: Instant,
        tracker: VelocityTracker,
    }
    #[derive(PartialEq, Clone, Copy)]
    enum DownMode { Undecided, Scroll, ItemDrag, Scrollbar }
    struct TouchState { id: u32, x: i32, y: i32, last_y: i32,
                        start_t: Instant, tracker: VelocityTracker,
                        moved: bool }

    impl Wnd {
        fn id(&self) -> u64 { self.data.fence.id }
        fn locked(&self) -> bool { self.data.fence.locked || self.style.lock_all }
        fn target_h(&self) -> f32 {
            if self.expanded { expanded_height(self.data.fence.h) }
            else { ROLLED_H }
        }
        fn layout(&self) -> Layout {
            let f = &self.data.fence;
            let mut top = TITLE_H + 2.0;
            let tabs_y = if f.tabs.len() > 1 {
                let y = top; top += 24.0; Some(y)
            } else { None };
            let portal_y = if self.data.portal_root.is_some() {
                let y = top; top += 26.0; Some(y)
            } else { None };
            let icon = f.icon_size.unwrap_or(self.style.icon_size);
            let view = (10.0, top, (f.w - 20.0).max(40.0),
                        (self.anim_h - top - 8.0).max(10.0));
            let cols = if f.list_view { 1 } else {
                ((view.2 / (icon + 56.0).max(96.0)).floor() as usize).max(1)
            };
            let (cell_w, cell_h) = if f.list_view {
                (view.2, 26.0)
            } else { (view.2 / cols as f32, icon + 50.0) };
            Layout { tabs_y, portal_y, view, cols, cell_w, cell_h, icon }
        }
        fn content_h(&self, l: &Layout) -> f32 {
            let rows = self.data.items.len().div_ceil(l.cols);
            rows as f32 * l.cell_h + 8.0
        }
        fn mask(&mut self, text: &str, w: i32, h: i32, font: i32,
                center: bool, wrap: bool) -> Rc<Mask> {
            let key = (text.to_string(), w, h, font, center, wrap);
            if let Some(m) = self.masks.get(&key) { return m.clone(); }
            if self.masks.len() > 512 { self.masks.clear(); }
            let m = Rc::new(unsafe { text_mask(text, w, h, font, center, wrap) });
            self.masks.insert(key, m.clone());
            m
        }
        fn icon(&mut self, path: &PathBuf, size: i32) -> Option<Rc<Icon>> {
            let key = (path.clone(), size);
            if let Some(i) = self.icons.get(&key) { return i.clone(); }
            if self.icons.len() > 256 { self.icons.clear(); }
            let icon = load_icon(path, size).map(Rc::new);
            self.icons.insert(key, icon.clone());
            icon
        }

        fn draw(&mut self) {
            let f = self.data.fence.clone();
            let w = f.w.round() as i32;
            let h = self.anim_h.round() as i32;
            if w < 10 || h < 10 { return; }
            let mut opacity = f.opacity.unwrap_or(self.style.opacity);
            if self.style.fade_until_mouseover && !self.hover {
                opacity *= 0.3;
            }
            let tint = f.tint.unwrap_or(self.style.tint);
            let mut cv = Canvas::new(w, h);
            let r = self.style.corner_radius;
            cv.fill_rounded(0.0, 0.0, w as f32, h as f32, r,
                [tint[0], tint[1], tint[2], (opacity * 255.0) as u8]);
            // Titlebar strip.
            let tb = self.style.titlebar_tint;
            cv.fill_rounded(0.0, 0.0, w as f32, TITLE_H, r,
                [tb[0], tb[1], tb[2],
                 ((opacity + 0.3).min(1.0) * 255.0) as u8]);
            cv.fill_rect(0.0, TITLE_H - r, w as f32, r,
                [tb[0], tb[1], tb[2],
                 ((opacity + 0.3).min(1.0) * 255.0) as u8]);
            // Hamburger (drawn lines) + X.
            let ink = [255, 255, 255, 200];
            for dy in [-4.0, 0.0, 4.0] {
                cv.line(11.0, 15.0 + dy, 23.0, 15.0 + dy, 1.6, ink);
            }
            let xcol = [255, 255, 255, 170];
            let xc = w as f32 - 13.0;
            cv.line(xc - 4.5, 10.5, xc + 4.5, 19.5, 1.6, xcol);
            cv.line(xc + 4.5, 10.5, xc - 4.5, 19.5, 1.6, xcol);
            if self.style.show_titles && self.edit.is_none() {
                let m = self.mask(&f.title, (w - 70).max(10), 30, 14, false, false);
                cv.blit_mask(&m, 34, 0, [255, 255, 255, 220], (0, 0, w, h));
            }
            if self.expanded {
                let l = self.layout();
                if let Some(ty) = l.tabs_y {
                    let mut x = 8.0;
                    for (i, tab) in f.tabs.iter().enumerate() {
                        let tw = 14.0 + tab.title.len() as f32 * 7.0;
                        let a = if i == f.active_tab { 60 } else { 24 };
                        cv.fill_rounded(x, ty, tw, 20.0, 4.0, [255, 255, 255, a]);
                        let m = self.mask(&tab.title, tw as i32, 20, 12, true, false);
                        cv.blit_mask(&m, x as i32, ty as i32,
                                     [255, 255, 255, 220], (0, 0, w, h));
                        x += tw + 4.0;
                    }
                }
                if let Some(py) = l.portal_y {
                    let root = self.data.portal_root.clone().unwrap_or_default();
                    let mut x = 6.0;
                    if self.data.portal_dir != root {
                        cv.fill_rounded(x, py, 52.0, 22.0, 4.0, [255, 255, 255, 36]);
                        let m = self.mask("< Back", 52, 22, 12, true, false);
                        cv.blit_mask(&m, x as i32, py as i32,
                                     [255, 255, 255, 220], (0, 0, w, h));
                        x += 56.0;
                    }
                    let name = self.data.portal_dir.file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let m = self.mask(&name, 140, 22, 12, false, false);
                    cv.blit_mask(&m, x as i32, py as i32,
                                 [255, 255, 255, 200], (0, 0, w, h));
                    // Filter box + Open folder, right-aligned.
                    let fx = w as f32 - 206.0;
                    cv.fill_rounded(fx, py, 110.0, 22.0, 4.0, [255, 255, 255, 28]);
                    let filter = if self.data.filter.is_empty() {
                        "Filter...".to_string()
                    } else { self.data.filter.clone() };
                    let m = self.mask(&filter, 104, 22, 12, false, false);
                    cv.blit_mask(&m, (fx + 4.0) as i32, py as i32,
                                 [255, 255, 255, 170], (0, 0, w, h));
                    cv.fill_rounded(w as f32 - 92.0, py, 86.0, 22.0, 4.0,
                                    [255, 255, 255, 36]);
                    let m = self.mask("Open folder", 86, 22, 12, true, false);
                    cv.blit_mask(&m, w - 92, py as i32,
                                 [255, 255, 255, 220], (0, 0, w, h));
                }
                self.draw_grid(&mut cv, &l, w, h);
            }
            cv.stroke_rounded(0.5, 0.5, w as f32 - 1.0, h as f32 - 1.0, r,
                              1.0, [255, 255, 255, 36]);
            // Snap feedback: violet edge glow on the snapped
            // side(s), flashing while dragging into a snap and
            // settling (decaying) after landing.
            let flash = self.flash_until
                .map(|t| t.saturating_duration_since(Instant::now())
                    .as_secs_f32() / 0.4)
                .unwrap_or(0.0).clamp(0.0, 1.0);
            if self.snap_sides != 0 && (self.dragging || flash > 0.0) {
                let a = if self.dragging { 230.0 }
                        else { 230.0 * flash };
                let glow = [150, 120, 255, a as u8];
                let soft = [150, 120, 255, (a * 0.35) as u8];
                let (wf, hf) = (w as f32, h as f32);
                if self.snap_sides & 1 != 0 {
                    cv.line(1.5, r, 1.5, hf - r, 3.0, glow);
                    cv.line(4.5, r, 4.5, hf - r, 5.0, soft);
                }
                if self.snap_sides & 4 != 0 {
                    cv.line(wf - 1.5, r, wf - 1.5, hf - r, 3.0, glow);
                    cv.line(wf - 4.5, r, wf - 4.5, hf - r, 5.0, soft);
                }
                if self.snap_sides & 2 != 0 {
                    cv.line(r, 1.5, wf - r, 1.5, 3.0, glow);
                    cv.line(r, 4.5, wf - r, 4.5, 5.0, soft);
                }
                if self.snap_sides & 8 != 0 {
                    cv.line(r, hf - 1.5, wf - r, hf - 1.5, 3.0, glow);
                    cv.line(r, hf - 4.5, wf - r, hf - 4.5, 5.0, soft);
                }
            }
            self.present(&cv);
        }

        fn draw_grid(&mut self, cv: &mut Canvas, l: &Layout, w: i32, h: i32) {
            let f = self.data.fence.clone();
            let content_h = self.content_h(l);
            self.scroll.max = (content_h - l.view.3).max(0.0);
            let offset = self.scroll.offset;
            let clip = (l.view.0 as i32, l.view.1 as i32,
                        (l.view.0 + l.view.2) as i32,
                        (l.view.1 + l.view.3) as i32);
            let items = self.data.items.clone();
            for (i, path) in items.iter().enumerate() {
                let (col, row) = (i % l.cols, i / l.cols);
                let cell = grid_cell((l.view.0, l.view.1), col, row,
                                     l.cell_w, l.cell_h, offset);
                if cell.1 + cell.3 < l.view.1
                    || cell.1 > l.view.1 + l.view.3 { continue; }
                if self.selected.as_deref() == Some(path.as_path()) {
                    cv.fill_rounded(cell.0 + 2.0, cell.1 + 2.0,
                        cell.2 - 4.0, cell.3 - 4.0, 6.0, [80, 140, 255, 90]);
                }
                let icon_size = if f.list_view { 20 } else { l.icon as i32 };
                if let Some(icon) = self.icon(path, icon_size) {
                    let (ix, iy) = if f.list_view {
                        ((cell.0 + 4.0) as i32, (cell.1 + 3.0) as i32)
                    } else {
                        ((cell.0 + cell.2 / 2.0 - l.icon / 2.0) as i32,
                         (cell.1 + 4.0) as i32)
                    };
                    cv.blit_icon(&icon, ix, iy, clip);
                } else {
                    cv.fill_rounded(cell.0 + cell.2 / 2.0 - 14.0, cell.1 + 10.0,
                                    28.0, 28.0, 4.0, [255, 255, 255, 70]);
                }
                let label = display_name(path);
                if f.list_view {
                    let m = self.mask(&label, (cell.2 - 36.0).max(20.0) as i32,
                                      26, 12, false, false);
                    cv.blit_mask(&m, (cell.0 + 30.0) as i32, cell.1 as i32,
                                 [255, 255, 255, 225], clip);
                } else {
                    let m = self.mask(&label, (l.cell_w - 16.0).max(40.0) as i32,
                                      32, 12, true, true);
                    cv.blit_mask(&m,
                        (cell.0 + cell.2 / 2.0) as i32 - m.w / 2,
                        (cell.1 + l.icon + 6.0) as i32,
                        [255, 255, 255, 225], clip);
                }
            }
            // Scrollbar.
            let scroll_max = self.scroll.max;
            if scroll_max > 0.0 && (!self.style.hide_scrollbars || self.hover) {
                let track_h = l.view.3;
                let frac = l.view.3 / content_h.max(1.0);
                let thumb_h = (track_h * frac).max(24.0);
                let thumb_y = l.view.1
                    + (track_h - thumb_h) * (offset / scroll_max);
                cv.fill_rounded(l.view.0 + l.view.2 - 4.0, thumb_y,
                                4.0, thumb_h, 2.0, [255, 255, 255, 90]);
            }
            let _ = (w, h);
        }

        fn present(&mut self, cv: &Canvas) {
            unsafe {
                if self.dib_size != (cv.w, cv.h) {
                    if !self.dib.is_invalid() {
                        let _ = DeleteObject(self.dib.into());
                        self.dib = HBITMAP::default();
                    }
                    if self.dib_dc.is_invalid() {
                        self.dib_dc = CreateCompatibleDC(None);
                    }
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: cv.w, biHeight: -cv.h, biPlanes: 1,
                            biBitCount: 32, biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
                    if let Ok(bmp) = CreateDIBSection(Some(self.dib_dc), &bmi,
                        DIB_RGB_COLORS, &mut bits, None, 0) {
                        self.dib = bmp;
                        self.dib_bits = bits as *mut u8;
                        SelectObject(self.dib_dc, bmp.into());
                        self.dib_size = (cv.w, cv.h);
                    } else { return; }
                }
                std::ptr::copy_nonoverlapping(cv.px.as_ptr(),
                    self.dib_bits, cv.px.len());
                // pptDst is None on purpose: presenting must
                // never move the window. Passing the current
                // rect top-left repositioned the picket to
                // where it was BEFORE the OS applied the
                // WM_MOVING rect -- a per-frame fight with
                // the drag loop, i.e. wobble. Position is
                // owned by the OS drag / SetWindowPos only.
                let size = SIZE { cx: cv.w, cy: cv.h };
                let src = POINT { x: 0, y: 0 };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = UpdateLayeredWindow(self.hwnd, None,
                    None, Some(&size), Some(self.dib_dc),
                    Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
            }
        }

        fn set_height(&mut self, h: f32) {
            self.anim_h = h;
            unsafe {
                let _ = SetWindowPos(self.hwnd, None, 0, 0,
                    self.data.fence.w.round() as i32, h.round() as i32,
                    SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER);
            }
        }
    }

    fn display_name(p: &std::path::Path) -> String {
        let name = p.file_name().unwrap_or_default()
            .to_string_lossy().to_string();
        for ext in [".lnk", ".url"] {
            if let Some(stripped) = name.to_lowercase().strip_suffix(ext) {
                return name[..stripped.len()].to_string();
            }
        }
        name
    }

    impl Wnd {
        fn item_at(&self, x: i32, y: i32) -> Option<PathBuf> {
            if !self.expanded { return None; }
            let l = self.layout();
            let (x, y) = (x as f32, y as f32);
            if x < l.view.0 || x > l.view.0 + l.view.2
                || y < l.view.1 || y > l.view.1 + l.view.3 { return None; }
            let col = ((x - l.view.0) / l.cell_w) as usize;
            let row = ((y - l.view.1 + self.scroll.offset) / l.cell_h) as usize;
            if col >= l.cols { return None; }
            self.data.items.get(row * l.cols + col).cloned()
        }
        fn open_item(&mut self, path: &PathBuf) {
            if path.is_dir() && self.data.portal_root.is_some() {
                self.data.portal_dir = path.clone();
                let _ = self.tx.send(Event::PortalNav {
                    id: self.id(), dir: path.clone() });
                self.draw();
            } else {
                crate::win::open_path(path);
            }
        }
        fn toggle_rollup_local(&mut self) {
            self.data.fence.rolled_up = !self.data.fence.rolled_up;
            self.expanded = !self.data.fence.rolled_up
                || !self.style.rollup_enabled;
            let _ = self.tx.send(Event::ToggleRollup(self.id()));
        }
        /// Pointer entered the picket (client or titlebar).
        /// The titlebar hit-tests as HTCAPTION, so hovering it
        /// delivers WM_NCMOUSEMOVE, never WM_MOUSEMOVE — a
        /// rolled picket is all titlebar, so hover-expand must
        /// listen to both. Track leave for both areas too.
        fn hover_enter(&mut self) {
            self.hover_seen = Instant::now();
            if self.hover { return; }
            self.hover = true;
            unsafe {
                for flags in [TME_LEAVE, TME_LEAVE | TME_NONCLIENT] {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: flags,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            if self.dragging || self.resizing { return; }
            if self.data.fence.rolled_up && self.style.rollup_enabled {
                self.expanded = true;
            }
            self.draw();
        }
        fn hover_leave(&mut self) {
            if !self.hover { return; }
            self.hover = false;
            self.hover_seen = Instant::now();
            self.draw();
        }
        fn start_edit(&mut self, kind: EditKind) {
            self.end_edit(false);
            let f = &self.data.fence;
            let (x, y, w, text) = match kind {
                EditKind::Rename => (30, 4, (f.w as i32 - 64).max(60),
                                     f.title.clone()),
                EditKind::Filter => (f.w as i32 - 206, self.layout()
                    .portal_y.unwrap_or(TITLE_H) as i32, 110,
                    self.data.filter.clone()),
            };
            unsafe {
                let class = wide("EDIT");
                let text_w = wide(&text);
                let mut pt = POINT { x, y };
                let _ = ClientToScreen(self.hwnd, &mut pt);
                if let Ok(edit) = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                    PCWSTR(class.as_ptr()),
                    PCWSTR(text_w.as_ptr()),
                    WS_POPUP | WS_VISIBLE | WS_BORDER
                        | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    pt.x, pt.y, w, 22, Some(self.hwnd), None, None, None) {
                    let _ = SetFocus(Some(edit));
                    SendMessageW(edit, 0x00B1 /* EM_SETSEL */, Some(WPARAM(0)),
                                 Some(LPARAM(-1)));
                    self.edit = Some((edit, kind));
                }
            }
        }
        fn end_edit(&mut self, commit: bool) {
            if let Some((edit, kind)) = self.edit.take() {
                if commit {
                    let mut buf = [0u16; 512];
                    let n = unsafe { GetWindowTextW(edit, &mut buf) };
                    let text = String::from_utf16_lossy(
                        &buf[..n.max(0) as usize]).trim().to_string();
                    match kind {
                        EditKind::Rename => if !text.is_empty() {
                            self.data.fence.title = text.clone();
                            let _ = self.tx.send(Event::Rename {
                                id: self.id(), title: text });
                        },
                        EditKind::Filter => {
                            self.data.filter = text.clone();
                            let _ = self.tx.send(Event::PortalFilter {
                                id: self.id(), filter: text });
                        }
                    }
                }
                unsafe { let _ = DestroyWindow(edit); }
                self.draw();
            }
        }
        fn show_menu(&mut self, sx: i32, sy: i32) {
            // Command ids.
            const RENAME: usize = 1;
            const ROLLUP: usize = 2;
            const LOCK: usize = 3;
            const DELETE: usize = 4;
            const CONFIGURE: usize = 5;
            const ADD_TAB: usize = 6;
            const TINT: usize = 7;
            const RESET_STYLE: usize = 8;
            const ICON_S: usize = 10;
            const ICON_M: usize = 11;
            const ICON_L: usize = 12;
            const SHOW_TITLE: usize = 13;
            const VIEW_ICONS: usize = 14;
            const VIEW_LIST: usize = 15;
            const SORT_NAME: usize = 20;
            const SORT_TYPE: usize = 21;
            const SORT_DATE: usize = 22;
            const OPACITY_BASE: usize = 30; // +0..3 = 30/55/75/100%
            unsafe {
                let Ok(menu) = CreatePopupMenu() else { return };
                let add = |m: HMENU, id: usize, label: &str, checked: bool| {
                    let mut flags = MF_STRING;
                    if checked { flags |= MF_CHECKED; }
                    let _ = AppendMenuW(m, flags, id, PCWSTR(wide(label).as_ptr()));
                };
                let sub = |m: HMENU, label: &str| -> HMENU {
                    let s = CreatePopupMenu().unwrap_or_default();
                    let _ = AppendMenuW(m, MF_POPUP, s.0 as usize,
                                        PCWSTR(wide(label).as_ptr()));
                    s
                };
                let f = self.data.fence.clone();
                add(menu, RENAME, "Rename picket", false);
                let view = sub(menu, "View");
                add(view, VIEW_ICONS, "Icons", !f.list_view);
                add(view, VIEW_LIST, "List", f.list_view);
                let _ = AppendMenuW(view, MF_SEPARATOR, 0, PCWSTR::null());
                let icon = f.icon_size.unwrap_or(self.style.icon_size);
                add(view, ICON_S, "Small icons", icon == 32.0);
                add(view, ICON_M, "Medium icons", icon == 40.0);
                add(view, ICON_L, "Large icons", icon == 56.0);
                let _ = AppendMenuW(view, MF_SEPARATOR, 0, PCWSTR::null());
                add(view, SHOW_TITLE, "Show title", self.style.show_titles);
                let sort = sub(menu, "Sort by");
                add(sort, SORT_NAME, "Name", f.sort == SortMode::Name);
                add(sort, SORT_TYPE, "Type", f.sort == SortMode::Type);
                add(sort, SORT_DATE, "Date modified", f.sort == SortMode::Date);
                let op = sub(menu, "Opacity / color");
                for (i, pct) in [30, 55, 75, 100].iter().enumerate() {
                    add(op, OPACITY_BASE + i, &format!("Opacity {pct}%"),
                        (f.opacity.unwrap_or(self.style.opacity) * 100.0)
                            .round() as i32 == *pct);
                }
                add(op, TINT, "Color...", false);
                add(op, RESET_STYLE, "Reset to global", false);
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                add(menu, ROLLUP,
                    if f.rolled_up { "Unroll" } else { "Roll up" }, false);
                if self.style.tabs_enabled {
                    add(menu, ADD_TAB, "Add tab (group)", false);
                }
                add(menu, LOCK,
                    if f.locked { "Unlock position" } else { "Lock position" },
                    false);
                add(menu, DELETE, "Delete picket", false);
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                add(menu, CONFIGURE, "Configure Picket...", false);
                let _ = SetForegroundWindow(self.hwnd);
                let cmd = TrackPopupMenu(menu,
                    TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN,
                    sx, sy, Some(0), self.hwnd, None);
                let _ = DestroyMenu(menu);
                let cmd = cmd.0 as usize;
                let id = self.id();
                match cmd {
                    RENAME => self.start_edit(EditKind::Rename),
                    ROLLUP => self.toggle_rollup_local(),
                    LOCK => { let _ = self.tx.send(Event::ToggleLock(id)); }
                    DELETE => { let _ = self.tx.send(Event::Delete(id)); }
                    CONFIGURE => { let _ = self.tx.send(Event::Configure); }
                    ADD_TAB => { let _ = self.tx.send(Event::AddTab(id)); }
                    TINT => self.pick_tint(),
                    RESET_STYLE => {
                        let _ = self.tx.send(Event::Opacity { id, opacity: None });
                        let _ = self.tx.send(Event::Tint { id, tint: None });
                    }
                    ICON_S => { let _ = self.tx.send(Event::IconSize { id, size: 32.0 }); }
                    ICON_M => { let _ = self.tx.send(Event::IconSize { id, size: 40.0 }); }
                    ICON_L => { let _ = self.tx.send(Event::IconSize { id, size: 56.0 }); }
                    SHOW_TITLE => { let _ = self.tx.send(Event::ToggleTitles); }
                    VIEW_ICONS => { let _ = self.tx.send(Event::ListView { id, list: false }); }
                    VIEW_LIST => { let _ = self.tx.send(Event::ListView { id, list: true }); }
                    SORT_NAME => { let _ = self.tx.send(Event::Sort { id, mode: SortMode::Name }); }
                    SORT_TYPE => { let _ = self.tx.send(Event::Sort { id, mode: SortMode::Type }); }
                    SORT_DATE => { let _ = self.tx.send(Event::Sort { id, mode: SortMode::Date }); }
                    c if (OPACITY_BASE..OPACITY_BASE + 4).contains(&c) => {
                        let v = [0.30, 0.55, 0.75, 1.0][c - OPACITY_BASE];
                        let _ = self.tx.send(Event::Opacity { id, opacity: Some(v) });
                    }
                    _ => {}
                }
            }
        }
        fn pick_tint(&mut self) {
            unsafe {
                use windows::Win32::UI::Controls::Dialogs::*;
                let t = self.data.fence.tint.unwrap_or(self.style.tint);
                let mut custom = [COLORREF(0); 16];
                let mut cc = CHOOSECOLORW {
                    lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
                    hwndOwner: self.hwnd,
                    rgbResult: COLORREF(
                        t[0] as u32 | (t[1] as u32) << 8 | (t[2] as u32) << 16),
                    lpCustColors: custom.as_mut_ptr(),
                    Flags: CC_RGBINIT | CC_FULLOPEN,
                    ..Default::default()
                };
                if ChooseColorW(&mut cc).as_bool() {
                    let c = cc.rgbResult.0;
                    let tint = [(c & 0xff) as u8, ((c >> 8) & 0xff) as u8,
                                ((c >> 16) & 0xff) as u8];
                    let _ = self.tx.send(Event::Tint {
                        id: self.id(), tint: Some(tint) });
                }
            }
        }
        fn tick(&mut self) {
            let now = Instant::now();
            let dt = now.duration_since(self.last_tick)
                .as_secs_f32().clamp(0.0001, 0.1);
            self.last_tick = now;
            let mut redraw = false;
            // Edit commit/cancel keys (EDIT child has focus).
            if self.edit.is_some() {
                if crate::win::key_down(0x0D) { self.end_edit(true); }
                else if crate::win::key_down(0x1B) { self.end_edit(false); }
            }
            // Reconcile hover with the real cursor position.
            // Client/non-client leave messages can arrive out
            // of order when crossing the titlebar/body border,
            // which would strand hover=false under a stationary
            // pointer; the tick is the ground truth.
            if !self.dragging && !self.resizing && self.edit.is_none() {
                unsafe {
                    let mut pt = POINT::default();
                    let mut rc = RECT::default();
                    if GetCursorPos(&mut pt).is_ok()
                        && GetWindowRect(self.hwnd, &mut rc).is_ok() {
                        let inside = pt.x >= rc.left && pt.x < rc.right
                            && pt.y >= rc.top && pt.y < rc.bottom;
                        if inside {
                            self.hover_enter();
                        } else {
                            self.hover_leave();
                        }
                    }
                }
            }
            // Hover collapse after grace.
            if self.data.fence.rolled_up && self.style.rollup_enabled
                && self.expanded && !self.hover && !self.dragging
                && !self.resizing && self.edit.is_none()
                && hover_should_collapse(false,
                    now.duration_since(self.hover_seen)) {
                self.expanded = false;
            }
            // Height animation (~90 ms ease).
            let target = self.target_h();
            if (self.anim_h - target).abs() > 0.5 && !self.dragging
                && !self.resizing {
                let k = 1.0 - (-dt / 0.09).exp();
                let nh = self.anim_h + (target - self.anim_h) * k;
                self.set_height(if (target - nh).abs() < 1.0 { target } else { nh });
                redraw = true;
            }
            // Scroll physics, vsync-paced while moving.
            // Frozen during drag/resize: content stays static
            // like Fences, nothing repaints against the drag.
            if self.expanded && !self.dragging && !self.resizing {
                let l = self.layout();
                self.scroll.max =
                    (self.content_h(&l) - l.view.3).max(0.0);
                if self.scroll.tick(dt) {
                    unsafe {
                        use windows::Win32::Graphics::Dwm::DwmFlush;
                        let _ = DwmFlush();
                    }
                    redraw = true;
                }
            }
            if self.flash_until.is_some_and(|t| now < t)
                && !self.dragging && !self.resizing {
                // Settle-flash decay only; during drag the glow
                // is static and redraws on snap-side change.
                redraw = true;
            } else if self.flash_until.is_some() {
                self.flash_until = None;
                if !self.dragging { self.snap_sides = 0; }
                redraw = true;
            }
            if redraw { self.draw(); }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Wnd;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let w = &mut *ptr;
        match msg {
            WM_NCDESTROY => {
                let _ = Box::from_raw(ptr);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            WM_TIMER => { w.tick(); LRESULT(0) }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
                w.draw();
                LRESULT(0)
            }
            WM_NCHITTEST => {
                let mut pt = POINT { x: lo(lparam.0), y: hi(lparam.0) };
                let _ = ScreenToClient(hwnd, &mut pt);
                let (x, y) = (pt.x as f32, pt.y as f32);
                let (ww, hh) = (w.data.fence.w, w.anim_h);
                let e = 8.0; let c = 16.0;
                if !w.locked() {
                    let hit = if x < c && y < c { HTTOPLEFT }
                        else if x > ww - c && y < c { HTTOPRIGHT }
                        else if x < c && y > hh - c { HTBOTTOMLEFT }
                        else if x > ww - c && y > hh - c { HTBOTTOMRIGHT }
                        else if y < e { HTTOP }
                        else if y > hh - e { HTBOTTOM }
                        else if x < e { HTLEFT }
                        else if x > ww - e { HTRIGHT }
                        else { 0 };
                    if hit != 0 { return LRESULT(hit as isize); }
                }
                if y < TITLE_H {
                    // Burger and X stay client; the rest of the
                    // titlebar is the OS drag handle.
                    if x < 44.0 || x > ww - 44.0 {
                        return LRESULT(HTCLIENT as isize);
                    }
                    if w.locked() {
                        return LRESULT(HTCLIENT as isize);
                    }
                    return LRESULT(HTCAPTION as isize);
                }
                LRESULT(HTCLIENT as isize)
            }
            WM_ENTERSIZEMOVE => {
                // Distinguish drag vs resize by the grab point:
                // edges/corners = resize, titlebar centre = drag.
                // (Titlebar height alone misclassifies the bottom
                // edge of a rolled picket, which is nearly all
                // titlebar.)
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let mut rc = RECT::default();
                let _ = GetWindowRect(hwnd, &mut rc);
                let (lx, ly) = ((pt.x - rc.left) as f32,
                                (pt.y - rc.top) as f32);
                let (ww, hh) = ((rc.right - rc.left) as f32,
                                (rc.bottom - rc.top) as f32);
                if !resize_grab(lx, ly, ww, hh) {
                    w.dragging = true;
                } else {
                    w.resizing = true;
                    w.expanded = true;
                    w.hover_seen = Instant::now();
                    // Bottom-edge drag on a rolled picket expands
                    // from the rolled height, following the
                    // cursor; other resizes open to full height.
                    let bottom_grab = ly > hh - 16.0;
                    let full = expanded_height(w.data.fence.h);
                    if !bottom_grab && (w.anim_h - full).abs() > 0.5 {
                        w.set_height(full);
                        w.draw();
                    }
                }
                LRESULT(0)
            }
            WM_MOVING => {
                // Live magnetic snap: the OS owns the drag, we
                // only adjust the proposed rect. Snap feedback
                // glow shows on the snapped side(s) immediately.
                let rc = &mut *(lparam.0 as *mut RECT);
                let (ww, hh) = ((rc.right - rc.left) as f32,
                                (rc.bottom - rc.top) as f32);
                let others: Vec<(f32, f32, f32, f32)> = w.others.iter()
                    .map(|o| (o.1, o.2, o.3, o.4)).collect();
                let (mut nx, mut ny) = (rc.left as f32, rc.top as f32);
                let mut sides = 0u8;
                if w.style.snap_enabled && !crate::win::key_down(crate::win::VK_SHIFT) {
                    let ((sx, sy), s) = snap_target(nx, ny, ww, hh,
                        &w.areas, &others);
                    nx = sx; ny = sy; sides = s;
                    // Stick at monitor boundaries; push
                    // through with continued drag.
                    let ((bx, by), bs) = boundary_resistance(
                        nx, ny, ww, hh, &w.areas);
                    nx = bx; ny = by; sides |= bs;
                }
                let (cx, cy) = clamp_to_virtual(nx, ny, ww, hh, &w.areas);
                if cx != nx { sides |= if cx > nx { 1 } else { 4 }; }
                if cy != ny { sides |= if cy > ny { 2 } else { 8 }; }
                rc.left = cx.round() as i32;
                rc.top = cy.round() as i32;
                rc.right = rc.left + ww.round() as i32;
                rc.bottom = rc.top + hh.round() as i32;
                if sides != w.snap_sides {
                    w.snap_sides = sides;
                    if sides != 0 {
                        w.flash_until = Some(Instant::now()
                            + Duration::from_millis(400));
                    }
                    w.draw();
                }
                LRESULT(1)
            }
            WM_SIZING => {
                let rc = &mut *(lparam.0 as *mut RECT);
                // Min size.
                if rc.right - rc.left < 220 { rc.right = rc.left + 220; }
                if rc.bottom - rc.top < 64 { rc.bottom = rc.top + 64; }
                // Stop at work-area edges (taskbar) and
                // neighbours instead of overlapping them.
                let others: Vec<(f32, f32, f32, f32)> = w.others.iter()
                    .map(|o| (o.1, o.2, o.3, o.4)).collect();
                for (ax, ay, aw, ah) in &w.areas {
                    if (rc.left as f32) >= *ax - 1.0
                        && (rc.left as f32) < ax + aw {
                        rc.right = rc.right.min((ax + aw) as i32);
                        rc.bottom = rc.bottom.min((ay + ah) as i32);
                    }
                }
                for (ox, oy, ow, oh) in &others {
                    let xov = (rc.left as f32) < ox + ow
                        && (rc.right as f32) > *ox;
                    let yov = (rc.top as f32) < oy + oh
                        && (rc.bottom as f32) > *oy;
                    if xov && yov {
                        if *ox >= rc.left as f32 {
                            rc.right = rc.right.min(*ox as i32);
                        }
                        if *oy >= rc.top as f32 {
                            rc.bottom = rc.bottom.min(*oy as i32);
                        }
                    }
                }
                // Even-multiple width snap (icon columns).
                if w.style.snap_enabled && w.style.snap_even_multiples
                    && !crate::win::key_down(crate::win::VK_SHIFT) {
                    let cell = w.style.icon_size + 48.0;
                    let width = (rc.right - rc.left) as f32;
                    let snapped = ((width / cell).round() * cell).max(220.0);
                    if (snapped - width).abs() <= 14.0 {
                        rc.right = rc.left + snapped.round() as i32;
                        if w.snap_sides & 4 == 0 {
                            w.snap_sides |= 4;
                            w.flash_until = Some(Instant::now()
                                + Duration::from_millis(400));
                            w.draw();
                        }
                    }
                }
                w.hover_seen = Instant::now();
                LRESULT(1)
            }
            WM_EXITSIZEMOVE => {
                let was_drag = w.dragging;
                w.dragging = false;
                w.resizing = false;
                w.hover_seen = Instant::now();
                let mut rc = RECT::default();
                let _ = GetWindowRect(hwnd, &mut rc);
                // Combine as tabs if dropped on another titlebar.
                if was_drag && w.style.tabs_enabled {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    if let Some(dst) = w.others.iter().find(|o| {
                        pt.x as f32 >= o.1 && (pt.x as f32) <= o.1 + o.3
                            && pt.y as f32 >= o.2
                            && (pt.y as f32) <= o.2 + TITLE_H
                    }).map(|o| o.0) {
                        let _ = w.tx.send(Event::Combine {
                            src: w.id(), dst });
                        return LRESULT(0);
                    }
                }
                // Settle: overlap resolution + clamp, once.
                let others: Vec<(f32, f32, f32, f32)> = w.others.iter()
                    .map(|o| (o.1, o.2, o.3, o.4)).collect();
                let vis_h = (rc.bottom - rc.top) as f32;
                let (nx, ny) = resolve_overlap(rc.left as f32,
                    rc.top as f32, (rc.right - rc.left) as f32, vis_h,
                    &w.areas, &others);
                if (nx - rc.left as f32).abs() > 0.5
                    || (ny - rc.top as f32).abs() > 0.5 {
                    let _ = SetWindowPos(hwnd, None, nx.round() as i32,
                        ny.round() as i32, 0, 0,
                        SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER);
                    rc.left = nx.round() as i32;
                    rc.top = ny.round() as i32;
                }
                if w.snap_sides != 0 {
                    // Settle flash decays in tick().
                    w.flash_until = Some(Instant::now()
                        + Duration::from_millis(400));
                }
                // A resize ending below a usable expanded
                // height (e.g. a bottom-edge click on a rolled
                // picket) must not overwrite the stored full
                // height; it springs back to it on expand.
                let full_h = if was_drag || vis_h < 240.0 {
                    expanded_height(w.data.fence.h)
                } else { vis_h };
                w.data.fence.x = rc.left as f32;
                w.data.fence.y = rc.top as f32;
                w.data.fence.w = (rc.right - rc.left) as f32;
                w.data.fence.h = full_h;
                w.anim_h = vis_h;
                let _ = w.tx.send(Event::Geometry {
                    id: w.id(), x: rc.left as f32, y: rc.top as f32,
                    w: (rc.right - rc.left) as f32, h: full_h });
                w.draw();
                LRESULT(0)
            }
            WM_NCMOUSEMOVE => {
                // Titlebar/edges hit-test as non-client
                // (HTCAPTION/HTTOP/...), so this is the hover
                // message a rolled picket actually receives.
                w.hover_enter();
                LRESULT(0)
            }
            WM_NCMOUSELEAVE => {
                w.hover_leave();
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if promoted_mouse(w) { return LRESULT(0); }
                let (x, y) = (lo(lparam.0), hi(lparam.0));
                w.hover_enter();
                // Tabs mouseover switching.
                if w.style.tabs_mouseover && w.expanded {
                    if let Some(ty) = w.layout().tabs_y {
                        if y as f32 >= ty - 4.0 && y as f32 <= ty + 28.0 {
                            let mut tx = 8.0;
                            for (i, tab) in w.data.fence.tabs.iter().enumerate() {
                                let tw = 14.0 + tab.title.len() as f32 * 7.0;
                                if x as f32 >= tx && x as f32 <= tx + tw
                                    && i != w.data.fence.active_tab {
                                    let _ = w.tx.send(Event::SetTab {
                                        id: w.id(), tab: i });
                                }
                                tx += tw + 4.0;
                            }
                        }
                    }
                }
                if let Some(mut down) = w.down.take() {
                    let now = Instant::now();
                    down.tracker.add(
                        now.duration_since(down.start_t).as_secs_f32(),
                        y as f32);
                    match down.mode {
                        DownMode::Undecided => {
                            let (dx, dy) = ((x - down.x) as f32,
                                            (y - down.y) as f32);
                            if is_drag_slop(dx, dy, MOUSE_SLOP) {
                                // Mouse first: dragging an icon
                                // moves it (any direction, as
                                // before the touch pass); drag
                                // from empty space scrolls. The
                                // vertical-scrolls-even-on-icon
                                // gesture is touch/pen only.
                                down.mode = if down.item.is_some() {
                                    DownMode::ItemDrag
                                } else { DownMode::Scroll };
                                if down.mode == DownMode::Scroll {
                                    w.scroll.drag_by(dy);
                                    w.draw();
                                }
                            }
                        }
                        DownMode::Scroll => {
                            let dy = (y - down.last_y) as f32;
                            w.scroll.drag_by(dy);
                            w.draw();
                        }
                        DownMode::Scrollbar => {
                            let l = w.layout();
                            let frac = ((y as f32 - l.view.1) / l.view.3)
                                .clamp(0.0, 1.0);
                            w.scroll.jump_to(frac * w.scroll.max);
                            w.draw();
                        }
                        _ => {}
                    }
                    down.last_y = y;
                    w.down = Some(down);
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                w.hover_leave();
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                if promoted_mouse(w) { return LRESULT(0); }
                let (x, y) = (lo(lparam.0), hi(lparam.0));
                let _ = SetFocus(Some(hwnd));
                if y < TITLE_H as i32 {
                    if x < 44 {
                        let mut pt = POINT { x, y };
                        let _ = ClientToScreen(hwnd, &mut pt);
                        w.show_menu(pt.x, pt.y + 30);
                    } else if x > w.data.fence.w as i32 - 44 {
                        let _ = w.tx.send(Event::Delete(w.id()));
                    }
                    return LRESULT(0);
                }
                // Tabs.
                if let Some(ty) = w.layout().tabs_y {
                    if y as f32 >= ty - 4.0 && y as f32 <= ty + 28.0 {
                        let mut tx = 8.0;
                        for (i, tab) in w.data.fence.tabs.iter().enumerate() {
                            let tw = 14.0 + tab.title.len() as f32 * 7.0;
                            if x as f32 >= tx && x as f32 <= tx + tw {
                                if crate::win::key_down(crate::win::VK_SHIFT)
                                    && w.data.fence.tabs.len() > 1 {
                                    let _ = w.tx.send(Event::DetachTab {
                                        id: w.id(), tab: i });
                                } else {
                                    let _ = w.tx.send(Event::SetTab {
                                        id: w.id(), tab: i });
                                }
                                return LRESULT(0);
                            }
                            tx += tw + 4.0;
                        }
                    }
                }
                // Portal bar.
                if let Some(py) = w.layout().portal_y {
                    if y as f32 >= py - 2.0 && y as f32 <= py + 30.0 {
                        let root = w.data.portal_root.clone()
                            .unwrap_or_default();
                        if w.data.portal_dir != root && x >= 6 && x <= 58 {
                            let parent = w.data.portal_dir.parent()
                                .map(|p| p.to_path_buf())
                                .filter(|p| p.starts_with(&root))
                                .unwrap_or(root);
                            w.data.portal_dir = parent.clone();
                            let _ = w.tx.send(Event::PortalNav {
                                id: w.id(), dir: parent });
                            w.draw();
                        } else if x >= w.data.fence.w as i32 - 206
                            && x <= w.data.fence.w as i32 - 96 {
                            w.start_edit(EditKind::Filter);
                        } else if x >= w.data.fence.w as i32 - 92 {
                            crate::win::open_path(&w.data.portal_dir.clone());
                        }
                        return LRESULT(0);
                    }
                }
                // Scrollbar grab.
                let l = w.layout();
                if w.scroll.max > 0.0
                    && x as f32 >= l.view.0 + l.view.2 - 24.0
                    && y as f32 >= l.view.1
                    && y as f32 <= l.view.1 + l.view.3 {
                    w.down = Some(Down { x, y, item: None,
                        mode: DownMode::Scrollbar, last_y: y,
                        start_t: Instant::now(),
                        tracker: VelocityTracker::default() });
                    SetCapture(hwnd);
                    return LRESULT(0);
                }
                let item = w.item_at(x, y);
                if let Some(p) = &item {
                    w.selected = Some(p.clone());
                    w.draw();
                }
                w.down = Some(Down { x, y, item, mode: DownMode::Undecided,
                    last_y: y, start_t: Instant::now(),
                    tracker: VelocityTracker::default() });
                SetCapture(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if promoted_mouse(w) { return LRESULT(0); }
                let (x, y) = (lo(lparam.0), hi(lparam.0));
                if let Some(down) = w.down.take() {
                    let _ = ReleaseCapture();
                    match down.mode {
                        DownMode::ItemDrag => {
                            if let Some(path) = down.item {
                                let mut pt = POINT { x, y };
                                let _ = ClientToScreen(hwnd, &mut pt);
                                let _ = w.tx.send(Event::DropItem {
                                    src: w.id(), path,
                                    cursor: (pt.x as f32, pt.y as f32) });
                            }
                        }
                        DownMode::Scroll => {
                            w.scroll.fling(down.tracker.velocity());
                        }
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                if promoted_mouse(w) { return LRESULT(0); }
                let (x, y) = (lo(lparam.0), hi(lparam.0));
                if let Some(p) = w.item_at(x, y) {
                    w.open_item(&p);
                }
                LRESULT(0)
            }
            WM_NCLBUTTONDBLCLK => {
                // Double-click titlebar toggles rollup.
                if w.style.rollup_enabled {
                    w.toggle_rollup_local();
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let (x, y) = (lo(lparam.0), hi(lparam.0));
                let mut pt = POINT { x, y };
                let _ = ClientToScreen(hwnd, &mut pt);
                w.show_menu(pt.x, pt.y);
                LRESULT(0)
            }
            WM_NCRBUTTONUP => {
                w.show_menu(lo(lparam.0), hi(lparam.0));
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = hi(wparam.0 as isize) as f32;
                if w.expanded {
                    // Wheel wins over any leftover fling inertia,
                    // else tick() overwrites the wheel target.
                    w.scroll.velocity = 0.0;
                    // ~100 px per notch, smooth-chased by tick().
                    w.scroll.target = (w.scroll.target
                        - delta / 120.0 * 100.0)
                        .clamp(0.0, w.scroll.max.max(0.0));
                }
                LRESULT(0)
            }
            WM_CHAR => {
                // Type-ahead: single letter cycles through items
                // starting with it (Fences behaviour).
                if w.edit.is_none() {
                    if let Some(ch) = char::from_u32(wparam.0 as u32) {
                        if ch.is_alphanumeric() {
                            let c = ch.to_ascii_lowercase();
                            let items = w.data.items.clone();
                            if !items.is_empty() {
                                let cur = w.selected.as_ref().and_then(|sel|
                                    items.iter().position(|p| p == sel));
                                let start = cur.map(|i| i + 1).unwrap_or(0);
                                let found = (0..items.len())
                                    .map(|k| (start + k) % items.len())
                                    .find(|&i| display_name(&items[i])
                                        .to_lowercase().starts_with(c));
                                if let Some(i) = found {
                                    w.selected = Some(items[i].clone());
                                    let l = w.layout();
                                    let row = (i / l.cols) as f32;
                                    w.scroll.max = (w.content_h(&l)
                                        - l.view.3).max(0.0);
                                    w.scroll.target = (row * l.cell_h)
                                        .clamp(0.0, w.scroll.max);
                                    w.draw();
                                }
                            }
                        }
                    }
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                if w.edit.is_none() && wparam.0 == 0x0D {
                    if let Some(p) = w.selected.clone() {
                        w.open_item(&p);
                    }
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                // EDIT child lost focus: commit.
                if hi(wparam.0 as isize) == 0x0200 {
                    w.end_edit(true);
                }
                LRESULT(0)
            }
            WM_DROPFILES => {
                let hdrop = HDROP(lparam.0 as *mut _);
                let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
                let mut files = Vec::new();
                for i in 0..count {
                    let len = DragQueryFileW(hdrop, i, None) as usize;
                    let mut buf = vec![0u16; len + 1];
                    DragQueryFileW(hdrop, i, Some(&mut buf));
                    files.push(PathBuf::from(
                        String::from_utf16_lossy(&buf[..len])));
                }
                DragFinish(hdrop);
                if !files.is_empty() {
                    let _ = w.tx.send(Event::Dropped { id: w.id(), files });
                }
                LRESULT(0)
            }
            WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP
            | WM_NCPOINTERDOWN | WM_NCPOINTERUPDATE
            | WM_NCPOINTERUP => {
                // Only touch/pen is handled here. A real mouse
                // also generates WM_POINTER* (PT_MOUSE); eating
                // those instead of DefWindowProc suppresses the
                // promoted mouse messages and the HTCAPTION
                // titlebar drag -- mouse scrolling and picket
                // dragging both died that way.
                if handle_pointer(w, hwnd, msg, wparam, lparam) {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_POINTERCAPTURECHANGED => {
                if let Some(t) = w.touch.take() {
                    if t.moved { w.scroll.fling(t.tracker.velocity()); }
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// Mouse messages promoted from touch/pen carry this
    /// signature in GetMessageExtraInfo; WM_POINTER already
    /// handled the gesture, so ignore the duplicate.
    unsafe fn promoted_mouse(w: &Wnd) -> bool {
        let touch_recent = w.touch.is_some() || w.touch_until
            .is_some_and(|until| Instant::now() < until);
        suppress_promoted_mouse(
            GetMessageExtraInfo().0 as u32, touch_recent)
    }

    /// WM_POINTER touch/pen: unified gesture with the mouse
    /// path — tap (within slop) selects / double-tap opens /
    /// title tap toggles rollup; vertical drag scrolls 1:1
    /// with rubber-band overscroll; release flings with
    /// Android-style inertia from a smoothed velocity.
    /// Returns true only for touch/pen. False (real mouse,
    /// unknown) means the caller must DefWindowProc the
    /// message so Windows promotes it to mouse input and
    /// runs the caption drag/resize loop.
    unsafe fn handle_pointer(w: &mut Wnd, hwnd: HWND, msg: u32,
                             wparam: WPARAM, lparam: LPARAM) -> bool {
        use windows::Win32::UI::Input::Pointer::GetPointerInfo;
        let id = (wparam.0 & 0xffff) as u32;
        let mut info = Default::default();
        if GetPointerInfo(id, &mut info).is_err() { return false; }
        if info.pointerType != PT_TOUCH && info.pointerType != PT_PEN {
            return false; // real mouse keeps the mouse path
        }
        // Promoted mouse duplicates may trail the gesture a
        // beat; suppress them only inside this window.
        w.touch_until = Some(Instant::now()
            + Duration::from_millis(600));
        let mut pt = POINT { x: lo(lparam.0), y: hi(lparam.0) };
        let _ = ScreenToClient(hwnd, &mut pt);
        let (x, y) = (pt.x, pt.y);
        let now = Instant::now();
        w.hover_enter();
        match msg {
            WM_POINTERDOWN | WM_NCPOINTERDOWN => {
                let _ = SetFocus(Some(hwnd));
                let mut tracker = VelocityTracker::default();
                tracker.add(0.0, y as f32);
                w.touch = Some(TouchState { id, x, y, last_y: y,
                    start_t: now, tracker, moved: false });
                if y >= TITLE_H as i32 {
                    if let Some(p) = w.item_at(x, y) {
                        w.selected = Some(p);
                        w.draw();
                    }
                }
            }
            WM_POINTERUPDATE | WM_NCPOINTERUPDATE => {
                if let Some(mut t) = w.touch.take() {
                    if t.id == id {
                        t.tracker.add(now.duration_since(t.start_t)
                            .as_secs_f32(), y as f32);
                        let (dx, dy) = ((x - t.x) as f32,
                                        (y - t.y) as f32);
                        if !t.moved && is_drag(dx, dy)
                            && scroll_gesture(dx, dy) {
                            t.moved = true;
                            if w.expanded {
                                w.scroll.drag_by(dy);
                                w.draw();
                            }
                        } else if t.moved && w.expanded {
                            w.scroll.drag_by((y - t.last_y) as f32);
                            w.draw();
                        }
                        t.last_y = y;
                    }
                    w.touch = Some(t);
                }
            }
            _ => { // up
                if let Some(mut t) = w.touch.take() {
                    if t.id != id { w.touch = Some(t); return true; }
                    t.tracker.add(now.duration_since(t.start_t)
                        .as_secs_f32(), y as f32);
                    if t.moved {
                        w.scroll.fling(t.tracker.velocity());
                    } else if y < TITLE_H as i32 {
                        if x >= 44
                            && x <= w.data.fence.w as i32 - 44 {
                            w.toggle_rollup_local();
                        }
                    } else if let Some(p) = w.item_at(x, y) {
                        let double = w.last_tap.is_some_and(|(at, lx, ly)|
                            now.duration_since(at)
                                < Duration::from_millis(400)
                            && (x - lx).abs() < 44
                            && (y - ly).abs() < 44);
                        w.selected = Some(p.clone());
                        if double {
                            w.open_item(&p);
                            w.last_tap = None;
                        } else {
                            w.last_tap = Some((now, x, y));
                            w.draw();
                        }
                    }
                }
            }
        }
        true
    }

    pub struct Manager {
        windows: HashMap<u64, HWND>,
        tx: Sender<Event>,
        rx: Receiver<Event>,
        class_registered: bool,
        last_pin: Instant,
        peeking: bool,
    }

    impl Manager {
        pub fn new() -> Self {
            let (tx, rx) = channel();
            Self { windows: HashMap::new(), tx, rx,
                   class_registered: false,
                   last_pin: Instant::now() - Duration::from_secs(60),
                   peeking: false }
        }
        pub fn drain(&mut self) -> Vec<Event> {
            self.rx.try_iter().collect()
        }
        pub fn shutdown(&mut self) {
            for (_, hwnd) in self.windows.drain() {
                unsafe { let _ = DestroyWindow(hwnd); }
            }
        }
        fn register_class(&mut self) {
            if self.class_registered { return; }
            self.class_registered = true;
            unsafe {
                let class = wide("PicketNative");
                let wc = WNDCLASSW {
                    style: CS_DBLCLKS,
                    lpfnWndProc: Some(wnd_proc),
                    lpszClassName: PCWSTR(class.as_ptr()),
                    hCursor: LoadCursorW(None, IDC_ARROW)
                        .unwrap_or_default(),
                    ..Default::default()
                };
                RegisterClassW(&wc);
            }
        }
        pub fn sync(&mut self, data: Vec<PicketData>, style: Style,
                    visible: bool, peeking: bool) {
            self.register_class();
            let areas = crate::win::work_areas();
            let others_all: Vec<(u64, f32, f32, f32, f32)> = data.iter()
                .map(|d| (d.fence.id, d.fence.x, d.fence.y, d.fence.w,
                          if d.fence.rolled_up { ROLLED_H }
                          else { d.fence.h }))
                .collect();
            let ids: Vec<u64> = data.iter().map(|d| d.fence.id).collect();
            // Destroy removed pickets.
            let stale: Vec<u64> = self.windows.keys().copied()
                .filter(|id| !ids.contains(id)).collect();
            for id in stale {
                if let Some(hwnd) = self.windows.remove(&id) {
                    unsafe { let _ = DestroyWindow(hwnd); }
                }
            }
            let pin_due = self.last_pin.elapsed() > Duration::from_secs(30)
                || peeking != self.peeking;
            if pin_due {
                self.last_pin = Instant::now();
                self.peeking = peeking;
            }
            for mut d in data {
                // Never leave a picket lost off-screen (dragged
                // past the far monitor, display removed, ...).
                let vis_h = if d.fence.rolled_up && style.rollup_enabled {
                    ROLLED_H } else { d.fence.h };
                let (rx, ry) = recover_position(d.fence.x, d.fence.y,
                    d.fence.w, vis_h, &areas);
                if (rx - d.fence.x).abs() > 0.5
                    || (ry - d.fence.y).abs() > 0.5 {
                    d.fence.x = rx; d.fence.y = ry;
                    let _ = self.tx.send(Event::Geometry {
                        id: d.fence.id, x: rx, y: ry,
                        w: d.fence.w, h: d.fence.h });
                }
                let id = d.fence.id;
                let hwnd = match self.windows.get(&id) {
                    Some(h) => *h,
                    None => match self.create(&d, &style) {
                        Some(h) => { self.windows.insert(id, h); h }
                        None => continue,
                    },
                };
                unsafe {
                    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA)
                        as *mut Wnd;
                    if ptr.is_null() { continue; }
                    let w = &mut *ptr;
                    let changed = w.style != style
                        || w.data.items != d.items
                        || w.data.fence.title != d.fence.title
                        || w.data.fence.tabs.len() != d.fence.tabs.len()
                        || w.data.fence.active_tab != d.fence.active_tab
                        || w.data.fence.list_view != d.fence.list_view
                        || w.data.fence.sort != d.fence.sort
                        || w.data.fence.icon_size != d.fence.icon_size
                        || w.data.fence.opacity != d.fence.opacity
                        || w.data.fence.tint != d.fence.tint
                        || w.data.fence.locked != d.fence.locked
                        || w.data.portal_dir != d.portal_dir
                        || (w.edit.is_none() && w.data.filter != d.filter);
                    let editing = w.edit.is_some();
                    let filter = w.data.filter.clone();
                    w.data = d;
                    if editing { w.data.filter = filter; }
                    w.style = style.clone();
                    w.areas = areas.clone();
                    w.others = others_all.iter().copied()
                        .filter(|o| o.0 != id).collect();
                    // Expanded state follows rollup unless the
                    // pointer is hovering a rolled picket.
                    if !w.data.fence.rolled_up || !style.rollup_enabled {
                        w.expanded = true;
                    } else if !w.hover && !w.dragging && !w.resizing {
                        w.expanded = false;
                    }
                    if visible {
                        if !IsWindowVisible(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                            w.draw();
                        }
                        // Geometry sync only when the OS is not
                        // dragging/resizing this window: the app
                        // never fights a live drag (the wobble).
                        if !w.dragging && !w.resizing {
                            let mut rc = RECT::default();
                            let _ = GetWindowRect(hwnd, &mut rc);
                            let want_h = w.target_h();
                            if (rc.left as f32 - w.data.fence.x).abs() > 1.0
                                || (rc.top as f32 - w.data.fence.y).abs() > 1.0
                                || ((rc.right - rc.left) as f32
                                    - w.data.fence.w).abs() > 1.0 {
                                let _ = SetWindowPos(hwnd, None,
                                    w.data.fence.x.round() as i32,
                                    w.data.fence.y.round() as i32,
                                    w.data.fence.w.round() as i32,
                                    w.anim_h.round() as i32,
                                    SWP_NOACTIVATE | SWP_NOZORDER);
                                w.draw();
                            } else if (w.anim_h - want_h).abs() <= 0.5
                                && ((rc.bottom - rc.top) as f32 - want_h)
                                    .abs() > 1.0 {
                                w.set_height(want_h);
                                w.draw();
                            }
                        }
                        if pin_due && !w.dragging && !w.resizing {
                            let z = if peeking { HWND_TOPMOST }
                                    else { HWND_BOTTOM };
                            let _ = SetWindowPos(hwnd, Some(z), 0, 0, 0, 0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                        }
                        if changed { w.draw(); }
                    } else if IsWindowVisible(hwnd).as_bool() {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
            }
        }
        fn create(&mut self, d: &PicketData, style: &Style) -> Option<HWND> {
            unsafe {
                let class = wide("PicketNative");
                let title = wide(&format!("Picket picket {}", d.fence.id));
                let expanded = !d.fence.rolled_up || !style.rollup_enabled;
                let h = if expanded { d.fence.h } else { ROLLED_H };
                let hwnd = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                    PCWSTR(class.as_ptr()), PCWSTR(title.as_ptr()),
                    WS_POPUP,
                    d.fence.x.round() as i32, d.fence.y.round() as i32,
                    d.fence.w.round() as i32, h.round() as i32,
                    None, None, None, None).ok()?;
                if hwnd.is_invalid() { return None; }
                let wnd = Box::new(Wnd {
                    hwnd,
                    data: d.clone(),
                    style: style.clone(),
                    tx: self.tx.clone(),
                    scroll: SmoothScroll::default(),
                    selected: None,
                    hover: false,
                    hover_seen: Instant::now(),
                    expanded,
                    anim_h: h,
                    dragging: false,
                    resizing: false,
                    snap_sides: 0,
                    flash_until: None,
                    areas: crate::win::work_areas(),
                    others: Vec::new(),
                    icons: HashMap::new(),
                    masks: HashMap::new(),
                    down: None,
                    last_tick: Instant::now(),
                    edit: None,
                    touch: None,
                    touch_until: None,
                    last_tap: None,
                    dib_dc: HDC::default(),
                    dib: HBITMAP::default(),
                    dib_bits: std::ptr::null_mut(),
                    dib_size: (0, 0),
                });
                SetWindowLongPtrW(hwnd, GWLP_USERDATA,
                                  Box::into_raw(wnd) as isize);
                DragAcceptFiles(hwnd, true);
                // 6 ms tick: scroll/height/flash animation paced
                // by DwmFlush while moving, idle ticks are cheap
                // no-ops (no redraw unless something changed).
                SetTimer(Some(hwnd), TIMER_ID, 6, None);
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Wnd;
                (*ptr).draw();
                Some(hwnd)
            }
        }
    }
}
