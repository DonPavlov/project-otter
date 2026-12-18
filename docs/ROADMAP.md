# Roadmap

Ideas and next steps, roughly in order. Nothing here is promised.

## Next

- **Smarter search (both stores).** Results while typing, suggestions from titles and earlier
  searches, typo tolerance with "did you mean …", search words highlighted in results, umlauts
  typed either way. Filters for age group and series. Idea from the MIT-licensed
  [linux-tiptoi-manager](https://github.com/hubelbubel/linux-tiptoi-manager); to be written
  independently for Otter's unified index (`index.rs`) and the tiptoi catalog.
- **Title descriptions** (short blurb, age range) where a public source lists them.
- **German user interface**, with English kept as the second language.
- **Demo pen.** A built-in fake pen (BOOKii and tiptoi) to try every screen without hardware,
  also used for GUI tests.
- **GUI tests in CI.** Headless runs (Xvfb + scripted clicks) against fake pens and a local test
  server, with screenshots kept as artifacts.

## DIY audio books

- **tiptoi: make your own titles.** Record or import audio, assign it to codes, build a `.gme`
  and print the matching code sheets, all inside Otter. Based on the open, MIT-licensed
  [tttool](https://github.com/entropia/tip-toi-reveng) file format work (YAML project →
  `.gme` + printable codes). Only for the user's own content; imported files are checked like
  downloaded ones before they go on the pen.
- **BOOKii: own recordings into books.** The pen already records (`record/`, `diyrecord/`);
  explore playlists and own audio per page using only what the pen offers. Book files are not
  decoded (ADR 0006).
- **Audio tools.** Trim, normalise loudness and convert recordings (mp3/ogg) before they go on a
  pen; keep originals in the backup.

## Pens and devices

- Test tiptoi detection, mounting and eject on Windows and macOS with real pens.
- Raw image backup (whole pen, including data outside files) as an option for experts.
- Show the pen's hardware generation with a picture, and which titles need a newer pen.

## Later

- Shared transfer queue for several pens at once (one cable per pen).
- Import a whole backup folder onto a new pen ("move to new pen").
- Statistics on the pen side only if the user asks for them; nothing is sent anywhere.

## Sources and licenses

Other projects are used for ideas only unless their license allows reuse and the code is
credited. Projects without a license (all rights reserved) and 1:1 copies of a vendor app are
not used at all.
