# ADR 0009: Zero-join segmented downloads (4 connections) and binary self-update

Status: accepted, 2026-12-10

## Observations
Benchmarking 8 MB HTTP Range slices across both book hosts:
- `www.bookii-streamingservice.de` (Tessloff):
  - 1 connection: **56.5 MB/s**
  - 4 connections: **80.3 MB/s**
  - 8 connections: **timed out after 25 s** (server drops >=8 concurrent connections per IP)
- `kondoo-verlag.de`:
  - 1 connection: 3.27 MB/s · 2 connections: 4.14 MB/s · 4 connections: **4.47 MB/s**

Writing separate `.seg0..N` files and joining them caused an unnecessary extra 600 MB disk
read+write on large titles.

## Decision
1. **Default to 4 parallel Range connections** (`-c 4`, configurable 1–8 in GUI/CLI), reaching full
   throughput without triggering server connection limits.
2. **Eliminate the join pass**: pre-size `<dest>.part` and write each Range segment directly at its
   offset using positional writes (`write_all_at` on Unix, `seek_write` on Windows), flushing data
   (`sync_data`) before persisting per-segment cursors and the remote ETag/Last-Modified validator
   in `<dest>.segstate`. Completion verifies checksums and atomically renames.
3. **Built-in self-updater (`src/updater.rs`)**: `otter self-update` and the GUI Device & Updates
   tab check a configurable HTTPS URL (GitHub Releases API or JSON manifest saved in
   `~/.config/otter/config.json`), compare `semver`, require a valid SHA-256 checksum, flush the
   temp file (`sync_all`), and atomically replace `current_exe()` (with Windows `.exe.old` rollback
   and a macOS `.app/Contents/MacOS` code-signature guard).

## Consequences
- Large books download at full line speed (~7–8 s for 600 MB) with zero extra local join pass.
- Both pen content and the `otter` binary itself update safely from one place.
