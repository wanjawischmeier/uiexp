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
