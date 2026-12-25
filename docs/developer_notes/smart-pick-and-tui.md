# Smart pick and the terminal screen

## Smart pick

`smart::plan` is a pure function. The hub calls it on `GET /api/servers/{id}/plan`, and the web page and the terminal screen show the same answer.

```mermaid
flowchart LR
  S[Last scan] --> P[smart::plan]
  H[History: size of each rule per scan, past cleanups] --> P
  K[Always keep list] --> P
  P --> A[Picks with score and reasons]
  P --> B[Tools in use]
  P --> C[Growth and days until full]
```

### Score

| Part | Points |
|---|---:|
| Safe rule | 60 |
| Check first rule | 25 |
| Only old files go | +20 |
| Idle time | +1 per 3 days, at most 30 |
| Touched in the last 2 days | -15 |
| Its tool is idle for over 30 days | +10 |
| Its tool is in daily use, the item is not | -5 |
| Disk above 85% and item above 1 GB | +10 |
| Downloaded app or installer | +10 |
| Item above 500 MB | +20 for being listed, not for being selected |
| Cleaned before | +8 each, at most 24 |
| Left out of 2 or more cleanups | -10 each, at most -30 |
| Refilled to 70% within a week | -15 |

An item is selected at 60 points on a calm disk, 50 from 70% full and 40 above 85%. Items up to 25 points below are listed without being selected.

- A **Check first** item is never preselected, whatever its score and however often that kind was cleaned.
- The page names smart pick as a part of the safe items. The totals above it come from `smart::totals`, and from the same rule in `app.js`: blocked, kept and removed things do not count, and something inside a folder that can go counts once.
- The age limit adapts too: logs 30 days (7 when the disk is almost full), chats 90 days (30 when almost full), other working files 30 days.
- `unknown` adds what no rule knows: the topmost folders and files above 50 MB that nobody opened for 30 days. They are never preselected. System paths and homes are left out through `rules::protected`.
- The forecast is a straight line through the scans since the last cleanup. It needs three scans over at least one day.
- "Always keep" is checked by the hub when a cleanup starts, in both directions: a kept path protects its content and its parents.

## Terminal screen

```mermaid
sequenceDiagram
  participant T as diskbroom tui
  participant H as Running hub
  T->>T: read token and address from the data folder
  T->>H: GET /api/state
  alt no answer
    T->>T: start a hub inside this process on a free port
  end
  T->>H: scan, plan, history, clean, keep
```

- One thread draws. Keys, state and answers arrive over one channel, so an idle screen uses no CPU.
- Every clickable place is saved while drawing, with the key it stands for. A click sends that key, so mouse and keyboard share one path.
- A mouse move only redraws when it reaches another item.
- A test sends 4,000 random keys, clicks and window sizes.
- `/api/events` answers as soon as something changes, then the state is read again. A timer steps in when that fails.
- Colors come from the 256-color palette, which works over SSH where true color is seldom announced.
- With its own hub, leaving during a job asks first, because the job would end.
- The rows of a list are built when something they show changes: tab, filter, folder, age or data. Moving the cursor only draws.
- Names are cleaned once, in `plain`: control characters and marks that turn the writing direction become `?`. Widths are counted in terminal columns, not letters.
- Every answer carries the id of its server, so a late one never lands on the server opened meanwhile.

### From a key to a deletion

```mermaid
flowchart LR
  c[c] --> Q[Question on screen]
  Q -->|y within 0.4 s, or a paste| Q
  Q -->|any other key| B[Back, nothing changes]
  Q -->|y| P[POST clean] --> A[Agent checks each path again]
  A --> H[History entry] --> M[What was freed, what stayed and why]
```

A window too small to show the question takes no answer at all.

### Leaving the terminal as it was

| How it ends | What happens |
|---|---|
| `q`, `ctrl+c` | Asks first when a job of its own hub runs |
| TERM, HUP, INT, QUIT | Blocked in all threads. One thread waits for them and sends a message, so the screen is given back first. Exit status 128 + signal |
| Terminal stuck or closed | The program ends within two seconds |
| `ctrl+z`, TSTP | Gives the screen back, stops, and draws everything again after `fg`. Without a shell that could wake it, the kernel ignores the stop |
| Panic | The panic hook gives the screen back before the message is printed |

### Numbers

A list of 2,000 files, 100 x 30 characters, x86-64 cloud machine with 4 CPUs. Time from a key to the first byte of the new frame.

| | Before | After | ncdu 1.22 | gdu 6.0 |
|---|---:|---:|---:|---:|
| Cursor down, median | 2.8 ms | 0.9 ms | 0.3 ms | 1.5 ms |
| Processor time per key | 2.2 ms | 0.7 ms | 0.2 ms | 1.6 ms |
| Bytes per key | 292 | 298 | 132 | 2,559 |
| Same with 2,000 files selected, median | 3.9 ms | 1.2 ms | | |
| Letter in the filter, median | 3.8 ms | 2.8 ms | | |
| 8 s idle | 0 bytes | 0 bytes | 0 bytes | 0 bytes |
| Peak memory, with its own hub | 7.1 MB | 7.2 MB | 3.6 MB | 24.6 MB |
| Start to a filled screen | 13-16 ms | 13-16 ms | | |

"Before" is the state of 0.8.0. ncdu and gdu listed the same folder with 6,000 files. diskbroom lists at most 2,000 items per rule.

### Test

`sudo python3 tests/tui.py DISKBROOM` starts the static binary in a small system on a disk image and uses it like a person: first scan, every view at sizes from 1x1 to 200x60, hostile names, mouse, cleaning, servers that refuse, hang or die (a script stands in for `ssh`), signals, `ctrl+z` and `fg`. It reads the output with a strict little terminal, so any escape sequence the screen has no reason to send is an error. It takes about 35 seconds.

## Known limits

- The forecast adds up all disks of a server.
- The tool behind a path is found by name, so data of tools that are not in the list has no owner.
