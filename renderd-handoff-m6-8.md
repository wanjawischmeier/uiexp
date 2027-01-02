# renderd handoff: milestones 6-8

Milestones 5 to 8 are written. This file planned the renderer redesign (M6), multiple clients (M7)
and window management (M8), and is kept for reference; `ARCHITECTURE.md` and `DECISIONS.md` say how
those milestones turned out. What is left is measuring, with the stress test at the end.

Repo `wanjawischmeier/uiexp`, branch **`engine-refactor`** (not `main`). `ARCHITECTURE.md`
describes the code as it is, `DECISIONS.md` the reasons, `renderd-handoff.md` the original
design. Where they disagree with this file, this file wins. Read `ARCHITECTURE.md` and this
file first, then the source sections your current chunk needs.

Nothing has been measured on the target hardware yet, so the caps, the area limit, the update
limit (`UPDATE_NODES`) and the page sizes are still guesses. Check before building on them.

## 1. How to work with me

This replaces the working agreements in all older handoffs (code as text, patch files, Python
scripts: all obsolete).

- **One session per milestone,** one chunk at a time. Every chunk compiles and passes its tests.
- **Edit the files directly.**
- **Don't compile or run anything yourself.** The project needs Linux, and I have the dev VM. After
  each chunk I run `cargo build && cargo test` there and report back. Wait for that before the
  next chunk.
- **Ask for UI checks.** End a chunk with a short list of what to try in demo3 and what I
  should see. I can also read you the `stats:` and `layout:` log lines.
- Also provide a short concise commit title and description for when i make the git commit (title in the form "Chunk 8.x: ...")
- No backwards compatibility and no legacy fallbacks. Delete what a chunk replaces.
- Ask when an API or crate behaviour is uncertain (winit 0.30, wgpu 24, Taffy 0.17, Wayland).
- Ask before deviating from section 2. Details marked **[proposal]** are open to better ideas.
- At the end of a milestone, update `ARCHITECTURE.md`, add the decisions to `DECISIONS.md`, and
  correct this file where later milestones are affected.

## 2. Agreed design

### Principles

- **The guarantee stays:** an app cannot make renderd drop a frame. Limits are counts (nodes,
  instances, area), not wall time.
- **A window costs what it retains and what it is doing.** There is no fixed window limit.
- **The region is the unit of rendering,** as it already is for layout, caching and fallback.

### Rendering

- **Instance ranges.** Each region owns a range of GPU instances in region-local coordinates. It
  is rewritten only when its layout, paint or edits change. There are no per-instance diffs.
- **Pages.** Ranges come from fixed-size GPU buffer pages, created off the render thread. No
  buffer grows during a frame.
- **Position table.** Every instance refers to an entry with an offset and a clip. Moving a
  window, dragging a card, easing and later scrolling change entries, not instances.
- **One pipeline, one instance format** for rects and glyphs, drawn strictly in paint order.
- **No composed copy** of a window is kept on the CPU. Input reads the regions.

### Windows and memory

| State | Kept | Work |
|---|---|---|
| Open, active or not | everything, including GPU instances | inactive: layout only when its own app changes something or its size changes, at low priority |
| Minimized | scene, layouts, interaction state, atlas pages | none per frame; GPU instances and the shaping cache are always dropped |
| Over the memory budget | scene and interaction state | layouts of the longest-minimized windows are dropped and their commits no longer read; if that is not enough, new windows are refused |

- A window uncovered by another one moving must need no layout, no compose and no upload.
- The scene is never dropped, so an app never has to send it again. Nothing goes to disk.
- renderd counts retained bytes itself: `mlockall` pins them, so the kernel can't swap them out.

### Frame budget

- **Updating a window can wait.** The interacted window always goes first; the others take turns
  within a fixed number of nodes per frame. A skipped window keeps its last image, and its input
  keeps reading that image.
- **Drawing can't wait.** Each window's drawn area is limited, and fully covered windows and
  regions are skipped.

### Text

- Fonts are shared. Each window has its own shaping cache and its own atlas pages, taken from a
  common pool, so one app's text can't evict another's.

### Not now

Node packing, disk storage, partial screen updates, a cheaper shader for square corners, and
updating single instances. Each waits for a measurement that asks for it.

## 3. M6: Renderer and memory, one window

