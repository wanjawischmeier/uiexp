# Architecture

renderd is a daemon that draws an app's UI and runs its layout and interactions. The aim:
**an app cannot make renderd drop a frame.** A frame never waits on an app, and waits on
layout only until a deadline. A slow app or a heavy layout makes *content* late, never the
frame. The design is in `renderd-handoff*.md`, the reasons in `DECISIONS.md`; this file
describes the code as it is.

## Crates

| Crate | Contents |
|---|---|
| `proto` | what both sides share: wire types, shared memory, programs and their evaluator, caps |
| `sdk` | the app side: `Client`, `Patches`, `NodeSpec`, recording behaviours |
| `renderd` | the daemon |
| `demo3` | the demo app, one feature per part of the design |

## Connection and IPC

A UNIX socket does the handshake and, by closing, says that the other side is gone. renderd
creates one sealed memfd per client and passes its fd over the socket. `SO_PEERCRED`
restricts clients to renderd's user. Each client has one window.

| In the mapping | Direction | Semantics |
|---|---|---|
| header | renderd → app | window size, pointer, close requests: plain atomics, written when they change. The app writes one, to refuse a close request |
| commit ring | app → renderd | 64 KB byte stream, never lost; full means the app waits |
| event ring | renderd → app | behaviour ends and drops, never lost (slot reserved up front) |
| slot | renderd → app | `Intent`: container sizes and the running drag, latest wins |

The app is woken through a futex. renderd's IPC thread sleeps until a socket has something: if
the app commits while the thread may be asleep, which a flag beside the ring says, it also
sends a byte. Clients take turns, one commit each.
A commit may be larger than the ring (up to 512 KB): it goes through in pieces, and is decoded
once all of it has arrived. Everything read from the mapping or the socket is untrusted:
copied, then validated. A rejected commit is reported over the socket and the client is
disconnected. The render thread can also disconnect a client, or have its commits wait in the
ring.

## Scene

A retained tree with app-assigned ids, changed by atomic commits of patches (insert, remove,
move, set node, set text, set and remove behaviour, place, answer, set title). `scene/apply.rs`
validates a commit against the caps and produces a new immutable `SceneVersion` (chunked
copy-on-write), which `scene/exchange.rs` hands to the render thread; newer versions
replace unread ones. The IPC thread holds on to every version until nobody else uses it, so
none is freed on the render thread, not even when its client goes.

Each container says how its children are laid out:

| Kind | Solved by | Rule |
|---|---|---|
| scaffold row, column, grid, stack | render thread | binding boxes, sizes only flow down |
| flex | layout worker | Taffy flexbox with text |
| app-placed | app | each child gets its rect from the app |

A **region** is a flex or app-placed node (or text) whose box comes from the scaffold. It is
the unit of worker jobs, caching, fallback and anti-flicker. Content never changes its box
and is clipped to it. The children of an app-placed node are positioned by the worker at
their rects; their contents are ordinary flex layout.

## Threads

| Thread | Does |
|---|---|
| render (winit, `SCHED_FIFO`) | input, behaviours, scaffold solve, compose, draw |
| IPC | accept clients and notice when they go; decode, validate and apply commits |
| 3 layout workers | Taffy and text, one job per region |
| free | frees large objects of the render thread, and whole windows |
| GPU pages | makes and frees instance pages |

The render thread takes no lock that another thread can hold for long, and large objects
are freed elsewhere. Per client state is in `Window` (`window.rs`), in window-local
logical px.

## A frame

1. Acquire the surface, then take the newest scenes and the finished layout results.
2. Update the window in use, then others that have something to do, in turns, up to a number of
   nodes: handle queued input against the last composed frame, run active behaviours, solve the
   scaffold if boxes changed, post jobs for regions whose inputs changed.
3. Wait for visible regions of the window in use until the deadline (refresh period - recent
   CPU and GPU cost - a quarter period).
