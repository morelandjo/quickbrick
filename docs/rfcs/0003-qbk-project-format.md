# RFC 0003: QuickBrick Native Project Format (`.qbk`)

- Status: draft
- Author: QuickBrick Contributors
- Date: 2026-12-08
- Milestone: M11+ (Render Studio & Project Persistence)

## Summary

Introduce `.qbk`, QuickBrick's native project archive format: a standard ZIP container holding a
versioned `manifest.json`, a standard LDraw `model.mpd` (including any custom sub-parts), a
versioned `render.json` for Render Studio state (cameras, key light, point lights, HDRI/floor
texture references, and render settings), and an optional `assets/` directory for future bundled
textures, decals, or thumbnails. When a user saves a project with render/lighting state to a
lossy LDraw format (`.mpd` / `.ldr`), QuickBrick warns them and offers to save as `.qbk` instead.

## Motivation

LDraw `.mpd`/`.ldr` is an excellent interchange format for brick geometry, but it has no standard
representation for QuickBrick's Render Studio state:

- Render Camera pose (position, target, FOV, orthographic/perspective mode)
- Local point lights (torches, window glows, lanterns — position, color, intensity, radius)
- Studio lighting rig, exposure, shadow softness, shadow contrast, and brick seam settings
- External HDRI environment maps and custom studio floor textures
- Future project data: multiple saved cameras, instruction page layouts, submodel groups, and
  bundled assets so projects stay portable across machines

Encoding all of this inside LDraw `0 !QUICKBRICK ...` comment lines makes `.mpd` files harder to
keep clean, cannot bundle binary assets, and creates confusion when users save an imported `.io` or
`.mpd` model expecting their lighting setup to persist cleanly.

## Design

### Container layout

A `.qbk` file is a standard ZIP archive (Deflate or Stored) with the following entries:

| Entry | Required | Purpose |
|---|---|---|
| `manifest.json` | Yes | Format identifier (`"quickbrick-qbk"`), integer schema `version` (`1`), and relative paths to the model and sidecar JSON entries. |
| `model.mpd` | Yes | Standard LDraw MPD containing all brick placements and any embedded custom part `0 FILE` blocks. No QuickBrick-specific LDraw meta-comments required. |
| `render.json` | No | Versioned JSON matching `ModelRenderState`: Render Camera pose, `RenderPreferences` (resolution, samples, studio rig, background, lighting, HDRI/floor texture paths & tile size), and `point_lights`. |
| `assets/...` | No | Reserved for embedded binary assets (e.g., bundled floor textures, HDRIs, custom decals, preview thumbnails) in future iterations. |

### `manifest.json` (version 1)

```json
{
  "format": "quickbrick-qbk",
  "version": 1,
  "model": "model.mpd",
  "render": "render.json"
}
```

### Security & validation limits

When reading a `.qbk` archive:
- Every entry path is validated against path traversal (no `..`, leading `/`, or backslashes).
- Uncompressed entry sizes are bounded (e.g. `manifest.json` ≤ 64 KiB, `render.json` ≤ 4 MiB,
  `model.mpd` ≤ 128 MiB) to guard against ZIP bombs.
- Unknown fields in `manifest.json` and `render.json` are ignored (`#[serde(default)]`) so newer
  `.qbk` files degrade gracefully in older builds.
- Unsupported future major `version` numbers return a clear error rather than silently corrupting
  data.

### Save & format-warning UX

- **File → Open** accepts `.qbk` alongside `.mpd`, `.ldr`, `.io`, `.lxf`, and `.lxfml`.
- **File → Save** writes back to `.qbk` directly if the document is already a `.qbk` file.
- **File → Save As** defaults to `QuickBrick Project (*.qbk)` (with `.mpd` and `.ldr` also
  selectable).
- If the user chooses `.mpd` or `.ldr` while the document has Render Studio state (point lights,
  positioned Render Camera, HDRI, floor texture, or non-default lighting), QuickBrick displays a
  confirmation popup:
  - Message: *"Saving as `.mpd` will not save your lighting, camera, or texture configuration. Are you sure?"*
  - Actions: **Save as .qbk** (switches extension to `.qbk` and saves), **Continue saving as .mpd**
    (writes standard LDraw `.mpd`), and **Cancel**.
- Existing `.mpd` files that already contain a `0 !QUICKBRICK RENDER <json>` comment remain
  readable for backwards compatibility.

### Performance

- Compression/decompression overhead of a ZIP container around text MPD + JSON is unmeasured but
  expected to be single-digit milliseconds for models up to 10,000 parts (matching `.io` import).

## Alternatives

1. **Keep embedding `0 !QUICKBRICK RENDER <json>` in `.mpd` forever:** Works for small metadata,
   but cannot bundle binary textures/HDRIs or scale cleanly to multi-camera scenes, instructions,
   and materials without bloating LDraw comments.
2. **Single monolithic JSON file (`.qbk` as plain JSON):** Easy to parse, but cannot embed binary
   assets (textures, HDRIs, thumbnails) without base64 inflation, and forces rewriting the LDraw
   geometry representation instead of reusing QuickBrick's tested MPD serializer.

## Clean-room statement

This format is an original QuickBrick design using standard ZIP (PKWARE APPNOTE) and JSON (RFC
8259) containers alongside the public LDraw file format specification
(<https://www.ldraw.org/article/218.html>). No decompiled or proprietary code was read or used,
and no GPL code was copied. See [../../CLEAN_ROOM.md](../../CLEAN_ROOM.md).

## Unresolved questions

- Whether future `.qbk` saves should offer an optional checkbox to embed large HDRI/floor texture
  files inside `assets/` vs. keeping external file path references (to avoid 50+ MiB project files
  by default).
- Whether `quickbrick-cli` should also accept `.qbk` inputs directly for headless rendering.
