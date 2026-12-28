# renderd handoff: milestone 3

Worker jobs per region, deadline wait, ladder, anti-flicker.

Repo `wanjawischmeier/uiexp`, branch **`engine-refactor`** (not `main`). Written against `5a34ab9` (chunk 2.3). `renderd-handoff.md` in the repo is still the design; this file adds the current state and what differs from it. Read both, then the source.

## 1. How to work with me

- Don't patch files in your sandbox, and don't compile or test. Give me Python programs as text that apply the changes, run from the repo root.
- Work in chunks that compile. I run each one and report back before you continue.
- Scripts check that files match what you read, and write nothing otherwise.
  - Convert CRLF to LF before hashing, and write LF. Some files in my working copy had CRLF although the repo has LF.
- For a small fix to a script you already gave me, tell me which lines to change instead of repeating the script.
- No backwards compatibility and no legacy fallbacks.
- Ask when an API or crate behaviour is uncertain (winit, wgpu 24, Taffy 0.17, Wayland).

## 2. State

Milestones 0 to 2 are done. All tests pass (`cargo test --no-fail-fast`), and demo3 behaves as described. `VERSION` is 9.

### The frame path today

1. Ingest thread: commit ring, decode, `SceneVersion::apply`, publish an `Arc<SceneVersion>` (`renderd/src/scene/`).
2. Render thread (`app.rs::redraw`): poll attach/detach, poll the scene inbox, take worker results.
3. `Scaffold::solve` (`layout/scaffold.rs`) when the scene or window changed. It produces `Placed { id, rect, clip, visible, region }` in paint order, without allocating.
4. `frame::compose` (`frame/compose.rs`) draws the scaffold boxes and moves the latest region content into them, clipped to each box.
5. Submit one job holding **all** region boxes (`worker/mod.rs`). Latest wins, one mailbox slot.
6. Draw and request the next redraw. There is no waiting and no deadline.

The worker flattens each region (`flatten_from`), shapes all texts of the job in one call, runs `layout_region`, and returns `LayoutResult { version, regions: Vec<RegionLayout>, atlas }` in region-local coordinates.

The only fallback so far: old content is clipped to the new box.

### Decisions that differ from or add to `renderd-handoff.md`

- Variable bindings were removed.
- `WireBehavior` and the SDK's program recording remain, but commits can't carry behaviours until milestone 4.
- State variables are stored, but nothing reads or writes them. Their write and ack rules wait until behaviours exist.
- demo3's view is still a single module.
- Hidden nodes keep their space, also in scaffolds. Hidden regions are still laid out, so showing one takes one frame.
- A text node directly under a scaffold is a region. So is a flex root.
- The root always fills the window.
- App-placed containers are not on the wire before milestone 5.
- Clipping is per instance (vertex shaders shrink the quad), not by scissor.
- Caps added: `MAX_REGIONS = 64`, `MAX_SIZE`, `MIN_WEIGHT`, `MAX_WEIGHT`.

See also "Scaffolds and regions" at the end of `DECISIONS.md`. `ARCHITECTURE.md` is out of date and gets rewritten once the work has landed.

## 3. Milestone 3 scope

From `renderd-handoff.md`, sections 4 and 11:

- Jobs per dirty region, latest wins per region, one worker.
- Deadline: `next vblank - estimated draw cost - safety margin`. Wait with `recv_timeout` only while current jobs are pending.
- Ladder per region: (1) final, (2) previous solve with the same box, (3) `Skeleton`, `ClipOld` or `Blank`.
- Anti-flicker.
- Late results are cached and used if their inputs still match.
- Stats: add missed deadlines, rung shown per region, job latency.
- Unit tests for ladder selection. Extend demo3 with a heavy text region using `Skeleton` and another using `ClipOld`.

## 4. Traps in the current code, and their agreed solutions

These have to be handled when jobs become per region.

1. **Shaping cache.** `TextEngine::shape_texts` ends with `self.shapes = next`, keeping only the runs of the latest call. One call per region would evict every other region's runs.
   - Solution: one shared map from shaping key to run, plus a list per region of the runs its last job used.
   - After a job, replace that region's list, forget the lists of removed regions, and drop runs no list refers to. An atlas reset clears everything.
