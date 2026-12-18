# ADR 0014: tiptoi pens as a second, separate store

Status: accepted

## Context
Households often have more than one kind of reading pen. tiptoi pens are plain USB drives too, but
their titles, catalog and update rules have nothing in common with BOOKii pens. One app should
manage all connected pens without ever putting a title on the wrong kind of pen.

Observations (read-only on two pens, each backed up and verified by SHA-256 first):
- The pen is a FAT32 volume labelled `tiptoi`. Titles are `<name>.gme` files in the root;
  installing one is copying the file. `.tiptoi.log` holds four 16-byte records padded with
  `00`/`FF`: serial, firmware, language, build. `system/`, `songs` and `stories` belong to the pen.
- Every pen reports the same filesystem id, so only the serial tells pens apart.
- The pen keeps data in FAT clusters that no file points to, and its two FAT copies differ.
  `fsck` reports this as damage, and a repair turns those clusters into `FSCK*.REC` files and
  drops the lowercase label.
- The public catalog `https://cdn.ravensburger.de/db/tiptoi.csv` lists every title
  (`Items._id`, `_version`, `_url`, `_fileName`) and, in row 2, one firmware (version, byte-sum
  checksum, URL). `_id` is the u32 at offset `0x14` of a `.gme`; `_version` is the date in its
  header text. A few ids are shared by several titles.
- Firmware files only fit one hardware revision; the revision follows from firmware and build in
  `.tiptoi.log`, the file name from `LanguageInfo*.txt` on the pen.

## Decision
- **Separate stores.** A BOOKii / tiptoi switch at the top of the sidebar picks the store. Each
  store shows only its own pens and its own catalog. CLI: `otter tiptoi <cmd>`; BOOKii commands on
  a tiptoi pen stop with a hint instead of writing anything.
- **One list of connected pens** across both kinds; picking a pen switches to its store, and a
  newly plugged-in pen is selected while nothing is running.
- **Only public, unauthenticated sources**: the catalog CSV and the public audio-files service
  page (each once a day, `netcache::daily`), the `.gme` URLs the catalog lists (one resumable
  connection per file) and cover images (at most two downloads at once, cached). No account,
  login or private API.
- **Covers** come from article numbers on the service page: a catalog title matches a page title
  with the same words (umlauts, case, camel case and filler words ignored) or the closest one
  containing them all; ambiguous matches get no cover rather than a wrong one.
- **Matching & transfers**: installed titles match catalog entries by file name first, by id only
  when the id is unique. Downloads must carry a valid `.gme` header; writes go through `.part`,
  `fsync` (`sync_all`), read-back SHA-256 and rename under `pen::write_lock` (ADR 0005, 0010).
  `tiptoi::install_many` uses the shared pipeline (`src/pipeline.rs`): up to `parallel` downloads
  at once (GUI `cfg.parallel`, CLI 3) while one writer puts finished titles onto the pen. In the
  GUI, titles clicked during an install join the running batch, other actions queue behind it
  ("Next:" / "Danach:"), and Cancel stops the active run and clears the queue.
- **Firmware** is offered only when the catalog firmware is for the pen's own revision, and is
  staged only after its checksum matches. The pen installs it itself.
- **Never check or repair a tiptoi pen's filesystem** (automount, adopt and repair skip it).
  `OTTER_NO_AUTOMOUNT` turns mounting, adopting and repairing off for tests.
- **Damaged-title check**: `otter tiptoi check` (and GUI Check) reads every `.gme` and reports
  corrupted files; `--redownload` fetches replacements through `install_many`.
- **Backups** copy the whole pen into `<backup dir>/<serial>/<timestamp>/`, hard-linking files
  unchanged since the last backup, under `Phase::ReadingPen` ("reading the pen" / "lese vom Stift").
  Copies check for cancel every 1 MiB and remove the unfinished backup folder when cancelled;
  restore puts missing titles back.

## How this was worked out
The tiptoi support was reverse engineered with AI agents: by reading two pens' files (read-only,
after a verified backup), the public catalog, and a static analysis of the maker's desktop app,
limited to the file layout and compatibility rules needed for interoperability. Nothing from that
app, its servers' private interfaces, the pens' firmware or other projects' code is included.

## Consequences
Both kinds of pens are managed in one window and one CLI, and titles cannot cross over. Both
stores share the same cards, grids and search. About three quarters of the catalog gets a cover;
categories are derived from file names.