Still one client filling the surface. After every chunk demo3 must look and behave as before,
apart from the area limit.

### Chunk 6.1: Measurements and a stress scene

Everything later is judged against this baseline, so nothing is optimized here.

- Add to the per-second stats: compose time, bytes uploaded, draw calls, instances, and drawn
  area as a multiple of the surface. `work_us` only covers encoding the draw, not composing.
- GPU time through timestamp queries, if the adapter supports them. Read results back some
  frames later and never wait for them. Log once if unsupported.
- Log `VmRSS` and `VmLck` when a client attaches and detaches, to get the cost of a window.
- `demo3 --stress`: a page that fills the caps with many small rects, text and regions, and a
  switch for large overlapping translucent rects.

**From me:** the numbers for the normal demo, `--stress`, a card drag and a resize.

### Chunk 6.2: One pipeline

- Merge `rect.wgsl` and `glyph.wgsl` and their pipelines. An instance says whether it is a rect
  or a glyph. `Batch` and the pipeline switches go: paint order is the instance order.
- Add the position table and move the clip into it. Pack colours as RGBA8. Rects are 72 bytes
  and glyphs 64 now; aim for about half.
- Make the atlas a texture array and give glyph instances a layer. One layer is used for now.
- `DrawList` stays flat in this chunk and only produces the new format.

Traps:
- WGSL requires derivatives and `textureSample` in uniform control flow. Compute `fwidth`
  before branching, and use `textureSampleLevel` (there are no mips).
- Scaffold boxes are clipped to all their ancestors, so they need more than one entry per
  region. **[proposal]** one per scaffold container.
- Glyphs are snapped to physical pixels. Offsets must be too, or text blurs.

### Chunk 6.3: Text state per window

- Split `TextEngine` into shared fonts and a per-window part (shaping cache, runs in use,
  packer, atlas pages) with its own lock. That also ends lock contention between windows.
- Atlas pages come from a pool: start with one, grow up to a quota, and only then clear as
  today. `epoch` and `rev` become per window.
- Upload changed pages only. Today every new glyph uploads the whole 1024² atlas, and
  `Arc::make_mut` copies it whenever the render thread still holds the last one.

Traps:
- **[proposal]** 512² pages. A glyph can be up to 800 physical px (200 px at scale 4) and would
  not fit: rasterize such glyphs smaller and stretch them.
- Cached layouts have atlas coordinates baked in. Dropping a page means relayout, which is why
  minimized windows keep theirs.

### Chunk 6.4: Input reads regions

The riskiest chunk, so it changes no drawing.

- Replace what input needs from `DrawList::{rects, nodes}` with a view made of the scaffold solve
  plus, per region, its rung, box and `RegionLayout`.
- Users: `input/hit.rs`, and in `input/mod.rs` `grabbed`, `rect`, `child_at`, `container_at` and
  `track`.
- It must stay the **last composed frame**, not the newest solve. Input arrives before a new
  solve and has to match what the user saw.

Keep these, with tests written before the change where they are missing:
- Queries see nodes in their slots, not where they are translated or eased to.
- Hidden nodes, and nodes gone from the scene, take no input. Edits can hide and show nodes.
- `ClipOld` content and skeletons take no input; the barrier sends it to the region itself.
- Later nodes in paint order win. Rects are clipped for hit-testing.

### Chunk 6.5: Instance ranges per region

- Each region gets a range sized for all its nodes and glyphs, hidden ones included, so showing
  a node never reallocates. Hidden nodes and nodes without visible fill or border are written
  with zero size. Today transparent boxes are blended over their whole area.
- Scaffold boxes, skeletons and barriers go into a range of the window. Drawing walks the
  scaffold in paint order and alternates between that range and the regions' ranges.
- **Paint revision.** Colour, border, radius, text colour and visibility don't change a region's
  `rev`, so nothing says today that its instances are outdated. Stamp a separate revision in
  `scene/apply.rs`, next to `stamp`. It must not trigger a layout job. `stamp` ignores
  skeletons, and so can this: they are in the window's range, as is a region's own box.
- **Edits.** Rewrite only regions whose edits changed. Composing now searches the whole edit
  list (up to 256) several times per node.
- **Lifted and easing nodes** get their own table entry instead of the copies in `lift()`. A
  subtree is contiguous in paint order, so a raised one is left out of its region's draw and
  drawn last. Keep the clip rules of `moved()`.
