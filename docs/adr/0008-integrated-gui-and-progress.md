# ADR 0008: Single binary with integrated Rust GUI and progress reporting

Status: accepted, 2026-12-10

## Context
Day-to-day management of pen books, covers, music, recordings, and updates benefits from a fast
native desktop interface alongside the CLI.

## Decision
- Keep one crate and one binary (`otter`): running with no subcommand (or `otter gui`) launches
  the native desktop GUI; all CLI subcommands remain available in the same executable.
- Use `eframe`/`egui` (0.31, Wayland + X11 on Linux, native OpenGL glow on Windows/macOS) behind
  an optional default `gui` feature, with a custom dark/light slate & ocean-teal theme, left
  navigation rail, card/grid layouts, lazy cover decoding, drag-and-drop import (`.kii`/`.zip`/
  `.mp3`/`.wav`), and off-thread USB hot-plug polling.
- Use a UI-agnostic `ProgressSink` (`src/progress.rs`) carrying explicit transfer phases
  (`Connecting`, `FetchingCatalog`, `CheckingSizes`, `Downloading { segments }`, `Joining`,
  `ExtractingZip`, `Verifying`, `ReadingPen`, `WritingToPen`, `FlushingFlash`, `Retrying`, `Done`,
  `Failed`, `Cancelled`) plus cooperative per-job and per-MID cancellation. `Verifying` covers both
  CRC32 and SHA-256 checks; `ReadingPen` is used for backups so read-only copies never say "writing
  to pen".
- UI strings support English and German (`src/lang.rs`).

## Consequences
- Zero UI freezes: all network, disk, cover decoding, drive polling, and BLE work runs on a
  background Tokio runtime and streams events to the UI.
- Headless builds remain possible via `--no-default-features` or `--no-default-features --features ble`.
- Adding another frontend later requires only implementing `ProgressSink`.
