# Task: implement the new renderd engine design, with a refactor

This message is the current design. Where it disagrees with `ARCHITECTURE.md`, `DECISIONS.md` or the existing code, this message wins. Rewrite `ARCHITECTURE.md` once the work has landed. I am attaching the source; read it before writing code.

## 0. Working agreement

- Do not run `cargo check`, tests or compile. I run them and report the output.
- Give code as text. New files in full; existing files as changed sections only.
- Ask when an API or crate behaviour is uncertain (winit, wgpu 24, Taffy 0.17, Wayland). I can look up docs.
- Work one milestone at a time (section 11) and wait for my build results before the next.
- Items marked **[proposal]** have not been discussed with me in detail. Raise problems with them before building on them.

## 1. Goal and guarantee

renderd (daemon) lets apps present full desktop UIs without being able to make renderd drop frames.

- **renderd's promise:** a frame is delivered on time. It never waits without a timeout on layout or on an app.
- **The app developer's job:** get final content into those frames as fast as possible (scaffolds, preloaded subtrees, cheap layouts).
- A heavy layout makes *content* late, never the frame. What is shown is always consistent, never half-solved.
- An interaction must not require the developer to write a second code path for "renderd was busy".
- This holds only if **input handling + behaviour evaluation + scaffold solve + compose + draw** always fit in a frame. All of these are capped by counts. The caps must be measured on the slowest target hardware. Desktop Linux is not hard real-time, so misses can be made rare, not impossible.

## 2. Out of scope now

Multi-window management, per-app CPU isolation, cgroups, separate layout processes, custom layout code inside renderd, text input, virtualization, popups/anchoring, tree expand/collapse as a primitive, video/canvas surfaces. Do not block them, and do not half-build them: validation rejects what is not implemented.

## 3. Scene model

- A **retained tree** with stable app-assigned node ids, updated by **patches** (insert, remove, move, set properties, set child rects), not by full snapshots.
- A patch batch is one atomic **commit** with a sequence number.
- Each node declares how its children are laid out:

| Kind | Solved by | Rule |
|---|---|---|
| Scaffold row/column | render thread | distribute by fixed size / weight / min / max |
| Scaffold uniform grid | render thread | column count from width and min cell width; fixed cell height |
| Scaffold stack/overlay | render thread | each child gets the parent box or a fixed inset |
| Content (flex) | layout worker | Taffy flexbox with text |
| App-placed | app | the app supplies each child rect, relative to the parent |

- **Scaffold boxes are binding.** Sizes flow downwards only. No text, no measuring, no parent size depending on children. A single bounded pass.
- A **region** is a content or app-placed node whose own box comes from the scaffold. It is the unit of worker jobs, caching, fallback and anti-flicker. Its contents can never change its box.
- Content that does not fit a box is **clipped**. Clipping is now required.

Scaffold distribution (a sketch, never compiled):

```rust
pub struct Item { pub weight: f32, pub min: f32, pub max: f32 } // fixed: weight 0, min == max

/// Assumes validated input: finite, non-negative, weight 0 or within 0.01..=100.
/// `avail` is the parent size minus padding and gaps, clamped to >= 0.
pub fn distribute(avail: f32, items: &[Item], out: &mut [f32]) {
    let size = |i: &Item, u: f32| (i.weight * u).min(i.max).max(i.min);
    let smallest = items.iter().map(|i| i.weight).filter(|w| *w > 0.0).fold(f32::INFINITY, f32::min);
    let (mut lo, mut hi) = (0.0, if smallest.is_finite() { avail / smallest } else { 0.0 });
    for _ in 0..32 {
        let mid = 0.5 * (lo + hi);
        if items.iter().map(|i| size(i, mid)).sum::<f32>() > avail { hi = mid } else { lo = mid }
    }
    for (o, i) in out.iter_mut().zip(items) { *o = size(i, lo) }
}
```

Dragging the wall between siblings A and B writes A's fixed size, `clamp(mouse - a.start, a.min, a.size + b.size - b.min)`, and B takes the rest of that pair. Other siblings do not move.

## 4. Frame loop and degradation ladder

```text
1. take the newest applied scene version (pointer swap)
2. collect finished worker results (non-blocking)
3. input -> behaviours -> state variables
4. solve the scaffold
5. submit jobs for dirty regions (latest wins per region)
6. wait with recv_timeout until the deadline, while current jobs are pending
7. per region pick a rung, compose, draw, present
```

