# RFC 0001: MVP document model (D1–D4)

- Status: accepted
- Author: QuickBrick contributors
- Date: 2026-12-06
- Milestone: M1

## Summary

This RFC defines the `quickbrick-core` document model for the MVP, codifying design decisions D1–D4
from [../mvp-plan.md](../mvp-plan.md): LDraw `.mpd`/`.ldr` as the native file format, LDraw-native
`f32` `glam::Affine3A` transforms in LDU with `-Y` up, stable monotonic `PlacementId` handles on
every placement, and a core `Command` / undo-stack architecture shared by the GUI, MCP server and
tests.

## Motivation

`quickbrick-core` sits at Layer 0 of the workspace: every other crate (`quickbrick-ldraw`,
`quickbrick-connect`, `quickbrick-render`, `quickbrick-mcp`, `quickbrick`, `quickbrick-cli`) builds
on its types. The initial M0 scaffold used raw `[f32; 12]` arrays with no stable placement identity
and a `StudPos` helper with Z-up axes that disagreed with LDraw's `-Y`-up convention.

Without settling the document model first:

- LDraw I/O, snapping, picking, selection, undo/redo and MCP tools would each invent incompatible
  identifiers or coordinate conventions.
- Storing placements on an integer stud grid would lose precision on rotated, sloped, or imported
  sub-LDU placements.
- Defining a custom `.qbk` file format before any feature needs non-LDraw data would add format
  versioning overhead and break out-of-the-box interop with LeoCAD, LDCad and LDView.

## Design

### D1: Native file format

The MVP native file format is LDraw `.mpd` / `.ldr`. No `.qbk` format is introduced in the MVP.
Files with submodels open into the core model (flattened for editing in the MVP) and save back to
valid `.mpd` / `.ldr`. A future RFC will specify `.qbk` only when a feature requires data LDraw
cannot represent (such as instruction page layout in M8 or flex bones in M7).

### D2: Coordinate system and transforms

QuickBrick uses the LDraw coordinate system natively throughout `quickbrick-core`:

- **Units:** LDraw Units (`f32` LDU). `1 stud = 20 LDU` horizontally (`LDU_PER_STUD = 20`),
  `1 plate = 8 LDU` vertically (`LDU_PER_PLATE = 8`), `1 brick = 24 LDU` (`LDU_PER_BRICK = 24`).
- **Axes:** right-handed, `+X` right, `+Y` down (so `-Y` is up), `+Z` away from a viewer looking at
  the model's front (matching the LDraw File Format Specification). The front view looks from `-Z`
  toward `+Z`.
- **Transform representation:** `glam::Affine3A` (`f32` 3×3 linear matrix + 3D translation).

LDraw line type 1 stores 12 floats `[x, y, z, a, b, c, d, e, f, g, h, i]` representing the row-major
affine map:

```text
x' = a*x + b*y + c*z + tx
y' = d*x + e*y + f*z + ty
z' = g*x + h*y + i*z + tz
```

`quickbrick-core` provides exact conversion helpers:

- `transform_from_ldraw(m: [f32; 12]) -> glam::Affine3A`: constructs column-major `Mat3A` with
  columns `(a, d, g)`, `(b, e, h)`, `(c, f, i)` and translation `(x, y, z)`.
- `transform_to_ldraw(t: glam::Affine3A) -> [f32; 12]`: extracts the 12 floats in LDraw order.

`StudPos` remains a lightweight integer grid helper for snapping and spatial hashing, aligned with
LDraw axes: `x` and `z` in studs, `y` in plates (where negative `y` is higher, matching `-Y` up),
so `StudPos::to_ldu()` returns `(x * 20, y * 8, z * 20)` directly in LDraw `(x, y, z)` coordinates.

### D3: Stable `PlacementId` and `Model`

Every placed part instance in a `Model` carries a `PlacementId`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlacementId(u64);
```

- Allocated monotonically by `Model` (starting from `1`; `0` is never issued by `Model::insert`).
- Ephemeral: not persisted to `.ldr`/`.mpd` files. Reloading a file assigns fresh IDs.
- Stable across unrelated insertions, removals, transforms and recolours within a session, so
  commands, undo/redo entries, selection sets, raycast hits and MCP tool calls can refer to a
  placement unambiguously.

Core types:

```rust
pub struct ColorId(pub u32);
pub struct PartId(pub String);

