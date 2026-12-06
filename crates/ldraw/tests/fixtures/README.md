# LDraw test fixtures

All files in this directory are original, hand-written synthetic LDraw files created for QuickBrick's
test suite under the repository's `MIT OR Apache-2.0` licence. They do not copy any file from the
official LDraw parts library or any third-party tool.

To test against the full official LDraw `complete.zip` library locally (never committed to git):

```sh
cargo xtask fetch-library
cargo test -p quickbrick-ldraw --test library_corpus -- --ignored
```