`deadline = next vblank - estimated draw cost - safety margin`.

**Ladder per region:**

1. **Final:** a solve matching the current inputs (box size, content version, order and other state it depends on).
2. **Previous solve, same box:** only order or content changed. Keep showing it until the new one arrives. This is not a degradation and does not trigger anti-flicker.
3. **The box changed and no matching solve exists.** The developer chooses per region:
   - `Skeleton` (default when supplied): the app's shaded placeholder nodes, laid out by scaffold rules.
   - `ClipOld`: old content clipped to the new box, clicks disabled.
   - `Blank`: background only.

**Anti-flicker:** per region, once it has shown rung 3 during a gesture it stays there until the gesture ends. Without a gesture (for example a key press), upgrade after input has been quiet for a few frames (start with 3).

**Late results** are cached and used if their inputs still match. A result for slightly older order state from the same drag is still worth showing if the box matches.

**Threads:**

- Render thread (winit, `SCHED_FIFO`): steps 1-7 only. No blocking locks shared with other threads, no unbounded loops over uncapped data, no allocation spikes, and large objects are freed elsewhere.
- Ingest thread: reads the commit ring, validates, applies patches, publishes an immutable scene version. **[proposal]** chunked copy-on-write storage so that publishing is cheap and the render thread only swaps an `Arc`; old versions go back to this thread to be dropped.
- Layout worker(s), normal scheduling class (`SCHED_RESET_ON_FORK` already ensures that; keep it). A job is self-contained: region id, box, immutable scene version, relevant state. No shared mutable data, so it could move to another process later. Start with **one** worker and a per-region mailbox. A pool comes later, because `TextEngine` and the glyph atlas need an ownership decision first.
- A Taffy call cannot be interrupted. Stale jobs are skipped before they start.

No separate compositor thread is needed while there is one window.

**Vblank estimate (open, needs measuring):** wgpu 24 gives no deadline callback. **[proposal]** start with the monitor refresh period counted from frame start, an env override for the frame budget, and `desired_maximum_frame_latency = 1`. Check how acquire blocking and winit's redraw scheduling affect input age before choosing where in the loop to wait. Keep the existing spin guard.

## 5. State, ownership, acks

- renderd owns small **state variables** that behaviours write and layout/draw read: numbers, visibility, colours, child-order previews, visual translation.
- One writer per variable at a time. Pointer-driven gestures preempt. Different variables can be written by different behaviours at once; the old one-layout-lease rule is gone.
- After a gesture, values stay **sticky** until a commit acknowledges the end event (`ack_seq`), then the app's values win. On cancel they revert.

## 6. Interactions

| Interaction | Handling |
|---|---|
| Show, hide, partial swap | flip visibility of a preloaded subtree |
| Translate (later: scale, opacity) | GPU/draw only; hit-testing uses the same transform |
| Colour, fill, border colour | instance data, next frame |
| Resize or rearrange scaffolded regions | scaffold solve + ladder |
| Drag and drop | translate the grabbed node in an overlay; see section 8 |
| Add or remove elements | instantiate a preloaded **template** into a scaffold or region |

**Templates:** each declares its scaffold size (fixed, fill or weight) so its first position is final. If the size is genuinely unknown, the app spawns it in an overlay or holding container and moves it later. Instances are capped; when slots run out the action is visibly disabled. **[proposal]** renderd assigns instance ids from a reserved range, reports them in an event, and the app adopts that id in its acking commit.

## 7. Behaviour model

The current programs (straight-line arithmetic writing to fixed node ids) are not enough. Keep the principles: flat instructions, single forward pass, no loops or jumps, validated once, never panics, known maximum cost.

Add:

- **Triggers:** pointer drag, click, key press. **Delegated** drag/click on a container, where `pressed` is the hit child.
- **Typed registers:** number or node. Validation checks types.
- **Comparisons, boolean ops, `select`.**
- **Bounded queries** against the layout on screen: `child_at(container, x, y)`, `container_at(x, y, tag)`, `over(node)`, `prev_sibling`, `side_of`, `exists`. Each is charged by the container's child cap.
- **Behaviour-local state:** `load` / `store`, a few slots.
- **Guarded effects** (`when(cond)`): `set_var`, `set_visible`, `set_color`, `translate`, `raise`, `preview_move`, `instantiate`, `emit`.
- **Phases:** `on_move`, `on_release`, `on_cancel`.

