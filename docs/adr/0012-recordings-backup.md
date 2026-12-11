# ADR 0012: Recordings backup

Status: accepted

## Context
The pen's own recordings (`record/`, `diyrecord/`) exist nowhere else, and a child can delete one
on the pen in a moment. Pens also reuse file names after a deletion.

## Decision
- **Library**: a plain folder, default `Documents/Otter Recordings`, chosen once and kept in the
  config (`recordings_dir`). Files keep their pen layout under `<pen name>/` (PenId, else the FAT
  volume serial `XXXX-XXXX`, read the same on Linux and Windows; macOS hides the serial, so there
  it is the volume UUID; else "pen"); imports go under `imported/`.
- **Index**: `otter-recordings.json` in the library: pen, place on the pen, library file, size,
  pen date, SHA-256, when added. Checking a pen only lists names, sizes and dates and compares them
  with the index; file contents are read only when a file is copied. Identical content is stored
  once.
- **Nothing is lost**: the library never deletes. A recording that comes back under a reused name
  is stored next to the old one as `NAME (2).ext`.
- **Ask only when new, or always automatic**: by default, when the pen has recordings that are
  not backed up, one quiet line in the pen card offers Back up / Not now / Always; nothing is
  shown otherwise, and never a popup. "Not now" lasts until newer recordings appear.
  `always_backup_recordings` (off by default; Music & Audio, or "Always") copies them without
  asking, each recording tried once per session. The library never overwrites or deletes; a
  changed recording is kept next to the old one.
- **Same folder, checked**: once a backup exists (`recordings_backup_made`), a missing index means
  the folder is gone (drive not connected, moved). Otter then backs up nothing and shows one line
  in the pen card (Choose folder… / Start a new backup here) instead of quietly starting a second,
  empty backup.
- **Restore is an option, not a question**: Otter never asks about recordings deleted on the pen.
  The Recordings section offers "Restore deleted from pen (N)": the newest backup of every
  recording this pen had that is gone from it. Pens named "pen" (no stable name) are not compared,
  since that could be any pen. `otter recordings list` shows them too.
- **Restore**: selected library files go back to their place on the pen through the verified,
  retrying pen writer (ADR 0005), with their original date. A different file already there is kept
  unless "Replace" is chosen; an identical one is skipped.
- **Selection**: per file, all, "not backed up" / "missing on pen". CLI: `otter recordings
  list|backup|restore|import`.
