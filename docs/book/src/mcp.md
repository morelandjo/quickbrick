# AI agents (MCP)

**Planned: tracked in milestone [M5 MCP and CLI](https://github.com/morelandjo/quickbrick/milestone/6).**
Nothing here is implemented.

The design:

- Every edit is a core command, shared by the UI and the MCP layer, so undo and redo cover both.
- `quickbrick-cli mcp` serves MCP over stdio and works on model files (headless). It uses the official `rmcp` SDK.
- An optional in-app server binds to `127.0.0.1` on a random port with a token, behind a cargo feature that is off by default.

This page will list the tools, their arguments, and setup snippets for common MCP clients.
See [Architecture](architecture.md).
