# ADR 0010: Verified local download cache (SHA-256/MD5/CRC32) and per-MID cancellation

Status: accepted, 2026-12-10

## Context
Large audio books (up to ~600 MB) are slow to re-download when reinstalling or syncing a second
pen, and silent bit-rot or truncated USB writes must never reach the pen's FAT32 flash. Deleting a
book while a transfer is in flight must also stop that transfer immediately so it cannot overwrite
the deleted book back onto the pen.

## Decision
1. **Verified local cache (`src/checksum.rs`)**:
   - Default `keep_cache = true` in `~/.cache/otter/` with a Clear Cache button and live size
     readout in Device & Updates.
   - Cache filenames include the book version (Tessloff) or `Last-Modified` hash (Kondoo) so
     same-size updates never serve stale bytes.
   - Every downloaded file is verified against `Content-Length` and optional server MD5 (pure-Rust
     RFC 1321 MD5), and gets a `<file>.sha256` sidecar. Failed checks delete `.part` and `.segstate`
     so retries always start clean.
   - Kondoo ZIP archives are extracted to local SSD and every member is verified against its ZIP
     central-directory CRC32 + size before streaming to the pen.
   - `copy_to_pen` paces `sync_data()` every 1 MiB, flushes (`sync_all`), drops OS page cache on
     Linux (`posix_fadvise(DONTNEED)`), and re-hashes the `.part` file directly from the pen before
     atomic rename and parent-directory fsync.
2. **Per-MID cancellation (`ProgressSink::is_job_cancelled` / `is_mid_cancelled`)**:
   - `is_job_cancelled(mid)` checks both global cancel (`is_cancelled`) and per-MID cancel
     (`is_mid_cancelled`).
   - Deleting a book immediately adds its MID to `cancelled_mids`, aborting any active download,
     extraction, or pen write for that MID (including skipping `rename` if a flush was in flight),
     removes it from `TBD.TXT`, removes matching cache files, drops it from queued jobs, and updates
     the UI immediately.

## Consequences
- Reinstalling cached books is instant and cryptographically verified end-to-end onto the pen.
- Deleting a book during a sync never races with an in-flight update for that book.

## Covers
Book covers are cached as `<cache>/otter/covers/<MID>.png` and always read from there first. A cover
read from the pen or downloaded from the server is cached once, only after it decodes as an image,
via a temporary file and rename. This avoids slow USB reads and repeated downloads on every start,
and lets Kondoo-only catalog entries show a cover once one is cached. "Clear Cache" keeps covers.
