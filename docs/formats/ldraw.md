# LDraw File Format (`.ldr`, `.mpd`, `.dat`)

Status: active specification for `quickbrick-ldraw` (M1).

## Sources and clean-room statement

This specification is written strictly from the official public LDraw.org specifications:

- LDraw File Format Specification 1.0.2: <https://www.ldraw.org/article/218.html>
- Multi-Part Document (MPD) Language Extension: <https://www.ldraw.org/article/47.html>
- Back Face Culling (BFC) Language Extension: <https://www.ldraw.org/article/415.html>
- Colour Definition (`!COLOUR`) Language Extension: <https://www.ldraw.org/article/299.html>
- Official Library Header Specification (`!LDRAW_ORG`, `!LICENSE`, `!CATEGORY`, `!KEYWORDS`): <https://www.ldraw.org/article/398.html>

No decompiled or proprietary code was read or used, and no GPL code was copied. See
[../../CLEAN_ROOM.md](../../CLEAN_ROOM.md).

## Coordinate system and units

- Right-handed coordinate system: `+X` right, `+Y` down (`-Y` up), `+Z` away from a viewer looking
  at the front, so the front view looks from `-Z` toward `+Z`.
- 1 LDraw Unit (LDU) ≈ 0.4 mm.
- 1 stud horizontally = 20 LDU; 1 plate vertically = 8 LDU; 1 brick = 24 LDU.

## Lexical structure

- Line-oriented text files, UTF-8 (with optional leading UTF-8 BOM `\u{FEFF}`). Legacy library files
  may contain non-UTF-8 bytes in comments/author headers; `quickbrick-ldraw` accepts lossy UTF-8 when
  reading raw bytes from `complete.zip`.
- Line endings may be LF (`\n`), CRLF (`\r\n`), or CR (`\r`).
- Blank or whitespace-only lines are ignored.
- Leading whitespace on a line is ignored. Fields are separated by ASCII spaces or tabs.
- Each non-blank line begins with a single integer **line type** in `0..=5`.

## Line types

### Type 0 — Comment or META command

`0 <text>`

An empty `0` line is a valid empty comment. Standard META statements parsed into structured AST
variants in `quickbrick-ldraw`:

| Syntax | Meaning |
|---|---|
| `0 FILE <name>` | Starts an MPD sub-file block. The first `0 FILE` block is the main model. |
| `0 NOFILE` | Ends the current MPD sub-file block; lines after `0 NOFILE` until the next `0 FILE` are ignored. |
| `0 Name: <name>` | Canonical filename header. |
| `0 Author: <author>` | Author header. |
| `0 !LDRAW_ORG <rest>` | Part type / official status header. |
| `0 !LICENSE <rest>` | Part licence header. |
| `0 !CATEGORY <category>` | Part category for palette grouping. |
| `0 !KEYWORDS <k1>, <k2>, ...` | Comma-separated search keywords. |
| `0 BFC <tokens...>` | Back-face culling directive: `CERTIFY [CW\|CCW]`, `NOCERTIFY`, `CLIP [CW\|CCW]`, `NOCLIP`, `CW`, `CCW`, `INVERTNEXT`. |
| `0 !COLOUR <name> CODE <n> VALUE <#rrggbb> EDGE <#rrggbb\|n> [...]` | Colour definition (see below). |
| `0 STEP` | Building instruction step boundary. |
| `0 WRITE <text>` / `0 PRINT <text>` | Display message during stepping. |
| `0 CLEAR` / `0 PAUSE` / `0 SAVE` | Legacy stepping commands. |

Any other `0` line (including `0 // ...`, title lines, `!HISTORY`, `!HELP`, `!CMDLINE`, `!TEXMAP`,
`!DATA`) is preserved as a generic comment so all official library files parse without error.

### Type 1 — Sub-file reference

`1 <colour> x y z a b c d e f g h i <file>`

- `<colour>`: integer colour code or direct RGB `0x2RRGGBB`.
- `x y z`: translation in LDU.
- `a..i`: 3×3 linear transform in row-major order:
  - `x' = a*px + b*py + c*pz + x`
  - `y' = d*px + e*py + f*pz + y`
  - `z' = g*px + h*py + i*pz + z`
- `<file>`: remainder of the line (trimmed of leading/trailing whitespace); may contain spaces and
  Windows-style backslashes (`s\3001s01.dat`).

### Type 2 — Line segment (edge)

`2 <colour> x1 y1 z1 x2 y2 z2`

### Type 3 — Triangle

`3 <colour> x1 y1 z1 x2 y2 z2 x3 y3 z3`

### Type 4 — Quadrilateral

`4 <colour> x1 y1 z1 x2 y2 z2 x3 y3 z3 x4 y4 z4`

### Type 5 — Optional (conditional) line

`5 <colour> x1 y1 z1 x2 y2 z2 x3 y3 z3 x4 y4 z4`

Draws edge `(v1, v2)` only when projected control points `v3` and `v4` fall on the same side of the
projected line through `v1` and `v2`.

## Colours and `!COLOUR`

- Standard codes are unsigned integers (`0..`): `16` is the main/inherited colour and `24` is the
  edge/complement colour.
- Direct RGB colours use hexadecimal `0x2RRGGBB` (case-insensitive `0x2` prefix).
- `!COLOUR` lines define `NAME`, `CODE <u32>`, `VALUE #RRGGBB`, `EDGE <#RRGGBB | u32>`, optional
  `ALPHA <0..=255>`, optional `LUMINANCE <0..=255>`, and optional finish (`CHROME`, `PEARLESCENT`,
  `RUBBER`, `MATTE_METALLIC`, `METAL`, or `MATERIAL <kind> <params...>`).

Flattening (`quickbrick_ldraw::flatten`) resolves colour `16` to the parent colour but leaves
colour `24` unresolved: the edge colour depends on the final main colour's `EDGE` value in
`LDConfig.ldr`, so the renderer resolves it.

## Saving models (RFC 0001, D1)

QuickBrick opens `.ldr` / `.mpd` files with submodels flattened into one list of placements, and
saves that list as a single flat file: one `0 FILE` block with a title, `0 Name:` and `0 Author:`
header and one type-1 line per placement. Saving does not preserve the original file's
structure. It drops:

- submodels (all MPD blocks other than the single block written),
- steps (`0 STEP` and legacy stepping commands),
- comments, and
- META commands QuickBrick does not model.

## Error reporting

Every parse error carries the source filename (when provided) and the 1-based line number, plus a
structured reason (unknown line type, wrong field count, invalid colour, invalid float, or malformed
META directive).
