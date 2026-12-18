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
}

impl SmoothScroll {
    /// One wheel notch (120 units in Win32 terms, egui gives points).
    /// `delta` is egui's smooth_scroll_delta.y in points.
    pub fn wheel(&mut self, delta: f32) {
        // egui already scales by line height; boost a touch so one
        // notch travels ~3 rows, like Explorer.
        self.target = (self.target - delta * 2.2).clamp(0.0, self.max.max(0.0));
    }

    /// Advance one frame. `dt` seconds since last frame.
    /// Returns true while still animating (caller requests repaint).
    pub fn tick(&mut self, dt: f32) -> bool {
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
