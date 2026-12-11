# ADR 0004: Deciding when a book needs an update

Status: accepted

## Observations
- The server `versions` map value used in download URLs equals `versionCount - 1`.
- Book metadata files store `Book Version: <versionCount>`.
- Kondoo Verlag uses independent version numbering in its `.txt` files, so version numbers cannot be
  compared across sources; file size and CRC32 are authoritative instead.

## Decision
A book needs an update when:
1. the server `.kii` `Content-Length` (HEAD) differs from the pen file size, or
2. sizes match, the `.txt` carries a Tessloff `URL:` entry, and server `versionCount` > local
   `Book Version`.

Missing `.kii` triggers a full download. Missing `.png` or `.txt` files are fetched individually.
Written `.txt` files preserve `Book Version = versionCount`.

Between sources: if the pen copy matches Kondoo's archive member exactly, a Tessloff size
difference is ignored. If Kondoo's archive is newer (`Last-Modified` > pen mtime) and differs,
Kondoo wins; otherwise a Tessloff version update wins. `otter verify` compares CRC32 values for
same-size, different-content detection.
