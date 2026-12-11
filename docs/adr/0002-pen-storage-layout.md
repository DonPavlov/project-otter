# ADR 0002: Pen storage layout and file formats

Status: accepted (observed on pen firmware 94 / image 92)

| Path | Format | Who writes | Meaning |
|---|---|---|---|
| `configure/settings.ini` | `key=value`, NUL padded, CRLF | pen | `autooff`, `book` (last MID), `testpen`, `volume`, `firmwareVersion`, `ImageVersion`, `Language`, optional `PenId` |
| `configure/TBD.TXT` | `MID=nnnn` lines, NUL padded | pen | books tapped on paper but missing on the pen ("to be downloaded") |
| `configure/LOG.TXT` | `MID=nnnn` lines | pen | clicked books log (never read or uploaded by `otter`) |
| `configure/firmwareV<n>.bin`, `imageisoV<n>.iso` | binary | host | official device update images applied by the pen itself |
| `book/<MID5>_<area>.kii` | opaque book data | host | audio + OID map |
| `book/<MID5>_<area>.png` | PNG | host | cover thumbnail |
| `book/<MID5>_<area>.txt` | `Key: value` lines, CRLF, UTF-8 | host | Name, Publisher, Author, Book Version, URL, ThumbMD5, FileMD5, Book Area Code, Type, ISBN, Volume |
| `mp3/` | mp3/wav | user | user music |
| `record/`, `diyrecord/` | audio | pen/user | user recordings |

Rules:
- MIDs are zero-padded to 5 digits everywhere in file names and catalog queries.
- Readers must strip NUL padding, accept LF or CRLF, and accept both `MID=nnnn` and bare `nnnn`.
- A book counts as present only when its `.kii` exists and is non-empty. Missing `.png`/`.txt` are re-fetched.
- `TBD.TXT` is rewritten atomically (`.part` + `sync_all` + `rename`) as `MID=nnnn\r\n` lines without the installed/dismissed MID.
- Never modify `settings.ini`.
- Files starting with `._`, plus `.DS_Store`, `Thumbs.db`, and stale `.part` files are cleaned by `otter clean`.
