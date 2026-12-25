# Speed next to other tools

Measured on 2026-12-24 with `bench/suite`, the released diskbroom 1.0.0 and GitHub's hosted machines, which anybody can use (the `bench` workflow). Every single run is in `bench/results/`. Lower is better. What changed in 1.0.3: [quick scans](#quick-scans) and [folder scans](#folder-scans-in-103).

## In short

- **Files already in memory:** diskbroom is the fastest on every tree on both machines, from 5,000 files to the whole disk. The whole disk of 2.5 million files takes 1.8 s on x86-64 (gdu 2.7 s, `du` 6.2 s), 2.1 million take 0.78 s on ARM64 (gdu 1.4 s, `du` 3.4 s).
- **Cold disk:** the fastest on one large folder and on many small ones. On a deep tree of small folders the disk decides: `ncdu` is ahead on x86-64, where the ranges overlap, and level with `du` on ARM64.
- **The speed comes from using all CPUs.** The total CPU time is close to that of `du`: 8% to 18% more on x86-64 for trees with many folders, up to 14% less on ARM64. On one CPU diskbroom has no such advantage.
- **Memory:** 3 to 9 MB. ncdu needs 2 to 4 MB and is the smallest nearly everywhere.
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
| CPU | AMD EPYC 9V74, 4 virtual cores | Neoverse-N2, 4 virtual cores |
| Memory | 15.6 GB | 15.6 GB |
| Kernel, filesystem | 7.0.0, ext4 | 7.0.0, ext4 |

Versions on both: du 9.4, ncdu 1.19, dust 1.2.8, dua 3.2.0, gdu 6.0.0, duc 1.4.5, and the QDirStat cache writer, which states none. GitHub gives a different processor from time to time, so numbers from different runs of the workflow cannot be compared.

## Warm, x86-64

Median ms, with the fastest and slowest run in brackets. 15 rounds, 7 for the million files, 5 for `/usr` and the whole disk.

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 747K | 1M files | /, 2.5M |
|---|---|---|---|---|---|---|---|
| **diskbroom** | **19.9** (18.8-25) | **60** (59-72) | **30** (29-33) | **5.9** (5.5-6.4) | **663** (662-669) | **568** (566-571) | **1763** (1748-1777) |
| dua | 46 (45-69) | 149 (145-224) | 42 (41-47) | 10.2 (9.8-10.5) | 1439 (1409-1457) | 1337 (1325-1353) | 3934 (3870-3996) |
| gdu | 83 (81-86) | 272 (269-282) | 48 (47-50) | 18.6 (17.8-19.6) | 1038 (1004-1259) | 851 (847-856) | 2673 (2651-2722) |
| ncdu | 61 (59-63) | 206 (205-240) | 89 (86-90) | 9.8 (9.7-10.4) | 2441 (2430-2448) | 1991 (1985-1998) | 6416 (6411-6425) |
| du | 67 (66-76) | 235 (233-249) | 89 (87-92) | 9.7 (9.0-10.2) | 2428 (2414-2452) | 1888 (1872-1938) | 6247 (6229-6265) |
| duc | 67 (66-71) | 216 (215-218) | 101 (99-107) | 14.8 (14.0-15.3) | 3112 (3104-3157) | 1913 (1905-1945) | 7457 (6991-7496) |
| dust | 77 (73-89) | 239 (228-312) | 79 (77-85) | 18.3 (17.5-21) | 2624 (2607-2666) | 2266 (2232-2331) | 6562 (6477-6602) |
| qdirstat | 205 (200-217) | 650 (646-688) | 237 (227-239) | 47 (46-48) | 6211 (6184-6373) | 5830 (5795-5867) | 18131 (17158-18155) |

