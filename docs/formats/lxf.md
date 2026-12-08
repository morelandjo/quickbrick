# LDD Exchange Format (`.lxf`, `.lxfml`)

Status: read-only import specification for `quickbrick-ldraw`.

## Sources and clean-room statement

This specification is written strictly from public community documentation of the LXFML XML schema
and independent inspection of sample `.lxfml` files. No decompiled or proprietary code was read or
used, and no GPL code was copied. See [../../CLEAN_ROOM.md](../../CLEAN_ROOM.md).

## Container layout

- **`.lxfml`**: Plain UTF-8 XML document (optionally with leading UTF-8 BOM `\u{FEFF}`) whose root
  element is `<LXFML ...>`.
- **`.lxf`**: Standard ZIP archive containing `IMAGE100.LXFML` (or a `.lxfml` entry, matched
  case-insensitively).

## XML structure read on import

```xml
<LXFML versionMajor="5" versionMinor="0">
  <Bricks>
    <Brick designID="3001" ...>
      <Part designID="3001" materials="21" ...>
        <Bone transformation="r00,r01,r02,r10,r11,r12,r20,r21,r22,tx,ty,tz" ... />
      </Part>
    </Brick>
  </Bricks>
</LXFML>
```

- Each `<Part>` element represents one part placement:
  - `designID`: numeric/alphanumeric part identifier, mapped to `<designID>.dat` (trimmed,
    lowercased if needed when resolving against the LDraw library).
  - `materials`: comma-separated material IDs (entries may carry `:0` decoration suffixes such as
    `199:0`). The first non-zero primary material ID is mapped to an LDraw `ColorId` via a static
    lookup table (unknown IDs fall back to `ColorId::MAIN` / `16`).
- Each child `<Bone>` element carries a `transformation` attribute containing 12 comma-separated
  floating-point numbers:
  - First 9 values: column-major 3×3 rotation matrix `M_ldd` (3 columns of 3 floats).
  - Last 3 values: translation `(tx, ty, tz)` in **centimetres**.

## Coordinate conversion (LDD → LDraw)

- **Units:** 1 stud = 0.8 cm = 20 LDU → scale factor **`25.0` LDU/cm** (1 plate = 0.32 cm = 8 LDU;
  1 brick = 0.96 cm = 24 LDU).
- **Handedness / axes:** LDD uses right-handed `+X` right, `+Y` up, `+Z` toward viewer. LDraw uses
  right-handed `+X` right, `+Y` down, `+Z` away from viewer — a 180° rotation about the X axis,
  `S = diag(1, -1, -1)`:
  - `translation_ldraw = (tx * 25.0, -ty * 25.0, -tz * 25.0)`
  - `matrix_ldraw = S * M_ldd * S`
- Transforms are validated with the same finite / non-singular / max-scale checks used for LDraw
  models.

## Save behaviour

On desktop `File > Open`, `.lxf` and `.lxfml` files are treated as **imported documents**: saving
changes prompts `Save As` to `.mpd` rather than overwriting the original file.