2. **Atlas.** There is one atlas per `LayoutResult`, and compose assumes every region's UVs refer to it. `AtlasImage::gen` bumps both when glyphs are added (old UVs stay valid) and on reset (old UVs are invalid).
   - Solution: split it into a revision and an epoch.
   - A reset (atlas full, or scale change) invalidates the cached content of *all* regions, so they all get new jobs.
3. **No per-region content version.** `SceneVersion` only has a global `seq`, so every commit would dirty every region.
   - Solution: ingest stamps a revision on each region when something in its subtree changes: node, text, child order, insert, remove, move in or out.
4. **Delay variable.** `RENDERD_LAYOUT_DELAY_MS` sleeps once per job. demo3 has 11 regions, so a 700 ms delay becomes about 8 s for all of them.
   - Solution: make it possible to slow down only chosen regions.
5. **Job order.** Hidden regions are solved too.
   - Solution: visible regions go first.
6. **Frame timing.** `dropped_frames` assumes 60 Hz, `desired_maximum_frame_latency` is the default, and acquire happens inside `gfx.render`, after compose.
   - Solution: count missed frames against the estimated refresh period, set the latency to 1, and check how acquire blocking affects input age before placing the wait.
7. **Under `SCHED_FIFO`.** The worker runs at normal priority.
   - Solution: the render thread blocks in the wait and never spins. Keep the spin guard.
8. **Paint-only changes.** demo3 changes a region root's colour every tick, and compose already draws that box from the newest scene.
   - Solution: a region root's own paint properties (fill, border, radius, visibility) don't bump its content revision. Text colour and anything on descendants do.

## 5. Decisions for milestone 3

### Skeletons

A skeleton is the placeholder drawn inside a region's box at rung 3. It is an extra child of the region, marked as its skeleton:

```
root (scaffold row)
├─ sidebar (region)
└─ main (region, flex)
   ├─ skeleton (marked; scaffold column)
   │  ├─ title bar   (fixed 24)
   │  └─ card grid   (uniform grid with grey boxes)
   └─ real content   (flex, with text)
```

- The worker lays out the real content and ignores the skeleton.
- At rung 3 the render thread solves the skeleton inside the region's current box and draws it instead of the content, in the same frame.
- At most one skeleton per region, as a direct child.
- Inside it are only scaffold containers and plain boxes: no flex, no text. Overflow is clipped.
- Its boxes don't count as regions, but they count towards `MAX_NODES`.
- A region that is a single text node has to be wrapped in a box to get a skeleton.
- Validation enforces these rules. They are the only exception to "no scaffolds inside a region".

### Other decisions

- **Default fallback:** `Skeleton` if the region has one. Without a skeleton and without a stated choice, `ClipOld`.
- **New region with no content yet:** rung 3 (`Skeleton`, else `Blank`).
- **Gestures before milestone 4:** a window resize counts as input for the quiet-frames rule (3 frames). Leave a gesture begin/end hook for milestone 4.
- **`ClipOld` and clicks:** there is no hit-testing yet. Record the rung per region now, and enforce it when hit-testing lands.
- **Vblank estimate:** monitor refresh period counted from frame start, with an env override for the frame budget. Confirm the winit 0.30 refresh-rate API before using it.

## 6. Suggested chunks

1. Per-region content revision in ingest, atlas epoch and revision, shaping cache that survives per-region calls.
2. Per-region mailbox, jobs and results, with per-region caching on the render thread.
3. Ladder selection as a pure module with tests, plus the fallback choice on the wire and in the SDK.
4. Deadline estimate, `recv_timeout` wait, new stats.
5. Anti-flicker, demo3 additions, `DECISIONS.md` notes.

## 7. Known gaps, not yet addressed

- A rejected commit stops ingest, and the app isn't told.
- The scene and result handoffs use std channels, which aren't guaranteed lock-free. Milestone 3 waits on the result channel, so this gets more relevant.
- The render thread can still end up freeing scene data (on detach, or when replacing a queued layout job). Per-region mailboxes are a chance to fix the second case by handing replaced jobs back to the worker.
