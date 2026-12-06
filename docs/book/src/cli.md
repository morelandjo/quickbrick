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

Parse an `.ldr`/`.mpd` file and check it against an LDraw library (from `--library`,
`QUICKBRICK_LDRAW_ZIP`, `QUICKBRICK_LDRAW_DIR`, `LDRAWDIR`, or the default local library paths)
for missing part references, parts that fail to flatten, and OBB collisions:

```sh
quickbrick-cli validate model.mpd
quickbrick-cli validate model.mpd --library /path/to/complete.zip
```

A library is required: if none is found, `validate` prints an error and exits non-zero rather
than reporting the model as valid. The last line of output is a summary that starts with `OK`
when every check passes and `INVALID` otherwise, for example:

```text
OK model.mpd: 2 placement(s), 0 missing part(s), 0 flatten error(s), 0 collision(s)
INVALID model.mpd: 3 placement(s), 1 missing part(s), 0 flatten error(s), 1 collision(s)
```

Each missing part and flatten error is also listed on standard error. Collision boxes are the
parts' body boxes: studs are cut off using the part's connectivity, so studs seated in the part
above do not count as a collision.

Exits with status `0` when valid and non-zero if parse errors, a missing library, missing parts,
flatten errors, or collisions are found.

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
