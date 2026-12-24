# Speed next to other tools

Made with `bench/suite/compete.sh`. diskbroom 0.7.1, GNU du, dust 1.2.8, dua 3.2.0, gdu 6.0.0, ncdu 1.22 (1.19 on ARM), duc 1.4.5, the QDirStat 1.9 cache writer. Lower is better.

## Size of one folder, x86-64, 4 CPUs, warm, median ms

| Tool | 30K files in one folder | 100K in one folder | many small folders | /usr (80K) | 1M files | Peak MB at 1M |
|---|---|---|---|---|---|---|
| **diskbroom** | **39** | **100** | 56 | 120 | 1118 | 2.7 |
| du | 50 | 155 | **42** | **108** | **1017** | 2.7 |
| ncdu | 45 | 108 | **42** | 124 | 1120 | **2.3** |
| duc | 50 | 125 | 50 | 144 | 1069 | 27 |
| gdu | 99 | 285 | 98 | 221 | 1912 | 26 |
| dua | 200 | 595 | 208 | 519 | 5232 | 4.1 |
| dust | 342 | 1140 | 420 | 921 | 8441 | 224 |
| QDirStat | 169 | 440 | 138 | 355 | 3769 | 8.3 |

No saved data was used here. diskbroom also collects ages, file kinds and the largest files here. With an empty disk cache `/usr` takes 1.0 to 1.5 s with every tool: the disk decides.

## Whole disk, ARM64, 2 CPUs, 2.4M files, busy server, warm, 3 runs

| Tool | Median s | Best s | CPU s | Peak MB |
|---|---|---|---|---|
| **diskbroom quick scan** (saved data and watcher) | **0.60** | **0.57** | **0.8** | 64 |
| diskbroom close look at `/` (saved data) | 1.8 | 1.6 | 2.4 | 48 |
| diskbroom full scan | 7.7 | 4.9 | 8.5 | 17 |
| gdu | 9.2 | 8.4 | 12.2 | 37 |
| dua | 11.4 | 11.2 | 15.7 | 18 |
| du | 11.8 | 9.4 | 8.6 | 30 |
| dust | 32.4 | 20.1 | 18.6 | 985 |

diskbroom's full scan is the fair comparison, the other two reuse what an earlier scan saved. Both scans also find cleanup candidates and check which files are in use. The run ended before ncdu, duc and QDirStat. Three runs on a busy server show the order of size, not small differences.
