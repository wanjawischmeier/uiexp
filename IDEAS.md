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

Complex demanding application: video editor
- needs multiple behaviours to run at the same time! could drag head and at same time press a key to split timeline at that point (all simple without complex layout? how do we define/seperate that?)
- have the head tracking the cursor on x be one behaviour. On click of the split button or shortcut key press, an overlay gets put in that position and made visible (already pre-loaded, no layout change)
- what about multiple layout changing behaviours? like a drag of a sidebar and simult. a shortcut to open a top menu?
  -> especially ticky: shortcut to add an element: could swap in place a placeholder element and then do an async layout

How do we work around these?
- placeholders that can be shown instantly?
- instantly pause/cancel one behaviour if another gets activated? Does not work for some things like keyboard shortcuts
- Or modification that need to be made while one behaviour is running
  -> those could potentially be laid out async, but how to we do that on a continuously daemon-side changing layout?

Dev side:
- for any interaction that for example opens another layout (in the case of moifying an existing one do a partial swap), specify a target layout reference
  -> the referenced layout can still be modified after the registration
  -> the daemon tries to load the modified layout on every change event
    -> what if an app spamms changes? the daemon would need to fairly determine what to spend its limited relayouts on 
  -> if it has the layout cached on click, simply toggle visibility
  -> otherwise, show the frame and a loading animation inside it
- what about modifying existing layouts? like with the video editor, opening a panel to the right of the timeline requires a relayout of the timeline
  -> if we do that async, the existing layout can look buggy during that time
    -> major issue: we want to preserve interactivity, but this means that the ui might jolt arount quickly (once during the initial layout change and again once the timeline was re laid out async) - what if the user tries to click on the dirty ui and it jolts back in that moment, thats a dealbreaker
      -> "weak" fix: disable any actions in the affected area, also just works for buttons that can be shown as disabled, keyboard shortcuts do not work
  -> maybe do overlay first, replace second?
  -> weak solution: simply show a spinner on top of a button whilst the layout pre-loads if it is not already
    -> does not work for keyboard shortcuts etc.
- maybe: in order to commit a change to a layout referenced in a behaviour, we have to update the associated pre-cached layout variations as well. This happens in the worker that processes the commit before it gets passed to the daemon - the daemon would only ever recieve behaviours that are cached
  -> makes updates slow
  -> what about updates that are not async but done by behaviours? do these already need to have the layout variations cached as well? there has to be some limit if computational resources are limited but where do we put it?
  -> for async ones, there could be a very large amount of behaviours affected by a given layout change, but that could be fine as it punishes the app by making the commit slower (but maybe not super intuitive for a dev)
- maybe: create a fsm that contains all pre-cached layouts. any partial swap must happen within that fsm


None of these specifically are answers to the problems, just to give ideas for the directions I have already been thinking in. The main problem rn is: I have this renderd-(multi-)client setup where I want the clients to be able to present full scale desktop ui's but without being able to skrew up the renderd performance. We obviously have a limitied amount of cpu time per frame. But we also have this concept of behaviours that are able to do layout changes instantly on the renderd. We have to limit the time the renderd spends on a given app somehow, but how do we do that elegantly? So far all ideas/implementations have always boiled down to some form of "this should happen instantly but if the renderd has to much to do it might not happen instantly" in a worst case. I'd love to find a design concept where thats not a necessary thing for a dev to handle. I'd love to find some kind of limit for what an instant action can avoid this. We had that for limiting the renderd to one sync behaviour per frame, but thats not enough for real apps. The example i was thinking about now was a video editor. Let us first think about how we would implement this ideally and then how we can design the engine limitations around that. Some cases:
1. Keyboard shortcuts for opening some other panel: This cannot be done async. If we do what we did before (partial island layout with some children frozen) the layout can jolt as described above. But in order to allow any panel to be opened instantly (and therefore also any successive panel to be opened instantly), we'd have to pre-cache every possible layout combination of all panels - that is not feasable. We cannot indefinetely change the layout on the renderd, we have to pause and (pre-)load somewhere. But where? The easy solution would be to simply block and pause all interactivity on affected regions after the layout was changed (for example by a keyboard shortcut that added a panel). But that feels fairly disruptive. We could show the newly added elements as an overlay that does not affect the layout until the changes are computed, but that would lead to the same kind of delayed jolt described above in affected regions. 
2. adding elements in a sync behaviour: say we have grid layout and we want to add a card to it on each click on a button. We could have a card scaffold/placeholder pre-loaded that we can clone+show on each click, that runs on a certain simplified renderd-side layout algorithm that has a constant complexety per card regardless of the number of cards (for example one that shows all cards in that state in a simple stack). The async worker then lays out the cards in the grid. This feels like it could work for certain scenarios where we want to add layout elements in sync behaviours. But I'm sure you can think of scenarios where that would not look/work good. If so, do you have other approaches for these?

