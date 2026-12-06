# Command-line tool (`quickbrick-cli`)

`quickbrick-cli` provides headless LDraw file conversion, model validation, and parts library
management (and will host the stdio MCP server in M5).

## Commands

### `convert`

Parse and rewrite an LDraw `.ldr` or `.mpd` file:

```sh
quickbrick-cli convert input.ldr output.mpd
quickbrick-cli convert multi_part.mpd flat.mpd --flatten
```

Pass `--flatten` to flatten embedded MPD submodels into top-level placements before saving.

### `validate`

Parse an `.ldr`/`.mpd` file and, when an LDraw library is available (via `--library`, `LDRAWDIR`,
or the default local library path), check for missing part references and OBB collisions:

```sh
quickbrick-cli validate model.mpd
quickbrick-cli validate model.mpd --library /path/to/complete.zip
```

Exits with status `0` when valid and non-zero if parse errors, missing parts, or collisions are
found.

### `library fetch`

Download the official LDraw `complete.zip` and the LDCad Shadow Library with HTTP range resume and
ZIP verification, or point QuickBrick at an existing local LDraw folder:

```sh
quickbrick-cli library fetch
quickbrick-cli library fetch --dest ./ldraw --no-shadow
quickbrick-cli library fetch --existing /path/to/ldraw
```

### `library status`

Inspect the active LDraw library (ZIP or folder), part counts, `LDConfig.ldr` colour count, and
baked mesh cache directory:

```sh
quickbrick-cli library status
quickbrick-cli library status --path ./ldraw/complete.zip
```
