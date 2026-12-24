# How threads share a scan

A scan uses at most four working threads (`spare` in `src/scan.rs` counts the free ones). A free thread always gets work, wherever in the tree it is left.

```mermaid
flowchart TD
  A[a thread takes the next subfolder, or the next buffer of names] --> B{spare > 0?}
  B -- no --> W[work on it]
  B -- yes --> C[Boss::call: ask the folders above, topmost first]
  C --> D{work left there?}
  D -- yes --> H[start a helper for that folder] --> B
  D -- no --> W
```

| Part | What it does |
|---|---|
| `Boss` | A chain of the folders a thread is inside of. The topmost one with work left gets the helper: its pieces are the largest, so a scan of a million files starts only about 30 threads |
| `share` | Runs the work of one folder here and in its helpers, and collects what each of them found |
| `coming` | Helpers that were started but have not taken anything. Without it the last subfolder would get several |
| Waiting | A thread that waits for its helpers gives its place back, so a few more than four threads can exist, but only four work |

## One folder with very many files

When the first buffer of names (64 KB, about 2,000 names) is nearly full, helpers join. All threads call `getdents64` on the same descriptor, and the kernel gives every name to exactly one of them.

- Each thread asks for the files through its own `O_PATH` descriptor. A shared one has a use counter that all processors would fight over.
- Names are sorted by inode number, and each thread starts in another quarter of that order. On a cold disk they would otherwise all wait for the same blocks.

## What stays the same

Totals, lists and saved folder records do not depend on the number of threads (`four_threads_find_the_same_as_one`). One thing does depend on their timing: a file with names in several folders is counted in the folder that is read first.
