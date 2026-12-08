# LDD Exchange Format (`.lxf`, `.lxfml`)

Status: read-only import specification for `quickbrick-ldraw`. **LDD import is experimental.**

## Known limitations

- **No per-part origin offsets.** LDD and LDraw put the origin of some parts in different places.
  The importer applies no per-part correction, so those parts land offset or rotated.
- **Design IDs map straight to `<designID>.dat`.** LDD design IDs and LDraw part numbers usually
  agree but not always; there is no renaming table, so some parts do not resolve.
- Every LDD import adds an "experimental" warning to its import report, and, when the caller passes
  a library lookup, the number of distinct part IDs that did not resolve in the library.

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
    `199:0`). The first non-zero primary material ID is mapped to an LDraw `ColorId` (see
    [Colour mapping](#colour-mapping)).
- Each child `<Bone>` element carries a `transformation` attribute containing 12 comma-separated
  floating-point numbers:
  - First 9 values: column-major 3×3 rotation matrix `M_ldd` (3 columns of 3 floats).
  - Last 3 values: translation `(tx, ty, tz)` in **centimetres**.

## Colour mapping

LDraw's own `LDConfig.ldr` records the LDD material ID of most colours in a comment on the line
before the colour definition:

```
0                              // LEGOID  26 - Black
0 !COLOUR Black                CODE   0   VALUE #1B2A34   EDGE #808080
0                              // LEGOID   1 / 426 - White
```

- The importer builds its material → colour map at runtime from these comments in the user's
  installed library (`LddColorMap::from_ldconfig_bytes`). A comment may list several IDs separated
  by `/`; it pairs only with the `!COLOUR` line directly after it.
- Materials the library's `LDConfig.ldr` does not name fall back to a small built-in table of
  common colours, whose entries match those same comments.
- Any material still unmapped is imported as colour `16` and listed in the import report. If
  `LDConfig.ldr` has no `LEGOID` comments at all, the report says so.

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
