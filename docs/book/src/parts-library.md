# Setting up the parts library

Part geometry comes from the [LDraw parts library](https://www.ldraw.org/). QuickBrick does not
bundle it. Parts are licensed per part, mostly CC BY 4.0, with older parts under CC BY 2.0.
Attribution is kept.

The setup flow described here is implemented and covered by unit tests, but nobody has yet run
it interactively in the GUI. Treat it as untested.

## First run: download or load

When no library is found, the Parts panel shows the setup controls. They are also available any
time from **File → LDraw Library…**.

- **Download Official LDraw Library** fetches the official `complete.zip` from
  `https://library.ldraw.org/library/updates/complete.zip` (about 137 MB, research figure from
  December 2026). On first run this is a single click.
- **Or load an existing complete.zip / ldraw folder** takes a path to a `complete.zip` or an
  unpacked LDraw folder you already have.

The dialog shows the library currently loaded, or "No library loaded".

### Where the download is stored

| OS | Location |
|---|---|
| Linux and other Unix | `$XDG_DATA_HOME/quickbrick/ldraw/complete.zip`, or `~/.local/share/quickbrick/ldraw/complete.zip` |
| macOS | `~/Library/Application Support/quickbrick/ldraw/complete.zip` |
| Windows | `%LOCALAPPDATA%\quickbrick\ldraw\complete.zip` |

An empty or relative `XDG_DATA_HOME` (or `LOCALAPPDATA` on Windows) is ignored, as the XDG spec
requires, and the fallback is used instead.

### Resume, verification and cancel

- The download is written to `complete.zip.part` first. If it stops (network error, app closed,
  or **Cancel**), the next download resumes from the `.part` file. The server's `ETag` or
  `Last-Modified` value is checked on resume, so a changed file on the server starts over
  instead of being spliced onto old bytes.
- When the transfer finishes, every ZIP entry is read and its CRC-32 checked before the file is
  renamed to `complete.zip`. A corrupt download is discarded.
- **Cancel** stops the download between reads and shows "Download cancelled". The `.part` file
  is kept, so **Resume Download** continues where it stopped. A read that is already waiting on
  the network can take up to 60 seconds to notice the cancel.

### Re-downloading

When a library is loaded, or a `complete.zip` already exists at the default location, the button
reads **Re-download Official LDraw Library** and needs a second click on **Confirm re-download**.
The existing file is only replaced once the new download has been verified.

## Remembered library path

After a library loads successfully (downloaded or loaded from a path), QuickBrick writes its
absolute path to `library-path.txt` in the QuickBrick data folder, next to the `ldraw` folder
above (for example `~/.local/share/quickbrick/library-path.txt`). If that path no longer exists
on the next start, it is ignored without an error.

## Lookup order at startup

1. The remembered path from `library-path.txt`, if it still exists.
2. The `QUICKBRICK_LDRAW_ZIP`, `QUICKBRICK_LDRAW_DIR` and `LDRAWDIR` environment variables, in
   that order.
3. `ldraw/complete.zip` and `ldraw/`, relative to the working directory.
4. The default download location in the table above (`complete.zip`, then the folder itself).
5. In your home folder: `ldraw/complete.zip`, `ldraw/`, `LDraw/`, and on macOS `Library/LDraw`.
6. System folders: `/usr/share/ldraw` and `/usr/local/share/ldraw` on Unix, `C:\LDraw` on
   Windows.

The first path that is a valid LDraw ZIP or folder wins. Because the remembered path comes
first, an environment variable does not override a library you loaded from the GUI.

If `LDConfig.ldr` (the colour table) cannot be read, the library still loads with default
colours and the status bar shows a warning.

## Planned

- Parts are baked into meshes once and cached in your OS cache directory, per library release.
- A command to update or clear the cache.
- Offline use and switching between several libraries.
