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

- A **Check first** item is only preselected after its owner cleaned that kind before, whatever its score.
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

## Known limits

- The forecast adds up all disks of a server.
- The tool behind a path is found by name, so data of tools that are not in the list has no owner.
