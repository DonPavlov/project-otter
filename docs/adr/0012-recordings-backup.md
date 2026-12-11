# ADR 0012: Recordings backup

Status: accepted

## Context
The pen's own recordings (`record/`, `diyrecord/`) exist nowhere else, and a child can delete one
on the pen in a moment. Pens also reuse file names after a deletion.

## Decision
- **Library**: a plain folder, default `Documents/Otter Recordings`, chosen once and kept in the
  config (`recordings_dir`). Files keep their pen layout under `<pen name>/` (PenId, else the FAT
  volume ID, else "pen"); imports go under `imported/`.
- **Index**: `otter-recordings.json` in the library: pen, place on the pen, library file, size,
  pen date, SHA-256, when added. Checking a pen only lists names, sizes and dates and compares them
  with the index; file contents are read only when a file is copied. Identical content is stored
  once.
- **Nothing is lost**: the library never deletes. A recording that comes back under a reused name
  is stored next to the old one as `NAME (2).ext`.
- **Ask, don't act**: when a pen with recordings that are not backed up connects, Otter asks once
  per connection (Back up / Not now / Don't ask again; `ask_recording_backup`). There is no
  automatic copying.
- **Restore**: selected library files go back to their place on the pen through the verified,
  retrying pen writer (ADR 0005), with their original date. A different file already there is kept
  unless "Replace" is chosen; an identical one is skipped.
- **Selection**: per file, all, "not backed up" / "missing on pen". CLI: `otter recordings
  list|backup|restore|import`.
