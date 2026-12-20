# Changelog

All notable changes to Project Otter. Versions follow [semantic versioning](https://semver.org).

## 0.9.2 (2026-12-20)

### Changed
- The releases page lists only the app files, without separate `.sha256` checksum files. Updates from inside the app are still checked against the checksum GitHub shows for each file.

## 0.9.1 (2026-12-19)

### Changed
- **Faster transfers.** Several titles download at the same time while finished ones go onto the pen, one at a time. tiptoi titles, Tessloff and Kondoo books all work this way; Kondoo books are unpacked in parallel too, and run alongside Tessloff books during a sync.
- **No waiting for a running transfer.** Buttons stay usable: titles you add join the transfer that is running, other actions wait their turn and show under **Danach** / **Next**. Titles already on their way show **In Arbeit** / **In progress**.
- One progress bar for the whole transfer, with what runs side by side right now.

### Fixed
- **Sichern** (back up) can be cancelled, leaves nothing behind when cancelled, and says it reads from the pen instead of writing to it. Each file is read once instead of twice.
- Cancel also clears what was waiting.

## 0.9.0 (2026-12-18)

### New
- **tiptoi pens.** Otter now also manages tiptoi pens. A switch at the top of the sidebar picks BOOKii or tiptoi; each shows only its own pens and titles, so nothing ends up on the wrong pen.
- See the titles on a tiptoi pen and which ones have an update, search the catalog, install, update or remove titles, and drop your own `.gme` files onto the window.
- Back up a whole tiptoi pen and put titles back from a backup. Unchanged files are stored only once.
- Firmware for a tiptoi pen is offered only if it is made for exactly that pen, and only after its checksum is verified.
- All connected pens, of both kinds, are listed together in the sidebar. A pen you plug in is selected by itself.
- The same commands on the command line: `otter tiptoi ...`.

- tiptoi titles show their cover pictures.
- **Check titles** on a tiptoi pen reads every title and finds files that were cut off or damaged (the pen cannot play them). Download them again with one click, or delete them. Also `otter tiptoi check`.
- Downloaded and imported tiptoi titles are checked the same way before they go onto the pen.
- Linux: an **AppImage** on the releases page. One file, no install, updates itself.
- Otter speaks German. English can be chosen under **Gerät & Updates → Sprache / Language**; the command line stays English.

### Changed
- Transfers of both kinds of pens show in one bar at the bottom, whichever store you are looking at.
- Bigger, sharper covers. Both stores use the same cards, and the catalogs can be shown as a grid too (**Grid** / **List**).
- Search ignores umlauts and word order: *märchen*, *maerchen* and *Marchen* find the same titles.
- Clicking **Updates** next to My pen jumps to **Update all** and makes it blink.

### Fixed
- Clicking on the text of a card or menu entry works again (it used to select the text instead).
- With two BOOKii pens connected, the one you picked stays picked after an install or **Rescan**.
- Starting with both kinds of pens plugged in no longer switches to the other store by itself.
- A tiptoi title that does not fit on the pen is refused before writing, not halfway through.
- Updating a tiptoi title stored under another file name replaces it instead of adding a second copy.
- tiptoi firmware for another language is never offered (a French pen gets no German firmware).
- A backup cut off halfway is not offered for restoring; titles from backups without a manifest are checked first.
- Odd characters in catalog links, firmware names or a pen's serial can no longer crash Otter or write outside its folders.
- The tiptoi screens no longer read the pen while drawing, so a slow pen cannot freeze the window.
- The tiptoi catalog stays fast with many titles on the pen; covers use less memory.
- Eject on Linux no longer gets undone by Otter mounting the pen again.
- Remaining English task names in the German interface are translated.
- The list of titles on a tiptoi pen no longer flickers empty after an install, delete or check.

### Tests
- The window is now tested automatically: the real app clicked through on a virtual screen, on Linux and as the Windows build under Wine, against fake pens. Runs on every push ([ADR 0015](docs/adr/0015-automated-gui-tests.md)).
- Otter supports screen readers (accessibility tree via AccessKit).

## 0.2.8 (2026-12-11)

### Changed
- Recordings are no longer backed up on their own. When the pen has new recordings, Otter asks with one short line in the pen card: **Back up**, **Not now** or **Always**. Choose **Always** (or the setting under Music & Audio) to back them up without asking.

## 0.2.7 (2026-12-11)

### Fixed
- Windows: after an update, **Restart Project Otter** opens the new version again.
- Windows: "Open folder" and links work again.

Coming from 0.2.6: close Otter once by hand after the update and start it again.

## 0.2.6 (2026-12-11)

### New
- Your pen's recordings are backed up by themselves whenever the pen is plugged in. Nothing in the backup is ever deleted or overwritten. You can turn this off under Music & Audio.
- Recordings deleted on the pen by mistake can be put back with **Restore deleted from pen** under Music & Audio.
- If the backup folder can't be found (for example, its drive isn't plugged in), Otter tells you instead of starting a second backup somewhere else.

### Fixed
- Mac: the pen can be unplugged safely at any time, so Windows no longer asks to repair it afterwards.
- A download that was interrupted carries on where it stopped, even after Otter was closed.
- Otter asks the publishers for their book lists only once a day. Press **Refresh** in the catalog to ask right away.
- Backups of several pens no longer get mixed up on Windows and Mac.
- Pen info shows up at once, even without internet.

## 0.2.5 (2026-12-11)

### Fixed
- Windows: Otter opens on computers without a graphics card driver (for example, a virtual machine).
- Linux: the pen can be unplugged safely at any time, so Windows no longer asks to repair it afterwards.

### Changed
- Otter asks the publishers for their book lists only once a day. Press **Refresh** in the catalog to ask right away.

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
