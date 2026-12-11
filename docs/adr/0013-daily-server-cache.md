# ADR 0013: Ask the publishers at most once a day

Status: accepted

## Context
Every catalog load and every update check (on each pen connect and after each install) used to
fetch the full Tessloff `versions` + `medias` listing, one HEAD per book on the pen, two software
versions, and Kondoo's download page plus a HEAD and Range request per zip. New titles and file
corrections appear a few times a year, so this mostly repeated identical answers and risked
looking like scraping.

## Decision
`netcache::daily` keeps each listing as JSON in `~/.cache/otter/` for 24 h:
`catalog.json` (Tessloff versions + metadata), `kondoo.json` (zips with member sizes/CRCs),
`software_{imageiso,firmware}.json`. `.kii` sizes are kept in `kii_sizes.json` by URL without
expiry, since the URL contains the version. If a refresh fails, the stale copy is used.

Fresh data is fetched only when the cache is older than a day, or when the user presses
Refresh in the catalog or passes `--refresh` (`catalog`, `check`, `sync`). A failed or
unreadable answer keeps the old copy, and the server is not asked again for a day after that
attempt (`{name}.tried`).
File downloads are unaffected.

## Consequences
A day-old release shows up within 24 h, or at once after Refresh. A typical day costs each
publisher one listing sweep per computer.
