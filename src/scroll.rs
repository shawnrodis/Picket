//! Smooth scrolling: the whole point of this app.
//!
//! Wheel input moves a *target* offset; the displayed offset chases it
//! with frame-rate-independent exponential smoothing, so motion is
//! identical at 60 Hz and 165 Hz and lands pixel-perfect with no
//! steps. While the offset is still moving we request a repaint every
//! frame, letting wgpu vsync pace us at the monitor's refresh rate.

#[derive(Clone, Debug, Default)]
pub struct SmoothScroll {
    pub offset: f32,   // displayed, px
    pub target: f32,   // where wheel input wants to be, px
    pub max: f32,      // max scrollable px
    pub velocity: f32, // fling inertia, px/s (touch/mouse drag)
}

/// Least-squares velocity over the last ~100 ms of drag samples,
/// like Android's VelocityTracker: a single noisy last move
/// (common over Moonlight/Parsec) can't launch a wild fling.
#[derive(Clone, Debug, Default)]
pub struct VelocityTracker {
    samples: Vec<(f32, f32)>, // (seconds, y px)
}
impl VelocityTracker {
    pub fn clear(&mut self) { self.samples.clear(); }
    pub fn add(&mut self, t: f32, y: f32) {
        self.samples.retain(|(st, _)| t - st <= 0.1);
        self.samples.push((t, y));
        if self.samples.len() > 20 { self.samples.remove(0); }
    }
    /// Finger velocity px/s; 0 if too few/stale samples.
    pub fn velocity(&self) -> f32 {
        let n = self.samples.len();
        if n < 2 { return 0.0; }
        let (mt, my) = self.samples.iter()
            .fold((0.0, 0.0), |(a, b), (t, y)| (a + t, b + y));
        let (mt, my) = (mt / n as f32, my / n as f32);
        let (mut num, mut den) = (0.0, 0.0);
        for (t, y) in &self.samples {
            num += (t - mt) * (y - my);
            den += (t - mt) * (t - mt);
        }
        if den < 1e-6 { 0.0 } else { (num / den).clamp(-6000.0, 6000.0) }
    }
}

/// Tap vs drag: Android touch slop ~8dp; a bit larger here so
/// streamed mouse-as-touch jitter still reads as a tap.
pub const TOUCH_SLOP: f32 = 12.0;
/// Real mouse is precise: keep the pre-touch 6 px threshold so
/// mouse drag/scroll starts immediately, not after touch slop.
pub const MOUSE_SLOP: f32 = 6.0;
pub fn is_drag(dx: f32, dy: f32) -> bool {
    is_drag_slop(dx, dy, TOUCH_SLOP)
}
pub fn is_drag_slop(dx: f32, dy: f32, slop: f32) -> bool {
    dx * dx + dy * dy > slop * slop
}
/// Mouse messages promoted from touch/pen carry this signature
/// in GetMessageExtraInfo. Suppress a promoted duplicate ONLY
/// while a touch/pen gesture is active or just ended: a real
/// mouse (including Parsec/Moonlight-injected input, whose
/// extra-info can look odd) must never be eaten when no touch
/// gesture is in flight.
pub fn suppress_promoted_mouse(extra: u32, touch_recent: bool) -> bool {
    touch_recent && (extra & 0xFFFF_FF00) == 0xFF51_5700
}
/// Vertical-dominant drag scrolls (app-drawer style) even when
/// it starts on an icon; horizontal drags move the icon.
pub fn scroll_gesture(dx: f32, dy: f32) -> bool {
    dy.abs() >= dx.abs()
}

impl SmoothScroll {
    /// One wheel notch (120 units in Win32 terms, egui gives points).
    /// `delta` is egui's smooth_scroll_delta.y in points.
    pub fn wheel(&mut self, delta: f32) {
        self.velocity = 0.0;
        // egui already scales by line height; boost a touch so one
        // notch travels ~3 rows, like Explorer.
        self.target = (self.target - delta * 2.2).clamp(0.0, self.max.max(0.0));
    }

