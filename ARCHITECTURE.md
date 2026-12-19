# Renderer: architecture and philosophy

Read this first. It explains what the engine is for, the guarantee it exists to provide, and the rules that keep that guarantee intact. The "Decision summary" doc holds the detailed decisions and an uncompiled data-type sketch. Where the two disagree, this doc wins (see "Known drift" at the end).

## 1. What this is

An experimental desktop UI renderer split into two processes:

- **`renderd`** (the daemon) owns the window, the GPU context, input, layout and the frame loop. It runs pinned in RAM (`mlockall`) at `SCHED_FIFO`, vsync-locked.
- **The app** holds all logic and state. It describes the UI as a scene and sends it to the daemon through shared memory plus a UNIX socket.

The goal is a **CPU-cost guarantee for frame-bound work**, while still allowing general desktop-style UIs (lists, dashboards, split panes, windows, overlays, text). Where the two goals conflict, the guarantee wins and the developer gets an explicit, discoverable concession. GPU and shader cost guarantees are out of scope for now.

## 2. The guarantee, defined precisely

**Everything the render thread does between two vsyncs has a cost bounded by compile-time constants (counts), enforced by validation at submission time. It never depends on app-supplied data volume, app behavior, or timing.**

- It is stated in **counts, not wall time**: ops per program, nodes per scene, nodes per lease, cuts, layers, reactions, effects per reaction, keys per track. The caps are hardcoded rough guesses (`caps`, `MAX_*` in `proto`) that get tuned by experiment so that the worst case fits a frame on reference hardware.
- **Frame-bound work** means anything the render thread executes per frame or per input event: ingesting a snapshot, applying a worker result, hit-testing, evaluating behavior programs, relayouting a leased island, evaluating bindings, flattening to a draw list.
- Anything with unbounded or data-dependent cost (custom layout, queries, text shaping, resource loading, app logic) runs in the **app** or on the **layout worker**. Its results come back **versioned** and are applied at a frame boundary with bounded work.
- The guarantee is about the daemon's own frame work. It does not promise the app is fast. It promises the app being slow can never make a frame late.
- **Over-cap input never fails at runtime on the render thread.** It is rejected when it arrives, with a reason the developer can see, or it demotes deterministically (for example an oversized lease scope becomes frame-only).

## 3. Principles

1. **Guarantee by construction.** Bounded work comes from the design (bounded interpreters, fixed-size snapshots, caps), not from monitoring or luck.
2. **The render thread never waits.** No blocking locks, no blocking IO, no waiting on the worker or the app. Handoffs are latest-wins snapshots, bounded queues or `try_*` operations. If something isn't ready, the frame uses the previous value.
3. **The daemon is a bounded interpreter of untrusted data.** Behavior programs are flat arrays of fixed-size ops: single forward pass, operands refer to earlier results, no loops, no jumps, validated on arrival, sanitized in evaluation (never panics, non-finite becomes 0). Programs only produce numbers.
4. **The app owns logic, the daemon owns latency-critical presentation.** If something needs search, custom layout, data, or arbitrary logic, it lives in the app and reaches the daemon as concrete data (ids, numbers, pre-submitted subtrees).
5. **What you see is what you click.** Input resolves against the snapshot that is displayed, never against newer app state. The app reconciles afterwards.
6. **Explicit ownership.** A lease owns specific node properties while a behavior runs. Worker results never overwrite leased properties. After a behavior ends, its final values stay as sticky overrides until the app acknowledges the end event.
7. **Deterministic degradation.** Over-cap means a defined fallback and a visible diagnostic (dev builds), not undefined behavior.
8. **Concessions are explicit and legible.** Cuts, declared sizes for async resources, pre-submitting overlays: the developer chooses these knowingly, and the cost is visible in the API. No hidden magic (for example no built-in FLIP; a per-node layout-apply hook snaps by default and the developer opts in to easing).
9. **Seams over half-features.** Deferred features get a clear seam (`flatten(scene)`, reserved node kinds that validation rejects). Do not half-support something. Reject it until it can be done within the guarantee.
10. **Reuse mechanisms.** One program model for gestures and motions. One ack plus sticky-override mechanism for gestures and reactions. One hold mechanism for async results. Prefer extending these over adding parallel ones.
11. **Identify things by key, never by position.** Node ids are app-assigned and stable across commits, derived from domain keys. This is what makes the races below tractable.
12. **The developer API must be intuitive.** Developers write a plain function from app state to a scene. They should not need to know which side something runs on.

## 4. Architecture

