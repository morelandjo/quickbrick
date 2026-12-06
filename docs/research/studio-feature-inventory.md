# Stud.io feature inventory (from public documentation)

This inventory was compiled only from BrickLink's public Studio help center (studiohelp.bricklink.com) and public product pages. No decompiled or proprietary code was consulted; see [../../CLEAN_ROOM.md](../../CLEAN_ROOM.md). Descriptions are paraphrased summaries, not copies of the documentation.

Priorities are QuickBrick's MVP tiers:

- **P0**: essential for a usable designer.
- **P1**: expected soon after the MVP.
- **P2**: later, nice to have.
- **P3**: BrickLink-proprietary or out of scope for an open project.

The "QuickBrick status" column tracks our own progress and is "Not started" everywhere for now. Anything the docs do not state is marked "not documented".

## 1. Feature inventory

### Build and edit

| Feature | Description | Priority | QuickBrick status |
|---|---|---|---|
| Viewport and ground | 3D viewport with a virtual baseplate that grows under parts or can be fixed in size; visibility toggle (Ctrl+B). ([Ground](https://studiohelp.bricklink.com/hc/en-us/articles/6481520864279)) | P0 | Not started |
| Camera | Pan, rotate and zoom with mouse or keyboard, preset views (front, back, left, right, top, bottom), orthographic toggle. ([Camera](https://studiohelp.bricklink.com/hc/en-us/articles/5409213150487)) | P0 | Not started |
| Part placement | Pick a part in the palette, it follows the cursor, click to place. | P0 | Not started |
| Snap | Compatible connectors attract each other while moving; the part re-orients to align; hidden parts are ignored; axles glide in one-stud steps. ([Snap](https://studiohelp.bricklink.com/hc/en-us/articles/5412087360919)) | P0 | Not started |
| Grid | Four levels: coarse (1 stud / 1 brick), medium (half stud / half brick), medium-plate (half stud / 1 plate), fine (1 LDU). Also sets the step size for keyboard moves. ([Grid](https://studiohelp.bricklink.com/hc/en-us/articles/5411879028375)) | P0 | Not started |
| Collision detection | Overlapping parts are shown as wireframe and placement is blocked. Accuracy depends on render quality and it is costly on big models; the keyboard can force a collision. ([Collision](https://studiohelp.bricklink.com/hc/en-us/articles/5412820155927)) | P0 | Not started |
| Move tool | Axis gizmo with a toggle between absolute and relative axes; arrow-key nudges of 4, 8 or 20 LDU depending on modifier. Formerly called Translation. ([Move tool](https://studiohelp.bricklink.com/hc/en-us/articles/5411126626199)) | P0 | Not started |
| Rotate and hinge tool | Rotation gizmo with up to three arcs, revolving around a shared connection point; a "Select and Rotate" mode keeps it always on; 90 and 45 degree key rotation; hinge handles at articulation points. ([Rotating and hinging](https://studiohelp.bricklink.com/hc/en-us/articles/5411433123351)) | P0 | Not started |
| Connect tool | Choose a connector on the moving part, then a target connector; supports multi-point connection. ([Connect](https://studiohelp.bricklink.com/hc/en-us/articles/6481651047319)) | P1 | Not started |
| Selection modes | Default, by color, by type, by type and color, by connected, window select, invert selection; Ctrl adds or removes. ([Selection tool](https://studiohelp.bricklink.com/hc/en-us/articles/5410231515543)) | P0 (basic), P1 (rest) | Not started |
| Clone | Tool that places repeated copies, plus ordinary copy, cut and paste. ([Clone](https://studiohelp.bricklink.com/hc/en-us/articles/5412307707031)) | P0 | Not started |
| Copy and mirror | Mirrors a selection left to right and swaps handed parts for their counterparts. ([Copy and mirror](https://studiohelp.bricklink.com/hc/en-us/articles/16031773580951)) | P1 | Not started |
| Hide and show | Hide tool, hide selection, show all, with a hidden-part counter; works per submodel and per step. ([Hide](https://studiohelp.bricklink.com/hc/en-us/articles/5412918811287)) | P1 | Not started |
| Group and ungroup | Group and ungroup shortcuts exist in the shortcut table, but the help text for the group shortcut describes making a submodel. | P1 | Not started |
| Submodels | Create, release and nest submodels; edit mode (rest of model in wireframe) or view mode; clones stay linked so one edit updates all. ([Submodel](https://studiohelp.bricklink.com/hc/en-us/articles/5625432131863), [Modifying](https://studiohelp.bricklink.com/hc/en-us/articles/7124878549399)) | P0 | Not started |
| Split and merge | Split replaces parts with smaller ones (for example plates into 1x1 plates); merge replaces matching small parts with one bigger part. One merge per operation. ([Split and merge](https://studiohelp.bricklink.com/hc/en-us/articles/6482107372823)) | P2 | Not started |
| Replace tool | Swap selected parts for others, with a suggested list, the full palette and search. ([Replace](https://studiohelp.bricklink.com/hc/en-us/articles/6507503981207)) | P1 | Not started |
| Flexible parts | Hoses, strings and chains: drag an end and the body bends along bones, then the result settles. Only a subset of real flexible parts is supported. ([Flexible parts](https://studiohelp.bricklink.com/hc/en-us/articles/6481921905303)) | P1 | Not started |
| Posable parts | Minifig legs and torso assemblies open like a submodel with hinge points; part ID is unchanged for lists and instructions. ([Posing](https://studiohelp.bricklink.com/hc/en-us/articles/6502749986967)) | P2 | Not started |
| Align tools | Align left, right, top, bottom, near, far appear in the shortcut table. | P2 | Not started |
| Reference image | PNG or JPG placed as a plane in the scene, with position, rotation and size editing. ([Reference image](https://studiohelp.bricklink.com/hc/en-us/articles/15341721435799)) | P2 | Not started |
| Model dimensions and weight | Bounding box in several units and an estimated weight (parts missing weight data are skipped); selection size in studs in the status line. ([Model dimensions](https://studiohelp.bricklink.com/hc/en-us/articles/8117822782103)) | P1 | Not started |
| Undo and redo | Standard history. | P0 | Not started |
| Save backups | Saving renames the previous `.io` to `.io.backup` and removes it once the new save succeeds. ([Backup files](https://studiohelp.bricklink.com/hc/en-us/articles/38269468384151)) | P1 | Not started |
| Sculpture | Voxelizes an OBJ or STL model into bricks, layer by layer, with settings for base size, wall thickness, base thickness and allowed bricks. ([Sculpture](https://studiohelp.bricklink.com/hc/en-us/articles/6508264220183)) | P2 | Not started |
| Mosaic | Converts a raster image (or a top-down view of a model) into a plate mosaic. ([Mosaic](https://studiohelp.bricklink.com/hc/en-us/articles/5625025298327)) | P2 | Not started |
| Stability check | Colors parts transparent, pink (caution) or red (warning) and draws green or red stability zones under connected groups; the docs describe it as conservative and prone to false alarms. ([Stability](https://studiohelp.bricklink.com/hc/en-us/articles/6501498505111)) | P1 | Not started |
| Connectivity check | Highlights groups of parts not connected to the main group. ([Connectivity](https://studiohelp.bricklink.com/hc/en-us/articles/6501624386071)) | P1 | Not started |
| Color validator | Lists parts whose color does not exist for that part; per-part fixes or an auto-fix to the nearest valid color. ([Color validator](https://studiohelp.bricklink.com/hc/en-us/articles/6501160941591)) | P2 | Not started |
| Step list in build mode | Parts organized by build step, with search, per-step hide and submodel unlock. ([Step list](https://studiohelp.bricklink.com/hc/en-us/articles/5626298196247)) | P0 | Not started |

### Parts palette and search

| Feature | Description | Priority | QuickBrick status |
|---|---|---|---|
| Building palette | Palette selector; tabs organizing the same parts by shape, BrickLink category or color; keyword and part-ID search; thumbnail sizes; vertical or horizontal layout, resizable. ([Building palette](https://studiohelp.bricklink.com/hc/en-us/articles/5428782263447)) | P0 | Not started |
| Default palettes | Main (everything), Hidden Parts, New Parts (current release), Custom Parts (from PartDesigner), and an archived 2018 designer-program palette. ([Default palettes](https://studiohelp.bricklink.com/hc/en-us/articles/5432369871383)) | P1 | Not started |
| Hide parts and categories | Hide parts or whole categories from the main palette, restore them from the Hidden palette, favorite and reorder categories. ([Organize](https://studiohelp.bricklink.com/hc/en-us/articles/5458323172887)) | P2 | Not started |
| Custom palettes | User-defined part lists with colors. ([Custom palette](https://studiohelp.bricklink.com/hc/en-us/articles/5456164357527)) | P1 | Not started |
| Official set palette | Import a set by number (inventory from the BrickLink catalog) as a counted palette whose quantities deplete. ([Set as palette](https://studiohelp.bricklink.com/hc/en-us/articles/5457935385239)) | P3 | Not started |
| Wanted list palette | Import a BrickLink wanted-list XML as a palette, with or without quantities. ([Importing a wanted list](https://studiohelp.bricklink.com/hc/en-us/articles/6483161921303)) | P2 | Not started |
| My Collection palette | Palette built from the user's BrickLink collection (needs login). ([My Collection](https://studiohelp.bricklink.com/hc/en-us/articles/20062101879447)) | P3 | Not started |
| Recently used parts | A recents palette. ([Recently used](https://studiohelp.bricklink.com/hc/en-us/articles/5459489060247)) | P2 | Not started |
| Filters | Hide parts unavailable in the selected color (catalog availability); show or hide decorated parts. ([Filtering](https://studiohelp.bricklink.com/hc/en-us/articles/43766580540567)) | P2 | Not started |
| Part IDs and alternates | Search copes with BrickLink, LDraw and other numbering. ([Part IDs](https://studiohelp.bricklink.com/hc/en-us/articles/43767995846935), [Missing parts](https://studiohelp.bricklink.com/hc/en-us/articles/8117942037911)) | P1 | Not started |

### Colors, materials, decorations

| Feature | Description | Priority | QuickBrick status |
|---|---|---|---|
| Color palette | Paint tool, eyedropper, color menu, persisted favorite colors, and a swatch of colors used in the design sorted by use. ([Color palette](https://studiohelp.bricklink.com/hc/en-us/articles/5459441964695), [Favorites](https://studiohelp.bricklink.com/hc/en-us/articles/7125006011031)) | P0 | Not started |
| Color shortcuts | User-assignable keys for colors. ([Color shortcuts](https://studiohelp.bricklink.com/hc/en-us/articles/7125031712663)) | P2 | Not started |
| Initial color | The color selected in the building palette is applied to new parts. | P0 | Not started |
| Decorated parts | Printed or stickered part variants, toggled by a palette filter. | P2 | Not started |
| Custom decals | PNG images applied to minifigs (head 416x320 px, face 193x142 px) or to one of 28 supported parts; texture size is capped at 16384 px. ([Decorated minifig](https://studiohelp.bricklink.com/hc/en-us/articles/5877834417303), [Decorated part](https://studiohelp.bricklink.com/hc/en-us/articles/5877861085079)) | P2 | Not started |

### PartDesigner (separate desktop app)

| Feature | Description | Priority | QuickBrick status |
|---|---|---|---|
| Custom part authoring | Creates parts and connectivity data, and edits shape and connectivity of existing parts. ([What is PartDesigner](https://studiohelp.bricklink.com/hc/en-us/articles/5872512112663)) | P2 | Not started |
| Drawing tools | Select tool, element select (studs, bottom tube, accessories), draw brick, plate or tile by bounding box, draw studs, draw bottom tubes (tube, post, tooth), add accessories. ([Tools](https://studiohelp.bricklink.com/hc/en-us/articles/5878231614999)) | P2 | Not started |
| 3D import | Imports `.obj`, `.dat` or `.ldr`; size set by a drawn bounding box or fixed. ([Importing a 3D object](https://studiohelp.bricklink.com/hc/en-us/articles/5877891573911)) | P2 | Not started |
| Export to Studio | Parts land in the Custom Parts palette. ([Export to Studio](https://studiohelp.bricklink.com/hc/en-us/articles/5878310547863)) | P2 | Not started |
| Studio parts import | Studio parts can be brought into PartDesigner for editing. ([Importing Studio parts](https://studiohelp.bricklink.com/hc/en-us/articles/5877946681111)) | P2 | Not started |

### Instructions maker

| Feature | Description | Priority | QuickBrick status |
|---|---|---|---|
| Two-stage workflow | Step Editor (steps and submodels) and Page Design (print layout), switched from the toolbar. ([Introduction](https://studiohelp.bricklink.com/hc/en-us/articles/5626403887511)) | P1 | Not started |
| Step Editor | Create, delete, reorder steps; move parts between steps; step preview strip; jump to a step number; ghost mode (earlier steps in wireframe) or outline highlight; step descriptions. ([Step Editor](https://studiohelp.bricklink.com/hc/en-us/articles/5626973531287), [Browsing](https://studiohelp.bricklink.com/hc/en-us/articles/7124207283351)) | P1 | Not started |
| Auto step generation | "Divide into steps" works best on simple builds with studs facing up; a manual peel-the-onion method is also described. ([Divide into steps](https://studiohelp.bricklink.com/hc/en-us/articles/7123910550039)) | P2 | Not started |
| Submodels in steps | Submodels have their own steps and are linked; a preview shows the finished submodel with a count multiplier. ([Submodels in Step Editor](https://studiohelp.bricklink.com/hc/en-us/articles/7123933495959), [Preview](https://studiohelp.bricklink.com/hc/en-us/articles/5679373275799)) | P1 | Not started |
| Page Design | Page setup, layout of steps in rows and columns, global style presets with per-element overrides, moving contents. ([Page layout](https://studiohelp.bricklink.com/hc/en-us/articles/5627373330327), [Global style](https://studiohelp.bricklink.com/hc/en-us/articles/5627392706199)) | P1 | Not started |
| Page elements | Step numbers, per-step parts lists, new-parts highlight outline, extra pages, images, text, lines, arrows, backgrounds and separators. ([Adding elements](https://studiohelp.bricklink.com/hc/en-us/articles/5680831206039)) | P1 | Not started |
| Callouts | Callout view versus step view. ([Callouts](https://studiohelp.bricklink.com/hc/en-us/articles/5679958311191)) | P2 | Not started |
| Model view per step | Orientation by quarter turns or angles, size, and camera setup; persists into following steps. ([Orientation](https://studiohelp.bricklink.com/hc/en-us/articles/5628009780119)) | P1 | Not started |
| Offset parts | Moves a part away from its final position with an insertion arrow; offsets in LDU, arrow style editable. ([Offsetting](https://studiohelp.bricklink.com/hc/en-us/articles/5680148881175)) | P2 | Not started |
| Guides | Flip indicator, 1:1 size guide, color guide, page lock and unlock. | P2 | Not started |
| Bill of materials page | Rows or columns, ordering, background, border, part size, labels; overflows onto new pages. ([BOM](https://studiohelp.bricklink.com/hc/en-us/articles/5681358947095)) | P1 | Not started |
| Export | PDF (single file) or PNG (one per page), page ranges, zoom factor. ([Exporting](https://studiohelp.bricklink.com/hc/en-us/articles/5628123432215)) | P1 | Not started |

### Rendering

| Feature | Description | Priority | QuickBrick status |
|---|---|---|---|
| Photoreal (Eyesight) | Sample-based renderer: presets of 128, 256 or 512 samples per pixel or a custom count; named background and light presets; solid or transparent background. ([Photoreal options](https://studiohelp.bricklink.com/hc/en-us/articles/6505772624023)) | P2 | Not started |
| POV-Ray | Bundles POV-Ray and LGEO part models; options for quality presets, high-quality models, stud logo, shadow quality, max trace level, floor color. ([POV-Ray](https://studiohelp.bricklink.com/hc/en-us/articles/6506022103447)) | P2 | Not started |
| Animation | Stop-motion style video from frame rate and duration; "building sequence" uses the step order; "revolve" orbits the camera. ([Animation](https://studiohelp.bricklink.com/hc/en-us/articles/6507015818263)) | P2 | Not started |
| Render queue | Queue renders of any type, reorder, change output name and format. ([Queue](https://studiohelp.bricklink.com/hc/en-us/articles/6507148199959)) | P2 | Not started |
| Viewport render quality | A preference that sets viewport detail and affects collision accuracy. | P1 | Not started |

### BrickLink integration

| Feature | Description | Priority | QuickBrick status |
|---|---|---|---|
| Account sign-in | Needed for My Studio, wanted lists, My Collection, the gallery. ([Logging in](https://studiohelp.bricklink.com/hc/en-us/articles/19760585785751)) | P3 | Not started |
| Prices and availability | Uses the BrickLink Price Guide for color availability and average prices (current listings or six-month sales), with currency and condition options; shown in several panels. ([Prices](https://studiohelp.bricklink.com/hc/en-us/articles/5705572363159)) | P3 | Not started |
| Add to wanted list | Opens a browser upload page for the whole model or one submodel. ([Wanted list upload](https://studiohelp.bricklink.com/hc/en-us/articles/5705925898135)) | P3 | Not started |
| My Studio cloud | Upload, reopen and delete designs. ([Uploading](https://studiohelp.bricklink.com/hc/en-us/articles/5705165651095)) | P3 | Not started |
| Studio Gallery | Publish with Private, Display or Full Access sharing; in-app gallery browser. ([Publishing](https://studiohelp.bricklink.com/hc/en-us/articles/5705436653847)) | P3 | Not started |
| Model info | Parts list with prices, and a physical-information tab. | P1 (parts list), P3 (prices) | Not started |

### Multi-user

| Feature | Description | Priority | QuickBrick status |
|---|---|---|---|
| Build Together | One host runs a TCP service and others join; the design is shared while cameras are per-user; includes chat; each user needs a BrickLink account. Removed in Studio v2.26.11. ([Build Together](https://studiohelp.bricklink.com/hc/en-us/articles/6477757327767), [Required update](https://studiohelp.bricklink.com/hc/en-us/articles/45414176709783)) | P3 | Not started |

### Settings, shortcuts, onboarding

| Feature | Description | Priority | QuickBrick status |
|---|---|---|---|
| Preferences | General (currency, condition), Appearance (palette layout, render quality, ground resize) and Shortcuts tabs. | P1 | Not started |
| Rebindable shortcuts | Most shortcuts can be remapped; some are locked; reset to defaults. ([Changing shortcuts](https://studiohelp.bricklink.com/hc/en-us/articles/5706195780631)) | P1 | Not started |
| Default shortcuts | Examples: V select, Shift+V cycle selection mode, C clone, L hide, R rotate, T translate, Alt+S split, Alt+M merge, Ctrl+G group, Ctrl+U ungroup, Ctrl+B ground, Tab expand palette. The two shortcut tables in the help center disagree on whether WASD or arrows move parts. ([Shortcuts](https://studiohelp.bricklink.com/hc/en-us/articles/5706320095255)) | P0 | Not started |
| Welcome screen and tutorial | Recent files, new and open buttons, gallery and My Studio entry points, in-app tutorial. ([Welcome screen](https://studiohelp.bricklink.com/hc/en-us/articles/5406122578711)) | P2 | Not started |
| Project tabs | Multiple open designs in tabs. | P1 | Not started |

## 2. Platform and hardware facts

- Supported OSes: Windows and Mac. The introduction article describes Studio as a Windows and Mac desktop app ([Introduction](https://studiohelp.bricklink.com/hc/en-us/articles/5404381697559)). Linux is not mentioned in any article read, so treat it as unsupported.
- The help center home page links a "Studio 2.0 for Mac" download ([home](https://studiohelp.bricklink.com/hc/en-us)).
- Secondary download listings (third-party, via web search, weak evidence) suggest minimums of Windows 7 SP1 and macOS 10.13.
- GPU: no minimum is documented in the pages read. The startup troubleshooting article only advises updating graphics drivers, running with elevated privileges, and changing display scaling for AMD or NVIDIA cards if the screen is black ([Failed to initialize Studio](https://studiohelp.bricklink.com/hc/en-us/articles/19858376184599)). Whether the Photoreal renderer needs a specific GPU is not documented in what was read.
- Performance: collision detection is expensive on large designs and can be switched off ([Collision](https://studiohelp.bricklink.com/hc/en-us/articles/5412820155927)). The stability check is described as over-cautious ([Stability](https://studiohelp.bricklink.com/hc/en-us/articles/6501498505111)).
- The decal tooling cites Unity texture limits, which suggests the app is built on Unity ([Decorated part](https://studiohelp.bricklink.com/hc/en-us/articles/5877861085079)).
- Version notices: a required update to v2.26.11 removes Build Together ([Required update](https://studiohelp.bricklink.com/hc/en-us/articles/45414176709783)). The product download page itself returned no usable content.

## 3. File format notes

- `.io` is Studio's native format. Its internal structure is not documented in the sources read, including any relationship to LDraw.
- Files Studio opens from its welcome screen: `.io`, `.mo`, `.ldr`, `.mpd`, `.lxf`, `.lxfml`. The `.mo` type is not explained ([Welcome screen](https://studiohelp.bricklink.com/hc/en-us/articles/5406122578711)).
- LDraw (`.ldr`, `.mpd`): read and written. Studio writes the multi-part (MPD) structure when a design has submodels or modified flexible or posable parts; the extension does not matter ([Exporting](https://studiohelp.bricklink.com/hc/en-us/articles/6502197862679)).
- LEGO Digital Designer: `.lxf` and `.lxfml` read and written. Export offers LXFML v5.0 (legacy compatible) and v5.6. An `.lxf` is a ZIP holding an LXFML file. Importing adds the file as a submodel while opening makes a new project; decorated parts mostly come in undecorated ([LDD import](https://studiohelp.bricklink.com/hc/en-us/articles/5606572365847)).
- Other exports: POV-Ray scene, Collada `.dae`, Sketchfab upload, parts list as `.csv`, `.tsv` or BrickLink wanted-list `.xml` ([Exporting](https://studiohelp.bricklink.com/hc/en-us/articles/6502197862679), [Shortcuts](https://studiohelp.bricklink.com/hc/en-us/articles/5706320095255)).
- Other imports: wanted-list XML (palette), set number (palette or placed parts), OBJ and STL (sculpture), PNG, BMP, TGA and JPG (mosaic); PartDesigner reads `.obj`, `.dat` and `.ldr` ([Import formats](https://studiohelp.bricklink.com/hc/en-us/articles/6502277722647)).
- Instructions export as PDF or per-page PNG ([Exporting instructions](https://studiohelp.bricklink.com/hc/en-us/articles/5628123432215)).

## 4. Sources

Read:

- Help center home: https://studiohelp.bricklink.com/hc/en-us
- Help center article index (JSON, public Zendesk API): https://studiohelp.bricklink.com/api/v2/help_center/en-us/articles.json and `sections.json`; the article bodies read through it are the ones linked in the tables above, plus the Overview, Interface, Tools, Working with parts, Import and Export, Building steps, Submodels, Page design, Rendering, PartDesigner, Gallery and My Studio sections.
- Quick Start: https://www.bricklink.com/help.asp?helpID=2446 (topic headings only)
- Studio download page: https://www.bricklink.com/v3/studio/download.page (title only, no content)
- Help center category pages (Getting Started, Build, Render, Instruction Maker, Gallery, Realizing designs, PartDesigner): render client-side and returned no article lists.
- A general web search on system requirements (third-party listings, secondary).

Blocked:

- https://rebrickable.com/help/guide-to-stud-io/ returned HTTP 402 on two attempts. Open it manually if needed.

## Install baseline (file names and sizes only)

Observed 2026-12-05 from the Stud.io 2.0 installers and the file listing of an installed copy.
Only file names and sizes were looked at: no code was opened, decompiled or disassembled, and no
data was copied (see [CLEAN_ROOM.md](../../CLEAN_ROOM.md)).

| Item | Observation |
|---|---|
| Installer size | Windows `.exe` 445,694,264 bytes; macOS `.pkg` 603,885,361 bytes |
| Engine | Unity, Mono scripting runtime (from bundled `UnityEngine.*` / `mscorlib` assembly names) |
| Bundled third-party libraries (by name) | Newtonsoft.Json, LiteDB (embedded database), Ionic.Zip, SharpPDF (PDF output), Parabox.Stl (STL), LxfmlReader (LDD `.lxfml`), Serilog, UniTask, Zenject, DOTween, TextMeshPro |
| Telemetry components (by name) | Snowplow tracker, Unity Analytics, Unity Cloud Diagnostics, crash and performance reporting modules |
| Updater | Separate Unity-based patcher app |
| Bundled parts data (entry counts from the macOS package listing) | `ldraw/parts` ~20.2k and `ldraw/p` ~2.7k (standard LDraw library); `ldraw/UnOfficial` ~30.4k (BrickLink-specific parts); `ldraw/connectivity` ~9.3k and `ldraw/collider` ~10.8k (BrickLink connection and collision data); `data/` with element info, an LDraw-to-LXFML mapping, split/merge rules and custom colours |
| Bundled renderer | `PhotoRealisticRenderer/` (Eyesight, HDR environment maps, ffmpeg libraries), about 150 MB |
| Licence terms | The bundled software licence agreement prohibits reverse engineering, decompiling, disassembling, and separating the product into its component parts |

What this means for QuickBrick:

- **Footprint target:** a single native binary plus a downloaded parts cache, measured against the
  installer sizes above. Our scaffold's release binary is 11,886,048 bytes (measured 2026-12-05,
  placeholder window only).
- **Connectivity data is ours to build.** Stud.io ships roughly 9.3k connectivity files; that scale is
  our rough coverage target. QuickBrick infers connections from the LDraw primitives parts already use
  (studs, anti-studs, axles, pins), plus hand-written overrides. Stud.io's data is not used.
- **No telemetry by default.** Any future crash reporting is opt-in.
- **Inventory additions:** STL export (P2) and UI localization (P2) were not in the tables above.
