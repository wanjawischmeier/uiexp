use super::*;

pub(super) fn sane(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0e6)
    } else {
        0.0
    }
}

fn dim(l: Len) -> Dimension {
    match l.kind {
        1 => Dimension::length(sane(l.value)),
        2 => Dimension::percent(sane(l.value)),
        _ => Dimension::auto(),
    }
}

fn lpa(l: Len) -> LengthPercentageAuto {
    match l.kind {
        1 => LengthPercentageAuto::length(sane(l.value)),
        2 => LengthPercentageAuto::percent(sane(l.value)),
        _ => LengthPercentageAuto::auto(),
    }
}

fn lp(v: f32) -> LengthPercentage {
    LengthPercentage::length(sane(v))
}

/// A child of an app-placed node: exactly its rect, whatever its siblings and content are.
pub(super) fn placed_style(s: &mut Style, place: [f32; 4]) {
    let [x, y, w, h] = place.map(sane);
    let auto = LengthPercentageAuto::auto;
    s.position = Position::Absolute;
    s.inset = Rect { left: LengthPercentageAuto::length(x), top: LengthPercentageAuto::length(y), right: auto(), bottom: auto() };
    s.size = Size { width: Dimension::length(w), height: Dimension::length(h) };
    s.min_size = Size { width: auto(), height: auto() };
    s.max_size = Size { width: auto(), height: auto() };
}

pub(super) fn base_style(nd: &WireNode) -> Style {
    let mut s = Style {
        display: Display::Flex,
        flex_direction: if nd.direction == DIR_COLUMN { FlexDirection::Column } else { FlexDirection::Row },
        flex_wrap: if nd.wrap == 1 { FlexWrap::Wrap } else { FlexWrap::NoWrap },
        size: Size { width: dim(nd.width), height: dim(nd.height) },
        min_size: Size { width: lpa(nd.min_width), height: LengthPercentageAuto::auto() },
        max_size: Size { width: lpa(nd.max_width), height: LengthPercentageAuto::auto() },
        flex_basis: dim(nd.flex_basis),
        flex_grow: sane(nd.flex_grow),
        flex_shrink: sane(nd.flex_shrink),
        gap: Size { width: lp(nd.gap), height: lp(nd.gap) },
        padding: Rect {
            left: lp(nd.padding[0]),
            top: lp(nd.padding[1]),
            right: lp(nd.padding[2]),
            bottom: lp(nd.padding[3]),
        },
        ..Default::default()
    };
    if nd.layout == LAYOUT_PLACED {
        s.position = Position::Relative; // the containing block of its children
    }
    s.align_items = match nd.align_items {
        1 => AlignItems::START,
        2 => AlignItems::CENTER,
        3 => AlignItems::END,
        _ => AlignItems::STRETCH,
    };
    s.justify_content = match nd.justify {
        1 => JustifyContent::CENTER,
        2 => JustifyContent::END,
        3 => JustifyContent::SPACE_BETWEEN,
        _ => JustifyContent::START,
    };
    s
}
