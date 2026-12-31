# renderd handoff: milestone 5-7

Repo `wanjawischmeier/uiexp`, branch **`engine-refactor`** (not `main`). Clone it into your sandboxed environment. `renderd-handoff.md` is still the design; this file (can also be found in the repo as `renderd-handoff-m5-7.md`) adds what differs from it. Read both, then the source (not in advance, only when you need specific source sections for your current chunk).

## 1. How to work with me

- Work in chunks that compile.
- don't compile or test yourself. Patch any changes you want to make in your sandbox, then run `git diff --binary HEAD > changes_chunk_x.patch` (ensure to add untracked new files before running that command, for example with `git add -A`)
- Then output the patch file to me. I will then run it in the actual dev environment and report back before you continue
- No backwards compatibility and no legacy fallbacks.
- Ask when an API or crate behaviour is uncertain (winit, wgpu 24, Taffy 0.17, Wayland).

## Non-focussed windows

Change the pool's rules. No fixed set of workers guarantees a free one after a focus switch, because a running solve can't be stopped. Frames stay on time, but new content can be late by the length of a running job.

For M6, I'd make these changes:

- **Limit each window to 2 of the 3 workers**, and background windows to fewer if the stress test calls for it.
- **Take jobs by focus, then visibility, then round-robin by window.** Today's queue gives a window with more regions more turns.
- **Track "slow" per window, not only per region.** A newly slow region gets one free pass, so an app that keeps creating regions can occupy all three workers.

## Where the guarantees would break

The first three are things the recommendation misses or underplays.

1. **Identity collides across clients.** `Handle { id, generation }` is only unique within one scene, and generations restart at 1. The mailbox and text engine are keyed by it. `retain_regions` would also evict other windows' text, since it checks against a single scene.
2. **The atlas is shared.** A clear drops all cached content, so one app with churning text could push every window to its fallback. I'd give each window its own atlas and shaping cache and share only the fonts. That also removes text-lock contention between windows.
3. **The frame wait and anti-flicker are global.** `wait_for_layout` waits for every visible region, so one slow background window would use up the budget every frame. Wait only for the focused or interacted window. `Quiet` should also be per window.
4. **Render-thread work multiplies.** Per-scene caps times N windows is not a bound, and the GPU buffers are sized for one scene. I'd cap the number of *visible* windows and measure that worst case. A shared node pool would let one app get another's commit rejected.
5. **Disconnects and idle cost.** The render thread can free a whole scene on detach, which would now hitch other apps. Each client also adds an ingest thread waking every 1 ms, plus memory pinned by `mlockall`.

## Order of milestones

M5's features can stay as designed. The one change is to **extract the per-window state first**, so drag path B isn't written into `App` and then moved. For the same reason, make behaviour and intent coordinates window-local now. I'd keep one window per connection through M7, so the wire needs no window ID yet.

**M5: App-placed layout**
1. Pure refactor: per-client state into a `Window` struct, window-local coordinates.
2. Protocol and SDK: app-placed containers, child rects, intent slot, drop event.
3. Runtime: drag path B, stale-answer rejection, stall handling.
4. demo3 dashboard and compaction; rewrite `ARCHITECTURE.md`.

**M6: Multiple clients, in fixed tiles**
1. Globally unique keys, per-window atlas and shaping cache.
2. Several sessions, composition and input routing per window.
3. Scheduler rules, wait policy, per-window anti-flicker.
4. Visible-window cap, off-thread freeing, futex wake for ingest, stress test.

**M7: Window management**
1. Stacking, focus, pointer capture.
2. Move and resize.
3. Decorations, close requests.
4. Minimize, dormant hidden windows, stress test again.
