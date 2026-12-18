# ADR 0005: Transfer pipeline

Status: accepted

- Shared pipeline (`src/pipeline.rs`): up to `parallel` items download (and for Kondoo, extract
  and CRC32-verify locally) concurrently while one blocking writer per pen writes finished items
  sequentially. `pen::write_lock(&root)` serializes every pen-mutating operation per pen (BOOKii,
  Kondoo, tiptoi, music, imports, junk cleanup, recording restores), never allowing two writes at
  once on the same drive. BOOKii book deletes are the exception: they take only `PEN_COMMIT_LOCK`
  (never `write_lock`), so they cut in during a long copy; lock order is always `write_lock`, then
  `PEN_COMMIT_LOCK`.
- Free space is checked again at write time, under `write_lock`, since parallel transfers fill the
  pen after their plans were made; an update deletes the old book first only if the new one then
  fits. A download aborted on cancel still reports its progress task finished (`Unfinished`), a
  panicking write fails only its item, and a book stays "in progress" until its cancelled
  transfer has wound down, so a new click cannot revive it. Queued tiptoi actions keep the pen they
  were clicked on.
- Tessloff and Kondoo run concurrently during sync and catalog installs; in the GUI they share one
  download semaphore sized to `parallel` (`-j`, default 2).
- Downloads go into `~/.cache/otter/` using resumable HTTP Range segments (5 retries,
  ETag/Last-Modified validation). Completed files are verified against `Content-Length`, server MD5
  when provided, and a local SHA-256 sidecar.
- Kondoo `.zip` archives are extracted and CRC32-verified locally on SSD first (`kondoo::prepare`),
  then streamed onto the pen (`kondoo::write_prepared`) so USB flash write latency never stalls
  decompression.
- BOOKii pen writer (`sync::copy_to_pen`): write `<name>.part` in 512 KiB chunks with `sync_data()`
  paced every 1 MiB, `sync_all()`, drop OS page cache (`posix_fadvise(DONTNEED)` on Linux), re-hash
  the `.part` file on the pen against the expected SHA-256, then `rename` (under
  `PEN_COMMIT_LOCK` so per-MID deletes never race the commit) and `sync_all()` the parent directory.
  tiptoi pen writer (`tiptoi::put_verified`) writes `<name>.part` in 1 MiB chunks, calls
  `sync_all()`, re-hashes the `.part` file, then renames and syncs the parent directory.
- Both BOOKii and tiptoi GUIs keep catalog buttons clickable during active transfers (only items in
  flight show "In progress" / "In Arbeit"): new tiptoi titles join the running batch and new BOOKii
  installs start under the shared download cap. Follow-up actions that cannot overlap queue up and
  show under "Next:" / "Danach:"; Cancel stops active work and clears the queue and pending markers.
- When the pen stops responding mid-write (USB reset, EIO/ETIMEDOUT/ENODEV and the Windows
  equivalents), the file is started over after waiting for the pen to come back, up to 3 attempts.
  A filesystem that went read-only after such an error is reported with a replug hint.
- Free space is checked before starting on Unix (`statvfs`) and Windows (`GetDiskFreeSpaceExW`).
  A file being replaced is deleted beforehand only when free space is tight.
- After a book is written, its MID is atomically removed from `TBD.TXT`.
- Cached downloads are kept by default in the GUI (`--keep-cache` in CLI) and can be cleared at any
  time from Device & Updates.
