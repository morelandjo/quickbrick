# Adding a command

**Planned: tracked in milestone [M3 Building basics](https://github.com/morelandjo/quickbrick/milestone/4).**
The command type does not exist yet; this page describes the intended shape.

A command is the unit of change in `quickbrick-core`. It must be:

- Applicable to the model and reversible, so the undo stack can record it.
- Free of GPU and UI types (layer 0).
- Reachable from both the UI and the MCP tool layer, with one MCP tool per command.

This page will include a worked example: the data type, `apply` and `undo`, the tests, and the MCP
tool that wraps it.
