## Where we stand

**Built so far (prototype):**
- **Workspace:** `proto`, `renderd` and `app` crates.
- **IPC:** a memfd with a seqlock scene commit, plus a UNIX socket handshake.
- **Rendering:** winit and wgpu on Vulkan with Fifo vsync, drawing instanced rects, with per-second stats logging.
- **Privileges:** renderd runs unprivileged. A pkexec/sudo helper raises the rlimits, then renderd sets `SCHED_FIFO` and `mlockall` on itself.
- **Missing:** the scene is still a flat rect list, with no node tree, no diffs and no layout.

**Decisions:**
- **Layout:**
  - Taffy, flexbox only, behind a trait. Cassowary is dropped.
  - Layout runs in the daemon. Custom layout logic, like dashboard compaction, stays in the app.
  - Gesture relayout uses a *layout island*: at gesture start the leased subtree (minus its cuts) is copied into a small private high-level `TaffyTree` whose root is the boundary node. Moving to Taffy's low-level traits on our own arena is a later optimization.
- **Threads:** a render thread that does only frame-bound work, and a layout worker. Worker jobs are latest-wins, cancellable, and their results are versioned.
- **Guarantee:** based on counts (ops, nodes, layers) and not wall time, with hardcoded rough caps that will be tuned by experiment. CPU only for now.
- **Vocabulary:** gesture, reaction, motion, ambient effect, layout job, lease, hold.
- **Ownership:** a lease owns specific node properties, and worker results never overwrite a leased property.
- **Gestures:**
  - They are recorded op programs: a single forward pass, validated on arrival, with no loops or jumps. Programs only produce numbers.
  - They use pointer capture and a layout scope: a boundary node with a definite size.
  - Nodes are made live breadth-first within `MAX_LEASE_NODES`, document order as the tie-break. A node that doesn't fit takes its fallback, `Interior` (default: contents frozen, the box still flexes and is writable) or `Sizes` (children become fixed read-only boxes, positions still reflow). A `Sizes` fallback that doesn't fit degrades to `Interior`. The lease root and the path to every written node are always live.
  - `Cut` is internal, the form the fallbacks resolve to; apps no longer declare cuts. An over-cap scope still demotes deterministically to frame-only (everything below the root frozen), and a demotion or fallback is logged.
  - Presets cover the common cases.
- **Holds:** a hold pins nodes' rects so worker results don't apply until a result of at least version V arrives (or a deadline passes). It costs nothing per frame and doesn't count against the one-layout-lease rule. On gesture end, the daemon enqueues a final worker job and the holds stay until its result lands, which is then applied through the per-node `LayoutApplied` hooks (snap by default).
- **Motions:**
  - A motion is the same program, driven by time.
  - Layout-driving motions take a lease, one at a time. Input-driven ones preempt, and app-driven ones queue with a held start pose.
  - Retargeting is a lease takeover with value and velocity handoff.
  - There is no built-in FLIP. A per-node layout-apply hook snaps by default, and the developer can opt in to an ease, a spring, or a custom track.
  - Smooth transitions of card positions and sizes need visual motions, which are deferred, so layout results snap for now.
- **Ambient effects:** built-in shader effects only, and free.
- **Text:**
  - Shaping and rasterization run on the worker.
  - Line breaking runs on the render thread, through Taffy's measure callback, for small runs.
  - Text input is a daemon-owned primitive.
- **Loading:**
  - Transactions use prepare and present, and the old view stays visible until the new one is ready.
  - Daemon-owned state variables, including `pending`, are bindable to visibility.
  - Async resources need declared sizes.
  - The daemon provides no loading UI of its own.
- **Window model:**
  - renderd draws its own windows inside one fullscreen Wayland surface. A window's size is a property of a node in the daemon's scene.
  - Resizing is an ordinary pointer gesture on the window's frame node. A window node with no resize behavior gets no resize handles.
  - The window manager itself (focus, input routing, decorations, damage) is deferred.
  - A resize behavior keeps expensive subtrees frozen via per-node freeze fallbacks during the drag, then triggers a full async relayout on release.