In both of these cases, the hard part is not solving how to pre-load one of these behaviour triggers. It is finding a place to load when we want to allow an arbitrarily fast amount of successive behavioural triggers that ideally should all instantly show smth that is not just a loading screen.


Intersting. Rn I'm really more interested in the bigger picture. Dont worry too much about the existing implementation, and more about whats theoretically possible.
1. I dont like the fixed budget on attatch. We can have high caps to avoid ridiculous commits, but nothing that a reasonable dev could be able to hit. For budget stuff, maybe we can rather have an algorithm that tries to "fairly" distribute the item across all sync behaviours running. That should not allow one badly written app to ruin the performance of another app (which would not be acceptable), if we sandbox windows per app. We can then stipulate that sync behaviours only run on the currently active window (as thats the one all input events get routed to) and all other windows run fully async/on their own threads. 
2. Regarding your split frame/pane approach: I kinda like the frame concept, but am still not sure how we should handle pane content on resize. I understood your proposal as these limited content rules only applying until a full relayout is done async. If thats the case, dont we still have a jolt? If not, how do you do complex layouts without full flexbox capabilities?
3. A more technical question: If we have vsync enabled, there is a specific time where the gpu needs the frame. Is there a way we can guarantee to meet that deadline? I feel like rn we are doing smth that could tune to meet the framerate target one average, but is there some way to ensure that we meet every deadline? For example in unity, i think i could write my algorithms to populate a buffer texture with as much as I get done in time and then when the gpu wants the frame OnRenderImage gets called and I can simply blit what I have done so far to the gpu ensuring at least smth gets shown. I'm sure theres a less roundabout way of archieveing this with the crates in use in this project.


I dont like your idea in 3., it misses the idea that the engine should never be at fault for a freeze. If we always just draw the last complete snapshot on the render thread and do a loop with regular flexing etc, a too complex layout would just result in the same frame being presented twice (cause the new one wasnt finished in time). We need a degradation ladder that (almost) always gives us smth to show. Maybe we can split the responsibilities into:
The renderd: Ensures a new frame gets delivered witout hickups or lags
The app dev: needs to try to use various techniques to ensure content gets to the delivered frames as fast as possible

1. Shader variables changes can happen instantly as already discussed
2. the app can supply a scaffolding for any section usig a simple layout algorithm that only needs a single pass, no text, no measure-relayout etc (and a very high node cap cause thats responsible for such a performant algorithm) - this can use shaded elements to deliver scaffolds as they are already quite common
  -> for any changes (the app dev does not need to connect the dots for every behaviour explicitly) the renderd can then render the scaffolding first so its ready if we were to not finish the main layout in time.
3. anti-flicker: if we are only able to show show the final content about 50% of the time for example during a drag, we should not flicker between the 2 degradation steps but rather stick with showing the scaffolding if we needed to show it once until the behaviour is finished. We should keep track of this not on a global level, but per-sublayout. 
4. maybe this allows us to get more ambitious than the previous multi-threaded design. Cause that would always have some inherent lag even if we had the cpu power for a full relayout every frame on a drag, right? Cause of the multithreading overhead if we need the new layout every frame? If it is possible, maybe we could do smth like this:
    - take inventory of all the running behaviour in the current frame and their affected regions on the render thread
    - using the compositor, take the previous frame and clear the affected regions in that frame
    - Look at the available time until next frame. For each sublayout that has a scaffolding available, try to render its scaffolding (maybe in parallel?). If this does not finish in time, we can show the result from the previous step instead
    - try to render the final content for each sublayout