4. Compose the updated windows where something changed, upload what that changed, publish window
   state and intents.
5. Find what is covered, draw the rest of the windows from the bottom up, present.

## Rendering

Everything is a 32-byte **instance**, a rounded rect or a glyph, drawn by one pipeline strictly
in paint order. An instance refers to an entry of its window's **position table**, which holds
an offset and a clip. The first entry is the window's own and applies to all others, so
everything else is relative to the window.

- The content of each region is a range of instances in region-local coordinates, in one of a
  few fixed-size GPU **pages**. It is written again only when its layout, paint, edits or set
  of lifted nodes change. Hidden nodes keep their place with zero size.
- The boxes the scaffold places, skeletons and barriers share one range of the window.
- The position table is a range in the pages too. It is bound with its offset for each window,
  so it can move and grow without any instance being written again.
- A dragged or easing node has its own table entry, so moving it changes only that. A raised
  one is left out of its region's draw and drawn last. If the root is a stack, that is after
  the child it is in, so that later ones, such as an overlay, stay above it.
- A window draws at most `MAX_AREA` times its own area. Raised nodes come first in that count,
  then the others in paint order. The rest is not drawn.
- **Covering** (`frame/cover.rs`): in every frame, windows that opaque boxes above them cover
  completely are left out, and draws that a single one covers. Only square, borderless boxes
  that the scaffold or the title bar places cover anything.
- The title bar and the border (`frame/decor.rs`) have a position table of their own, outside of
  what the app can draw on. The title is laid out by a worker and cached like a region.
- New pages are made on a thread of their own, ahead of need.

Input does not read any of this. `frame/view.rs` keeps the boxes, layouts and visibility of the
last composed frame, with every node in its slot.

**Text:** the fonts are shared. Each window has its own shaping cache and atlas pages, taken from
a common pool, with a lock that only the workers take. Workers send new glyph bitmaps to the
render thread, and there is no copy of the atlas on the CPU. When a window's pages are full, its
atlas is cleared and its regions are laid out again. Every window has one page from the start and
can grow to 16. A client for which there is no page is refused.

## Fallbacks

A region shows the first of: its final layout; the previous layout of the same box (not a
degradation); its fallback for a changed box, which is the skeleton, the old content
clipped and inert under a tint, or blank. It stays on a fallback until there is no gesture
and input has been quiet for 3 frames.

Workers take jobs of the window in use first, then visible regions, and windows take turns. A
region is on one worker at a time, and a window on two at most, with one slow region at most.
One worker is left for regions whose last job was within the frame budget. The pool knows
regions by session and handle, as handles are unique within one scene only.

## Behaviours

Small programs recorded by the SDK (a closure runs once, building instructions), sent as
part of the scene and run by renderd. Straight-line, typed, no loops; validated once; at
most 128 instructions. Phases: start, move, release, cancel. Triggers: drag, click, key,
hover, optionally delegated to a container's children.

They never change the scene. Their effects are **pending edits** (`scene/edits.rs`) on top
of it: colour, visibility, scaffold size, translate, raise, order previews and template
instances. Edits from a release stay until the app acks the event and the new content is on
screen; cancel (Escape, focus loss) drops them.

## Drag and drop

**In renderd** (flex lists and grids): the behaviour previews an order, the worker lays it
out, and the app hears of it only at the drop.

**In the app** (app-placed containers, behaviour marked `intents`):

```text
renderd → app   Intent { containers, drag { gesture, seq, card, pointer, card_at } }
app → renderd   commit { answer(gesture, seq), place... }
renderd → app   Event  { drag }                               the drop, or a cancel
app → renderd   commit { answer, place..., ack }
```

- The program translates the card, so it follows the pointer without the app. renderd draws
  it there whatever rect the app gives it.
- Rects in an answer to a drag that a newer one has replaced are ignored, unless the commit
  also acks something new.
- After the drop the card is held where it was released until the app acks, or until the
  behaviour's `drop_timeout`.
