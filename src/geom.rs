//! Picket geometry: snap, monitor-boundary resistance,
//! clamping, overlap, recovery. Pure and tested; the
//! Flutter runner mirrors the live-drag parts in C++,
//! the host applies these on release/startup.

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

/// Loose Recycle Bin grid: 16 logical px steps scaled by the
/// monitor DPI (16/24/28/32 physical at 100/150/175/200%).
/// Fine enough not to fight a drag, coarse enough that the
/// bin always lands in visible order. The grid is anchored
/// at the default bottom-left corner (14px from the left
/// edge, 16px above the bottom, as in my screenshots), so
/// the default spot is exactly on-grid at any DPI and rows
/// stack upward from the taskbar instead of drifting.
pub const BIN_GRID_LOGICAL: f32 = 16.0;
pub const BIN_MARGIN_X: f32 = 14.0;
pub const BIN_MARGIN_Y: f32 = 16.0;

/// Snap the bin's top-left to the grid of the work area
/// containing/nearest its centre, staying fully inside that
/// area: at the far edges the snap steps inward to the last
/// grid line that still fits, never past the edge. A work
/// area too small for the grid falls back to plain clamping.
/// Already-on-grid positions pass through untouched.
pub fn snap_bin_to_grid(x: f32, y: f32, w: f32, h: f32,
                        areas: &[(f32, f32, f32, f32)], dpi: f32)
    -> (f32, f32) {
    if areas.is_empty() || w <= 0.0 || h <= 0.0 { return (x, y); }
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let mut best: Option<((f32, f32, f32, f32), f32)> = None;
    for a in areas {
        let dx = (a.0 - cx).max(cx - (a.0 + a.2)).max(0.0);
        let dy = (a.1 - cy).max(cy - (a.1 + a.3)).max(0.0);
        let d = dx * dx + dy * dy;
        if best.is_none_or(|(_, bd)| d < bd) { best = Some((*a, d)); }
    }
    let (ax, ay, aw, ah) = best.unwrap().0;
    let step = BIN_GRID_LOGICAL * dpi.max(0.25);
    // Columns run right from the default left margin; the
    // last usable column is the largest grid x that fits.
    let col0 = ax + BIN_MARGIN_X;
    let max_x = ax + aw - w;
    let sx = if max_x < col0 {
        max_x.max(ax)
    } else {
        let k = ((x - col0) / step).round()
            .clamp(0.0, ((max_x - col0) / step).floor());
        col0 + k * step
    };
    // Rows run up from the default bottom row; the topmost
    // usable row is the smallest grid y still inside.
    let row0 = ay + ah - BIN_MARGIN_Y - h;
    let min_y = ay;
    let sy = if row0 < min_y {
        min_y
    } else {
        let k = ((row0 - y) / step).round()
            .clamp(0.0, ((row0 - min_y) / step).floor());
        row0 - k * step
    };
    (sx, sy)
}

