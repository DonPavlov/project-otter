# Changelog

All notable changes to Project Otter. Versions follow [semantic versioning](https://semver.org).

## 0.2.7 (2026-12-11)

### Fixed
- Windows: **Restart Project Otter** after an update starts the new version again (it only renamed the old file); "Open folder" and links work again too. Updating from 0.2.6 still needs one restart by hand.

## 0.2.6 (2026-12-11)

### Changed
- Recordings are backed up automatically when the pen is connected, without asking; nothing in the backup is ever overwritten or deleted. Turn it off under Music & Audio.
- If the backup folder is missing (e.g. its drive is not connected), Otter says so once in the pen card instead of starting a second backup elsewhere.
- **Restore deleted from pen** in Music & Audio puts back recordings that were deleted on the pen; Otter never asks about it on its own. `otter recordings list` shows them too.
- Windows and macOS recognise each pen by its volume serial, so backups of several pens no longer mix.
- `otter info` uses today's cached server versions and no longer waits on an unreachable server.
- macOS: the pen stays read-only while idle and is writable only while Otter writes, as on Linux, so Windows no longer asks to repair it after it was used on a Mac.
- The Windows binary is built on Linux (MinGW); macOS (Intel) binaries are added to a release on request.

### Fixed
- An interrupted download continues where it stopped after Otter is restarted, instead of starting over.
- Updater: a Linux or Windows computer with an ARM processor no longer downloads the x86_64 binary it cannot run.
- Otter asks Tessloff and Kondoo for their book lists at most once a day, also when a book is missing or the server fails (it then keeps the last list); **Refresh** still asks right away.
- If no Kondoo download can be read, the last Kondoo list is kept instead of an empty one.
- Linux: Otter no longer switches a pen to read-only while another Otter window or command is writing to it.

## 0.2.5 (2026-12-11)

### Fixed
- Windows: Otter opens its window on machines without a graphics driver (e.g. VirtualBox); the DirectX 12 renderer was missing from the build.
- Linux: a pen the desktop mounted writable is switched to read-only after a check, so Windows no longer asks to repair it after it was used on Linux.

### Changed
- Otter asks Tessloff and Kondoo for their book lists at most once a day; checking for updates on every pen connect now uses that list. **Refresh** in the catalog (CLI: `--refresh` on `catalog`, `check`, `sync`) asks right away.

## 0.2.4 (2026-12-11)

### New
- **Recordings backup** (Music & Audio): back up the recordings made with the pen to a folder on the computer (default `Documents/Otter Recordings`, changeable) and put them back on the pen. Select single recordings, only the new ones, or all of them. The backup never deletes anything, and when the pen reuses a name (e.g. `REC0001` after a deletion) both versions are kept. An index in the folder means a check only compares names, sizes and dates; nothing is read or copied twice.
- When a pen with recordings that are not backed up is plugged in, Otter asks whether to back them up (never copies on its own).
- Import recordings from anywhere, e.g. an old backup.
- CLI: `otter recordings list | backup | restore | import`.
- **Update now**: stops running transfers, installs the update and restarts Otter by itself.
- The report window shows what is attached (screenshot preview, debug log, report).
- After sending a report, a thank-you from the otter.

### Fixed
- **Windows: Otter no longer closes right after starting.** It now draws with DirectX (wgpu) and falls back to OpenGL; if the window still cannot open, an error box says why instead of closing silently.
- **Pens no longer need a repair after unplugging** (Linux). Otter keeps the pen read-only while it is not writing, so it is safe to unplug any time. The pen card shows "Safe to unplug" or "Writing, don't unplug".
- **Damaged pen filesystems are repaired automatically** (Linux): checked before mounting, and repaired when a write finds the pen read-only, then the file is written again. Previously one cut-off write made every later write fail.
- Writing to a slow or hanging pen: the speed drops instead of freezing at the last value, a "waiting for the pen" counter appears, and progress shows what really reached the pen.
- Kondoo books marked "Neu" showed "Jetzt downloaden" in their title.
- Transfer names read "Downloading …", "Unpacking …", "Copying … to the pen" instead of "DL:", "Extract:", "Pen:".
- Deleting a book no longer starts a full update check against the servers.
- "Search again" is the only thing that re-mounts a pen that was unmounted on purpose.
- The command line ends quietly when its output is cut off (`otter list | head`).
- Each report sent by hand is its own entry for the developer, named after its first line.

## 0.2.3 (2026-12-11)

### Improved
- Book covers are kept in a local cache and read from there; the pen and the servers are no longer asked for them on every start.
- Crash reports show the exact file and line in Otter's code (release builds now ship debug symbols to the error tracker, the downloads themselves stay small).

### Known issues
- On some Windows PCs the app closes right after starting. Fixed in 0.2.4.

## 0.2.2 (2026-12-11)

### New
- **Problem reports**: a warning sign at the top right turns red when something fails. A report holds the error, the app state, the transfer queue, the logs and a screenshot; home folder and user name are removed. Reports are sent only with consent (asked once) or when you press "Send report".
- A small debug log of what happened (`otter.log`, at most about 2 MB) helps find the cause of problems.

### Fixed
- When the pen stops responding over USB in the middle of a write, Otter waits for it and writes the file again (up to 3 times) instead of failing at once, and explains what to try.
- Linux: the pen's built-in CD-ROM drive is no longer mistaken for the pen.

### Changed
- Downloads identify as an ordinary browser.

## 0.2.1 (2026-12-11)

### New
- Linux: a plugged-in pen is mounted by Otter itself when the desktop does not do it (KDE, for example), and found again after replugging.
- "Search again" button when no pen is found, and the reason when a pen could not be mounted.
- Linux install script (`tools/install.sh`) with app menu entry and icon, and `--uninstall`.
- The otter icon shows on Wayland desktops and in the Windows `.exe`.

## 0.2.0 (2026-12-11)

First public version.

- One program for desktop (Linux, Windows, macOS) and command line.
- One catalog of all books from Tessloff and Kondoo Verlag: browse, search, install and update.
- Fast, verified downloads with a local cache; books are checked byte for byte on the pen before they count as installed.
- Book updates, books the pen asked for, and firmware/image updates for the pen.
- Music and audio files, drag and drop for local books and audio.
- Bluetooth link: open videos and links the pen sends.
- Self-update with checksum verification.
- No telemetry; the pen's settings are never changed.
