# ADR 0015: Automated GUI tests, on Linux and under Wine

Status: accepted

## Context
Unit and CLI tests covered the pen code, but nothing checked the window: a label that swallowed
clicks, a badge that did nothing and a pen switch that snapped back were all found by hand.
Releases ship for Linux, Windows and macOS, but only a Linux machine is at hand. Tests must never
see the user's real pens, settings or the internet, and must give the same result every run.

Observations:
- egui can describe every frame through AccessKit (role, label, position of each widget).
  egui_kittest drives an `eframe::App` from that, with no window and no GPU, and it works the
  same under Wine.
- The real binary on Xvfb can be read through AT-SPI, once a private D-Bus session runs the
  AT-SPI bus and registry and accessibility is switched on. Under Wine there is no AT-SPI
  bridge; OCR (tesseract) on screenshots reads the window well enough when text on coloured
  backgrounds is handled by removing the local background first.
- Without a window manager Wine still takes keyboard input, but a message that disappears after a
  few seconds moves the page, so a click must not race it.

## Decision
- Three layers, all against fake pens in a temp folder, a local HTTP server and a dead proxy
  for every other address:
  1. **In-process GUI tests** (`src/gui/tests.rs`, egui_kittest): the real `OtterApp`, clicked by
     label. Each test reruns itself in a child process so environment and UI language stay its
     own. Part of `cargo test`, so they run on Linux, macOS and under Wine.
  2. **Smoke test of the real binary** (`tools/gui-mcp/otter_gui_mcp.py smoke`): Otter on Xvfb,
     found and clicked through AT-SPI on Linux and OCR for the Windows build under Wine;
     checks the files the app writes to the fake pen. `--record` films the run.
  3. **MCP server** (same script, `.mcp.json`): the same harness as tools (launch, click by label,
     type, read the screen, screenshot, files on the pen), so an agent can explore the app the
     way a user does. `tools/gui-mcp/mcp_check.py` checks it over the protocol.
- The fixture's service page names one title with an article number, and the local server
  serves a solid magenta cover for it (`OTTER_TIPTOI_COVER_URL`): the in-process test checks the
  texture is loaded, the smoke test counts its pixels on screen (works for OCR-only Wine too).
- `OTTER_MOUNTS` makes pen detection see only the listed folders and switches automount off, so
  "connected" pens in tests are always fake ones.
- eframe is built with AccessKit, which also gives screen readers access to the app.
- `tools/test-all.sh` runs every check in CI order; CI runs layers 1 and 2 on each push and keeps
  screenshots and videos as artifacts.

## Consequences
- The main path (start, see pens, update a title, search, switch store, change language) is
  checked on every push for Linux and the Windows build, without a Windows or macOS machine.
- OCR is slower and less exact than the accessibility tree; Windows checks stick to text it
  reads reliably. The Wine GUI step still carries `continue-on-error: true` in `ci.yml` until
  promoted to a required check.
- A real pen, real servers and real Windows are still not covered: release testing by hand stays.