- The intent also carries each app-placed container's size, so the app can place on resize.

A container with `ease` lets its children glide to new positions, visually only.

## Windows

`Router` (`desk.rs`) has the stacking order, the focus and the minimized windows, and decides what
a pointer event means: for the content of the topmost window there, or for the window itself.

- A new window opens in a cascade at 2/3 of the surface's size, on top and with the focus. While a
  button is held, it opens below the window in use instead.
- A press raises a window, gives it the focus and also reaches its content. A press beside all
  windows takes the focus away. Windows without the focus hover.
- The title bar moves a window and its edges resize it. Meanwhile its content has no pointer, and
  while it is resized, its regions stay on their fallbacks.
- While a button is held, the pointer belongs to the content where it was pressed.
- The close button asks the app, which can refuse. If it does not answer within 2 s, the next
  click disconnects it.

The **window in use** is the one with the focus. It gets the keys, is updated in every frame, and
is the only one a frame waits for. The others take turns, covered ones last. A window whose update
has to wait keeps its last image, and its input waits with it. One with nothing to do costs
nothing but being drawn.

A **minimized** window has nothing on the GPU, and nothing is done for it. Its scene, layouts and
atlas pages stay, so it is back within a frame. For now, Alt and a digit bring it back.

**Memory:** four times a second renderd counts what it keeps for each window: scene, layouts,
instances, atlas pages and shared memory. Over the budget (`memory.rs`), minimized windows lose
their layouts, the longest minimized first, and their commits are no longer read until they are
restored. If that is not enough, new clients are refused.

## Where to look in renderd

| Path | Contents |
|---|---|
| `app.rs` | winit wiring and the frame |
| `window.rs` | per-client state |
| `desk.rs` | where windows are, and what a pointer event does |
| `memory.rs` | the budget |
| `scene/` | store, apply, ingest, edits, order previews, instances |
| `layout/` | scaffold solve; Taffy |
| `worker/` | the pool and its mailbox |
| `frame/` | region cache, ladder, compose, covering, decorations, view for input, deadline, stats |
| `input/` | hit-testing and the behaviour runtime |
| `text/`, `gfx/` | shaping and atlas; wgpu |
| `ipc/`, `platform/` | socket; realtime setup and signals |

## Limits

Caps are in `proto/src/caps.rs` and are rough guesses. Among them: 2048 nodes, 64 regions,
8 app-placed containers, 256 texts of 120 bytes, 64 behaviours, 8 unacked instances.

Known gaps: nothing limits the area of many windows that overlap without covering each other; an
app can refuse every close request; hit-testing uses layout slots, so a held or easing
node is not hit where it is drawn; a held card keeps its window position if the window is
resized meanwhile.

## Testing knobs

| | |
|---|---|
| `RENDERD_LAYOUT_DELAY_MS`, `..._REGIONS`, `..._SESSIONS` | slow down layout jobs (demo3: regions 61 and 70) |
| `RENDERD_FRAME_BUDGET_MS` | replace the deadline estimate |
| `RENDERD_MEMORY_BUDGET_MB` | replace the memory budget of 512 MB |
| `demo3 --stall` | the app blocks for 2 s every 5 s |
| `demo3 --drop-timeout` | dashboard drops give up after 500 ms |
| `demo3 --keep-open`, `--ignore-close` | refuse close requests, or don't answer them |
| `demo3 --small` | a window with little in it |
| `demo3 --stress` | a page that fills the caps; `o` toggles 64 large translucent boxes |

Every second renderd logs `stats:` (frame times), `render:` (compose, upload, GPU time, what
was drawn), `memory:` (what the windows keep) and `layout:` (deadline, jobs, fallbacks). Averages are over the frames that did
the work, `draws`, `instances` and `area` are the highest of any frame. `waited` counts
updates that were put off to the next frame. Other `memory` lines show
what is resident and locked before a client attaches, before its window is freed and after that.
