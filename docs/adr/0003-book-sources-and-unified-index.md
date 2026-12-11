# ADR 0003: Book sources and unified catalog index

Status: accepted

## Sources
1. **Tessloff media server** (HTTPS JSON + file endpoints):
   - `GET https://www.bookii-medienservice.de/Medienserver-1.0/api/download/versions` → `{"09540":2,…}`
   - `GET …/download/medias?mids="09540","09990"` → book metadata JSON
   - `GET …/software/{imageiso|firmware}/version` → integer version; `GET …/software/<file>/size`
   - Files: `https://www.bookii-streamingservice.de/files/<publisherId>/<mid>/<mid>_<area>.png`,
     `…/<publisherId>/<mid>/<versionsMap[mid]>/<MID5>_<area>.kii`, `…/files/software/<file>`
2. **Kondoo Verlag**: `https://kondoo-verlag.de/download-bookii/` publishes
   `https://kondoo-verlag.de/wp-content/uploads/bookii-files/<MID5>_en.zip`, each containing the
   book triplet plus `__MACOSX` metadata (filtered out). Freshness uses HTTP `Last-Modified`, and
   member sizes + CRC32 values are read directly from the ZIP central directory via HTTP Range
   requests without downloading the archive.

## Decision
`index::build` merges both sources by MID into one unified catalog (`otter catalog`, GUI Catalog tab,
and `otter add`). Each entry records which sources carry it. The catalog is cached for 24 h in
`~/.cache/otter/catalog.json`; see ADR 0013 for all server caching.

## Extending
A new source must supply: a list of `(MID, title, publisher)`, a way to learn exact `.kii` size
(and ideally a checksum or timestamp) without downloading the full file, and an install routine
that writes verified files through the pen writer (ADR 0005).