### Processes and threads
- **Render thread** (winit event loop, `SCHED_FIFO`): frame-bound work only (see frame order).
- **IPC thread** (in the daemon): accepts the app, handles the socket, and sends events to the app. The render thread hands events to it through a bounded non-blocking queue.
- **Layout worker** (in the daemon): runs full Taffy layouts and, later, text shaping and rasterization. Its mailbox is a single slot with buffer recycling, not a queue; jobs are latest-wins and cancellable. Each result is a complete `Displayed` bundle (snapshot, index, solved layout, draw list, visibility, pre-resolved behaviors); the render thread reads only that, and the newest commit is just a staging buffer for the next job. Results apply if newer than what is displayed and not below the hold version.
- **App process**: everything else.

### IPC
- A sealed memfd, shared by both processes and passed over the UNIX socket handshake with `SCM_RIGHTS`. It has a 128-byte header with two seqlocks. One covers the legacy flat rect list (prototype; to be replaced). The other covers the **`SceneSnapshot`**: a fixed-size, full-tree snapshot (nodes plus behaviors, with `ack_seq`). The app is the single writer. The daemon reads latest-wins.
- The **seqlock reader on the render thread must bound its retries** and fall back to the previous snapshot. An unbounded retry loop would break the guarantee.
- **Events to the app** (`BehaviorEnded`, etc.) go over the socket from the IPC thread. They are discrete and must not be lost, so they are not latest-wins state. A monotonic end-sequence counter in the header is a cheap safety net. The **app's ack** travels in the next snapshot (`ack_seq`). If event volume grows, a shm ring plus an eventfd is the planned upgrade.
- Behaviors travel in the same snapshot as the nodes, so they always match the node ids.

### Realtime and privileges
- renderd runs **unprivileged**. At startup it re-launches itself as `renderd --rt-helper <pid> <prio> <mlock>` through pkexec/sudo. The helper raises `RLIMIT_RTPRIO` and `RLIMIT_MEMLOCK` through prlimit. Then renderd sets `SCHED_FIFO` and `mlockall` on itself.
- **Do not simplify this by running renderd as root.** Running as root loses access to the Wayland session, and wgpu falls back to llvmpipe with broken vsync.
- Rendering is wgpu (Vulkan, Fifo) and draws instanced rects. Vsync is the pacing mechanism, not a sleep loop.

### Frame order (render thread)
1. Ingest app commits (capped per frame).
2. Apply finished worker results: drop stale, skip leased and held properties, run `LayoutApplied` hooks (snap by default), release holds whose version arrived.
3. Process pointer events: hit-test against the displayed snapshot, start or cancel behaviors, create or take over leases, create holds.
4. Evaluate every active program and write its outputs.
5. Relayout the leased island (Taffy).
6. Update state variables, bindings and visibility.
7. Flatten the scene to a draw list, upload, draw.
8. On lease end: send the end event, enqueue the final worker job, keep holds and sticky overrides.

## 5. Vocabulary and core mechanisms

- **Scene snapshot:** full tree of `WireNode`s plus behaviors. Fixed caps today: 1024 nodes, 8 behaviors. The node cap is what bounds snapshot copy and hit-test cost. Larger UIs need virtualization (deferred), not a bigger unbounded scene.
- **Gesture:** pointer-driven behavior. Trigger node, button, slop, cancel key, end action, program, layout scope. Uses pointer capture.
- **Program:** the recorded op list. The implemented subset is `const, input, start, read, add, sub, mul, div, min, max, neg, abs, clamp, snap`. Others from the sketch (spring, track, select, slot lookup) are not implemented, and the validator rejects what is not implemented.
- **Motion:** the same program driven by time. Layout-driving motions take a lease, one at a time. Input-driven motions preempt, and app-driven ones queue with a held start pose. Retargeting is a lease takeover with value and velocity handoff. Visual motions are deferred.
- **Lease:** ownership of specific node properties while a behavior runs. At most one layout lease at a time (plus short tails).
- **Layout scope (`LayoutScope`):** a boundary node with a definite size. Nodes are made live breadth-first within `MAX_LEASE_NODES` (500), document order as the tie-break. A node that doesn't fit takes its fallback, `Interior` (default) or `Sizes`, set per node via `freeze`. The lease root and the path to every node a program writes are always live.
  - `Interior`: the box still flexes in its parent and is writable; its contents are frozen.
  - `Sizes`: children become fixed boxes (read-only), their positions still reflow (grids, card lists). A `Sizes` fallback that doesn't fit degrades to `Interior`.
  - `Cut` is now internal, the form the fallbacks resolve to. Apps no longer declare cuts; `WireBehavior` has no `cuts` field.
  - Over cap, the scope still demotes deterministically to frame-only (`ChildrenOf(root)`), and programs are re-validated against the final scope (a program writing a now-frozen node is rejected). A demotion or fallback is logged.
