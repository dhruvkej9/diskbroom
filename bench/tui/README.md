# Terminal screen benchmark

The same screen in several toolkits: 128 x 34 cells, a title, 28 visible rows of 200, each with a colored box, a name, a bar and a size. The cursor moves one row per frame for 3,000 frames, then the program ends.

`run.sh` starts each program in its own pseudo terminal and prints wall time, CPU time, peak memory and file size.
