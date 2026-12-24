# Speed next to other tools

Measured on 2026-12-24 with `bench/suite/compete.py` and the released diskbroom 0.7.2. Every single run is in `bench/results/`. Lower is better.

## In short

- **Warm, x86-64:** diskbroom had the lowest median on five of six folders. On a million files the gap to `du` is 3% and the ranges overlap, so that is a tie. `du` and ncdu were ahead on the folder with a few large files.
- **On many small folders** diskbroom is faster only because it uses more than one CPU. It spends about 20% more CPU time than `du`, and on a single CPU it is slower.
- **Cold, x86-64:** the first four tools are too close to rank.
- **Whole disk, ARM64:** the server was overloaded, so those times show the order of size at best.
- **Totals:** every tool that gave a total agrees with `du`, except QDirStat, whose cache file holds file lengths.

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
| CPU | AMD EPYC, 4 cores, virtual | Neoverse-N1, 2 cores, virtual |
| Memory | 7.8 GB | 11.6 GB |
| Kernel, filesystem | 6.18.60, ext4 | 7.0.0, ext4 |
| du, ncdu | 9.7, 1.22 | 9.4, 1.19 |
| Same on both | dust 1.2.8, dua 3.2.0, gdu 6.0.0, duc 1.4.5, the QDirStat cache writer (states no version) | |

## Warm, x86-64

Median ms, with the fastest and slowest run in brackets. 15 rounds, 7 for the million files.

| Tool | flat, 30K files | flat, 100K files | 3,000 small folders | 5,000 small and 400 large files | /usr, 82K | 1M files |
|---|---|---|---|---|---|---|
| diskbroom | **31** (29-60) | **95** (91-142) | **29** (26-60) | 7.5 (6.8-9.1) | **76** (52-150) | **1031** (917-1089) |
| du | 43 (40-75) | 147 (136-178) | 42 (39-86) | **6.8** (6.3-8.4) | 105 (98-145) | 1058 (1013-1174) |
| ncdu | 34 (31-54) | 105 (101-125) | 46 (41-93) | 7.4 (6.2-9.2) | 111 (103-159) | 1120 (1075-1204) |
| duc | 41 (36-76) | 119 (114-136) | 53 (49-94) | 11 (10-19) | 165 (139-199) | 1132 (1053-1240) |
| gdu | 60 (47-116) | 166 (145-201) | 54 (35-94) | 16 (14-22) | 151 (126-201) | 1953 (1814-2061) |
| dua | 70 (40-347) | 538 (300-743) | 138 (35-261) | 16 (7.2-21) | 504 (253-745) | 5547 (5100-7268) |
| dust | 107 (38-226) | 607 (322-955) | 292 (139-456) | 20 (14-25) | 758 (391-884) | 7533 (6262-8864) |
| QDirStat | 128 (121-167) | 387 (379-427) | 140 (129-177) | 35 (33-46) | 332 (307-365) | 3542 (3352-3835) |

CPU time and peak memory:

| Tool | CPU ms, 3,000 small folders | CPU ms, /usr | CPU ms, 1M files | Peak MB, 100K files | Peak MB, /usr | Peak MB, 1M files |
|---|---|---|---|---|---|---|
| diskbroom | 49 | 133 | 1066 | 2.6 | 4.0 | 2.6 |
| du | 41 | 100 | 1037 | 31 | 2.7 | 2.7 |
| ncdu | 43 | 106 | 1108 | 3.6 | 2.4 | 2.3 |
| duc | 50 | 145 | 1086 | 12 | 11 | 27 |
| gdu | 89 | 198 | 1973 | 44 | 27 | 23 |
| dua | 202 | 532 | 5932 | 3.8 | 3.8 | 3.8 |
| dust | 310 | 808 | 7472 | 25 | 21 | 223 |
| QDirStat | 130 | 314 | 3523 | 16 | 8.5 | 8.3 |

### Many small folders

This case depends on the conditions, so it was repeated with two more seeds and 41 rounds each:

| Run | diskbroom, median ms | du | ncdu | gdu |
|---|---|---|---|---|
| seed 1, 15 rounds | 29 | 42 | 46 | 54 |
| seed 11, 41 rounds | 34 | 50 | 53 | 60 |
| seed 12, 41 rounds | 32 | 47 | 49 | 47 |

A separate check ran one tool 25 times in a row. These runs are not in the result files:

| CPUs allowed | diskbroom, median ms (best) | du |
|---|---|---|
| 1 | 51 (48) | 47 (45) |
| 2 | 45 (27) | 48 (45) |
| 4 | 64 (34) | 53 (48) |

- On one CPU `du` wins by about 9%.
- With more CPUs diskbroom takes either about 28 ms or about 50 ms. In most of the slow runs the wall time equals the CPU time, so its threads did not run side by side.
- A likely reason is its idle priority (`SCHED_IDLE`), which leaves the choice of CPU to the kernel and gives way to all other work. A test without that priority was too noisy to prove it.
- The number of system calls does not explain the extra CPU time: both ask once about each file, and `du` makes more calls for each folder. diskbroom has 1,180 page faults here and `du` 318.

On a million files wall time and CPU time are also almost equal for diskbroom, so its second thread gained nothing there.

## Cold, x86-64

The disk cache was emptied before each run. 5 rounds, median ms.

| Tool | /usr | flat, 100K files |
|---|---|---|
| diskbroom | 983 (875-1082) | 404 (362-461) |
| gdu | 1055 (1023-1159) | 586 (569-746) |
| ncdu | 1095 (875-1187) | 414 (378-437) |
| du | 1096 (964-1212) | 473 (392-563) |
| duc | 1253 (1021-1276) | 441 (415-472) |
| dua | 1312 (1236-1578) | 883 (751-1006) |
| dust | 1460 (1392-1618) | 1020 (981-1209) |
| QDirStat | 1485 (1376-1639) | 771 (667-789) |

The disk decides most of this. On the flat folder ncdu beat diskbroom in 3 of 5 rounds. Loading the program itself from the disk is part of the time.

## Whole disk, ARM64, warm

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

Quick scans, which reuse saved data, are not part of this comparison.

## Do the totals agree with du?

| Tool | Agrees | Difference |
|---|---|---|
| dust, dua, gdu, ncdu, duc | yes | 0 bytes on every x86-64 folder |
| diskbroom | yes | lower by exactly the block of the folder itself, 4 KB to 2.9 MB, which it does not count |
| QDirStat | no | the cache file holds lengths, not disk blocks. With files that have holes counted by blocks, as the cache file does, the sum of all lengths explains the difference to the byte |

- On the ARM64 disk all totals were within 0.1% of `du`, while files changed during the runs. dua and QDirStat gave none.
- duc counts a file with several names once only with `-H`, which is used here. The others do so by default.
- No difference is left unexplained on x86-64.

## What the watcher costs

`diskbroom agent watch` on the ARM64 server, measured without restarting it:

| | |
|---|---|
| CPU, 22.5 minutes with builds and benchmarks running | 16.4 s, or 44 s per hour (1.2% of one CPU) |
| CPU, the 32 minutes before, since its start | 6.5 s, or 12 s per hour (0.3%) |
| Memory (PSS) | 1.3 MB, almost all private |

The cost follows the number of file changes, so other servers will differ. `writes.c` measures what it costs the programs that write.

## What the tools do besides

| Tool | Extra work in the measured run |
|---|---|
| diskbroom `agent folder` | ages, kinds of files, the largest files |
| diskbroom `agent scan full` | also cleanup suggestions, files in use, Docker and package caches |
| duc, QDirStat | write a file that can be browsed later |
| ncdu, gdu, dua, dust | keep or show a tree. ncdu, gdu and dua can also be browsed in the terminal |
| du | the total only |

## Where others are better

- `du` is installed everywhere, uses less CPU than diskbroom on many small folders, `/usr` and a million files. On one CPU it was faster on the many small folders, the only folder tested that way.
- ncdu used the least memory in four of the six folders, and is close to diskbroom on flat folders.
- On the folder with a few large files `du` and ncdu are up to 1 ms faster.

## Repeat it

```sh
python3 bench/suite/fixtures.py /data/fx big
python3 bench/suite/compete.py --self-test
sudo python3 bench/suite/compete.py ./diskbroom ./tools warm.json /data/fx/many /usr --rounds 15 --seed 1
sudo python3 bench/suite/compete.py ./diskbroom ./tools cold.json /usr --rounds 5 --cold
sudo python3 bench/suite/compete.py ./diskbroom ./tools disk.json / --rounds 5 --live
```

`./tools` holds the other programs, with `lib/` for duc's libtokyocabinet and `uri/usr/share/perl5` for the Perl module URI::Escape that QDirStat needs. The result file is written at the end, so a run that is stopped leaves none. Use `--cold` only on a machine nobody else uses.
