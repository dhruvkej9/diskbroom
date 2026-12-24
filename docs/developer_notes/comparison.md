# Speed next to other tools

Measured on 2026-12-24 with `bench/suite/compete.py`, the released diskbroom 0.8.0 and GitHub's hosted machines, which anybody can use. The cold runs and the cost of the watcher come from another virtual machine. Every single run is in `bench/results/`. Lower is better.

## In short

- **Many files in many folders:** diskbroom is the fastest or second. A million files take 0.35 s on x86-64 (gdu 0.54 s, `du` 1.23 s) and 0.32 s on ARM64 (gdu 0.57 s, `du` 1.43 s).
- **gdu is faster on the x86-64 `/usr`** with 747,000 files and folders: 0.64 s against 0.72 s.
- **One flat folder:** a small lead, 4% to 8% before ncdu. Only one CPU can read one folder.
- **A few thousand files:** all good tools need 5 to 10 ms.
- **The speed comes from using all CPUs.** The total CPU time is close to that of `du`, on x86-64 11% to 33% more for trees with many folders. On one CPU diskbroom has no advantage there.
- **Memory:** 2.5 MB for one folder, up to 12.5 MB with four threads. ncdu needs 2 to 4 MB.
- **Totals:** every tool agrees with `du`, except QDirStat, whose cache file holds file lengths.

## Method

| Point | How |
|---|---|
| Order | new random order in every round, the seed is in the result file |
| Warm-up | one run of each tool that is not timed |
| Coverage | one filesystem for every tool (`-x`). For `/`, all other disks are unmounted in a private view of the mounts, because `agent scan full` walks every local disk |
| Saved data | diskbroom's `/var/cache/diskbroom` is hidden and empty before each run, so nothing from an earlier scan or a watcher helps |
| Total | compared with `du -xs --block-size=1` of the same round |
| Failure | a tool that exits with an error, takes too long or gives no total gets no time |
| CPU, faults, switches | median of all runs |
| Peak memory | highest of all runs, started from a small C program (`launch.c`), because a child inherits the peak of the process that starts it |
| Output | duc's and QDirStat's files go to memory, not to the disk. ncdu exports to `/dev/null` when timed; its total comes from an export in the warm-up |

All tools ran as root.

| | x86-64 | ARM64 |
|---|---|---|
| Machine | GitHub `ubuntu-24.04` | GitHub `ubuntu-24.04-arm` |
| CPU | Intel Xeon 6975P-C, 4 virtual cores | Neoverse-N2, 4 virtual cores |
| Memory | 15.3 GB | 15.6 GB |
| Kernel, filesystem | 7.0.0, ext4 | 7.0.0, ext4 |

Versions on both: du 9.4, ncdu 1.19, dust 1.2.8, dua 3.2.0, gdu 6.0.0, duc 1.4.5, and the QDirStat cache writer, which states none.

## Warm, x86-64

Median ms, with the fastest and slowest run in brackets. 15 rounds, 7 for the million files.

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 747K | 1M files |
|---|---|---|---|---|---|---|
| **diskbroom** | **41** (39-43) | **127** (121-140) | **23** (22-25) | 5.2 (5.1-5.6) | 718 (668-747) | **353** (351-355) |
| gdu | 57 (54-59) | 172 (170-199) | 32 (31-34) | 11.0 (10.4-11.2) | **636** (620-659) | 540 (534-558) |
| du | 53 (50-55) | 170 (164-186) | 51 (48-53) | **5.0** (4.9-5.2) | 1206 (1195-1238) | 1230 (1224-1243) |
| ncdu | 44 (43-47) | 137 (134-150) | 54 (50-59) | 5.2 (5.0-5.8) | 1272 (1262-1298) | 1330 (1323-1342) |
| duc | 50 (49-53) | 150 (147-153) | 60 (57-65) | 8.6 (8.1-9.2) | 1848 (1836-1864) | 1294 (1290-1308) |
| dua | 56 (53-60) | 188 (179-197) | 48 (46-50) | 11.5 (11.1-12.1) | 1679 (1576-1740) | 1397 (1382-1472) |
| dust | 90 (87-96) | 285 (271-298) | 98 (95-102) | 17.1 (16.7-18.5) | 2566 (2464-2728) | 2341 (2278-2383) |
| qdirstat | 147 (143-156) | 431 (424-484) | 141 (139-147) | 31 (30-32) | 3351 (3323-3397) | 3367 (3361-3409) |

