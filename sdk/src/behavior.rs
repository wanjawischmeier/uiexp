use crate::{record::tape, Gesture, SdkError};
use proto::program::{validate, Instr, NodeId, Phase, Reject, Type, WireProgram, MAX_SLOTS};
use proto::scene::{WireBehavior, BEHAVIOR_DELEGATED, BEHAVIOR_INTENTS, TRIGGER_CLICK, TRIGGER_DRAG, TRIGGER_HOVER, TRIGGER_KEY};
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub enum Button {
    Left = 0,
    Right = 1,
    Middle = 2,
}

/// A behaviour being recorded. Each phase closure runs once, right away; recording a phase
/// again replaces it.
pub struct Behavior {
    wire: WireBehavior,
    code: [Vec<Instr>; 4], // as `Phase`
    slots: tape::SlotTypes,
    error: Option<Reject>,
}

fn behavior(id: u32, node: NodeId, trigger: u8, flags: u8) -> Behavior {
    let program = WireProgram::from_parts([&[], &[], &[], &[]], &[]).expect("an empty program fits");
    let mut wire = WireBehavior::new(id, node, trigger, program);
    wire.flags = flags;
    Behavior { wire, code: Default::default(), slots: [None; MAX_SLOTS], error: None }
}

/// Pressing on `node` and moving starts a drag.
pub fn on_drag(id: u32, node: NodeId) -> Behavior {
    let mut b = behavior(id, node, TRIGGER_DRAG, 0);
    b.wire.slop_px = 3.0;
    b
}

/// A drag on any child of `container`, which is then `pressed`.
pub fn on_drag_child(id: u32, container: NodeId) -> Behavior {
    let mut b = on_drag(id, container);
    b.wire.flags = BEHAVIOR_DELEGATED;
    b
}

/// The move phase runs while the button is held, the release phase on the click.
pub fn on_click(id: u32, node: NodeId) -> Behavior {
    behavior(id, node, TRIGGER_CLICK, 0)
}

pub fn on_click_child(id: u32, container: NodeId) -> Behavior {
    behavior(id, container, TRIGGER_CLICK, BEHAVIOR_DELEGATED)
}

/// The move phase runs while the pointer is over `node`.
pub fn on_hover(id: u32, node: NodeId) -> Behavior {
    behavior(id, node, TRIGGER_HOVER, 0)
}

pub fn on_hover_child(id: u32, container: NodeId) -> Behavior {
    behavior(id, container, TRIGGER_HOVER, BEHAVIOR_DELEGATED)
}

/// Pressing `key` runs the start and release phases.
pub fn on_key(id: u32, node: NodeId, key: char) -> Behavior {
    let mut b = behavior(id, node, TRIGGER_KEY, 0);
    b.wire.key = key as u32;
    b
}

impl Behavior {
    pub fn button(mut self, button: Button) -> Self {
        self.wire.button = button as u8;
        self
    }
    /// Pointer movement before a drag starts, logical px.
    pub fn slop(mut self, px: f32) -> Self {
        self.wire.slop_px = px;
        self
    }

    /// For a drag that moves a child of an app-placed container: renderd reports where it
    /// is (`Client::intent`), and its event carries the drop. The program still has to
    /// translate the child; it then stays where it is released until the app acks.
    pub fn intents(mut self) -> Self {
        self.wire.flags |= BEHAVIOR_INTENTS;
        self
    }

    /// With `intents`: let a dropped child go back if the app has not acked after `wait`.
    pub fn drop_timeout(mut self, wait: Duration) -> Self {
        self.wire.drop_timeout_ms = wait.as_millis().clamp(1, u32::MAX as u128) as u32;
        self
    }

    pub fn on_start(self, f: impl FnOnce(&Gesture)) -> Self {
        self.phase(Phase::Start, f)
    }
    pub fn on_move(self, f: impl FnOnce(&Gesture)) -> Self {
        self.phase(Phase::Move, f)
    }
    pub fn on_release(self, f: impl FnOnce(&Gesture)) -> Self {
        self.phase(Phase::Release, f)
    }
    pub fn on_cancel(self, f: impl FnOnce(&Gesture)) -> Self {
        self.phase(Phase::Cancel, f)
    }

    fn phase(mut self, phase: Phase, f: impl FnOnce(&Gesture)) -> Self {
        let recorded = tape::record(self.slots, || f(&Gesture::new()));
        self.code[phase as usize] = recorded.code;
        self.slots = recorded.slots;
        self.error = self.error.or(recorded.error);
        self
    }

    /// Put the phases together and check the program, as renderd will.
    pub fn build(mut self) -> Result<WireBehavior, SdkError> {
        if let Some(e) = self.error {
            return Err(SdkError::Program(e));
        }
        let used = self.slots.iter().rposition(Option::is_some).map_or(0, |i| i + 1);
        let slots: Vec<Type> = self.slots[..used].iter().map(|t| t.unwrap_or(Type::Num)).collect();
        let [start, moving, release, cancel] = &self.code;
        let program = WireProgram::from_parts([start, moving, release, cancel], &slots)
            .map_err(SdkError::Program)?;
        validate(&program).map_err(SdkError::Program)?;
        self.wire.program = program;
        Ok(self.wire)
    }
}
