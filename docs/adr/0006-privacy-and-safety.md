# ADR 0006: Privacy and safety defaults

Status: accepted

- **No telemetry**: `otter` never reads or uploads `LOG.TXT` or pen usage statistics. The only data
  that leaves the machine besides downloads are error reports, and only with consent (ADR 0011).
- **Firmware/image updates**: `otter` only copies official `firmwareV<n>.bin` / `imageisoV<n>.iso`
  files into `configure/` so the pen applies them itself; skip with `--no-software`.
- **`settings.ini` is read-only**: `otter` never modifies device settings.
- **Safe deletion**: deleting books or junk asks for confirmation first (`-y` in CLI).
- **Safe Bluetooth links (ADR 0007)**: incoming URLs are strictly parsed and opened only when the
  scheme is `http` or `https` with no control characters, never passed through a shell.
- **Verified self-updates**: binary self-updates strictly require HTTPS and a valid SHA-256 digest
  before replacing the executable.
