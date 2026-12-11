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
  shown or sent. report.md stays under 30,000 characters; otter.log is the last 200 KB.
- **Sending**: to the project's Sentry (EU region) as an error event with `report.md`, `otter.log`
  and `screenshot.png` attached. The DSN is compiled in; it can only submit events, so publishing it
  is safe (abuse is limited by a rate limit on the key). Events carry no host name and no default
  PII; their messages are redacted too. GitHub issues were rejected because filing them needs a
  GitHub login, and a token in the binary could be extracted and abused.
- **Consent**: after the first failure Otter asks once whether to send reports automatically
  (`error_reports` in the config; changeable under Device & Updates). `before_send` drops every
  event without that consent, except reports the user sends by hand (`report.kind=manual`). The CLI
  reports failed commands only with the same consent.
- **Trigger**: a warning sign at the top right of every screen, red with a count after failures.
  A failure saves a report on its own and, with consent, sends it once per distinct error per session.
- **Readable crashes**: release CI builds the `release-debuginfo` profile (line tables, not
  stripped), uploads the debug info (ELF with GNU build-id / PDB / dSYM) plus a source bundle to
  Sentry with the `SENTRY_AUTH_TOKEN` repository secret, then strips the shipped binary, which keeps
  its debug ID. The public key is rate-limited to 100 events per hour.