CPU time, median ms:

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 747K | 1M files |
|---|---|---|---|---|---|---|
| ncdu | 44 | 137 | 53 | 5.2 | 1272 | 1330 |
| du | 53 | 170 | **51** | **4.9** | **1205** | **1230** |
| **diskbroom** | **41** | **126** | 68 | 5.2 | 1481 | 1363 |
| duc | 50 | 150 | 60 | 8.5 | 1847 | 1294 |
| gdu | 62 | 203 | 93 | 11.6 | 2356 | 1877 |
| qdirstat | 147 | 431 | 141 | 31 | 3350 | 3366 |
| dua | 187 | 672 | 176 | 37 | 6131 | 5084 |
| dust | 267 | 872 | 336 | 50 | 8443 | 7885 |

Peak memory, MB:

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 747K | 1M files |
|---|---|---|---|---|---|---|
| ncdu | 2.6 | 3.5 | **2.4** | **2.5** | **2.6** | **2.4** |
| dua | 3.8 | 3.8 | 3.9 | 3.7 | 8.7 | 3.9 |
| **diskbroom** | **2.5** | **2.5** | 8.7 | 2.6 | 7.7 | 12.5 |
| du | 10.7 | 31 | 2.9 | 3.6 | 5.1 | 2.7 |
| qdirstat | 10.6 | 16.0 | 8.5 | 8.6 | 9.3 | 8.6 |
| duc | 9.2 | 12.3 | 9.4 | 8.7 | 29 | 29 |
| gdu | 27 | 47 | 24 | 19.7 | 38 | 26 |
| dust | 8.6 | 25 | 8.0 | 3.4 | 232 | 195 |

## Warm, ARM64

Median ms, with the fastest and slowest run in brackets.

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 373K | 1M files |
|---|---|---|---|---|---|---|
| **diskbroom** | **49** (47-53) | **161** (159-165) | **23** (23-24) | **9.4** (9.3-9.7) | **216** (202-224) | **316** (314-318) |
| gdu | 61 (59-63) | 196 (193-200) | 35 (34-38) | 14.8 (14.4-17.0) | 316 (307-331) | 572 (560-592) |
| du | 52 (50-57) | 176 (174-181) | 65 (64-66) | 9.7 (9.5-10.0) | 709 (698-719) | 1431 (1418-1478) |
| ncdu | 51 (50-56) | 170 (167-176) | 67 (66-68) | 9.9 (9.7-10.1) | 726 (718-738) | 1532 (1523-1567) |
| duc | 57 (56-66) | 184 (181-187) | 77 (75-78) | 14.6 (14.2-14.8) | 991 (971-1011) | 1535 (1499-1570) |
| dua | 72 (71-76) | 240 (233-250) | 75 (71-80) | 15.9 (15.4-17.1) | 981 (933-1056) | 1902 (1837-1940) |
| dust | 118 (112-123) | 381 (366-398) | 131 (127-135) | 24 (24-25) | 1645 (1612-1764) | 3289 (3176-3364) |
| qdirstat | 176 (175-179) | 565 (553-581) | 189 (186-200) | 46 (45-46) | 2126 (2098-2149) | 4845 (4747-4862) |

CPU time, median ms:

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 373K | 1M files |
|---|---|---|---|---|---|---|
| **diskbroom** | **49** | **160** | 68 | **9.4** | **705** | **1231** |
| du | 51 | 176 | **65** | 9.6 | 708 | 1431 |
| ncdu | 51 | 170 | 67 | 9.8 | 726 | 1532 |
| duc | 57 | 184 | 77 | 14.5 | 990 | 1535 |
| gdu | 66 | 223 | 97 | 15.3 | 1100 | 1882 |
| qdirstat | 176 | 565 | 189 | 46 | 2126 | 4845 |
| dua | 229 | 805 | 235 | 46 | 3258 | 6418 |
| dust | 322 | 1084 | 393 | 63 | 4877 | 9737 |