/// Loose Recycle Bin default placement: bottom-left of the
/// primary work area, sized 84x104 logical px scaled by the
/// monitor DPI, on the grid and clamped fully inside the
/// work area. Anchoring y at work-bottom minus a fixed 120
/// put the 208px-tall window at 200% DPI 88px past the
/// taskbar. Returns (x, y, w, h, clamped).
pub fn bin_placement(work: (f32, f32, f32, f32), dpi: f32)
    -> (f32, f32, f32, f32, bool) {
    let (ax, ay, _aw, ah) = work;
    let (w, h) = (84.0 * dpi, 104.0 * dpi);
    let want = (ax + BIN_MARGIN_X, ay + ah - BIN_MARGIN_Y - h);
    let (x, y) = snap_bin_to_grid(want.0, want.1, w, h, &[work], dpi);
    (x, y, w, h, (x, y) != want)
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

/// Push a rect out of any overlap with `others`, staying fully
/// on a work area. Candidate placements flush against each
/// neighbour (and the original spot) are tried nearest-first;
/// a plain smallest-penetration push can clamp straight back
/// into overlap when a row of pickets is wider than the screen,
/// which is how expanded pickets ended up overlapping.
pub fn resolve_overlap(x: f32, y: f32, w: f32, h: f32,
                       areas: &[(f32, f32, f32, f32)],
                       others: &[(f32, f32, f32, f32)]) -> (f32, f32) {
    let overlaps = |px: f32, py: f32| others.iter().any(|(ox, oy, ow, oh)| {
        px < ox + ow && *ox < px + w && py < oy + oh && *oy < py + h
    });
    let on_screen = |px: f32, py: f32| areas.is_empty() || areas.iter().any(
        |(ax, ay, aw, ah)| px >= *ax && py >= *ay
            && px + w <= ax + aw && py + h <= ay + ah);
    if !overlaps(x, y) && on_screen(x, y) { return (x, y); }
    let mut cands: Vec<(f32, f32)> = vec![(x, y)];
    for (ox, oy, ow, oh) in others {
        cands.extend([
            (ox + ow, y), (ox - w, y), (x, oy + oh), (x, oy - h),
            (ox + ow, *oy), (ox - w, *oy), (*ox, oy + oh), (*ox, oy - h),
            (ox + ow - w, oy + oh), (ox + ow - w, oy - h),
            (ox + ow, oy + oh - h), (ox - w, oy + oh - h),
        ]);
    }
    for (ax, ay, aw, ah) in areas {
        cands.extend([(*ax, y), (ax + aw - w, y), (x, *ay), (x, ay + ah - h),
                      (*ax, *ay), (ax + aw - w, *ay),
                      (*ax, ay + ah - h), (ax + aw - w, ay + ah - h)]);
    }
    // Cross product of edge-aligned x and y positions: a free spot
    // may need one neighbour's right edge and another's bottom.
    let xs: Vec<f32> = cands.iter().map(|c| c.0).collect();
    let ys: Vec<f32> = cands.iter().map(|c| c.1).collect();
    for px in &xs { for py in &ys { cands.push((*px, *py)); } }
    // Also each candidate clamped on-screen.
    let clamped: Vec<(f32, f32)> = cands.iter()
        .map(|(px, py)| clamp_to_work_areas(*px, *py, w, h, areas)).collect();
    cands.extend(clamped);
    cands.sort_by(|a, b| {
        let da = (a.0 - x).powi(2) + (a.1 - y).powi(2);
        let db = (b.0 - x).powi(2) + (b.1 - y).powi(2);
        da.partial_cmp(&db).unwrap()
    });
    for (px, py) in &cands {
        if !overlaps(*px, *py) && on_screen(*px, *py) {
            return (*px, *py);
        }
    }
    // No free spot at this size: least-overlap candidate on-screen.
    let mut best = clamp_to_work_areas(x, y, w, h, areas);
    let mut best_area = f32::MAX;
    for (px, py) in &cands {
        if !on_screen(*px, *py) { continue; }
        let area: f32 = others.iter().map(|(ox, oy, ow, oh)| {
            ((px + w).min(ox + ow) - px.max(*ox)).max(0.0)
                * ((py + h).min(oy + oh) - py.max(*oy)).max(0.0)
        }).sum();
        if area < best_area { best_area = area; best = (*px, *py); }
    }
    best
}

/// Like resolve_overlap, but if the rect cannot fit anywhere at
/// full size (row of expanded pickets wider than the screen),
/// shrink width/height to the free strip beside/below neighbours
/// instead of overlapping. Minimums match the runner's.
pub fn resolve_overlap_fit(x: f32, y: f32, w: f32, h: f32,
                           areas: &[(f32, f32, f32, f32)],
                           others: &[(f32, f32, f32, f32)])
    -> (f32, f32, f32, f32) {
    let overlaps = |px: f32, py: f32, pw: f32, ph: f32|
        others.iter().any(|(ox, oy, ow, oh)| {
            px < ox + ow && *ox < px + pw && py < oy + oh && *oy < py + ph
        });
    let (nx, ny) = resolve_overlap(x, y, w, h, areas, others);
    if !overlaps(nx, ny, w, h) { return (nx, ny, w, h); }
    let mut sizes: Vec<(f32, f32)> = Vec::new();
    for (ax, ay, aw, ah) in areas {
        for (ox, oy, ow, oh) in others {
            sizes.push((w, (ay + ah - (oy + oh)).max(0.0)));
            sizes.push(((ax + aw - (ox + ow)).max(0.0), h));
            sizes.push(((ax + aw - (ox + ow)).max(0.0),
                        (ay + ah - (oy + oh)).max(0.0)));
        }
        sizes.push((aw.min(w), ah.min(h)));
    }
    sizes.retain(|(sw, sh)| *sw >= 220.0 && *sh >= 240.0);
    sizes.sort_by(|a, b| (b.0 * b.1).partial_cmp(&(a.0 * a.1)).unwrap());
    for (sw, sh) in sizes {
        let (px, py) = resolve_overlap(x, y, sw, sh, areas, others);
        if !overlaps(px, py, sw, sh) { return (px, py, sw, sh); }
    }
    (nx, ny, w, h)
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
    fn rolled_neighbours_do_not_push_down() {
        // Parsec 200% case: Programs/Files rolled across the top
        // (68px titlebars), Folders dropped at the top-right
        // corner. With visible heights it stays at y=0; reserving
        // expanded heights (857) seated it at y=857 instead.
        let areas = [(0.0, 0.0, 2560.0, 1344.0)];
        let others = [(0.0, 0.0, 1024.0, 68.0), (1024.0, 0.0, 768.0, 68.0)];
        let (x, y, w, h) =
            resolve_overlap_fit(1792.0, 0.0, 768.0, 68.0, &areas, &others);
        assert_eq!((x, y, w, h), (1792.0, 0.0, 768.0, 68.0));
        // Expanded neighbours still block: no overlap, ever.
        let others = [(0.0, 0.0, 1024.0, 857.0), (1024.0, 0.0, 900.0, 857.0)];
        let (x, y, w, h) =
            resolve_overlap_fit(1792.0, 0.0, 768.0, 68.0, &areas, &others);
        assert!(y >= 857.0 || x + w <= 1024.0, "seated {x},{y} {w}x{h}");
    }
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
        // Row wider than the screen: expanded pickets side by side
        // must not overlap; the third goes below instead of clamping
        // back over its neighbour.
        let row = [(0.0, 0.0, 1100.0, 900.0), (1100.0, 0.0, 1100.0, 900.0)];
        let (x, y, w, h) =
            resolve_overlap_fit(2000.0, 0.0, 900.0, 600.0, &areas, &row);
        for (ox, oy, ow, oh) in row {
            assert!(x + w <= ox || ox + ow <= x
                    || y + h <= oy || oy + oh <= y,
                    "still overlapping: {x},{y} {w}x{h}");
        }
        assert!(x >= 0.0 && y >= 0.0 && x + w <= 2560.0
                && y + h <= 1392.0);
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
    fn bin_placement_inside_work_area_at_any_dpi() {
        // Server: 2560x1440 at 200%, taskbar leaves 1392.
        let work = (0.0, 0.0, 2560.0, 1392.0);
        let (x, y, w, h, clamped) = bin_placement(work, 2.0);
        assert_eq!((x, w, h, clamped), (14.0, 168.0, 208.0, false));
        assert_eq!(y, 1392.0 - 16.0 - 208.0);
        assert!(y + h <= 1392.0, "bin bottom {y}+{h} past work area");
        for dpi in [1.0, 1.5, 1.75, 2.0] {
            let (x, y, w, h, _) = bin_placement(work, dpi);
            assert!(x >= 0.0 && y >= 0.0
                    && x + w <= 2560.0 && y + h <= 1392.0,
                    "dpi {dpi}: {x},{y} {w}x{h}");
        }
        // Tiny work area: clamp wins over the margins.
        let (x, y, w, h, clamped) =
            bin_placement((0.0, 0.0, 150.0, 180.0), 2.0);
        assert!(clamped && x == 0.0 && y == 0.0 && w == 168.0 && h == 208.0);
        // Every edge: a bin dragged/resized past any side is
        // pulled minimally back inside (168x208 at 200%).
        let areas = [work];
        assert_eq!(clamp_to_work_areas(14.0, 1392.0 - 120.0, 168.0, 208.0, &areas),
                   (14.0, 1392.0 - 208.0)); // old bottom anchor
        assert_eq!(clamp_to_work_areas(2500.0, 100.0, 168.0, 208.0, &areas),
                   (2560.0 - 168.0, 100.0));
        assert_eq!(clamp_to_work_areas(-50.0, -20.0, 168.0, 208.0, &areas),
                   (0.0, 0.0));
        assert_eq!(clamp_to_work_areas(100.0, 100.0, 168.0, 208.0, &areas),
                   (100.0, 100.0)); // already inside: untouched
    }

    #[test]
    fn bin_snaps_to_bottom_left_grid_at_any_dpi() {
        // Server work area; default bottom-left is on-grid.
        let work = (0.0, 0.0, 2560.0, 1392.0);
        for dpi in [1.0, 1.5, 1.75, 2.0] {
            let (x, y, w, h, clamped) = bin_placement(work, dpi);
            assert!(!clamped, "dpi {dpi}: default moved");
            assert_eq!((x, y), (14.0, 1392.0 - 16.0 - h));
            // Default is a fixed point of the snap.
            assert_eq!(snap_bin_to_grid(x, y, w, h, &[work], dpi), (x, y));
            // A few px off-grid settles back to the same cell.
            let step = BIN_GRID_LOGICAL * dpi;
            assert_eq!(
                snap_bin_to_grid(x + step * 0.4, y - step * 0.4,
                                 w, h, &[work], dpi),
                (x, y), "dpi {dpi}");
            // One cell right/up lands exactly one step over.
            assert_eq!(
                snap_bin_to_grid(x + step * 1.4, y - step * 1.4,
                                 w, h, &[work], dpi),
                (x + step, y - step), "dpi {dpi}");
        }
        // Edges at 200% (step 32, bin 168x208): dragged past
        // any side, the bin stays inside on the last grid
        // line that fits -- right column 14+74*32=2382
        // (next would end past 2560), top row 1168-36*32=16.
        let areas = [work];
        assert_eq!(snap_bin_to_grid(2500.0, 100.0, 168.0, 208.0, &areas, 2.0),
                   (2382.0, 1168.0 - 33.0 * 32.0));
        assert_eq!(snap_bin_to_grid(-50.0, -20.0, 168.0, 208.0, &areas, 2.0),
                   (14.0, 16.0));
        assert_eq!(snap_bin_to_grid(100.0, 1300.0, 168.0, 208.0, &areas, 2.0),
                   (14.0 + 3.0 * 32.0, 1168.0));
        // Already on-grid: untouched.
        assert_eq!(snap_bin_to_grid(110.0, 112.0, 168.0, 208.0, &areas, 2.0),
                   (110.0, 112.0));
        // Nearest monitor's grid wins (portrait on the right,
        // anchored at its own bottom-left).
        let two = [work, (2560.0, 0.0, 1440.0, 2512.0)];
        assert_eq!(snap_bin_to_grid(3900.0, 2400.0, 168.0, 208.0, &two, 2.0),
                   (2560.0 + 14.0 + 39.0 * 32.0, 2512.0 - 16.0 - 208.0));
        // No work areas: pass through.
        assert_eq!(snap_bin_to_grid(33.0, 44.0, 168.0, 208.0, &[], 2.0),
                   (33.0, 44.0));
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