- **Layout island:** at gesture start the leased subtree (minus the cuts) is copied into a private `TaffyTree` rooted at the boundary node. The island root keeps its last-solved size unless a program writes it. Moving to Taffy's low-level traits on our own arena is a later optimization.
- **Hold and tail:** all behaviors share one lifecycle: trigger, active frames (zero for a click), end, tail. A click fires on release, only if the pointer is still on the pressed node. On a non-revert end the daemon submits the final worker job and records the release version V. A **tail** — the displayed layout patched with the island's final rects — is shown, hit-tested and used for new gestures until a worker result with version ≥ V lands; a 1 s deadline expires the tail. It costs nothing per frame. `Keep` and `RelayoutAndRelease` are identical; only `Revert` differs. Holds persist until the result is applied through `LayoutApplied` hooks.
- **Sticky overrides and ack:** after a behavior ends, the daemon keeps the final values on top of incoming snapshots until a commit whose `ack_seq` acknowledges the end event arrives. This stops a commit that crossed in flight from snapping the UI back.
- **Transactions:** `Prepare` then `Present`. The old view stays until the new one is ready. The daemon provides no loading UI. Async resources need declared sizes. `pending` is a bindable daemon-owned variable.
- **Ambient effects:** built-in shader effects only, free of CPU cost.
- **Window model:** renderd draws its own windows inside one fullscreen Wayland surface. A window's size is a node property. Resizing is an ordinary pointer gesture on the frame node, and no resize behavior means no handles. The window manager (focus, routing, decorations, damage) is deferred.
- **Text:** `NODE_KIND_TEXT` leaf nodes; content in `SceneSnapshot::texts` (≤64 runs × 120 bytes, keyed by node id, validated on arrival). Shaping (rustybuzz) and rasterization (ab_glyph, one CPU atlas) run on the layout worker, which ships `Arc<Shaped>` runs and the atlas in `Displayed`. The render thread only does greedy line breaking over cached advances (Taffy measure callback, gesture islands, glyph placement), bounded by the text caps. The atlas is uploaded when the `Displayed` that references it goes on screen. Limits: LTR only, one font, text drawn above all boxes, logical-size rasterization.

## 6. Reactions and targeting (decided, not yet implemented)

How apps change properties of pre-submitted elements (show an overlay on click, swap partials, toggle details):

`MAX_BEHAVIORS = 8` is a registered-count cap tied to the fixed snapshot size, so one-behavior-per-clickable-node won't scale; delegated reactions (below) are the planned fix.

1. **No selectors run on the daemon, and no query language exists there.** Reaction targets are node ids, resolved by the app **when it commits** (plain app code, as complex as needed, re-run on every commit, so always current as of the last commit). Caps apply to the resulting reaction table (count and effects per reaction).
2. **Daemon-owned state variables plus bindings** cover most toggle and swap flows. A click sets or toggles a variable, and nodes bind a property to it (for example `visible_when(tab == 1)`). A change costs a capped number of bindings.
3. **A small closed set of event-relative references** (`This`, `Parent`, `Ancestor(tag)`, `Child(tag)`, `NextSibling`) allows delegation (one reaction on a list container handles any row). Each is a walk of at most `MAX_DEPTH`.
4. **Two kinds of "unhide":** a visibility flag on a pre-laid-out subtree (such as an overlay: a pure flip, no relayout), versus a change that affects flow (goes through the hold and worker-job path). Expose them as different verbs so the cost is legible.
5. **Races:** a click resolves against the displayed generation. The event to the app carries that generation and the node id. The reaction's effects are sticky until acked. The app reconciles by key.
6. Anything that needs fresh data the app has not pre-resolved is a round trip (one or two frames; `pending` can cover it). This is an honest, explicit limit.

The `Trigger::Event`, `StateVar::Flag` and `SetVisibleWhen` items in the Decision summary sketch are superseded by this design.

## 7. Layout notes (hard-won)

- **Taffy 0.17, flexbox only,** behind a trait. Cassowary was dropped. Custom layout logic (for example dashboard compaction) stays in the app.
- Style conversion **sanitizes** all app-supplied numbers (non-finite and negative values). Alignment and justify fields are not mapped yet.
- **Flexbox pitfall:** a pane's automatic minimum size (its content's min-width) can override a program's clamp. For a split pane use the standard setup: left pane and divider `shrink(0)`, right pane `grow(1)` plus `basis(0)`. Explicit `MinWidth` and `MaxWidth` props are probably needed later.
- A frozen box whose size really depends on hidden content can only be approximated by its last-solved size. For a content-sized main axis, the island pins it to the solved size so it doesn't collapse to 0.

## 8. Deferred, each with a seam

