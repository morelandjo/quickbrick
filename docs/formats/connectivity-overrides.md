# QuickBrick Connectivity Override Format

Status: active specification for `quickbrick-connect` (M3 / issue #22, decision D5).

## Purpose

QuickBrick resolves part connectivity in three layers:

1. **LDCad Shadow Library** (`0 !LDCAD SNAP_*` metas, CC BY-SA 4.0) — primary source.
2. **Geometry inference** from LDraw `stud*.dat` primitives and 20 LDU bottom footprints — fallback.
3. **QuickBrick override file** — small hand-written fixes for parts where both shadow data and
   inference are missing or inaccurate.

## Clean-room statement

This format is an original QuickBrick design. Override entries are authored solely from public
LDraw geometry and physical brick observation. No proprietary connectivity data (such as Stud.io's)
may ever be converted into or copied into this format. See [../../CLEAN_ROOM.md](../../CLEAN_ROOM.md).

## Syntax

Line-oriented UTF-8 text. Blank lines and lines starting with `#` are ignored. Coordinates are in
part-local LDraw Units (LDU, `-Y` up).

```text
# Replace or append connectors for a specific LDraw part ID
part 3001.dat replace
  stud -30 0 -10
  stud -10 0 -10
  tube -30 24 -10

part 3024.dat append
  tube 0 8 0
```

### Directives

- `part <part_id> <replace|append>`: begins a section for `<part_id>` (case-insensitive).
  - `replace` discards shadow/inferred connectors for this part and uses only the listed connectors.
  - `append` keeps shadow/inferred connectors and adds the listed connectors.
- Connector lines inside a `part` section:
  `<kind> <x> <y> <z>`
  where `<kind>` is one of:
  - `stud` (male system stud, radius 6 LDU, length 4 LDU)
  - `tube` (female system stud/tube receptor, radius 6 LDU, length 4 LDU)
  - `pin` / `pin_hole` (Technic pin / pinhole)
  - `axle` / `axle_hole` (Technic axle / axle hole)
  - `clip` / `bar` (clip / bar)