- Delete the flat `DrawList`. Share the remaining scratch, including that of `Scaffold`; only
  `placed` belongs to the window. Easing state also stays with the window.
- Free ranges when a region goes, and never on a path that can block.

**From me:** the 6.1 numbers again. A hover colour change should upload one region, and a card
drag or easing almost nothing.

### Chunk 6.6: Limits

- **Area limit.** An app within all caps can stack fullscreen translucent rects and make renderd
  miss frames. Sum the clipped area of a window's instances, allow a multiple of its size
  (**[proposal]** 8, to be tuned), drop the rest in paint order and log it once. A dragged card
  is drawn last and must not be the first thing dropped.
- **GPU time in the deadline.** `frame/deadline.rs` only subtracts CPU drawing cost, so a busy
  GPU makes frames late unnoticed. Without timestamps, keep today's estimate.
- **Raise the caps** using the stress numbers. Start with `MAX_TEXTS` (64) and `MAX_NODES` (1024),
  which real apps reach first. Buffers must no longer be allocated at the size of the caps, and a
  first commit must still fit a ring slot (512 KB, at 184 bytes per node).

**Done when:** demo3 behaves as before, `--stress` holds the frame rate on the target hardware,
and the overlapping rects are cut off instead of costing frames.

## 4. M7: Multiple clients, in fixed tiles

One window per connection through M8, so the wire needs no window id.

### Chunk 7.1: Identity and fixed cost

- **Unique keys.** `Handle { id, generation }` is unique within one scene only, and generations
  restart at 1. Key the mailbox, its slow and running lists, and the stats by session too.
- `Window::close` clears **all** pending jobs and slow marks. It must clear only its own.
- **Smaller commit ring.** 8 × 512 KB per client are pinned now, used or not. **[proposal]** one
  byte ring with variable-sized records. Settle what happens to a commit larger than the ring
  before changing the format.

### Chunk 7.2: Shared ingest

- One thread for all clients, replacing both the ingest thread (1 ms polling) and the socket
  watcher of each client. Their stacks probably cost 2 MB each under `mlockall`.
- **[proposal]** an `eventfd` per client, passed in the handshake, and `epoll` over those and the
  sockets. The app signals it only if the thread may be asleep; mind the race between going to
  sleep and a new commit.
- Commits stay in order per client. Take turns between clients, one commit each.
- Keep stale-answer rejection, `newest_drag` and the reporting of rejected commits. One bad
  client must not stop the thread.

### Chunk 7.3: Several windows

- Accept more than one client; the newest no longer replaces the others. Tile the windows.
- Each window has an origin, a size and a clip, applied through the position table. Glyphs stay
  on physical pixels.
- **Position table.** There is one, for one window, sized by the caps (135 KB). Instances hold
  absolute indices into it, so each window needs a block that stays in place. Settle the size of
  the blocks: most windows need a few dozen entries.
- Route input to the window under the pointer, in its coordinates. Publish the pointer only to
  that window. Keys go to the last clicked window until M8 brings real focus.
- Write shared memory only where something changed. Hidden windows get no frame work.

### Chunk 7.4: Scheduling and isolation

- **Workers:** at most 2 of 3 per window. Take jobs by interaction, then visibility, then round
  robin by window. Today a window with more regions gets more turns.
- **Track slowness per window too.** A newly slow region gets one free pass, so an app that
  keeps creating regions could hold all workers.
- **Waiting and anti-flicker** become per window. A frame waits only for the interacted window.
- **Update budget** as in section 2, counted in nodes.
- **Free whole windows off the render thread.** A detach can free a scene there today. Workers
  also free what is retired only when they take a job, so after the last window closes, its
  memory and atlas pages stay taken until the next job.
- **Atlas pool.** `POOL_PAGES` (64 of 256 KB, allocated up front) is less than a page for each of
  100 windows, and a window without a page shows no text. Settle the size, at most 256 layers,
  and what a window gets when the pool is empty.
- **Stress test:** several `demo3 --stress`, one with slow layout, one with `--stall`, clients
  attaching and detaching, while dragging in another.

**Done when:** no client in that test causes missed frames or visible lag in the one being used,
and the memory of a window is close to what it retains. Measure 100 small windows.

