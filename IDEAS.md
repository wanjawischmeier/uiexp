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
- 