pub struct Placement {
    pub id: PlacementId,
    pub part: PartId,
    pub color: ColorId,
    pub transform: glam::Affine3A,
}

pub struct Model {
    // Ordered storage preserving file/insertion order for deterministic LDraw output,
    // plus a monotonic PlacementId counter.
}
```

`ColorId` holds either a standard LDraw colour code (e.g. `4` for Red, `ColorId::MAIN` = `16`,
`ColorId::EDGE` = `24`) or an LDraw direct RGB colour (`0x02RRGGBB`).

`Model` exposes:

- `Model::new() -> Self` (and `Default`)
- `len(&self) -> usize`, `is_empty(&self) -> bool`
- `placements(&self) -> &[Placement]` (deterministic order)
- `get(&self, id: PlacementId) -> Option<&Placement>`
- `get_mut(&self, id: PlacementId) -> Option<&mut Placement>`
- `insert(&mut self, part: PartId, color: ColorId, transform: Affine3A) -> PlacementId`
- `insert_with_id(&mut self, placement: Placement) -> bool` (for undo/redo restoration; advances
  the internal ID counter past `placement.id` if needed, returns `false` on duplicate ID)
- `remove(&mut self, id: PlacementId) -> Option<Placement>`

`Model::get` and `Model::remove` are `O(n)` over `Vec<Placement>` initially (unmeasured; fast for
MVP model sizes up to ~5,000 parts, and trivially backed by an index map later without changing the
public API).

### D4: Commands and undo/redo (specified here, implemented in #21)

All model mutations in the GUI and MCP server will go through a `Command` enum in `quickbrick-core`
with `apply(&self, model: &mut Model)` and inverse generation:

- `Add(Placement)` / `Remove(PlacementId)`
- `Transform { id: PlacementId, from: Affine3A, to: Affine3A }`
- `Recolour { id: PlacementId, from: ColorId, to: ColorId }`
- `Batch(Vec<Command>)`

An undo/redo stack in `quickbrick-core` records applied commands and replays inverses in reverse
order. Because `PlacementId` is preserved by `insert_with_id`, undoing a `Remove` restores the exact
same `PlacementId` so subsequent redo/undo steps remain valid. Full command-bus and undo-stack
implementation is tracked in issue #21.

## Alternatives

- **Integer stud-grid storage:** Rejected because non-90° rotations, hinges, Technic assemblies and
  imported LDraw files require arbitrary `f32` transforms; snapping is a placement-time helper, not
  a storage constraint.
- **Right-handed Y-up or Z-up in core:** Rejected because converting at the LDraw boundary invites
  handedness bugs and floating-point drift on round-trip. Converting only at the renderer/camera
  boundary keeps model math identical to LDraw.
- **`Vec` index as placement handle:** Rejected because removing a placement shifts indices and
  invalidates undo entries, selection sets and MCP references.
- **Generational arena (`slotmap`):** Considered, but adds a dependency and makes deterministic
  insertion-order iteration harder than a `Vec<Placement>` with monotonic `u64` IDs. Since `u64`
  never wraps in practice, simple monotonic IDs are sufficient and trivially serialisable for MCP.

## Clean-room statement

This RFC was written solely from the public LDraw File Format Specification
(<https://www.ldraw.org/article/218.html>) and original QuickBrick design work. No decompiled or
proprietary code was read or used, and no GPL code was copied. See
[../../CLEAN_ROOM.md](../../CLEAN_ROOM.md).

## Unresolved questions

- Whether `Model` should eventually store metadata (title, author, header comments) for lossless
  `.ldr`/`.mpd` round-tripping in #10. Likely yes, as optional header fields on `Model` when #10
  lands.
- Whether `Model` needs an internal `HashMap<PlacementId, usize>` index once models exceed ~10,000
  parts. Can be added without API breakage if profiling warrants it.
