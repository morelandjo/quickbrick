# File formats

A format spec goes here before any code that reads or writes it. This follows rule 3 of the
[clean-room policy](../../CLEAN_ROOM.md): proprietary formats are supported only through public
documentation or findings worked out independently from sample files.

| Format | Extension | Status | Source |
|---|---|---|---|
| LDraw | `.ldr`, `.mpd`, `.dat` | In progress (M1) — [ldraw.md](ldraw.md) | Official spec: <https://www.ldraw.org/article/218.html>. |
| Connectivity overrides | text | Active (M3) — [connectivity-overrides.md](connectivity-overrides.md) | Original QuickBrick format for per-part connectivity overrides. |
| QuickBrick native | `.qbk` | Active (v1) — [qbk.md](qbk.md) | ZIP archive (`manifest.json` + `model.mpd` + `render.json`); see [RFC 0003](../rfcs/0003-qbk-project-format.md). |
| LDD | `.lxf`, `.lxfml` | Read-only import, **experimental** — [lxf.md](lxf.md) | Public community documentation and sample files only. An `.lxf` is a ZIP containing an LXFML XML file. |
| Stud.io | `.io` | Read-only import — [studio-io.md](studio-io.md) | Worked out from sample `.io` archives (ZIP containing standard LDraw `model.ldr`). |

Spec pages for each format will be added next to this file (for example `ldraw.md`) when work on it
starts. Each page lists its sources and states that no proprietary code was used.