API sketch (does not exist yet):

```rust
on_drag_child(GRID)
    .on_move(|g| {
        let card = g.pressed();
        g.translate(card, g.pointer_dx(), g.pointer_dy());
        g.raise(card);
        let over = g.child_at(GRID, g.pointer_x(), g.pointer_y());
        let entered = over.exists() & over.ne(g.load(LAST)) & over.ne(card);
        g.when(entered).preview_move(card, g.side_of(over, card), over);
        g.store(LAST, over);
    })
    .on_release(|g| g.emit(MOVED, [g.pressed(), g.prev_sibling(g.pressed())]))
```

Details the implementation must get right:

- `child_at` tests layout slots, not the translated visual.
- `translate` must compensate when the dragged card's own slot moves, so it stays under the pointer.
- With varied card sizes, a reflow can put a different card under a still pointer and cause oscillation. Require pointer movement since the last reorder, and test this.
- Comparisons are on explicit ops, not Rust `PartialOrd` / `PartialEq`.

## 8. Drag and drop: two paths, one gesture model

**A. renderd-side (lists, flex grids, kanban).** The behaviour only decides order (`preview_move`). The layout worker computes positions from the whole order (never a delta, so jobs can be skipped). Until a result arrives the other cards stay put. No app involvement during the drag. Uniform fixed-size grids can be done by the scaffold in the same frame.

**B. App-side (custom algorithms such as dashboard compaction).** The container is app-placed.

```text
renderd -> app   intent { gesture, seq, card, pointer }     latest wins
app -> renderd   patch  { gesture, answers_seq, rects }
renderd -> app   drop   { gesture, seq, card, pointer }     must not be lost
app -> renderd   patch  { gesture, answers_seq, rects, ack }
```

renderd rejects answers to an old gesture and ignores the app's rect for the card being dragged. Slightly lagging intermediate answers are shown. If the app stalls, the grabbed card still moves, others stay, and after the drop it stays where released until the final patch (optional developer timeout snaps it back).

**Position easing:** per container, opt-in. New positions are approached from where the node is drawn, by visual translation only.

## 9. IPC

- Keep the UNIX socket handshake, the sealed memfd and `SO_PEERCRED`. Socket EOF stays the liveness signal.
- App to renderd: an **SPSC commit ring** of patch batches. Commits must not be lost, so this is not latest-wins. A full ring is back-pressure on the app, never on renderd.
- renderd to app: an event ring for must-not-lose events (ends, drops, emits), and a latest-wins slot for intents.
- **[proposal]** eventfds passed in the handshake to wake the app and the ingest thread. Demos currently poll on a timer, which is useless for path B.
- The app can scribble on the mapping at any time: copy, then validate; bound every length, offset and retry. No unwraps or unchecked indexing on wire data.

## 10. Refactor

Delete: the legacy flat-rect path (`Shm::commit`, `read_scene`, `Scene`), the island, leases, freeze fallbacks and cuts, the tail/hold, the full-snapshot seqlock (once patches work), `gesture.rs`. Keep the tests that still apply and move them with their code.

```text
proto/src/
  lib.rs            re-exports, VERSION
  caps.rs           every MAX_* in one place
  clock.rs
  socket.rs         Hello, fd passing, socket_path, peer_cred
  shm/              mod.rs (create/map/seal), header.rs, ring.rs (new), slot.rs (latest-wins)
  scene/            mod.rs, node.rs, layout_spec.rs (new), text.rs, behavior.rs,
                    patch.rs (new), index.rs, validate.rs
  program/          mod.rs, ops.rs, wire.rs, eval.rs, validate.rs
  event.rs          events and intents

sdk/src/
  lib.rs
  record/           mod.rs, tape.rs, sym.rs, node_sym.rs (new), effects.rs (new)
  behavior.rs       builders and triggers
  scene/            mod.rs, builder.rs, node_spec.rs, template.rs (new), patch.rs (new)
  client/           new: mod.rs (attach, reconnect), commit.rs, events.rs
                    (replaces the code duplicated in the demos)

renderd/src/
  main.rs           args and startup only
  app.rs            winit ApplicationHandler, wiring only
  platform/         mod.rs, elevate.rs, rt.rs, signals.rs
  ipc/              mod.rs, accept.rs, session.rs, ingest.rs (new)
  scene/            new: mod.rs (retained store), apply.rs
  state/            new: mod.rs, vars.rs, sticky.rs (acks)
  input/            mod.rs, pointer.rs, keyboard.rs, hit.rs
  behavior/         new: mod.rs, runtime.rs, query.rs, effect.rs
  layout/           mod.rs, scaffold.rs (new), flex.rs, style.rs
  worker/           mod.rs, mailbox.rs, job.rs
  frame/            new: mod.rs, deadline.rs, ladder.rs, compose.rs, stats.rs
  text/             mod.rs, shape.rs, linebreak.rs, place.rs, atlas.rs
  gfx/              mod.rs, device.rs, rect.rs, glyph.rs, clip.rs (new), rect.wgsl, glyph.wgsl
```

