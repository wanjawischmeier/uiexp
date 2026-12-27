use super::*;

// ---------------------------------------------------------------------------------------
// Style conversion
// ---------------------------------------------------------------------------------------

pub(super) fn sane(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0e6)
    } else {
        0.0
    }
}

pub(super) fn dim(l: Len) -> Dimension {
    match l.kind {
        1 => Dimension::length(sane(l.value)),
        2 => Dimension::percent(sane(l.value)),
        _ => Dimension::auto(),
    }
}

pub(super) fn lpa(l: Len) -> LengthPercentageAuto {
    match l.kind {
        1 => LengthPercentageAuto::length(sane(l.value)),
        2 => LengthPercentageAuto::percent(sane(l.value)),
        _ => LengthPercentageAuto::auto(),
    }
}

pub(super) fn lp(v: f32) -> LengthPercentage {
    LengthPercentage::length(sane(v))
}

pub(super) fn ovr(ov: &Overrides, id: NodeId, p: Prop) -> Option<f32> {
    ov.get(&(id, p as u8)).copied()
}

/// What the shader needs to draw a node's box, with visual overrides applied. Constant
/// time per node; sanitized because overrides come from untrusted programs.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub color: [f32; 4],
    pub border_color: [f32; 4],
    pub border_width: f32,
    pub radius: f32,
}

pub fn look(nd: &WireNode, ov: &Overrides) -> Look {
    let get = |p: Prop, d: f32, lo: f32, hi: f32| -> f32 {
        match ov.get(&(nd.id, p as u8)) {
            Some(v) if v.is_finite() => v.clamp(lo, hi),
            _ => d,
        }
    };
    let c = nd.color;
    let b = nd.border_color;
    Look {
        color: [
            get(Prop::ColorR, c[0], 0.0, 1.0),
            get(Prop::ColorG, c[1], 0.0, 1.0),
            get(Prop::ColorB, c[2], 0.0, 1.0),
            get(Prop::ColorA, c[3], 0.0, 1.0),
        ],
        border_color: [
            get(Prop::BorderR, b[0], 0.0, 1.0),
            get(Prop::BorderG, b[1], 0.0, 1.0),
            get(Prop::BorderB, b[2], 0.0, 1.0),
            get(Prop::BorderA, b[3], 0.0, 1.0),
        ],
        border_width: get(Prop::BorderWidth, nd.border_width, 0.0, 1.0e4),
        radius: get(Prop::Radius, nd.radius, 0.0, 1.0e4),
    }
}

pub(super) fn s01(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

/// Apply the snapshot's bindings on top of an already-built draw list (parallel to the nodes).
/// Cost: one compare per binding plus a linear scan of at most MAX_VARS variables.
/// A channel that has an explicit override (a behavior wrote it) is left alone.
/// `ov` also supplies the sticky variable values, which win over the snapshot's.
pub fn apply_bindings(
    snap: &SceneSnapshot,
    idx: &SceneIndex,
    ov: &Overrides,
    hidden: &[bool],
    draw: &mut [proto::Rect],
) {
    use proto::scene::{BIND_BORDER, BIND_BORDER_WIDTH, BIND_FILL, BIND_RADIUS, CMP_EQ, CMP_GT, CMP_LT, CMP_NE};
    let vars = snap.vars();
    let var = |id: u32| -> f32 {
        ov.get(&(id, Prop::Var as u8))
            .copied()
            .or_else(|| vars.iter().find(|v| v.id == id).map(|v| v.value))
            .unwrap_or(0.0)
    };
    for b in snap.bindings() {
        let Some(&i) = idx.index_of.get(&b.node) else { continue };
        let Some(r) = draw.get_mut(i) else { continue };
        let x = var(b.var);
        let on = match b.cmp {
            CMP_EQ => x == b.rhs,
            CMP_NE => x != b.rhs,
            CMP_LT => x < b.rhs,
            CMP_GT => x > b.rhs,
            _ => continue,
        };
        let v = if on { b.then_v } else { b.else_v };
        let free = |code: u8| !ov.contains_key(&(b.node, code));
        match b.target {
            BIND_FILL => {
                for c in 0..4 {
                    if free(Prop::ColorR as u8 + c as u8) {
                        r.color[c] = s01(v[c]);
                    }
                }
            }
            BIND_BORDER => {
                for c in 0..4 {
                    if free(Prop::BorderR as u8 + c as u8) {
                        r.border_color[c] = s01(v[c]);
                    }
                }
            }
            BIND_BORDER_WIDTH if free(Prop::BorderWidth as u8) => r.border_width = sane(v[0]).min(1.0e4),
            BIND_RADIUS if free(Prop::Radius as u8) => r.radius = sane(v[0]).min(1.0e4),
            _ => {}
        }
        if hidden.get(i).copied().unwrap_or(false) {
            r.color[3] = 0.0;
            r.border_color[3] = 0.0;
        }
    }
}

pub(super) fn base_style(nd: &WireNode, ov: &Overrides) -> Style {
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
    if let Some(v) = ovr(ov, nd.id, Prop::Width) {
        s.size.width = Dimension::length(sane(v));
    }
    if let Some(v) = ovr(ov, nd.id, Prop::MinWidth) {
        s.min_size.width = LengthPercentageAuto::length(sane(v));
    }
    if let Some(v) = ovr(ov, nd.id, Prop::MaxWidth) {
        s.max_size.width = LengthPercentageAuto::length(sane(v));
    }
    if let Some(v) = ovr(ov, nd.id, Prop::Height) {
        s.size.height = Dimension::length(sane(v));
    }
    if let Some(v) = ovr(ov, nd.id, Prop::FlexBasis) {
        s.flex_basis = Dimension::length(sane(v));
    }
    if let Some(v) = ovr(ov, nd.id, Prop::FlexGrow) {
        s.flex_grow = sane(v);
    }
    if let Some(v) = ovr(ov, nd.id, Prop::Gap) {
        s.gap = Size { width: lp(v), height: lp(v) };
    }
    if let Some(v) = ovr(ov, nd.id, Prop::Padding) {
        s.padding = Rect { left: lp(v), top: lp(v), right: lp(v), bottom: lp(v) };
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdk::{Bind, Cmp, Len, NodeSpec, SceneBuilder, NO_NODE};

    #[test]
    fn bound_fill_follows_the_variable() {
        let (red, blue) = ([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]);
        let mut s = SceneBuilder::new();
        s.node(NodeSpec::new(1, NO_NODE).size(Len::px(100.0), Len::px(100.0)))
            .node(NodeSpec::new(2, 1).size(Len::px(50.0), Len::px(50.0)).color([0.0; 4]))
            .var(9, 0.0)
            .bind(2, Bind::Fill, 9, Cmp::Eq, 1.0, red, blue);
        let snap = s.finish().unwrap();
        let idx = SceneIndex::build(&snap).unwrap();
        let hidden = [false; 2];
        let i = idx.index_of[&2];

        let mut draw = vec![proto::Rect::default(); idx.n];
        apply_bindings(&snap, &idx, &Overrides::new(), &hidden, &mut draw);
        assert_eq!(draw[i].color, blue);

        let mut ov = Overrides::new();
        ov.insert((9, Prop::Var as u8), 1.0);
        apply_bindings(&snap, &idx, &ov, &hidden, &mut draw);
        assert_eq!(draw[i].color, red);
    }
}