- **Conventions for the divider slice:**
  - Node ids are assigned by the app and are stable across commits.
  - The scene is a full tree snapshot through the existing seqlock, and behaviors travel in the same snapshot so they always match the node ids.
  - Events back to the app are sent from the daemon's IPC thread over the socket, so the render thread never blocks.
  - Hit-testing is a linear scan over rects.
  - After a gesture ends, the daemon keeps the final values as overrides until a commit that acknowledges the end event arrives, so a commit crossing in flight can't snap the divider back.
  - The op subset for the slice is const, input, start, read, add, sub, clamp and snap. Everything else is rejected.
  - The slice includes a minimal layout worker (latest-wins, versioned) with an env var for artificial delay.

**Deferred, each with a seam:**
- **Visual properties and GPU group transforms:** the validator rejects visual props for now. Draw-list construction is a single `flatten(scene)` function, which is where visual transforms plug in.
- **Text input, virtualization, surfaces for embeds:** reserved node kinds that validation rejects.
- **Clipping:** frozen cards that overflow a shrinking container need per-container clipping, which is not needed for the divider slice.
- **Window manager:** see above.
- **Taffy low-level traits on our own arena:** replaces the island copy if profiling says it matters.

## Data types

This is a sketch and has not been compiled. These are the logical types. On the wire, each `Vec` becomes an offset and length into a shared-memory array.

```rust
// ---- ids and properties ------------------------------------------------
pub struct NodeId(pub u32);
pub struct BehaviorId(pub u32);
pub struct LeaseId(pub u32);
pub struct TxnId(pub u64);
pub struct FlagId(pub u32);

#[repr(u8)]
pub enum Prop {
    // layout-affecting: writing these requires a layout lease
    Width, Height, FlexBasis, FlexGrow, Gap, Padding,
    // visual-only: deferred, rejected by the validator for now
    TranslateX, TranslateY, Scale, Rotation, Opacity,
    // scrolling and stacking
    ScrollX, ScrollY, ZOrder,
}
impl Prop {
    pub fn affects_layout(self) -> bool {
        matches!(self, Prop::Width | Prop::Height | Prop::FlexBasis
                     | Prop::FlexGrow | Prop::Gap | Prop::Padding)
    }
}
pub struct PropRef { pub node: NodeId, pub prop: Prop }
pub enum RectField { X, Y, W, H }
pub struct RectRef { pub node: NodeId, pub field: RectField }
```

```rust
// ---- the recorded program ----------------------------------------------
pub type Reg = u16;

#[repr(u8)]
pub enum Op {
    Const,       // imm
    Input,       // a = InputKind (PointerX/Y/Dx/Dy/Vx/Vy, Time, Dt)
    Start,       // a = index into starts: value at activation
    Target,      // a = index into starts: value the new layout assigns (LayoutApplied only)
    Read,        // a = index into reads: last frame's solved layout
    Add, Sub, Mul, Div, Min, Max, Abs, Neg,
    Clamp,       // regs[a].clamp(regs[b], regs[c])
    Lt,          // 1.0 if regs[a] < regs[b] else 0.0
    Select,      // regs[a] != 0 ? regs[b] : regs[c]   (both branches already computed)
    Snap,        // round regs[a] to a multiple of regs[b]
    Lerp,        // regs[a] + (regs[b] - regs[a]) * regs[c]
    Smoothstep,
    Spring,      // stateful, O(1): a = target reg, b = index into springs
    Track,       // a = index into tracks, b = time reg
    SlotAt,      // a = index into lists (prefix sums), b = coordinate reg; O(log n)
}

#[repr(C)]
pub struct Instr { pub op: u8, pub _pad: u8, pub a: Reg, pub b: Reg, pub c: Reg, pub imm: f32 } // 12 bytes

pub struct SpringParams { pub stiffness: f32, pub damping: f32, pub rest_eps: f32 }
pub struct Key { pub t: f32, pub v: f32 }
pub struct Track { pub keys: Vec<Key> }            // sorted by t, <= caps::MAX_TRACK_KEYS
pub struct Output { pub target: PropRef, pub src: Reg }

pub struct Program {
    pub instrs: Vec<Instr>,        // <= caps::MAX_OPS
    pub starts: Vec<PropRef>,
    pub reads: Vec<RectRef>,
    pub tracks: Vec<Track>,
    pub springs: Vec<SpringParams>,
    pub lists: Vec<Vec<f32>>,
    pub outputs: Vec<Output>,
}

// Runs once on arrival; the daemon treats the program as untrusted data.
// Checks: length caps, every operand index < the instruction's own index,
// table indices in range, every node touched is inside the lease scope,
// layout-affecting outputs only when the behavior has a scope.
pub fn validate(p: &Program, scope: Option<&LayoutScope>, scene: &SceneIndex) -> Result<(), Reject>;
```