CPU time, median ms:

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 747K | 1M files | /, 2.5M |
|---|---|---|---|---|---|---|---|
| ncdu | **61** | **206** | 89 | 9.8 | 2440 | 1991 | 6415 |
| du | 67 | 235 | **88** | **9.6** | **2428** | **1888** | **6246** |
| **diskbroom** | 70 | 228 | 99 | 13.3 | 2634 | 2237 | 7010 |
| duc | 67 | 216 | 101 | 14.8 | 3112 | 1912 | 7456 |
| gdu | 88 | 300 | 140 | 19.4 | 3778 | 2995 | 9860 |
| dua | 152 | 512 | 152 | 30 | 5236 | 4648 | 14144 |
| qdirstat | 205 | 650 | 237 | 47 | 6210 | 5829 | 18131 |
| dust | 206 | 643 | 258 | 45 | 7796 | 6901 | 19941 |

Peak memory, MB:

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 747K | 1M files | /, 2.5M |
|---|---|---|---|---|---|---|---|
| ncdu | **2.6** | 3.5 | **2.4** | **2.5** | **2.6** | **2.4** | **4.1** |
| dua | 3.7 | 3.8 | 3.8 | 3.7 | 7.9 | 3.9 | 11.3 |
| **diskbroom** | 3.1 | **3.1** | 3.8 | 2.9 | 7.4 | 8.1 | 9.4 |
| du | 10.7 | 31 | 2.9 | 3.6 | 5.1 | 2.7 | 32 |
| qdirstat | 10.7 | 16.1 | 8.6 | 8.7 | 9.2 | 8.5 | 17.5 |
| duc | 9.2 | 12.2 | 9.3 | 8.6 | 30 | 28 | 46 |
| gdu | 27 | 46 | 24 | 20 | 39 | 25 | 38 |
| dust | 8.6 | 25 | 8.0 | 3.4 | 232 | 194 | 642 |

## Warm, ARM64

Median ms, with the fastest and slowest run in brackets.

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 373K | 1M files | /, 2.1M |
|---|---|---|---|---|---|---|---|
| **diskbroom** | **15.1** (14.7-20.0) | **44** (42-45) | **21** (20-21) | **5.3** (5.1-7.7) | **183** (183-187) | **314** (309-318) | **776** (774-787) |
| gdu | 61 (59-63) | 197 (191-200) | 34 (33-36) | 14.8 (14.1-15.8) | 311 (304-314) | 569 (551-572) | 1353 (1340-1465) |
| du | 52 (50-53) | 178 (172-183) | 64 (63-65) | 9.4 (8.6-9.7) | 731 (725-738) | 1416 (1397-1475) | 3413 (3375-3465) |
| ncdu | 51 (48-52) | 170 (168-174) | 67 (65-67) | 9.6 (9.1-10.3) | 743 (740-750) | 1506 (1497-1526) | 3587 (3570-3619) |
| duc | 57 (56-57) | 182 (180-186) | 76 (76-78) | 14.1 (13.7-14.5) | 998 (995-1008) | 1493 (1474-1526) | 4234 (4220-4256) |
| dua | 71 (68-73) | 231 (225-244) | 73 (69-75) | 15.5 (15.1-15.9) | 935 (919-1019) | 1818 (1778-1929) | 4193 (4038-4415) |
| dust | 117 (112-121) | 372 (354-387) | 129 (123-133) | 23 (23-24) | 1624 (1605-1679) | 3218 (3123-3295) | 7099 (6866-7302) |
| qdirstat | 176 (173-186) | 554 (544-572) | 188 (185-188) | 45 (44-46) | 2130 (2119-2141) | 4696 (4647-4791) | 11262 (11116-11279) |

CPU time, median ms:

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 373K | 1M files | /, 2.1M |
|---|---|---|---|---|---|---|---|
| **diskbroom** | **50** | **163** | 65 | 10.9 | **721** | **1216** | **3074** |
| du | 52 | 177 | **64** | **9.3** | 731 | 1416 | 3413 |
| ncdu | 51 | 170 | 66 | 9.5 | 742 | 1505 | 3586 |
| duc | 56 | 182 | 76 | 14.0 | 998 | 1493 | 4233 |
| gdu | 69 | 224 | 95 | 16.4 | 1090 | 1849 | 4660 |
| qdirstat | 176 | 554 | 188 | 45 | 2130 | 4696 | 11262 |
| dua | 231 | 770 | 231 | 46 | 3061 | 6114 | 14361 |
| dust | 324 | 1065 | 389 | 62 | 4819 | 9523 | 21483 |

