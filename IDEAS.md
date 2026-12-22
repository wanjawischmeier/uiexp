- Flex layout can run on second thread by renderd process with some way to "guarantee" 60fps
- maybe require layout to be "flattened" in some way by app process

Cassowary:
- dual simplex: after an edit (may show invalid result)
- primal simplex: after adding a constraint
- on large resizes: interpolate edits to avoid invalid layouts (adaptive to time limit)
- keep kiwi on seperate thread
- on large edits: run app-side and only upload valid table
- Interaction model: usually edits run on seperate renderd thread, if you want them to run interactively, you have to specify a certain interaction model that can guarantee frame times.


Advantages over a simple app that has a seperate background worker process:
- There's no app ui process that might be put to sleep and has to wake back up



# Questions
- What do we do with behaviour relayouts, like drags etc?
    - time bound, degradation ladder (could look weird when it jumps between lod's mid drag)
    - or node count bound, like a fixed "you always only get to relayout n levels deep" and the dev can specify how the freeze looks (modes like freeze complete, only freeze size and still move position in parent flex - nice for grids maybe)
- what about multiple simultanious behaviours? is that needed?
- How do we build clicks that require relayouts?
  - handle clicks and drags the same
  - allow single pass bottom up relayout immediately (freeze?)
  - do full relayout async
- allow all constant time prop sets in sync behaviour

todo: test text to make sure it works + graphics
freeze mode override for behaviours


6. Click semantics.
A click fires on release even if the pointer was dragged off the node.
Each press builds an island for a no-op program.
Clicks skip the event_queue_full guard, so pending_events is unbounded.
The dropdown button always writes "open", while the app toggles on the event. Clicking it while open leaves the daemon and app disagreeing until the ack.
7. Smaller items.
Event-ring slots can be read torn if the app lags by 32 or more events.
start_value returns a constant 1.0 for Visibility.
The FlexBasis fallback uses width even in a column.
Detach doesn't clear the gesture or solved.
Doc drift: events go through an shm ring, not the IPC thread, and the doc's Prop list and MAX_BEHAVIORS differ from the code.


Island::new still allocates at press (a Taffy tree and a few Vecs), bounded by MAX_LEASE_NODES. That is the "island copy" item already on your open list, so I left it for the benchmark.
Freeing the old bundle's index, rects and vectors still happens on the render thread, also bounded by the node cap. Only the two big buffers are recycled.
A behavior that fails validation is now only visible as a debug log from the worker, because the press path no longer sees the error. If you want it more visible, the worker is the place for a warn!, rate-limited per behavior id.




- drag and drop elements and then snap to list?
- interactively order list via drag and drop?
- what happens when I click on smth that takes a round trip and then start a drag? is there some way for the app to ensure the change applies? should propably take another round trip as soon as the drag stops

- add clipping
- dont scale parent if child cant be re-layouted?
- complex async behaviour support? (drag card over grid and have the flex grid expand/move to make space around it)
  - when to do async relayouting and when to freeze? allow that as freeze mode as well?
  - when dragging a divider or doing any property based relayouting (behaviour sets width etc), no async relayout would propably be best as default behaviour as it can look like the layout lagging behind, break "snappy" feel
  - For custom async behaviours: on drag would literally make no sense, set to relayout async there
  - for custom async behaviours that run in a loop for example: also always relayout async, would not make sense otherwise


- allow the same kind of behaviour attatched to all nodes? that would propably not scale. So for complex things like advanced state based color change on click still do async?
- do press animation? (run behaviours on press and on release, like radius, border, color)