# A cleanup is what somebody confirmed

A person looks at a scan, picks things and confirms. Until then somebody else can scan again or mark something "always keep". The service must then refuse, not guess.

Every scan result gets a random name, `rev`, in its summary. The time is only for display: two scans can end in the same second.

```mermaid
sequenceDiagram
  participant A as Person A
  participant H as Service
  participant B as Person B
  A->>H: read scan R1
  B->>H: scan again, or keep an item
  H->>H: result R2, or a longer keep list
  A->>H: clean these items, seen in R1
  H-->>A: 409 for an older scan, 400 for a kept item
  Note over H: nothing deleted, a running scan goes on
```

| Case | What happens |
|---|---|
| `rev` missing or not the current one | 409, checked before anything changes |
| An item was kept meanwhile | Refused. The list is read under the same lock |
| "Always keep" during a cleanup | 409, because the item may already be gone |
| Sent twice, or again after a lost answer | One cleanup. It uses up the `rev`, so the second request gets 409 |
| The service starts again | Every result gets a new name, so pages load it again |
| A service before 1.0.1 | The page and the terminal screen go by the time of the scan |

The question in the web page holds exactly what it lists: items, age limits, server and `rev`. It closes when a newer scan arrives or another server is opened. Things picked by hand then have to be picked again: the scan has no check for them, and another file can have the same path. Suggestions stay picked, with their new sizes. The button is switched off before the request leaves. Without an answer the question closes too, because nobody knows if the cleanup started.

Paths that have to be checked first are open in the question, and its button works only after a tick that they were looked at. The terminal screen lists each of them too.

A link to a disk that is not part of the scan says "Mount unavailable" and offers the disks that are there. It shows no rows, so nothing can be picked under a wrong path.

| Test | What it covers |
|---|---|
| `tests/page.sh` | The real page in Chrome with an invented service: 51 checks on the totals, what is selected and what is not, small and wide screens, incomplete scans, old links, scans in the same second, slow answers, two taps, lost answers |
| `two_people` in `tests/e2e.py` | The real service: older or missing `rev`, a kept item, a running scan, six requests at once, one sent again |
| `a_scan_in_the_same_second_is_loaded_and_ends_an_open_question` in `src/tui.rs` | The terminal screen |
