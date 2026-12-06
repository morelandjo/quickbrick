# Setting up the parts library

**Planned: tracked in milestone [M1 Parts library and LDraw I/O](https://github.com/morelandjo/quickbrick/milestone/2).**

What is decided:

- Part geometry comes from the [LDraw parts library](https://www.ldraw.org/). QuickBrick does not bundle it.
- The official `complete.zip` is about 137 MB (research figure, December 2026).
- Parts are licensed per part, mostly CC BY 4.0, with older parts under CC BY 2.0. Attribution is kept.

What is planned:

- On first run QuickBrick downloads the library, or you point it at an existing LDraw folder.
- Parts are baked into meshes once and cached in your OS cache directory, per library release.
- A command to update or clear the cache.

This page will document the cache location per OS, offline use and how to switch libraries.
