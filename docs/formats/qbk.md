# QuickBrick native project format (`.qbk`)

- Status: Active (v1) — see [RFC 0003](../rfcs/0003-qbk-project-format.md)
- Sources: Original QuickBrick design using standard ZIP + JSON + the public LDraw MPD spec
  (<https://www.ldraw.org/article/218.html>). No proprietary or decompiled code was used.

## Archive structure

A `.qbk` file is a standard ZIP archive containing:

1. **`manifest.json`** (required):
   ```json
   {
     "format": "quickbrick-qbk",
     "version": 1,
     "model": "model.mpd",
     "render": "render.json"
   }
   ```
2. **`model.mpd`** (required): Standard LDraw MPD text containing the model placements and any
   embedded custom part `0 FILE` blocks.
3. **`render.json`** (optional): Versioned JSON describing the Render Studio state:
   - `camera`: Render Camera pose (`target`, `distance`, `yaw`, `pitch`, `ortho`, `fov_y_radians`,
     `ortho_half_height`, `near`, `far`)
   - `settings`: `RenderPreferences` (resolution, samples, studio rig, background mode/color, floor
     toggle, exposure, key light angle/height/strength/softness, shadow contrast, ambient/fill, brick
     seams, HDRI path/rotation, floor texture path/tile size)
   - `point_lights`: Array of local point lights (`name`, `position`, `color`, `intensity`, `radius`)
4. **`assets/`** (optional, reserved): Future embedded binary textures, HDRIs, decals, or
   thumbnails.

## Validation & safety

- Archive entry names must be relative paths without `..`, leading `/`, or `\`.
- Uncompressed read limits: `manifest.json` ≤ 64 KiB, `render.json` ≤ 4 MiB, `model.mpd` ≤ 128 MiB.
- Unknown JSON fields are ignored for forward compatibility; unsupported major `version` values
  fail with an explicit error.
