# renderd handoff: milestone 4

New program model and SDK, concurrent behaviours, templates, drag path A, easing.

Repo `wanjawischmeier/uiexp`, branch **`engine-refactor`** (not `main`). Written against `e1c6a05` (chunk 3.5). `renderd-handoff.md` is still the design; this file adds the current state and what differs from it. Read both, then the source.

## 1. How to work with me

- Don't patch files in your sandbox, and don't compile or test. Give me Python programs as text that apply the changes, run from the repo root.
- Work in chunks that compile. I run each one and report back before you continue.
- Scripts check that files match what you read, and write nothing otherwise. Convert CRLF to LF before hashing, and write LF.
- For a small fix to a script you already gave me, tell me which lines to change instead of repeating the script.
- No backwards compatibility and no legacy fallbacks.
- Ask when an API or crate behaviour is uncertain (winit, wgpu 24, Taffy 0.17, Wayland).

## 2. State

Milestones 0 to 3 are done. `VERSION` is 10. Tests passed up to 3.4, and the fallback behaviour looks right in a VM without hardware acceleration and without vsync. Budget constants are not tuned yet; I'll do that later.

### Frame path (`renderd/src/app.rs::frame`)

1. Acquire the surface (first, so blocking there doesn't age the state).
2. Take the newest scene, then finished region results.
3. Scaffold solve and `RegionCache::update` if the scene or window changed.
4. Post one job per region that needs one (latest wins per region, visible first, one worker).
5. Wait with `recv_timeout` for visible, unheld, pending regions until `start + budget` (`frame/deadline.rs`).
6. Release anti-flicker holds if input has settled, compose (`frame/compose.rs`, ladder in `frame/ladder.rs`), draw.

Ingest is its own thread per session and publishes immutable `Arc<SceneVersion>`s. Text shaping and the atlas live on the worker (`rev` and `epoch`, see `DECISIONS.md`).

### Added in milestone 3 that the design doesn't say

- Skeletons: `FLAG_SKELETON`, direct child of a region, scaffolds and empty boxes only, inside the region's padding.
- `WireNode::fallback`: `AUTO`, `CLIP_OLD`, `BLANK`.
- Content revisions per region, stamped by ingest with the commit's `seq`.
- `frame::Quiet` has `begin_gesture` / `end_gesture`, unused so far.
- Each region's rung is recorded (`RegionCache::shown`).

## 3. Milestone 4 scope

From `renderd-handoff.md`, sections 5, 6, 7, 8A and 11:

- Program model with typed registers, comparisons, `select`, bounded queries, behaviour-local state, guarded effects and `on_move` / `on_release` / `on_cancel`. Delegated drag and click.
- Behaviours in commits, SDK builders, events back to the app, `ack_seq`.
- Several behaviours at once, one writer per variable, pointer gestures preempt. Sticky values until acked, revert on cancel.
- Hit-testing. Clicks are disabled on a region showing `ClipOld`.
- Templates with capped instance slots.
- Drag path A (`preview_move`), position easing.
- demo3 features from section 12, except the dashboard page (milestone 5).

## 4. What exists to build on, and what has to go

| Piece | State |
|---|---|
| `proto/src/program/` | Divider-slice ops only, float registers. `Prop` still has layout properties and lease wording. `validate` talks about islands and cuts. |
| `proto/src/scene/behavior.rs` | `WireBehavior` (1024 bytes, pinned). No patch can carry it. |
| `sdk/src/record/`, `behavior.rs` | Tape recording, `Sym`, `on_drag` / `on_click` / `on_press`. |
| `proto/src/event.rs` | Only `BehaviorEnded`, in a ring that **overwrites** old entries. The client never reads it. |
| `sdk/src/client/commit.rs` | `ack_seq` is always 0. |
| State variables | Stored by ingest, read and written by nobody. |
| Input | `app.rs` keeps mouse position and buttons. No hit-testing, no `input/` module. |
| demo3 | One view module, driven by a 500 ms timer. |

## 5. Traps in the current code

These are from reading the code; none has a solution agreed with me yet.

1. **Region layouts carry no node ids.** `RegionLayout.rects` is in flatten order, and hidden nodes are only transparent. Hit-testing, queries, colour overrides and translation all need id and visibility per rect.
2. **Colours are baked in by the worker,** including glyph colours. "Hover colour next frame while the worker is busy" needs an override applied at compose.
3. **Translate and raise don't fit compose.** Region content is appended contiguously and clipped to its box, and glyph batches are positions in the rect list. A dragged card has to leave the clip and draw last, with its text.
4. **The scaffold solve reads `WireNode` directly.** A wall drag needs size overrides consulted there.
5. **Order previews are a new layout input.** `Inputs` is `(rev, w, h, scale)`. It needs an order revision, and the job needs the preview order. The same box then gives `Previous`, which is what we want.
6. **renderd has no way to change the scene.** Only ingest applies patches, it rejects any `seq` not above the last one, and revisions reuse `seq`. Template instances need a path from the render thread to ingest and a revision counter that is separate from the app's `seq`.
7. **Events that must not be lost** need a ring with a consumer index and back-pressure. The render thread can't block on it.
8. **Escape exits renderd** (`app.rs`). It is meant to cancel drags.
9. **One worker stalls everything behind a slow region.** With 700 ms delays on two demo3 regions, the header and card grid (not delayed) lagged too, with job latency up to 1.8 s. A drag preview would lag the same way. This needs either priority for the dragged region (which still waits for the running job) or a pool, which needs the glyph atlas ownership decision.
10. **Input arriving while the frame waits** is only handled next frame.

## 6. Observations from milestone 3 (tuning, deferred)

VM, software rendering, 60 Hz reported:

- Without delay: about 79 fps, budget 4.2 to 5.7 ms, 0 or 1 missed deadlines per second. A sidebar toggle sometimes shows one fallback frame.
- With the delay: fps fell to 53 to 66. Likely cause: the draw estimate (which includes a `present` of 7 to 11 ms) is capped at half a period, so the budget never goes below a quarter period (4.2 ms), even when waiting that long misses the frame. Check this on real hardware.

## 7. Known gaps, carried over

- A rejected commit stops ingest, and the app isn't told.
- std channels aren't guaranteed lock-free, and the render thread now blocks on one.
- The render thread can still free scene data on detach.
- Hidden regions' jobs can starve while visible regions keep changing.
- `ARCHITECTURE.md` is out of date and gets rewritten once the work has landed.

## 8. Questions to settle first

- Instruction encoding for typed registers and effects. Check it against: reorder, swap, kanban, drop-to-delete, axis-locked drag, wall resize.
- What do queries return for a region on a fallback rung?
- Worker pool now, or priority only (trap 9)?
- Where does quitting renderd go (trap 8)?

## 9. Suggested chunks

1. Program model: types, ops, validation, evaluation, with tests. Delete the old one.
2. Behaviours in commits, SDK builders, event ring, acks.
3. Node ids in region layouts, hit-testing, input module, behaviour runtime, colour and visibility overrides.
4. Translate and raise, queries, `preview_move`, sticky values and cancel.
5. Templates, easing, demo3.
