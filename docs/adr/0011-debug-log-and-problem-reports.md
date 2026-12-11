# ADR 0011: Debug log and problem reports

Status: accepted

## Context
A transfer failed with a bare "Input/output error (os error 5)". The real cause (the pen's USB
controller hanging and being reset by the kernel) was only visible in the kernel log, and nothing
recorded what Otter itself had been doing.

## Decision
- **Debug log**: `<cache>/otter/logs/otter.log`, one timestamped line per event: start-up, pen
  scans and automount attempts, task start / phase change / finish, progress every 10 %, write
  retries, UI log lines, panics. Rotates to `otter.log.1` at 1 MiB (at most ~2 MiB on disk).
- **Report**: Markdown built from the live app state (system, settings, pen, catalog, update
  check, transfer queue, visible log), the tail of the debug log and, on Linux, kernel USB/storage
  lines from `journalctl -k`. The home directory and user name are replaced before anything is
  shown or sent. The body stays under 60,000 characters (GitHub's limit is 65,536); the browser
  link variant is cut to ~5.5 KB and points to the saved files.
- **Filing**: with a GitHub token (`GITHUB_TOKEN`/`GH_TOKEN` or `gh auth token`) through the issues
  API; otherwise a pre-filled `issues/new` page. No token is ever compiled into the binary.
  Every report is saved locally with `screenshot.png` and `otter.log`, since the API cannot attach
  images.
- **Trigger**: a warning sign at the top right of every screen, red with a count after failures.
  A failure saves a report on its own; filing it without asking is opt-in (`auto_report_errors`,
  off by default) and happens once per distinct error per session.
