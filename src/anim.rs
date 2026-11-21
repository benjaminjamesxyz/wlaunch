//! Launcher animation: open fade/slide, close fade, gliding selection.
//!
//! Pure state math — no Wayland types. The caller advances it on a ~8 ms
//! timer tick and renders whatever values fall out.

use std::time::{Duration, Instant};

pub const OPEN: Duration = Duration::from_millis(150);
pub const CLOSE: Duration = Duration::from_millis(110);
/// px the window slides down from on open.
pub const SLIDE: f32 = 14.0;
/// Fraction of the remaining selection distance per tick.
const HIGHLIGHT_LERP: f32 = 0.38;
/// px below which the highlight snaps.
const HIGHLIGHT_SNAP: f32 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    Opening { start: Instant },
    Open,
    Closing { start: Instant, from: f32 },
}

pub struct Animation {
    pub phase: Phase,
    /// Current window alpha, 0..=1.
    pub alpha: f32,
    /// Current upward slide offset in px, SLIDE..=0.
    pub offset: f32,
    /// Animated y of the selection highlight.
    pub highlight_y: f32,
    last_page: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    /// Phase animation still running (open/close).
    Fading,
    /// Fade finished; highlight may still be settling.
    Settling,
    /// Nothing left to animate.
    Done,
}

impl Animation {
    /// Start opening from the top, `initial_y` = first selected row's y.
    pub fn new(now: Instant, initial_y: f32) -> Self {
        Self {
            phase: Phase::Opening { start: now },
            alpha: 0.0,
            offset: SLIDE,
            highlight_y: initial_y,
            last_page: usize::MAX, // force a snap on the first settle
        }
    }

    /// Advance the fade; call once per tick.
    pub fn advance(&mut self, now: Instant) -> Step {
        match self.phase {
            Phase::Opening { start } => {
                let t = ease_out(now.duration_since(start).as_secs_f32() / OPEN.as_secs_f32());
                self.alpha = t;
                self.offset = SLIDE * (1.0 - t);
                if t >= 1.0 {
                    self.phase = Phase::Open;
                    Step::Settling
                } else {
                    Step::Fading
                }
            }
            Phase::Closing { start, from } => {
                let t = ease_out(now.duration_since(start).as_secs_f32() / CLOSE.as_secs_f32());
                self.alpha = from * (1.0 - t);
                if t >= 1.0 {
                    Step::Done
                } else {
                    Step::Fading
                }
            }
            Phase::Open => Step::Settling,
        }
    }

    /// Begin the close fade; input arriving mid-open fades from the current
    /// alpha. Repeat calls are no-ops.
    pub fn start_close(&mut self, now: Instant) {
        if !matches!(self.phase, Phase::Closing { .. }) {
            let from = self.alpha;
            self.phase = Phase::Closing { start: now, from };
        }
    }

    pub fn is_closing(&self) -> bool {
        matches!(self.phase, Phase::Closing { .. })
    }

    /// Lerp the highlight toward the selected row. Page changes snap.
    /// Returns true while the highlight is still visibly moving.
    pub fn settle_highlight(&mut self, row_y: f32, page: usize) -> bool {
        if page != self.last_page {
            self.last_page = page;
            self.highlight_y = row_y;
            return false;
        }
        let diff = row_y - self.highlight_y;
        if diff.abs() < HIGHLIGHT_SNAP {
            self.highlight_y = row_y;
            return false;
        }
        self.highlight_y += diff * HIGHLIGHT_LERP;
        true
    }
}

fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_completes_to_full_alpha_no_offset() {
        let t0 = Instant::now();
        let mut anim = Animation::new(t0, 0.0);
        assert_eq!(anim.alpha, 0.0);
        let step = anim.advance(t0 + OPEN + Duration::from_millis(50));
        assert_eq!(anim.phase, Phase::Open);
        assert_eq!(anim.alpha, 1.0);
        assert_eq!(anim.offset, 0.0);
        assert_eq!(step, Step::Settling);
    }

    #[test]
    fn close_from_mid_open_fades_to_zero() {
        let t0 = Instant::now();
        let mut anim = Animation::new(t0, 0.0);
        anim.advance(t0 + OPEN / 2); // alpha somewhere in (0, 1)
        let mid_alpha = anim.alpha;
        assert!(mid_alpha > 0.0 && mid_alpha < 1.0);
        anim.start_close(t0 + OPEN / 2);
        assert!(anim.is_closing());
        anim.start_close(t0 + OPEN / 2 + Duration::from_millis(1)); // no-op re-entry
        let step = anim.advance(t0 + OPEN / 2 + CLOSE + Duration::from_millis(50));
        assert_eq!(step, Step::Done);
        assert_eq!(anim.alpha, 0.0);
    }

    #[test]
    fn highlight_glides_then_snaps_and_page_change_snaps_instantly() {
        let t0 = Instant::now();
        let mut anim = Animation::new(t0, 0.0);
        anim.settle_highlight(34.0, 0);
        assert!(anim.settle_highlight(68.0, 0), "should still be gliding");
        assert!(anim.highlight_y > 34.0 && anim.highlight_y < 68.0);
        // converge
        for _ in 0..50 {
            if !anim.settle_highlight(68.0, 0) {
                break;
            }
        }
        assert_eq!(anim.highlight_y, 68.0);
        // page change snaps, no glide
        assert!(!anim.settle_highlight(0.0, 1));
        assert_eq!(anim.highlight_y, 0.0);
    }
}
