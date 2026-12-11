<p align="center">
  <img src="assets/otter-logo.png" alt="Project Otter Logo" width="160" />
</p>

# Project Otter (`otter`)

Fast, single-binary Rust desktop GUI and CLI manager for SONiX-based optical reading pens. Works with BOOKii® pens, not affiliated.

## Features
- **One binary, GUI + CLI**: run `otter` (or `otter gui`) for the cross-platform desktop app (Linux, Windows, macOS), or use any CLI subcommand.
- **Unified catalog**: browse, search, filter, install, and update books from both Tessloff's media server and Kondoo Verlag in one interface, plus drag-and-drop import for local `.kii` / `.zip` books and `.mp3` / `.wav` audio.
- **Fast verified transfers**: 4 parallel resumable HTTP Range connections written directly at offset with SHA-256 / MD5 / CRC32 verification, local caching (`~/.cache/otter`), SSD-first ZIP extraction, paced USB flash flushing, and end-to-end pen SHA-256 verification before atomic rename.
- **Updates & self-update**: manages book updates, requested titles (`TBD.TXT`), firmware/image updates, and verified HTTPS + SHA-256 self-updates (`otter self-update`).
- **Privacy & safety**: zero telemetry, `settings.ini` is never modified, Bluetooth links strictly allow `http(s)://`, and `otter clean` removes macOS/Windows filesystem junk.

## Build
```bash
./tools/build.sh
# release binary is written to ./bin/otter
```

Headless CLI build without GUI:
```bash
cargo build --release --no-default-features --features ble
```

## Usage
```bash
# Desktop GUI
./bin/otter

# CLI
./bin/otter info
./bin/otter list --music
./bin/otter check
./bin/otter sync
./bin/otter catalog "Weltatlas"
./bin/otter catalog --kondoo
./bin/otter add kondoo
./bin/otter add 09990
./bin/otter remove 09990
./bin/otter clean
./bin/otter verify
./bin/otter listen
./bin/otter self-update
```

Pass `--pen /path/to/mount` to override auto-detection, or `-c N` to adjust parallel connections per file (default `4`).

## Architecture
Design notes live in [docs/adr/](docs/adr/README.md).

## License
[MIT](LICENSE)