```rust
// ---- behaviors (gestures, motions, transition hooks), scopes, leases, holds ----
pub enum Trigger {
    PointerDown { node: NodeId, button: Button, slop_px: f32 }, // gesture
    Event { node: NodeId, event: NodeEvent },                   // click, hover, focus...
    Immediate,                                                  // app-started motion
    LayoutApplied { node: NodeId },                             // per-node transition hook
}
pub enum Source { Input, App }                  // Input preempts, App queues

pub enum Cut {
    Node(NodeId),        // interior only frozen; the box still flexes in its parent
    ChildrenOf(NodeId),  // each child is a fixed box; the parent still relayouts
}
pub struct LayoutScope {
    pub root: NodeId,    // layout boundary: definite size on both axes
    pub cuts: Vec<Cut>,  // <= caps::MAX_CUTS
}

pub enum EndAction {
    Keep, Revert,
    Settle { target: Reg, spring: u16 },
    RelayoutAndRelease,  // enqueue a final worker job; holds persist until its result lands
}
pub enum Report { EndOnly, Throttled { hz: u16 } }

pub struct Behavior {
    pub id: BehaviorId,
    pub trigger: Trigger,
    pub program: Program,
    pub scope: Option<LayoutScope>,    // Some => layout-driving
    pub source: Source,
    pub duration_ms: Option<u32>,      // None = until springs settle
    pub max_wait_ms: Option<u32>,      // App source: snap to the end state after this wait
    pub on_end: EndAction,
    pub cancel_key: Option<Key>,
    pub report: Report,
}

pub enum LeaseState { Queued, Active, Tail, Ended }
pub enum Demotion {
    SubtreeTooLarge,     // demoted: everything below the root is cut
    ProgramRejected(Reject),
    Preempted,
    OverVisualCap,
}

pub struct Hold {
    pub cuts: Vec<Cut>,
    pub until_version: u64,            // worker result version that releases the hold
    pub deadline_ms: Option<u32>,
}

pub struct Lease {
    pub id: LeaseId,
    pub behavior: BehaviorId,
    pub owned: Vec<PropRef>,           // worker results for these are ignored
    pub scope: Option<LayoutScope>,    // after any demotion
    pub state: LeaseState,
    pub start_values: Vec<f32>,        // for Start and Revert
    pub spring_state: Vec<(f32, f32)>, // (value, velocity) per Spring op
    pub started_frame: u64,
}
// takeover(old, new): for every PropRef owned by both, copy the old value and
// velocity into the new lease's state, so retargeting is smooth.
```