Peak memory, MB:

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 373K | 1M files |
|---|---|---|---|---|---|---|
| ncdu | **2.3** | 3.2 | **2.1** | **2.2** | **2.3** | **2.1** |
| dua | 3.4 | 3.2 | 3.4 | 3.2 | 5.2 | 3.6 |
| **diskbroom** | 2.3 | **2.3** | 8.4 | 2.4 | 4.9 | 12.3 |
| du | 10.1 | 29 | 2.5 | 3.2 | 5.1 | 2.4 |
| qdirstat | 9.9 | 15.1 | 7.8 | 7.9 | 8.5 | 7.6 |
| duc | 8.6 | 11.2 | 8.7 | 8.0 | 22 | 28 |
| gdu | 23 | 42 | 19.4 | 16.2 | 22 | 22 |
| dust | 8.1 | 25 | 7.5 | 2.7 | 101 | 194 |

## Why du and ncdu could win before

Up to version 0.7.2 `du` was level or ahead on a million files and sometimes on many small folders. The reasons, one by one:

| Suspect | Finding |
|---|---|
| Helper threads | **The cause.** Only one helper joined at each level of the tree. A folder with 1,000 subfolders used 2 threads, however many CPUs were free. Now it uses up to 4 |
| System calls | Not the reason. Each tool asks once about each file, and `du` makes more calls for each folder |
| Idle priority (`SCHED_IDLE`) | Not the reason. Without it the times were the same: 82 and 84 ms, 195 and 188 ms, 1,338 and 1,379 ms |
| CPU quota | One test machine with 4 CPUs really gave the time of one. There no tool gains from threads, and `du` needs the least CPU time |

## Whole disk, ARM64, version 0.7.2

151 GB on a server in use. All 5 planned rounds finished. Software builds ran at the same time and the load was 4 to 7 on 2 CPUs, which hurts diskbroom most, because it runs at idle priority.

| Tool | Median s | Min-max | CPU s | Peak MB |
|---|---|---|---|---|
| diskbroom `agent folder` | 9.6 | 7.9-20.1 | 6.4 | 5.4 |
| du | 11.7 | 10.0-15.9 | 6.8 | 11 |
| diskbroom `agent scan full` | 14.7 | 12.0-19.4 | 8.7 | 92, itself 11 |
| ncdu | 15.3 | 11.7-18.1 | 7.3 | 3.8 |
| gdu | 17.3 | 8.8-18.3 | 11.5 | 28 |
| duc | 21.1 | 15.2-29.6 | 11.8 | 53 |
| dust | 27.5 | 23.6-35.2 | 15.3 | 821 |
| dua | FAILED | stopped after 240 s | | |
| QDirStat | FAILED | the script misread a file name in its cache file | | |

- The ranges overlap a lot. CPU time is the steadier number here.
- `agent scan full` starts other programs, and 92 MB is the largest of them.
- The reason for dua's timeout is unknown. It ran without trouble on x86-64.
- The QDirStat failure was in the script, not in QDirStat. The script is corrected, but the whole disk was not measured again.
- Files were not counted in this run, because it was stopped after the last round.

## Cold, x86-64

The disk cache was emptied before each run. 5 rounds, median ms, on a virtual machine with an AMD EPYC and a CPU quota of about one core:

| Tool | /usr, 82K | flat, 100K files |
|---|---|---|
| **diskbroom** | **1044** (998-1143) | 428 (403-456) |
| ncdu | 1182 (1054-1356) | **426** (400-438) |
| du | 1178 (1096-1306) | 466 (421-552) |
| duc | 1237 (1192-1328) | 479 (458-509) |
| gdu | 1078 (1005-1148) | 610 (589-645) |
| dua | 1332 (1198-1557) | 852 (629-962) |
| qdirstat | 1649 (1461-1895) | 758 (711-855) |
| dust | 1576 (1464-2719) | 1026 (886-1176) |

The disk decides most of this. The ranges of the first tools overlap, so they cannot be ranked.

## Quick scans

Quick scans reuse saved data, so they are not part of this comparison. On the server above, 2.2 million files, 12 scans each, taking turns:

| | Best | Median | CPU, median |
|---|---|---|---|
| 0.7.2 | 0.50 s | 0.58 s | 0.76 s |
| 0.8.0 | 0.37 s | 0.46 s | 0.68 s |

Where the time goes and what the memory is: [incremental scan](incremental-scan.md#cost).

## Do the totals agree with du?

| Tool | Agrees | Difference |
|---|---|---|
| dust, dua, gdu, ncdu, duc | yes | 0 bytes on every folder of both GitHub machines |
| diskbroom | yes | lower by exactly the block of the folder itself, which it does not count |
| QDirStat | no | the cache file holds lengths, not disk blocks |

On the ARM64 server all totals were within 0.1% of `du`, while files changed during the runs. duc counts a file with several names once only with `-H`, which is used here.

## What the watcher costs

Whole programs with a watcher running, `bench/suite/apps.py` on the virtual machine above, a fresh ext4 image, median ms of 5 rounds in random order. In brackets: processor time of the watcher itself in ms.

| Work | No watcher | 0.7.2 normal | 0.7.2 incremental | 0.8.0 normal | 0.8.0 incremental |
|---|---|---|---|---|---|
| database, 2,000 synced commits | 997 ms | 881 (0) | 2058 (50) | 1456 (0) | 979 (0) |
| database, 40,000 commits, no sync | 145 ms | 149 (0) | 367 (150) | 150 (0) | 165 (0) |
| log, 200,000 lines, no buffer | 47 ms | 51 (0) | 414 (270) | 50 (0) | 106 (10) |
| unpack a tar of 20,000 files | 161 ms | 395 (170) | 465 (230) | 185 (50) | 187 (50) |
| delete 20,000 files | 148 ms | 391 (130) | 398 (150) | 252 (100) | 247 (100) |
| compile 200 C files | 5928 ms | 5974 (30) | 6259 (30) | 5813 (20) | 5762 (30) |
| write a 400 MB file | 85 ms | 85 (0) | 85 (0) | 81 (0) | 83 (0) |
| Watcher, all of it | | (330) | (880) | (170) | (190) |

- **Builds and large files:** no cost that can be measured.
- **Databases without sync and logs without a buffer:** these make a system call for each line, the worst case. Incremental mode adds about 0.5 us per commit and 0.3 us per log line.
- **Unpacking and deleting many small files:** 15% and about 70% longer. Deleting is the most expensive work for a watcher, because each file is an event and the program itself does little.
- **Synced commits** swing by a factor of two between runs, because the disk decides. They show no reliable difference.
- One CPU has to do both jobs here. With a free CPU the program waits less.

Memory of the watcher on two servers: 1.0 and 1.8 MB. The hub: 1.9 MB. Version 0.7.2 used 12 to 44 s of processor time per hour on the ARM64 server, the higher number while software was being built there.

## What the tools do besides

| Tool | Extra work in the measured run |
|---|---|
| diskbroom `agent folder` | ages, kinds of files, the largest files |
| diskbroom `agent scan full` | also cleanup suggestions, files in use, Docker and package caches |
| duc, QDirStat | write a file that can be browsed later |
| ncdu, gdu, dua, dust | keep or show a tree. ncdu, gdu and dua can also be browsed in the terminal |
| du | the total only |

## Where others are better

- `du` is installed everywhere and uses the least CPU time on trees with many folders.
- ncdu used the least memory almost everywhere.
- gdu was faster on the large x86-64 `/usr`.

## Repeat it

On GitHub: fork, open Actions, run `bench` with a released version. By hand:

```sh
python3 bench/suite/fixtures.py /data/fx big
bash bench/suite/tools.sh tools
sudo python3 bench/suite/compete.py ./diskbroom tools warm.json /data/fx/many /usr --rounds 15 --seed 1
sudo python3 bench/suite/compete.py ./diskbroom tools cold.json /usr --rounds 5 --cold
sudo python3 bench/suite/compete.py ./diskbroom tools disk.json / --rounds 5 --live
sudo python3 bench/suite/apps.py watcher.json 5 ./diskbroom
```

The result file is written at the end, so a run that is stopped leaves none. Use `--cold` only on a machine nobody else uses.
