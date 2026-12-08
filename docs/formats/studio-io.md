# Stud.io Archive Format (`.io`)

Status: read-only import specification for `quickbrick-ldraw`.

## Sources and clean-room statement

This specification is worked out independently from inspecting user-provided `.io` sample archives
and the official LDraw specification ([ldraw.md](ldraw.md)). No decompiled or proprietary code was
read or used, and no GPL code was copied. See [../../CLEAN_ROOM.md](../../CLEAN_ROOM.md).

## Container layout

A `.io` file is a standard ZIP archive containing several entries. Observed entries in sample
archives include:

| Entry | Role |
|---|---|
| `model.ldr` | Standard LDraw MPD document (UTF-8, optionally with leading BOM `\u{FEFF}`) using standard LDraw colour codes and `0 FILE` submodel blocks. |
| `modelv2.ldr` | Extended model file with non-standard line type `11` carrying per-part instance metadata. |
| `model2.ldr` | Expanded LDraw file using alternative colour numbering and optional embedded custom part blocks. |
| `model.lxfml` | LDD-compatible LXFML XML export of the model. |
| `model.ins` | Building instruction layout data. |
| `thumbnail.png` | Preview image. |
| `.info` | Small JSON metadata object (`version`, `total_parts`, `parts_db_version`). |

## Import strategy

1. Open the `.io` bytes as a ZIP archive.
2. Locate `model.ldr` (case-insensitive match, ignoring any leading `./`).
3. Decompress `model.ldr` (bounded by a safety size limit) and parse it with the standard LDraw
   MPD loader (`open_model_bytes`), which strips UTF-8 BOMs and recursively flattens `0 FILE`
   submodel blocks into placements.
4. For any part ID referenced by `model.ldr` that is not present in the installed LDraw library
   (including Studio `bl_<id>.dat` BrickLink-prefixed parts), find its geometry and resolve it via
   an in-memory overlay resolver:
   - First look for a geometry `0 FILE <id>.dat` block embedded in `model.ldr` itself. It uses
     standard LDraw colour codes, so it is used unchanged.
   - Otherwise scan `model2.ldr` for a matching `0 FILE <id>.dat` block (the `0 FILE` keyword is
     matched case-insensitively, since `0 File` occurs). Studio's `-1` inherited colour code becomes
     LDraw `16` (or `24` for edge lines). Explicit, non-negative colour codes in `model2.ldr` follow
     Stud.io's own numbering; there is no published mapping to LDraw, so they are kept unchanged and
     the import report names each part that uses them, because its colours may be wrong.
5. On desktop `File > Open`, treat `.io` files as **imported documents**: do not overwrite the
   original `.io` archive on `Save`, because it contains non-LDraw entries (`model.ins`,
   `thumbnail.png`, etc.). Instead, prompt `Save As` to `.mpd` when the user saves changes.
