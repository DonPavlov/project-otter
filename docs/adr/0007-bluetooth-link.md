# ADR 0007: Bluetooth LE video/link feature

Status: implemented, untested with hardware

Compatible pens advertise a BLE name starting with `Bookii` and expose GATT service
`0000fff0-0000-1000-8000-00805f9b34fb` with notify characteristic `0000fff1-…`. Packets:
- `0xAA total index <utf-8>`: chunks of a URL (capped at 4 KiB; index comparison uses `u16`).
- `0xBB 0xB1`: pen shutting down. `0xBB 0xA1`: keep-alive.
- `0xCC midHi midLo …`: tapped book MID.

`otter listen` (and the BLE panel in the GUI) uses `btleplug` and opens validated `http(s)://` URLs
with platform-native launchers (`xdg-open` on Linux, `open` on macOS, `rundll32.exe
url.dll,FileProtocolHandler` on Windows — never via `cmd.exe`).
Cargo feature `ble` (enabled by default) can be disabled to drop the D-Bus dependency on Linux.