```rust
// ---- state variables, transactions, messages ---------------------------
pub enum StateVar {
    Hover(NodeId), Pressed(NodeId), Focused(NodeId),
    Flag(FlagId),                                  // daemon-owned, set by reactions
    Pending { txn: TxnId, longer_than_ms: u32 },   // transaction outstanding too long
    AwaitingApp { longer_than_ms: u32 },           // an event was sent and nothing came back
}
pub struct Cond { pub var: StateVar, pub equals: bool }

pub enum ToDaemon {
    SceneCommit,                                   // existing seqlock path; carries behaviors and the ack of the last end event
    AddBehavior(Behavior), RemoveBehavior(BehaviorId),
    StartBehavior(BehaviorId),                     // for Trigger::Immediate
    SetVisibleWhen { node: NodeId, cond: Option<Cond> },
    Prepare { txn: TxnId, root: NodeId, max_wait_ms: Option<u32> },
    Present { txn: TxnId, transition: Option<BehaviorId> }, // flips when ready
    CancelTxn(TxnId),
}
pub enum ToApp {
    BehaviorStarted { id: BehaviorId },
    Progress { id: BehaviorId, values: Vec<(PropRef, f32)> },   // throttled
    BehaviorEnded { id: BehaviorId, seq: u64, finals: Vec<(PropRef, f32)> },
    LeaseDemoted { id: LeaseId, reason: Demotion },             // visible in dev builds
    TxnReady(TxnId), TxnPresented(TxnId), TxnTimedOut(TxnId),
}

pub mod caps {  // rough guesses, to be tuned by experiment
    pub const MAX_OPS: usize = 64;
    pub const MAX_TRACK_KEYS: usize = 256;
    pub const MAX_LEASE_NODES: usize = 500;
    pub const MAX_CUTS: usize = 16;
    pub const MAX_LAYOUT_LEASES: usize = 1;   // plus tails
    pub const MAX_TAILS: usize = 2;
    pub const MAX_VISUAL_LAYERS: usize = 4096;
}
```

## Frame order

1. Ingest app commits, up to a per-frame cap.
2. Apply finished layout results. Drop stale ones, skip leased properties and held nodes, and run any `LayoutApplied` behavior, snapping by default. Release holds whose version has arrived.
3. Process pointer events. Hit-test, start or cancel behaviors, create or take over leases, create holds for cut nodes.
4. Evaluate every active program and write its outputs.
5. Relayout the leased island with Taffy.
6. Update state variables and visibility conditions.
7. Flatten the scene to a draw list, then upload and draw.
8. On lease end: send the end event to the app, enqueue the final worker job, keep the holds.

## Open

- Whether the island copy cost matters (benchmark), and when to move to Taffy's low-level traits.
- Per-container clipping for frozen boxes.
- Visual motions and the transition hook that depends on them.
- Text input primitive, virtualization primitives, surfaces for embeds.
- The window manager.
- All cap values (rough guesses for now).

## Scaffolds and regions (milestone 2)

These replace anything above about leased islands and whole-tree relayout. The full design is in `renderd-handoff.md`.

- **Scaffold containers** (row, column, uniform grid, stack) are solved on the render thread, in the frame a commit or resize arrives. They sit at the root or inside another scaffold container. Sizes only flow downwards.
- **Regions** are flex nodes (or text nodes) directly inside a scaffold, and a flex root. The box is binding; the content is laid out by the worker and clipped to it. At most `MAX_REGIONS`.
- **The root** always fills the window.
- **Hidden nodes keep their space.** Hidden regions are still laid out, so showing one takes one frame. Swap pages by putting them in a stack and toggling visibility.
- **Composing:** the render thread draws the scaffold boxes of the newest scene and moves the newest region content into them. Content may be older than the boxes; the ladder below says what is shown then.
- **Clipping** is per instance: the vertex shaders shrink each quad to its clip bounds.
- **App-placed containers** are not on the wire before milestone 5.

## Jobs, deadline and ladder (milestone 3)

- **One job per region.** The mailbox keeps the latest job of each region, visible regions go first, and replaced jobs' scenes are dropped on the worker.
- **Content revisions.** Ingest stamps a region when something in its subtree changes. Paint (fill, border, radius, visibility, text colour) and the region's placement by the scaffold don't count.
- **Atlas.** `rev` changes with every new glyph, `epoch` only when the atlas is cleared, which invalidates all cached content. A full atlas is only cleared if over a quarter of its glyphs are unused, so a scene that cannot fit does not relayout forever.
- **Deadline.** A frame acquires its surface first, then waits for visible regions until refresh period - recent draw cost - a quarter period. `RENDERD_FRAME_BUDGET_MS` overrides this. `desired_maximum_frame_latency` is 1.
- **Ladder.** Final; previous layout of the same box; then the fallback. The fallback is the region's skeleton if it has one and nothing else is chosen, otherwise the clipped old content. `fallback_clip_old` and `fallback_blank` choose explicitly. A region without any content shows the skeleton, else nothing.
- **Skeletons** are a direct child of a region, made of scaffold containers and empty boxes. They sit inside the region's padding, are solved by the render thread and are not regions.
- **Late results** are used unless the cached content fits the current inputs better.
- **Anti-flicker.** A region on a fallback stays there until there is no gesture and no input for 3 frames. Window resizes count as input. Held old content does not change. Gestures are a hook until milestone 4.
- **Testing:** `RENDERD_LAYOUT_DELAY_MS` slows layout jobs, `RENDERD_LAYOUT_DELAY_REGIONS` (node ids) limits which. demo3's heavy regions are 61 (skeleton) and 70 (clipped old).
- **Later:** clicks must be disabled on a region whose rung is `ClipOld` (there is no hit-testing yet).

