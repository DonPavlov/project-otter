# ADR 0001: Single cross-platform Rust binary

Status: accepted, 2026-12-10

## Context
SONiX SN95300-based optical reading pens (USB `0c45:3201`) expose a standard FAT32 USB mass-storage
partition containing book audio files, configuration files, and optional user audio, plus an
optional Bluetooth LE link for interactive web/video codes (ADR 0007). Linux and macOS lack a
native, fast, open-source manager for organizing books, checking updates, and maintaining the
device's storage safely.

## Decision
Build a single native Rust binary (`otter`) with modular internals (`pen`, `api`, `kondoo`, `index`,
`sync`, `checksum`, `progress`, `updater`, `ble`, `gui`) that runs on Linux, Windows, and macOS
using only standard OS system libraries (no Wine, .NET, or third-party runtime).

## Consequences
- No virtualization, Wine, or proprietary runtime is required on Linux or macOS.
- Nothing needs to be installed on the pen itself; all operations use standard filesystem I/O,
  HTTPS, and standard BLE GATT notifications.
- Feature flags (`gui`, `ble`) allow building a minimal headless CLI when desired.
