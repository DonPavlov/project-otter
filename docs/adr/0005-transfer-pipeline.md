# ADR 0005: Transfer pipeline

Status: accepted

- Downloads run in parallel (`-j`, default 2) into `~/.cache/otter/` using resumable HTTP Range
  segments (5 retries, ETag/Last-Modified validation). Completed files are verified against
  `Content-Length`, server MD5 when provided, and a local SHA-256 sidecar.
- Kondoo `.zip` archives are extracted and CRC32-verified locally on SSD first, then streamed
  sequentially onto the pen so USB flash write latency never stalls decompression.
- One writer copies finished files to the pen sequentially: write `<name>.part` in 512 KiB chunks
  with `sync_data()` paced every 1 MiB, `sync_all()`, drop OS page cache (`posix_fadvise(DONTNEED)`
  on Linux), re-hash the `.part` file on the pen against the expected SHA-256, then `rename` and
  `sync_all()` the parent directory.
- When the pen stops responding mid-write (USB reset, EIO/ETIMEDOUT/ENODEV and the Windows
  equivalents), the file is started over after waiting for the pen to come back, up to 3 attempts.
  A filesystem that went read-only after such an error is reported with a replug hint.
- Free space is checked before starting on Unix (`statvfs`) and Windows (`GetDiskFreeSpaceExW`).
  A file being replaced is deleted beforehand only when free space is tight.
- After a book is written, its MID is atomically removed from `TBD.TXT`.
- Cached downloads are kept by default in the GUI (`--keep-cache` in CLI) and can be cleared at any
  time from Device & Updates.