- Visual properties and GPU group transforms: the validator rejects visual props. Draw-list construction is one `flatten(scene)` function, which is where transforms plug in.
- Text input, virtualization, surfaces for embeds: reserved node kinds that validation rejects.
- Per-container clipping for frozen cards that overflow.
- Window manager.
- Taffy low-level traits on our own arena (only if profiling shows the island copy matters).

## 9. Before you add a feature: guarantee review

Stop and reconsider if any answer below is "yes" or "not sure".

1. **Does it add per-frame or per-event work on the render thread whose cost depends on something the app controls** (list length, string length, number of reactions, tree depth, program length) **and is not capped by a constant?** Add a cap and validate it on arrival, or move the work off the render thread.
2. **Can the app make the render thread wait?** A mutex the worker or IPC thread can hold, a blocking syscall, a channel `recv`, a file read, an allocation spike, an unbounded seqlock retry. All of these break the guarantee.
3. **Does it introduce a loop, recursion, jump, search or query on the daemon?** Resolve it app-side into ids or numbers instead, or bound it explicitly (for example a walk of at most 64 steps).
4. **Does it run app-supplied logic on the daemon?** Programs may only compute numbers through the fixed op set. Adding an op needs a bounded cost and sanitized semantics (never panic, no NaN or infinity escaping).
5. **Does validation catch every over-cap case on arrival, and does evaluation tolerate whatever validation lets through?** Untrusted means untrusted: no `unwrap`, no unchecked indexing from wire data.
6. **What happens at the cap?** There must be a defined deterministic demotion or rejection with a visible diagnostic, never a runtime failure.
7. **Does it create a second writer for a property, or a second async-result path?** Use leases, holds and the ack plus sticky-override mechanism instead.
8. **Does a worker result or app commit apply in bounded time at a frame boundary, and does it respect leases, holds and sticky overrides?**
9. **Does input resolve against the displayed snapshot?** A hit-test, selector or target must never consult newer app state or unversioned data.
10. **Does it identify things by position or index?** Use stable keys.
11. **Is the cost visible to the developer?** If a concession is hidden, the developer will hit it by surprise. Expose it in the API.
12. **Is it needed now, or only a seam?** If it can't be done within the guarantee yet, reject it in validation and leave a seam.

## 10. Anti-patterns

- Running renderd as root, or "fixing" realtime by dropping privilege separation.
- A daemon-side selector or query language, or "just a small search" on the render thread.
- A constant-time-looking operation that is really linear in an app-controlled count.
- Measuring wall time to enforce the guarantee. Enforce counts.
- Applying worker results without a version check, or overwriting leased or held properties.
- Letting a commit that predates the app seeing an event override a behavior's final values (skipping the sticky override).
- Silent fallbacks the developer can't see. Silent magic (auto-FLIP, auto-loading UI).
- Growing scene caps instead of adding virtualization.
- Panicking, or using unchecked indexing, on any value that came off the wire.
- Writing locks into the frame path "because it's rarely contended".

## 11. Current status of the code

Rust workspace, members `proto`, `sdk`, `renderd`, `app` (rustc 1.97, winit 0.30, wgpu 24, Taffy 0.17, memmap2, bytemuck, libc).

- `proto`: shared types. `program.rs` has the program types, evaluator and validator (tests pass). `scene.rs` has the wire nodes and behaviors, `SceneSnapshot`, the second seqlock, `SceneIndex`, scope resolution (freeze-fallback expansion) and behavior resolution. The wire version is 2.
- `sdk`: a recorder that records closures into programs through operator-overloaded symbols, plus the scene builder. It validates with the same code as the daemon.
- `renderd`: window, wgpu rect renderer, IPC accept loop, realtime setup and elevation helper, `layout.rs` (full layout and the island), `gesture.rs` (`ActiveGesture` and tests), the layout worker with `Displayed` bundles, hit-testing, sticky overrides, end events and the tail.
- `app` and `demo2`: divider and dashboard demos using the sdk.
- **Divider gesture vertical slice**, in 6 parts: parts 1 to 5 are done. **Remaining:** part 6 polish (app divider demo refinements) and the follow-ups below.
- Reactions (section 6) come after the slice.

## 12. Known drift between docs

- Its data-type sketch is aspirational and was never compiled. The real wire types are in `proto/src/program.rs` and `proto/src/scene.rs`.
- Events go through the shm ring, not the IPC thread.
- `MAX_BEHAVIORS` and the `Prop` list differ from the sketch.

## 13. Working agreement with the user

The user runs `cargo check` and `cargo test` themselves and reports the output. For existing files, provide only the changed sections. New files are given in full. Ask when an API or crate behavior is uncertain. The user can look up docs.
