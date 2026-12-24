# Benchmark suite

All scripts read only, apart from `fixtures.py`, which writes test folders where it is told to.

| Script | What it does |
|---|---|
| `fixtures.py DIR [big]` | test folders: empty, flat 30K and 100K, wide, nested 300 levels, 1,000 folders with 150 files, 3,000 with 10, hard links, sparse files, small files beside 400 large ones; `big` adds a million files and 3,000 files of 1.1 MB |
| `launch.c` | runs a command N times: p50, p95, p99 and best wall time, median CPU, page faults and context switches, peak memory. A command that fails gets no numbers |
| `folder.sh DIR RUNS BIN...` | `agent folder` on each fixture, the binaries taking turns |
| `logins.sh BIN` | not a benchmark: real password and key logins to a throwaway SSH server in Docker, and a search for plain-text secrets |
| `compete.py DISKBROOM TOOLS OUT.json DIR...` | the size of each folder with diskbroom and with du, dust, dua, gdu, ncdu, duc and QDirStat: time, CPU, memory and whether the total agrees with `du`. New random order in every round. `--cold` empties the disk cache before each run |
| `memory.py DISKBROOM TOOLS OUT.json DIR` | peak memory of a folder scan, a full scan and a quick scan, with all helper programs they start, every 5 ms |
| `mixed.py DISKBROOM OUT.json` | a minute of steady work (database, log, unpacking, deleting, compiler) without a watcher and with one: delay of each kind of work, the watcher's CPU and memory, quick scans meanwhile, and whether the last one agrees with a full scan |
| `apps.py OUT.json ROUNDS BIN...` | what a running watcher costs a database, a log, unpacking, a compiler and a large copy, next to no watcher |
| `tools.sh DIR` | downloads the tools for `compete.py` |
| `same.py OLD NEW PATH...` | compares the output of two binaries for each folder, and of a full scan with `scan` |
| `micro.c` | the kernel's share: listing and asking about every file in one folder, sorted, unsorted, `statx` and `io_uring` |
| `visit.py`, `replay.c` | how many folders and files a quick scan has to ask about, and how long that takes alone |
| `writes.c` | what a running watcher costs programs that write files |

Example:

```sh
python3 fixtures.py /data/fx
bash folder.sh /data/fx 41 ./diskbroom-old ./diskbroom-new
sudo python3 same.py ./diskbroom-old ./diskbroom-new /data/fx/* /usr/lib scan
```