    /// Advance one frame. `dt` seconds since last frame.
    /// Returns true while still animating (caller requests repaint).
    /// Direct drag: content follows the finger 1:1, with
    /// rubber-band resistance past either end.
    pub fn drag_by(&mut self, dy: f32) {
        self.velocity = 0.0;
        let raw = self.offset - dy;
        let max = self.max.max(0.0);
        self.offset = if raw < 0.0 { raw * 0.35 }
            else if raw > max { max + (raw - max) * 0.35 }
            else { raw };
        self.target = self.offset;
    }
    /// Release with finger velocity (px/s, + = finger moving
    /// down). Below the fling threshold it just settles back
    /// from any overscroll.
    pub fn fling(&mut self, finger_vel: f32) {
        self.velocity = if finger_vel.abs() > 60.0 {
            -finger_vel
        } else { 0.0 };
        self.target = self.offset.clamp(0.0, self.max.max(0.0));
    }
    pub fn tick(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0001, 0.05);
        if self.velocity.abs() > 1.0 {
            // Android-style inertia: exponential friction
            // (~0.9 s to shed most speed), hard stop at edges.
            self.offset += self.velocity * dt;
            self.velocity *= (-dt / 0.32).exp();
            let max = self.max.max(0.0);
            if self.offset <= 0.0 || self.offset >= max {
                self.offset = self.offset.clamp(0.0, max);
                self.velocity = 0.0;
            }
            if self.velocity.abs() <= 12.0 { self.velocity = 0.0; }
            self.target = self.offset;
            return self.velocity != 0.0;
        }
        self.target = self.target.clamp(0.0, self.max.max(0.0));
        let diff = self.target - self.offset;
        if diff.abs() < 0.05 {
            self.offset = self.target;
            return false;
        }
        // Time constant ~55 ms: fast response, soft landing.
        // exp(-dt/tau) makes it frame-rate independent.
        let k = 1.0 - (-dt.max(0.0001) / 0.055).exp();
        self.offset += diff * k;
        true
    }

    pub fn jump_to(&mut self, v: f32) {
        self.velocity = 0.0;
        self.offset = v.clamp(0.0, self.max.max(0.0));
        self.target = self.offset;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_rate_independent() {
        // Same simulated second at 60 Hz and 165 Hz lands in the
        // same place.
        let run = |hz: f32| {
            let mut s = SmoothScroll { max: 5000.0, ..Default::default() };
            s.wheel(-100.0);
            for _ in 0..(hz as usize) { s.tick(1.0 / hz); }
            s.offset
        };
        assert!((run(60.0) - run(165.0)).abs() < 1.0);
    }
    #[test]
    fn fling_inertia_and_edge_stop() {
        let mut s = SmoothScroll { max: 5000.0, ..Default::default() };
        s.fling(-2000.0); // finger flicked up: content flies down
        let mut prev = 0.0;
        for _ in 0..600 {
            let moving = s.tick(1.0 / 165.0);
            assert!(s.offset >= prev - 0.01);
            prev = s.offset;
            if !moving { break; }
        }
        assert!(s.offset > 400.0 && s.offset < 900.0, "{}", s.offset);
        // Hard edge stop, no overshoot past max.
        s.jump_to(4990.0);
        s.fling(-6000.0);
        for _ in 0..600 { s.tick(1.0 / 165.0); }
        assert_eq!(s.offset, 5000.0);
        // Slow release: no fling, overscroll settles back.
        s.drag_by(100.0); // pull past top
        assert!(s.offset < 5000.0);
        s.jump_to(0.0);
        s.drag_by(100.0);
        assert!(s.offset < 0.0 && s.offset > -40.0);
        s.fling(10.0);
        for _ in 0..600 { if !s.tick(1.0 / 165.0) { break; } }
        assert_eq!(s.offset, 0.0);
    }
    #[test]
    fn velocity_tracker_smooths_jitter() {
        let mut v = VelocityTracker::default();
        // Steady -1000 px/s with one jittered sample.
        for i in 0..10 {
            let t = i as f32 * 0.01;
            v.add(t, -1000.0 * t + if i == 5 { 6.0 } else { 0.0 });
        }
        assert!((v.velocity() + 1000.0).abs() < 120.0, "{}", v.velocity());
        assert!(is_drag(0.0, 13.0) && !is_drag(5.0, 5.0));
        // Mouse slop is tighter than touch slop.
        assert!(is_drag_slop(0.0, 7.0, MOUSE_SLOP));
        assert!(!is_drag_slop(0.0, 7.0, TOUCH_SLOP));
        // Promoted-mouse suppression needs a live touch gesture;
        // real mouse input is never suppressed on signature alone.
        assert!(suppress_promoted_mouse(0xFF51_5701, true));
        assert!(!suppress_promoted_mouse(0xFF51_5701, false));
        assert!(!suppress_promoted_mouse(0, true));
        assert!(scroll_gesture(3.0, 20.0) && !scroll_gesture(20.0, 3.0));
    }
    #[test]
    fn clamps_and_settles() {
        let mut s = SmoothScroll { max: 300.0, ..Default::default() };
        s.wheel(-10_000.0);
        assert_eq!(s.target, 300.0);
        let mut animating = true;
        for _ in 0..600 { animating = s.tick(1.0 / 165.0); }
        assert!(!animating);
        assert_eq!(s.offset, 300.0);
    }
}