## Composed frame (milestone 4)

- **Paint and visibility** come from the newest scene at compose, for every node, so they show in the next frame even while the worker is busy. Held old content keeps its layout but follows paint.
- **Draw list.** Every rect has a record (node handle, end of its subtree, whether it takes input). Hidden nodes are left out. Input reads the last composed frame.
- **Clipped old content** takes no input and is covered by a tinted barrier. The tint is fixed for now.

## Worker pool (milestone 4)

- **Three workers** at normal priority. A region is never on two at once, so its results stay in order.
- **Slow regions** (last job longer than the frame budget, not counting the wait for the text engine) hold at most two workers, so fast regions don't queue behind them. A region that has just turned slow can still do that once.
- **Text engine** and glyph atlas are shared behind one mutex, held for shaping only. Layout and glyph placement run in parallel.
- **Out-of-order results.** A result from before the last atlas clear is dropped and its region asked again. The newest atlas revision wins.

## Programs (milestone 4)

These replace the earlier op list, output table and state variables.

- **Phases:** start, move, release, cancel. Each is straight-line code with its own registers. Values that must survive are kept in up to 8 typed slots.
- **Instructions** are 12 bytes, at most 128 per program. Registers are numbers, booleans or nodes (which may be none). Effects can be guarded by a boolean register.
- **Queries** (`child_at`, `container_at`, `over`, `side_of`, `prev_sibling`): at most 8 per program.
- **Where effects are allowed:** translate and raise in move only; colours, visibility, size, previews and instantiate in move and release; emit in release and cancel, one event per phase. Start only stores.
- **Effect lifetime:** translate and raise last one frame. Colour and visibility last one frame in move, and until acked from release. Size, previews and instances stay until replaced or cancelled, and from release until acked.
- **No state variables.** The pending edits of renderd are the only state on top of the scene.
- **Validation** needs no scene. A node that does not exist is none at run time.
- **Triggers:** drag, click, key, hover, each optionally delegated to a container's children. Escape cancels an active drag.

## Behaviours, events and acks (milestone 4)

- **Behaviours** are part of the scene: set and removed by patches, at most 64, validated when the commit is applied. One goes when its node goes.
- **Events** say that a behaviour ended. The ring never overwrites: renderd reserves a slot before a behaviour starts, and does not start it without one. The app is woken through a futex in the mapping.
- **Acks** are explicit and cumulative: `ack(seq)`, sent with the next commit.
- **Rejected commits** are reported over the socket, and the client is disconnected.

## Input and the runtime (milestone 4)

- **Input is queued** and handled in order at the start of a frame, against the last composed frame. A press and release within one frame are not lost.
- **Hit-testing:** the topmost node that takes input, then its ancestors. The innermost node with a matching behaviour wins.
- **One button at a time.** A press can arm a drag and start a click; the click is cancelled when the drag starts.
- **Click** releases if the pointer is still over the node, and cancels otherwise.
- **Hover** runs start and move while the pointer is over the node, and release when it leaves. Nothing hovers during a drag.
- **Gestures for anti-flicker** are drags only.
- **Losing focus** cancels like Escape. Escape no longer quits renderd.
- **Acked edits** stay until the node's region shows content at least as new as the scene that carried the ack.

## Drag and drop (milestone 4)