Peak memory, MB:

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small, 400 large files | /usr, 373K | 1M files | /, 2.1M |
|---|---|---|---|---|---|---|---|
| ncdu | **2.3** | 3.2 | **2.1** | **2.2** | **2.3** | **2.1** | **3.4** |
| dua | 3.4 | 3.2 | 3.4 | 3.2 | 5.1 | 3.6 | 7.2 |
| **diskbroom** | 3.0 | **3.0** | 3.6 | 2.8 | 4.4 | 8.0 | 6.8 |
| du | 10.1 | 29 | 2.5 | 3.2 | 5.1 | 2.4 | 29 |
| qdirstat | 10.0 | 15.3 | 7.9 | 8.0 | 8.6 | 7.8 | 16.8 |
| duc | 8.6 | 11.3 | 8.7 | 8.0 | 22 | 28 | 38 |
| gdu | 23 | 42 | 19.6 | 15.9 | 22 | 21 | 31 |
| dust | 8.1 | 25 | 7.5 | 2.8 | 101 | 194 | 506 |

## Why du and ncdu could win before

Up to version 0.7.2 `du` was level or ahead on a million files and sometimes on many small folders. The reasons, one by one:

| Suspect | Finding |
|---|---|
| Helper threads | **The cause.** Only one helper joined at each level of the tree. A folder with 1,000 subfolders used 2 threads, however many CPUs were free. Now it uses up to 4 |
| System calls | Not the reason. Each tool asks once about each file, and `du` makes more calls for each folder |
| Idle priority (`SCHED_IDLE`) | Not the reason. Without it the times were the same: 82 and 84 ms, 195 and 188 ms, 1,338 and 1,379 ms |
| CPU quota | One test machine with 4 CPUs really gave the time of one. There no tool gains from threads, and `du` needs the least CPU time |

Since 1.0.0 all threads also stay busy until the end of a scan, and several read one large folder together.

## Cold

The disk cache was emptied before each run. 5 rounds.

x86-64, median ms:

| Tool | one folder, 100K files | 1,000 folders of 150 files | deep tree, 30K files |
|---|---|---|---|
| dua | 375 (368-420) | 593 (506-837) | 311 (281-507) |
| **diskbroom** | **340** (311-418) | **540** (468-946) | 384 (258-493) |
| dust | 552 (498-711) | 827 (585-1515) | 321 (305-553) |
| gdu | 1100 (1027-1263) | 761 (707-1284) | 346 (329-910) |
| ncdu | 927 (899-945) | 1367 (1323-2461) | **272** (256-357) |
| duc | 969 (946-1384) | 1885 (1396-2847) | 358 (289-778) |
| du | 1035 (947-1267) | 1930 (1563-2257) | 410 (288-632) |
| qdirstat | 1420 (1387-1689) | 2508 (2097-3358) | 1002 (907-1328) |

ARM64, median ms:

| Tool | one folder, 100K files | 1,000 folders of 150 files | deep tree, 30K files |
|---|---|---|---|
| **diskbroom** | **207** (203-213) | **269** (268-274) | 162 (155-164) |
| dua | 302 (301-302) | 371 (368-383) | 306 (301-369) |
| gdu | 626 (610-629) | 352 (340-357) | 211 (210-266) |
| dust | 484 (479-490) | 545 (539-562) | 212 (211-218) |
| ncdu | 532 (522-541) | 755 (747-756) | **159** (158-170) |
| du | 567 (565-568) | 727 (724-733) | **159** (155-163) |
| duc | 571 (567-575) | 770 (767-781) | 181 (180-182) |
| qdirstat | 936 (921-939) | 1286 (1274-1292) | 614 (614-699) |

The disk of the x86-64 machine swings by a factor of two between runs. Where ranges overlap, tools cannot be ranked.

