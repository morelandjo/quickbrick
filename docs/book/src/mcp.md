# AI agents (MCP)

QuickBrick ships a headless [Model Context Protocol (MCP)](https://modelcontextprotocol.io) server
in `quickbrick-cli mcp`, built on the official Rust `rmcp` SDK over stdio transport. Every mutating
tool maps 1:1 onto core `quickbrick-core::Command`s, so agent edits get the same snapping and
collision checking as the desktop app. The MCP server is a separate process with its own
undo/redo history (`model_undo` / `model_redo`); the desktop app only reloads the saved file and
starts with a fresh undo stack after each reload.

## Prerequisites

1. Build or install `quickbrick-cli`:
   ```sh
   cargo build --release -p quickbrick-cli
   ```
   (The binary is at `target/release/quickbrick-cli`, or on your `PATH` if installed.)
2. Optional (recommended for full part search and accurate snapping): download the LDraw library:
   ```sh
   quickbrick-cli library fetch
   ```

## Client configuration

### Claude Desktop

Add `quickbrick` to your `claude_desktop_config.json`:

- **macOS:** `~/Library/Application Support/Claude/claude_desktop_config.json`
- **Windows:** `%APPDATA%\Claude\claude_desktop_config.json`
- **Linux:** `~/.config/Claude/claude_desktop_config.json`

```json
{
  "mcpServers": {
    "quickbrick": {
      "command": "/absolute/path/to/quickbrick-cli",
      "args": ["mcp", "--library", "/absolute/path/to/ldraw/complete.zip"]
    }
  }
}
```

Always give `--library` as an absolute path: a client such as Claude Desktop starts the server with
an unknown working directory, so relative paths will not resolve. You may omit it if your LDraw
library is in a standard location (`LDRAWDIR` or `~/ldraw`). Restart Claude Desktop after saving.

### Confining file access with `--root`

`quickbrick-cli mcp --root <dir>` confines every model path the tools may read or write
(`model_open`, `model_save`, and the initial `--model`) to `<dir>`. Paths are canonicalised, so
`..` and symlinks cannot escape it, and relative paths resolve inside the root. Recommended when
an agent is not fully trusted:

```json
"args": ["mcp", "--library", "/absolute/path/to/ldraw/complete.zip", "--root", "/absolute/path/to/models"]
```

### Claude Code

Register the server with a single command:

```sh
claude mcp add quickbrick -- quickbrick-cli mcp --library /absolute/path/to/ldraw/complete.zip
```

Or check a `.mcp.json` file into your project directory:

```json
{
  "mcpServers": {
    "quickbrick": {
      "command": "quickbrick-cli",
      "args": ["mcp", "--library", "/absolute/path/to/ldraw/complete.zip"]
    }
  }
}
```

### Other stdio MCP clients (Cursor, Windsurf, Zed, etc.)

Any MCP client that supports stdio servers can launch:

- **Command:** `quickbrick-cli`
- **Arguments:** `["mcp"]` (optionally add `"--library"`, `"/absolute/path/to/complete.zip"`,
  `"--model"`, `"/absolute/path/to/model.mpd"` and/or `"--root"`, `"/absolute/path/to/models"`;
  use absolute paths)

## Watching the agent build live

In the MVP (decision D9), live preview uses file watching:

1. Start the desktop app pointed at your model file:
   ```sh
   quickbrick /path/to/wall.mpd
   ```
2. Ask your MCP client to build and save to `/path/to/wall.mpd` (for example: *"Create a small
   interlocking wall of 2x4 red and yellow bricks, then save it to `/path/to/wall.mpd`"*).
3. Whenever the agent calls `model_save`, QuickBrick detects the change and reloads the viewport
   automatically within a second.

## Available MCP tools

| Tool | Purpose |
|---|---|
| `model_new` | Start a new empty model (optional `file_path`) |
| `model_open` | Open an existing `.ldr` or `.mpd` file |
| `part_search` | Search the LDraw library by part number, name, category, or keywords |
| `part_add` | Place a part with optional stud-to-tube snapping (`snap: true`) and collision check |
| `part_move` | Move an existing placement by `PlacementId` (undoable) |
| `part_rotate` | Rotate an existing placement around the vertical Y axis in degrees (undoable) |
| `part_recolour` | Change a placement's LDraw colour code (undoable) |
| `part_remove` | Remove a placement by `PlacementId` (undoable) |
| `model_undo` | Undo the most recent edit |
| `model_redo` | Redo the most recently undone edit |
| `model_describe` | List all placements (`id`, `part`, `color`, `position`, `transform`) and undo state |
| `model_save` | Atomically save the model to a valid LDraw `.mpd` file |

See [Architecture](architecture.md) for how `quickbrick-mcp` layers cleanly over `quickbrick-core`
with no GPU or UI dependencies.