- **Translate and raise** only change what is drawn. Input and queries see every node in its slot, so a lifted card does not hide what is under it. A translation is relative to the slot the node had when first translated.
- **Order previews** are move, swap or remove, one per gesture. They change the children that the scaffold solve and the worker read; the scene is untouched. Nodes stay within the scaffold or within one region.
- **A region's inputs include its previews,** so the old order stays on screen until the new one is laid out.
- **No oscillation:** the next preview of a gesture waits until the last one is on screen and the pointer has moved since. Until then the program's slot writes of that frame are undone, so it asks again.
- **Acked previews** are dropped at once; the old layout stays on screen until the app's order is laid out.
- **`side_of`:** among siblings, past the other in the direction of travel; from elsewhere, the half under the pointer.
- **Node tags** name containers for `container_at`. 0 is none.

## Templates (milestone 4)

- **A template** is a subtree with a flag. It is never laid out, drawn or counted as a sibling, and behaviours on its own nodes don't reach the copies: use delegated behaviours on the container.
- **Instances are pending edits.** renderd adds copies to a private version of the app's scene, which everything on screen reads; the app's scene is untouched.
- **Ids** come from a reserved range and are never reused in a session. The root's id is in the event, the other nodes follow it in preorder. The app adopts them in the commit that acks; reserved ids have a fixed handle generation, so what was laid out for the instance stays.
- **An acked instance is gone,** adopted or not.
- **One instance per gesture,** at most `MAX_INSTANCES` unacked. `can_instantiate` lets a behaviour show that there is no free slot.
- **Instances count** against the node, text and region limits. One that would exceed them, or that puts a scaffold container into a region's content, is not made.

## Position easing (milestone 4)

- **Per container, opt-in,** for its direct children. Visual translation only: slots, hit-testing and queries see the final position.
- **Measured relative to the container,** so moving it as a whole is not eased.
- **A node released from a drag** starts from where it was drawn.

## App-placed layout (milestone 5)

- **App-placed containers** are regions. Child rects are node properties, so they are part of the scene and go through the worker like any content.
- **One slot** carries all that the app places by: container sizes and the running drag.
- **Stale answers** lose their rects, except in a commit that acks something new: that is the app's final word on a drop and may not be repeated.
- **Drop timeout** is set per behaviour by the app, off by default.

## Rendering (milestone 6)

- **The region is the unit of writing.** Its instances are written as a whole or not at all. What decides is a small key: layout, paint revision, edits, and which nodes are lifted. There are no per-instance diffs.
- **Paint has a revision of its own,** because it needs no layout job. A commit that only changes words changes nothing on screen until the new layout is there, so it causes no write either.
- **Moving is a table entry.** Offsets are on physical pixels, or text blurs.
- **Hidden nodes are written with zero size,** so showing one never needs another range.
- **Pages have a fixed size** that holds the largest region the caps allow. They are shared, so their size does not count per window.
- **Without room in any page,** content is missing until the next page is there. One empty page is kept ready, so this should not happen.
- **The area limit** is counted exactly for boxes, lifted nodes and regions that cover more than the window, and within the region's box for all others. What is left out still takes input.
- **GPU time** comes from timestamp queries some frames late and counts in the deadline like the CPU cost of drawing.

## Input view (milestone 6)

- **Input reads the last composed frame,** not the newest layouts, which may have arrived since. Both share the layouts, and the last one to let go has them freed on a worker.
- **Skeletons and old content** leave input to their region.

## Text per window (milestone 6)

- **Only new glyphs are uploaded,** in the order they were made. A result arrives after all glyphs it refers to.
- **After an atlas is cleared,** new glyphs wait until content that uses them has arrived, as they replace glyphs still on screen. For the same reason a window keeps its pages until it closes.
- **Glyphs too large for a page** are rasterized smaller and stretched.

## Multiple clients (milestone 7)