### How it turned out

- **Commits** larger than the ring go through it in pieces. An app may have a commit half sent
  when `Client::commit` returns `Ok(false)`.
- **The socket is the doorbell,** not an `eventfd`.
- **Position tables** are ranges in the instance pages, one per window, bound by offset. The first
  entry is the window's place and clip.
- **The window in use** (`Router::active`) is the one clicked last. It goes first everywhere.
- **Pointer capture** while a button is held already exists, in `desk.rs`.
- **An update is all or nothing** for a window: `Window::update`, within `UPDATE_NODES`.

## 5. M8: Window management

### Chunk 8.1: Stacking and focus

- Window order and raise on click. The last clicked window already has the keys, and a held
  button already keeps the pointer.
- `take_turns` in `desk.rs` relies on windows being sorted by session. Keep the paint order apart
  from that.
- Losing focus cancels gestures, as losing the surface's focus does now.
- **Settled:** windows without the focus hover like on any desktop, and the click that focuses a
  window also reaches its content. A click beside all windows takes the focus away. Tiles stay
  until 8.2.

**How it turned out:** the order is in `Router`, apart from `App::windows`. Closing the window
with the focus gives it to the topmost of the others.

### Chunk 8.2: Moving and covering

- Tiles go, and windows keep their own places. **Settled:** new windows cascade, at 2/3 of the
  surface's size. A new window takes
  the focus, unless a button is held: then it opens below the window in use.
- Moving a window changes only the first entry of its table: `Window::arrange` and
  `Gfx::move_window` do that already if the size stays the same.
- Skip windows and regions that are fully covered by opaque content. Be conservative: rounded
  corners and translucent fills cover nothing. Covered windows are still updated, last in line,
  so that they are current when uncovered.

**How it turned out:** `frame/cover.rs` decides in every frame what to draw. A window may be
covered by several others together, a draw only by a single box. Only boxes that the scaffold
places cover anything, as the content of regions is not looked at. 64 px of a window always stay
on the surface, and its top edge too. Nothing limits the area of many windows that overlap
without covering each other: measure that in the stress test of 8.4.

### Chunk 8.3: Resizing and decorations

- Resize from the edges, with the existing ladder and anti-flicker for the window's regions.
- Frame, title, and a close request the app can answer. An app that does not answer can still be
  closed.
- **Settled:** renderd draws the title bar and the border outside of the app's area, and the app
  sends the words of the title. If it has not answered a close request within 2 s, a second click
  disconnects it.

**How it turned out:** the decorations (`frame/decor.rs`) have a position table of their own, so a
moved window writes two entries. The title is shaped by the workers and kept like a region, under
the handle `TITLE`, with glyphs in the window's atlas pages. Count both for the budget in 8.4. An
app can refuse every close request; nothing but ending the app helps against that. The minimize
button goes next to the close button: `part_at` in `desk.rs` and `Decor::compose`.

### Chunk 8.4: Minimizing and the memory budget

- Minimize and restore as in section 2. Atlas pages stay, and so does the position table's slot
  numbering, which the instances refer to. Restoring writes the instances again and needs no
  layout if nothing changed.
- Count retained bytes per window: scene, layouts, GPU instances, atlas pages, shared memory.
- Over the budget, follow the table in section 2. Once the commits of a minimized window are
  no longer read, its ring fills up, `Client::commit` returns `Ok(false)` and the app retries.
  Resume reading when the window is restored.
- **Settled:** the budget for all windows together is 512 MB, with an environment variable to
  lower it for tests. Minimized windows come back in the simplest way that works, such as number
  keys for their position: no bar or other lasting UI. Dock, taskbar, start menu and the like get
  a design of their own first.
- Repeat the M7 stress test with moving, overlapping and minimized windows.

**Done when:** moving a window over others uploads no instances and posts no layout jobs, and
restoring a minimized window takes one frame.

**How it turned out:** the budget is in `memory.rs`, and `App::count_memory` applies it four times a
second. `RENDERD_MEMORY_BUDGET_MB` lowers it. Alt and a digit bring a minimized window back. Moving
windows with Alt is gone. Raised nodes now stay below the later children of a stack at the root.

**Next:** a design for the windows of the system itself (dock, taskbar, start menu) before any of
them is built.