Where existing code goes:

| Old | New |
|---|---|
| `proto/lib.rs` | `shm/`, `socket.rs`, `clock.rs`, `event.rs`; the `Rect` GPU instance type to `renderd/gfx/rect.rs` |
| `proto/scene.rs` | `scene/`; scope and fallback logic deleted |
| `proto/program.rs` | `program/` |
| `sdk/lib.rs` | `record/`, `behavior.rs`, `scene/` |
| `renderd/main.rs` | `app.rs`, `input/`, `frame/`, `state/`, `platform/signals.rs` |
| `renderd/layout.rs` | `layout/flex.rs`, `layout/style.rs`; island deleted |
| `renderd/worker.rs` | `worker/`; draw-list building to `frame/compose.rs` |
| `renderd/text.rs` | `text/` |
| `renderd/gfx.rs` | `gfx/` |
| `renderd/ipc.rs`, `elevate.rs`, `rt.rs` | `ipc/`, `platform/` |

**Old demos:** `app` and `demo2` are not updated and will stop compiling after milestone 1. Then remove them from workspace `members`, add them to `exclude`, and point `snapcraft.yaml` at `demo3`. Add `demo3` to `members`.

## 11. Milestones

0. **Pure refactor:** move code into the new layout with no behaviour change. Skip files that are only new features. All tests pass and both old demos still run.
1. Retained scene, commit ring, patches, ingest thread, state variables; start `demo3`.
2. Scaffold solver, regions, clipping.
3. Worker jobs per region, deadline wait, ladder, anti-flicker.
4. New program model and SDK, multiple concurrent behaviours, templates, drag path A, easing.
5. Intents and drop events, app-placed containers, drag path B.

Extend `demo3` with each milestone, and add unit tests for the scaffold solver, patch validation, ring handling, program validation and ladder selection.

## 12. demo3

```text
demo3/src/
  main.rs, model.rs, behaviors.rs, compact.rs (custom layout)
  view/ mod.rs, shell.rs, flex_page.rs, dashboard_page.rs
```

| Feature | Passes when |
|---|---|
| Flex grid of cards with varied sizes and text, drag to reorder | grabbed card tracks the pointer; others reflow; no oscillation; order survives release |
| Dashboard page, app-side compaction, drag cards | same feel; with an app stall the grabbed card still moves |
| Tabs switching the two pages | partial swap in one frame |
| Draggable sidebar wall | boundaries follow the pointer every frame |
| Heavy text region with `Skeleton`, another with `ClipOld` | with `RENDERD_LAYOUT_DELAY_MS` set, frames stay on time and regions do not flicker |
| "Add card" button and shortcut, using a template | appears next frame; works during a sidebar drag |
| Key-toggled overlay | works during any drag |
| Hover/press colour changes | next frame even while the worker is busy |
| Escape during a drag | everything reverts |
| `--stall` flag | renderd keeps animating and handling renderd-side interactions |

Keep renderd's frame stats and add: missed deadlines, rung shown per region, and job latency.

## 13. Open questions to settle as we go

- How to estimate the vblank and where in the winit loop to wait.
- Cap values (nodes, regions, running behaviours, template slots). you can just set them to smth for now, I will tune them later
- Instruction encoding for typed registers and effects. Before fixing it, check it against: reorder, swap, kanban, drop-to-delete, axis-locked drag, wall resize.
- Glyph atlas ownership once there is more than one worker.