- **The commit ring is a byte stream** of 64 KB, pinned for every client. Commits up to 512 KB go through it in pieces; renderd collects them in ordinary memory, which it gives back afterwards. A ring that fits the largest commit would pin 512 KB for every window, and a second way for large commits would need its own ordering.
- **A commit sent in part** is taken out of the app's `Patches`. `Client::commit` returns `Ok(false)` until the rest is in the ring, and what was added meanwhile becomes the next commit.
- **One IPC thread** accepts clients, watches their sockets and applies their commits, each client one commit per turn. A bad commit, or a panic on one, only costs the client that sent it.
- **The socket is the doorbell,** not an `eventfd`. There is one anyway, and its blocking mode is renderd's own; that of an `eventfd` is shared with the app, which could make renderd block on it. The app only rings if renderd has announced that it stops looking, so a busy ring needs no system calls.
- **Old scenes are freed by the IPC thread.** It keeps a reference to each until it has the only one, and looks every 100 ms while any are left. Nothing wakes it for that.
- **Each window has its own position table,** a range in the instance pages, as an entry is as large as an instance. Instances hold indices relative to it. So there is no table with a fixed size, and no window has to fit its block: growing it only writes the table and the scaffold's boxes again.
- **Entry 0 is the window's place and clip,** and the shader adds it to every other entry. Moving a window writes one entry, and composing, hit-testing and behaviours only know window coordinates. Raised nodes leave their containers, but not the window, and stay below the later children of a stack at the root: an overlay should cover a card that is being dragged.
- **A held button keeps the pointer in its window,** or a drag that leaves the window would never hear of its release. Losing the surface's focus ends that.
- **Frame counters are gone from the header:** no app read them, and they were written in every frame.
- **A region is unproven until a job of it was fast.** Slow and new ones together hold at most two workers, so an app can't take all three by making new regions. Within a window only one slow region runs at a time, or two of them would use up its share. A region that turns slow still has one free job.
- **The window in use is the one with the focus,** not the one under the pointer, so moving across others changes no priorities.
- **Other windows are updated within a number of nodes per frame.** An update is all or nothing: scene, input, solve and compose wait together, so input always meets the image it was meant for. The limit may be exceeded by the last one, so that every window fits.
- **A window with nothing to do is not looked at,** apart from checking that.
- **A thread of its own frees things,** not the workers: they only did so with the next job, which may never come.
- **Atlas pages are 256 px,** not 512, in 256 layers. That is the same 16 MB, but enough for a page for every window. Half of them are kept for first pages, so windows that grow don't keep others from opening. Glyphs above 250 physical px are stretched.
- **A client without a page is refused.** A window that shows no text would be worse, and harder to notice.

## Window management (milestone 8)

- **The stacking order is apart from the list of windows,** which stays sorted by session, for taking turns and for lookups.
- **The press that focuses a window reaches its content,** and windows without the focus hover, as on other desktops. A press beside all windows takes the focus away.
- **A new window takes the focus,** unless a button is held: then it opens below the window in use, so it can't interrupt a drag.
- **Covering is worked out anew in every frame.** That is a few comparisons per draw, and nothing can be out of date. Several windows can cover one together, or a cascade of many would all be drawn; for a draw, one box has to do it. Rounded, bordered and translucent boxes cover nothing.
- **Covered windows are still updated,** last in line, so that they are current when uncovered.
- **renderd draws the title bar,** outside of the app's area, so an app can neither fake nor hide it. The app only sends the words. Their glyphs are in the window's own atlas pages: a page per window more would halve the number of windows, and in a shared one apps could evict each other's titles.
- **Resizing a window counts as a gesture,** like dragging a wall in it: regions stay on their fallbacks until the button is released.
- **Close requests are counters in the header,** not events: the event ring may be full, and an app that does not read it is just the one to be closed. The app refuses by copying the counter. An app that refuses every time can't be closed.
- **Disconnecting shuts the socket down** from the render thread. The IPC thread then sees the client go as if it had left by itself.
- **Minimizing drops what can be made again without the app or a layout:** instances, and the shaped runs, which are freed elsewhere as a worker may hold their lock. The slots of the position table stay, as the layouts' instances refer to them.
- **The memory budget drops layouts of minimized windows only.** Then it also pauses their commits: nobody would lay them out. The app notices by its ring filling up, and nothing is lost.
- **Shaped runs are not counted.** A count would need the lock of the text, and they are bounded by what is on screen.
- **Alt and a digit restore a window** until there is a design for the dock, the taskbar and the like.
- **Round corners without a border** are smoothed only if the radius is not zero, so that neighbouring boxes still share their edges without a seam.
