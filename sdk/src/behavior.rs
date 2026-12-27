use crate::{Gesture, SdkError};
use proto::program::{NodeId, WireProgram};
use proto::scene::{WireBehavior, END_KEEP, END_REVERT, KEY_ESCAPE};

#[derive(Clone, Copy, Debug)]
pub enum Button {
    Left = 0,
    Right = 1,
    Middle = 2,
}

#[derive(Clone, Copy, Debug)]
pub enum End {
    Keep,
    Revert,
}

pub struct DragBuilder {
    b: WireBehavior,
}

/// A pointer-drag gesture started by pressing on `node`.
pub fn on_drag(id: u32, node: NodeId) -> DragBuilder {
    let mut b = WireBehavior::new(id, node, WireProgram::from_parts(&[], &[], &[], &[]).unwrap());
    b.slop_px = 3.0;
    b.on_end = END_KEEP;
    DragBuilder { b }
}

/// A pointer click that runs its recorded program once on release.
pub fn on_click(id: u32, node: NodeId) -> DragBuilder {
    let mut b = WireBehavior::new(id, node, WireProgram::from_parts(&[], &[], &[], &[]).unwrap());
    b.trigger_kind = proto::scene::TRIGGER_CLICK;
    DragBuilder { b }
}

/// A behavior that runs its recorded program once on pointer-down.
pub fn on_press(id: u32, node: NodeId) -> DragBuilder {
    let mut b = WireBehavior::new(id, node, WireProgram::from_parts(&[], &[], &[], &[]).unwrap());
    b.trigger_kind = proto::scene::TRIGGER_PRESS;
    DragBuilder { b }
}

impl DragBuilder {
    pub fn button(mut self, button: Button) -> Self {
        self.b.button = button as u8;
        self
    }
    pub fn slop(mut self, px: f32) -> Self {
        self.b.slop_px = px;
        self
    }
    pub fn cancel_on_escape(mut self) -> Self {
        self.b.cancel_key = KEY_ESCAPE;
        self
    }
    pub fn on_end(mut self, end: End) -> Self {
        self.b.on_end = match end {
            End::Keep => END_KEEP,
            End::Revert => END_REVERT,
        };
        self
    }
    /// Record the per-frame program and finish the behavior.
    pub fn record(mut self, f: impl FnOnce(&Gesture)) -> Result<WireBehavior, SdkError> {
        self.b.program = Gesture::record(f).map_err(SdkError::Program)?;
        Ok(self.b)
    }
}

