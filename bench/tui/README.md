# Terminal screen benchmark

The same screen in several toolkits: 128 x 34 cells, a title, 28 visible rows of 200, each with a colored box, a name, a bar and a size. The cursor moves one row per frame for 3,000 frames, then the program ends.

`run.sh` starts each program in its own pseudo terminal and prints wall time, CPU time, peak memory and file size.

## Results

x86_64, 4 vCPU, best of 5. Lower is better.

| Toolkit | Time | CPU | Peak memory | File size |
|---|---:|---:|---:|---:|
| Blood 0.0.20, `tui` | 0.21 s | 0.18 s | 2.2 MB | 587 KB |
| Zig 0.17.1, libvaxis | 0.27 s | 0.26 s | 1.9 MB | 573 KB |
| Rust, ratatui | 0.49 s | 0.38 s | 2.3 MB | 492 KB |
| C, ncurses | 0.62 s | 0.58 s | 3.0 MB | 15 KB + shared libraries |
| C++, FTXUI | 1.34 s | 0.72 s | 3.8 MB | 195 KB + shared libraries |
| Go, Bubble Tea | 5.56 s | 0.61 s | 10.2 MB | 3.4 MB |

Bubble Tea limits its frame rate, so compare its CPU time, not its total time.

Per frame, Rust needs about 0.16 ms and Blood 0.07 ms. A screen that redraws once per key press shows no difference. diskbroom uses ratatui because the TUI then shares one binary and one set of types with the hub.

The Zig build expects a libvaxis checkout next to the repository folder: `zig build --release=fast` in `zig/`.