5. none of this should conflict with our existing ideas about partial swaps, that would in this framing just be one of the ways the app tries to optimize frame delivery

the degradation ladder for an affected region could look like:
a) blank bg
b) scaffolding if available
c) final content

we can add more steps/variations to the ladder but this feels like a good start. What do you think about the approach? I'd especially appreciate your input on multi vs single threading in this case. I need a tight frameloop, so smth like ipc for example could always lag behind by a few frames and therefor would propably not be feasable. On the contrary, a synchronous loop that works through the ladder and for each step through all sublayouts would have the least overhead. But would also synchronously compute layouts that are independent of each other and could be computed in parallel. Plus i am not sure if and how we could interrupt a synchronous loop on the render thread every time we need to deliver a frame. Would we create a seperate compositor thread? If it is possible i feel like multithreading might be faster. We could do either all sublayouts of all steps of the degradation ladder in parallel. Or work through the steps synchronously and just parallelize the sublayouts. Advantage might be that the main thread would not be blocked and could always deliver a frame (although i still dont understand how that part - the frame delivery - works). Can you weigh in on the overhead of multithreading here? Is it negligble? If I do it in this way, the overhead could just eat into the time spent on actual layout jobs but could never result in layouts being delivered in a delayed way right? Cause I would have the main thread await the results of a given ladder step and discard them if they dont arrive in time for the current frame.

1. I agree that scaffolds should be binding
2. clipping old content instead of clearing: preffered behaviour could differ between scenarios, can make these modes available as options to the dev
3. can you summarize the different types of interactions we should allow in behaviours and how we handle them? i can think of:
  - partial swaps: trivial
  - simple transforms like translation/scaling without layout computations required: trivial
  - stuff like drag and drop in a grid/list: we can use a simple translation of the grabbed element, and then flow the other elements around it async on the worker
  - layout updates on an element that is also defined as part of a scaffolding with simplified layout rules (single pass): gets handled with degradation ladder just discussed
  - updates to shader variables (color, border, fill etc): gets sent to gpu immediately
  - how do we best handle adding elements instantly in behaviour in a case where a partial swap is not feasable? we can maybe also do a simmilar kind of scaffold-based degradation ladder. The tricky part being that the size is gonna be unknown until the actual layout is computed. but maybe positioning the element once during the scaffold render and again during the final render is fine here, as if an app does not want that (for example for a grid) - it can be left to it how it wants to avoid that (by for example spawning the element in an intermediate holding container where it then gets moved out of once the final layout is computed asnyc).
  - can you think of any important desktop app layout cases i've forgotten here?
4. how could the actual simplified layout algorithm work? Cause we'd need it to be able to do smth like: move the wall between these to boxes to the mouse x, thus increasing the size of one sibling and decreasing it for another. I feel like we should be fine for not allowing children to affect parent sizes, but would need siblings to be able to affect each other.
5. The current design has the full layouts computed on a worker thread of the renderd. Is this architecture able to ensure a poorly optimized app is not able to negatively affect other app's performances? If one app saturates the cpu with many threads for sublayouts, and the user clicks into another window, can these threads be stopped immediately to free the cpu for the new current app? I am asking cause as far as ive understood our plan inactive apps should not get to use the renderd for any layout work and should need to do all that on their own app thread that is subject to regular "fair" scheduling. and I want to make sure the transition between these 2 modes is possible as i imagine it. And how an inactive app potentially doing relayouts on its own thread could then best submit those? Cause surely that should not happen through the main commit queue. Should it fully render its frames on its own and then submit those to the compositor? If you have multiple options in mind, you can also lay them out for me


Degradation ladder:
Previous solve, same box: only order or content changed. Keep showing it until the new one arrives. This is not a degradation and does not trigger anti-flicker.
- idk about that, wouldnt that look like a lag? though maybe not, as potential changes couldnt've been triggered by behaviour


## Future ideas
- only show barrier if region has interaction triggers/behaviours
- provide a startup layout in a seperate file in a programs folder that the os can immediately show until the app process is ready