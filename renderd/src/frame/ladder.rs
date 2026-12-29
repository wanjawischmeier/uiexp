//! Which rung of the fallback ladder a region is on. Pure.

use crate::worker::Inputs;
use proto::scene::{FALLBACK_BLANK, FALLBACK_CLIP_OLD};

/// How well a layout fits what is wanted. Better fits compare greater.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Fit {
    OtherBox,
    SameBox, // only the content changed
    Exact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rung {
    Final,
    Previous, // the last layout of the same box: not a degradation
    Skeleton,
    ClipOld,
    Blank,
}

impl Rung {
    /// Rung 3: there is no layout for the current box.
    pub fn is_fallback(self) -> bool {
        matches!(self, Rung::Skeleton | Rung::ClipOld | Rung::Blank)
    }
}

/// Frames without input before fallbacks may be replaced.
pub const QUIET_FRAMES: u32 = 3;

/// Whether input has settled, so that a region may leave its fallback without flickering.
pub struct Quiet {
    frames: u32, // started since the last input
    gesture: bool,
}

impl Quiet {
    pub fn new() -> Quiet {
        Quiet { frames: QUIET_FRAMES + 1, gesture: false }
    }

    /// Input that can change boxes, outside of gestures: for now only window resizes.
    pub fn input(&mut self) {
        self.frames = 0;
    }

    pub fn frame(&mut self) {
        self.frames = self.frames.saturating_add(1);
    }

    #[allow(dead_code)] // gestures arrive with behaviours (milestone 4)
    pub fn begin_gesture(&mut self) {
        self.gesture = true;
    }

    #[allow(dead_code)]
    pub fn end_gesture(&mut self) {
        self.gesture = false;
        self.frames = QUIET_FRAMES + 1; // nothing left to wait for
    }

    pub fn settled(&self) -> bool {
        !self.gesture && self.frames > QUIET_FRAMES
    }
}

/// Anti-flicker: until input has settled, a region that showed a fallback stays on it.
/// Returns the rung to show and the one to hold on to.
pub fn steady(selected: Rung, held: Option<Rung>, settled: bool) -> (Rung, Option<Rung>) {
    if settled {
        return (selected, None);
    }
    match held {
        Some(rung) => (rung, held),
        None => (selected, selected.is_fallback().then_some(selected)),
    }
}

pub fn fit(have: Inputs, wanted: Inputs) -> Fit {
    if have == wanted {
        Fit::Exact
    } else if (have.w, have.h, have.scale) == (wanted.w, wanted.h, wanted.scale) {
        Fit::SameBox
    } else {
        Fit::OtherBox
    }
}

/// `content`: how the cached layout fits, if there is one. `fallback`: a FALLBACK_* value.
pub fn select(content: Option<Fit>, fallback: u8, has_skeleton: bool) -> Rung {
    let placeholder = if has_skeleton { Rung::Skeleton } else { Rung::Blank };
    match content {
        Some(Fit::Exact) => Rung::Final,
        Some(Fit::SameBox) => Rung::Previous,
        None => placeholder,
        Some(Fit::OtherBox) => match fallback {
            FALLBACK_CLIP_OLD => Rung::ClipOld,
            FALLBACK_BLANK => Rung::Blank,
            _ if has_skeleton => Rung::Skeleton,
            _ => Rung::ClipOld,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::scene::FALLBACK_AUTO;

    #[test]
    fn fit_distinguishes_box_and_content() {
        let wanted = Inputs { rev: 2, w: 10.0, h: 10.0, scale: 1.0 };
        assert_eq!(fit(wanted, wanted), Fit::Exact);
        assert_eq!(fit(Inputs { rev: 1, ..wanted }, wanted), Fit::SameBox);
        assert_eq!(fit(Inputs { w: 11.0, ..wanted }, wanted), Fit::OtherBox);
    }

    #[test]
    fn a_fallback_is_held_until_input_settles() {
        use Rung::{ClipOld, Final, Previous};
        assert_eq!(steady(Final, None, false), (Final, None));
        assert_eq!(steady(Previous, None, false), (Previous, None));
        assert_eq!(steady(ClipOld, None, false), (ClipOld, Some(ClipOld)));
        assert_eq!(steady(Final, Some(ClipOld), false), (ClipOld, Some(ClipOld)));
        assert_eq!(steady(Final, Some(ClipOld), true), (Final, None));

        let mut quiet = Quiet::new();
        assert!(quiet.settled());
        quiet.input();
        for _ in 0..QUIET_FRAMES {
            quiet.frame();
            assert!(!quiet.settled());
        }
        quiet.frame();
        assert!(quiet.settled());
        quiet.begin_gesture();
        assert!(!quiet.settled());
        quiet.end_gesture();
        assert!(quiet.settled());
    }

    #[test]
    fn rungs() {
        for fallback in [FALLBACK_AUTO, FALLBACK_CLIP_OLD, FALLBACK_BLANK] {
            for skeleton in [false, true] {
                assert_eq!(select(Some(Fit::Exact), fallback, skeleton), Rung::Final);
                assert_eq!(select(Some(Fit::SameBox), fallback, skeleton), Rung::Previous);
                let empty = if skeleton { Rung::Skeleton } else { Rung::Blank };
                assert_eq!(select(None, fallback, skeleton), empty);
            }
        }
        let other = |fallback, skeleton| select(Some(Fit::OtherBox), fallback, skeleton);
        assert_eq!(other(FALLBACK_AUTO, true), Rung::Skeleton);
        assert_eq!(other(FALLBACK_AUTO, false), Rung::ClipOld);
        assert_eq!(other(FALLBACK_CLIP_OLD, true), Rung::ClipOld);
        assert_eq!(other(FALLBACK_BLANK, true), Rung::Blank);
    }
}