## Memory with all helper programs

Peak of the memory a tool and everything it starts use at the same time (PSS), in MB, every 5 ms, `bench/suite/memory.py`:

| Work | Tool | x86-64 | ARM64 |
|---|---|---|---|
| 1,000 folders of 150 files | ncdu | 0.5 | 0.4 |
| 1,000 folders of 150 files | du | 0.6 | 0.5 |
| 1,000 folders of 150 files | dua | 3.5 | 3.2 |
| 1,000 folders of 150 files | **diskbroom** | 4.5 | 4.5 |
| 1,000 folders of 150 files | gdu | 21.5 | 20.8 |
| 1,000 folders of 150 files | dust | 29.5 | 27.4 |
| Whole disk | ncdu | 2.3 | 1.8 |
| Whole disk | dua | 11.7 | 7.2 |
| Whole disk | du | 29.8 | 27.6 |
| Whole disk | gdu | 33.6 | 31.6 |
| Whole disk | **diskbroom `agent scan full`**, itself | 17.7 | 21.1 |
| Whole disk | **the same, with `apt-get`, `docker` and `snap`** | 120.3 | 127.1 |
| Whole disk | dust | 637.9 | 505.3 |
| Quick scan | **diskbroom** | 54.6 | 43.8 |

A full scan asks APT, Docker and snap for the sizes of their packages, and `apt-get` alone takes about 80 MB for a moment. Most of a quick scan is the saved folder data, which is read in place from the disk cache: [incremental scan](incremental-scan.md#where-the-memory-goes).

## Quick scans

Quick scans reuse saved data, so they are not part of this comparison. On an ARM64 server in use with 2 CPUs, 2.2 million files, 12 scans each, taking turns:

| | Best | Median | CPU, median |
|---|---|---|---|
| 0.7.2 | 0.50 s | 0.58 s | 0.76 s |
| 0.8.0 | 0.37 s | 0.46 s | 0.68 s |
| 1.0.0 | 0.20 s | 0.21 s | 0.36 s |

1.0.3 against 1.0.2 on GitHub's machines, the whole disk, 31 pairs in random order ([raw runs](../../bench/results), `1.0.3-quick-*`), median and 95th percentile:

| | Files | Time | CPU | Peak memory | 1.0.3 faster in |
|---|---|---|---|---|---|
| x86-64, 1.0.2 | 991,000 | 50.9 ms, 78.4 | 172.9 ms, 175.4 | 27.7 MB | |
| x86-64, 1.0.3 | 991,000 | 26.6 ms, 63.1 | 80.4 ms, 82.3 | 25.3 MB | 28 of 31 |
| ARM64, 1.0.2 | 614,000 | 15.3 ms, 17.6 | 44.4 ms, 46.6 | 15.1 MB | |
| ARM64, 1.0.3 | 614,000 | 9.9 ms, 10.6 | 25.1 ms, 26.6 | 14.8 MB | 31 of 31 |

Five quick scans of each were compared with a full one right after: the same bytes, the same suggestions and the same protection every time.

On the ARM64 server in use the gain is smaller, 0.259 s to 0.213 s, because hundreds of programs run there and finding their open files takes a third of the time.

Where the time goes and what the memory is: [incremental scan](incremental-scan.md#cost).

## Folder scans in 1.0.3

A close look at a folder is as fast as before. Same machines, 31 warm and 15 cold rounds in random order (`1.0.3-folders-*`), median time / CPU in ms and peak memory in MB:

| | x86-64: 1.0.2 | 1.0.3 | du | ncdu | ARM64: 1.0.2 | 1.0.3 | du | ncdu |
|---|---|---|---|---|---|---|---|---|
| 300 folders deep, 30K files | 60 / 60 / 4.4 | 61 / 60 / 4.5 | 60 / 60 / 3.8 | 62 / 62 / 2.9 | 22 / 22 / 4.1 | 22 / 22 / 4.2 | 24 / 24 / 7.2 | 26 / 26 / 2.6 |
| 3,000 folders, 30K files | 30 / 100 / 3.5 | 30 / 100 / 3.8 | 86 / 86 / 2.9 | 87 / 87 / 2.3 | 12 / 38 / 3.3 | 12 / 38 / 3.3 | 34 / 34 / 2.4 | 36 / 36 / 2.1 |
| nearly all in one branch, 26K files | 28 / 96 / 3.0 | 28 / 96 / 3.0 | 89 / 89 / 2.6 | 88 / 88 / 2.3 | 11 / 36 / 2.7 | 11 / 36 / 2.7 | 35 / 35 / 2.3 | 36 / 36 / 2.0 |
| 1,000 folders, 150K files | 90 / 339 / 4.6 | 89 / 338 / 4.6 | 276 / 276 / 2.5 | 296 / 296 / 2.3 | 33 / 122 / 5.1 | 33 / 121 / 5.1 | 121 / 121 / 2.1 | 137 / 137 / 2.0 |
| one folder, 30K files | 20 / 69 / 2.9 | 20 / 68 / 2.9 | 66 / 66 / 10.8 | 59 / 59 / 2.6 | 8 / 25 / 2.6 | 8 / 25 / 2.7 | 27 / 27 / 10.1 | 27 / 27 / 2.3 |
| cold: 300 deep | 312 / 202 / 4.2 | 308 / 202 / 4.3 | 294 / 204 / 3.8 | 321 / 208 / 2.9 | 125 / 76 / 4.1 | 124 / 76 / 4.3 | 129 / 81 / 7.3 | 132 / 83 / 2.5 |
| cold: 1,000 folders | 591 / 1317 / 4.2 | 589 / 1322 / 4.3 | 1521 / 1082 / 2.5 | 1912 / 1102 / 2.3 | 228 / 516 / 5.0 | 226 / 515 / 5.3 | 566 / 403 / 2.1 | 576 / 414 / 1.9 |

- **Cold and deep:** level with ncdu on x86-64, where the ranges overlap and `du` is 5% ahead, and first on ARM64.
- **CPU:** as much as `du` or less on deep trees, and within 10% of it elsewhere on ARM64 while warm. On x86-64 it is 4% to 23% more, and on a cold disk with many folders 22% to 28% more on both. Two virtual cores share a real one on x86-64, so four threads count more time for the same work. With two threads that part is gone, but a scan takes 40% to 60% longer, so it stays at four.
- **Memory:** over 4 MB on the deep tree and with 1,000 folders. ncdu needs 2 to 3 MB.
- **Totals:** every run of both versions gave the total of `du` without the folder itself: `du` counts the blocks of the folder it is given, diskbroom only what lies in it.

## Do the totals agree with du?

| Tool | Agrees | Difference |
|---|---|---|
| dust, dua, gdu, ncdu, duc | yes | 0 bytes on every folder of both GitHub machines |
| diskbroom | yes | lower by exactly the block of the folder itself, which it does not count |
| QDirStat | no | the cache file holds lengths, not disk blocks |

On the whole disk ncdu was within 0.1%. duc counts a file with several names once only with `-H`, which is used here.

## What the watcher costs

Whole programs with a watcher running, `bench/suite/apps.py`, a fresh ext4 image, median ms of 9 rounds in random order. In brackets: processor time of the watcher itself in ms.

x86-64:

| Work | No watcher | 0.8.0 normal | 0.8.0 incremental | 1.0.0 normal | 1.0.0 incremental |
|---|---|---|---|---|---|
| database, 2,000 synced commits | 591 ms | 513 (0) | 632 (0) | 685 (0) | 602 (0) |
| database, 40,000 commits, no sync | 415 ms | 414 (0) | 499 (0) | 414 (0) | 500 (0) |
| log, 200,000 lines, no buffer | 223 ms | 228 (0) | 480 (260) | 235 (0) | 437 (50) |
| unpack a tar of 20,000 files | 477 ms | 552 (160) | 589 (170) | 549 (110) | 588 (110) |
| delete 20,000 files | 370 ms | 405 (210) | 405 (200) | 401 (140) | 404 (150) |
| compile 200 C files | 2645 ms | 2610 (30) | 2618 (30) | 2608 (30) | 2621 (30) |
| write a 400 MB file | 74 ms | 74 (0) | 75 (0) | 74 (0) | 75 (0) |

ARM64:

| Work | No watcher | 0.8.0 normal | 0.8.0 incremental | 1.0.0 normal | 1.0.0 incremental |
|---|---|---|---|---|---|
| database, 2,000 synced commits | 398 ms | 392 (0) | 395 (0) | 393 (0) | 404 (0) |
| database, 40,000 commits, no sync | 281 ms | 281 (0) | 321 (0) | 282 (0) | 320 (0) |
| log, 200,000 lines, no buffer | 139 ms | 140 (0) | 221 (20) | 140 (0) | 214 (10) |
| unpack a tar of 20,000 files | 280 ms | 321 (90) | 338 (90) | 319 (60) | 337 (60) |
| delete 20,000 files | 238 ms | 268 (120) | 273 (120) | 267 (90) | 269 (80) |
| compile 200 C files | 2132 ms | 2136 (20) | 2130 (20) | 2138 (20) | 2136 (20) |
| write a 400 MB file | 65 ms | 65 (0) | 66 (0) | 65 (0) | 65 (0) |

- **Builds and large files:** no cost that can be measured.
- **Databases without sync and logs without a buffer:** these make a system call for each line, the worst case. Only incremental mode adds something: about 2 us per commit and 1 us per log line on x86-64, 1 us and 0.4 us on ARM64.
- **Unpacking and deleting many small files:** 14% to 23% and 8% to 13% longer. The kernel makes an event for each file, and this is the price of that.
- **Synced commits** swing by a factor of two between runs on x86-64, because the disk decides. They show no reliable difference.
- 1.0.0 costs programs about as much as 0.8.0 here, where a CPU is free for the watcher. The watcher itself uses a quarter to a third less processor time, and for the log a fifth to a half. With one CPU for both, the log took 29% longer than without a watcher instead of 135%, and deleting 30% instead of 65%.

A minute of steady work, `bench/suite/mixed.py`: 40 commits, 400 log lines, 5 unpacks, 5 deletes and 4 compiler runs a second, with a quick scan every 10 s:

| | No watcher | Normal | Incremental |
|---|---|---|---|
| x86-64, database commit, p95 | 0.085 ms | 0.096 ms | 0.113 ms |
| x86-64, log line, p95 | 0.009 ms | 0.01 ms | 0.012 ms |
| x86-64, unpack, p95 | 3.109 ms | 3.479 ms | 3.205 ms |
| x86-64, delete, p95 | 1.316 ms | 1.536 ms | 1.469 ms |
| x86-64, compile, p95 | 21.375 ms | 19.531 ms | 23.812 ms |
| x86-64, watcher CPU in the minute | - | 150 ms | 160 ms |
| x86-64, watcher memory | - | 1.8 MB | 1.8 MB |
| x86-64, quick scan, median | 1154 ms | 933 ms | 1060 ms |
| x86-64, last quick scan equals a full one | yes | yes | yes |
| ARM64, database commit, p95 | 0.089 ms | 0.086 ms | 0.094 ms |
| ARM64, log line, p95 | 0.013 ms | 0.013 ms | 0.014 ms |
| ARM64, unpack, p95 | 2.974 ms | 3.061 ms | 3.061 ms |
| ARM64, delete, p95 | 1.252 ms | 1.224 ms | 1.158 ms |
| ARM64, compile, p95 | 14.568 ms | 14.698 ms | 14.602 ms |
| ARM64, watcher CPU in the minute | - | 130 ms | 140 ms |
| ARM64, watcher memory | - | 1.8 MB | 1.8 MB |
| ARM64, quick scan, median | 577 ms | 512 ms | 551 ms |
| ARM64, last quick scan equals a full one | yes | yes | yes |

No event was lost.
