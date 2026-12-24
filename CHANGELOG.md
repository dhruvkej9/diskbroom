# Changelog

## 0.5.1

- Cleanup rules are found by the names in a path. Before, every folder was tried against all rules that end in a wildcard, which took half the processor time of a quick scan.

## 0.5.0

- A close look at a folder keeps only the entries it can show, instead of one entry per file. A folder of 30,000 files now takes 2.3 MB instead of 10.2 MB.
- Among entries with the same number of files, the larger ones are shown, and equal entries are ordered by name, so the same folder always gives the same list.
- Scans get small memory blocks from per-thread pools. musl's allocator let only one thread in at a time. A close look at 300 folders of 100 files takes 32 ms instead of 66 ms, a quick scan of the OCI test server 1.6 s instead of 2.6 s.
- Progress and size-per-kind counters are kept per thread.
- `bench/suite`: benchmark and comparison scripts.

## 0.4.2

- Old versions and backups, where the newest stays, are dated by their last change. A text search that opened files in every version made them all look used a moment ago.
- Scans open folders with `O_NOATIME`, so they no longer change access dates of folders they own or, as root, of any folder.
- A tool is no longer called unused because its files did not change for a month, when only change dates are known.
