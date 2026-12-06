# Architecture

QuickBrick is split into layers; lower layers never depend on higher ones, and
`cargo xtask layers` enforces it.

| Layer | Crates |
|---|---|
| 0 | `quickbrick-core`: document model, commands, undo |
| 1 | `quickbrick-ldraw`, `quickbrick-connect` |
| 2 | `quickbrick-render`, `quickbrick-mcp` |
| 3 | `quickbrick` (app), `quickbrick-cli` |

The central rule: every change to the model is a command. The UI and the MCP layer both issue
commands, and the undo stack records them.

The full description, with the data-flow diagram, is in
[docs/architecture.md](https://github.com/morelandjo/quickbrick/blob/main/docs/architecture.md).
Most of it is design, not yet code.
