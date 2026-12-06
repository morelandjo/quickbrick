# Troubleshooting

**Planned: tracked in milestone [M2 Viewport](https://github.com/morelandjo/quickbrick/milestone/3).**
There is no user-facing build yet, so there is little to troubleshoot.

## GPU and drivers

QuickBrick renders through wgpu, which uses Vulkan, Metal, Direct3D 12 or OpenGL depending on the
platform. This section will cover:

- Which backend and adapter QuickBrick picked, and how to see it.
- Forcing a backend (wgpu honours the `WGPU_BACKEND` environment variable).
- Missing Vulkan or OpenGL drivers on Linux, and software fallbacks.
- What to include in a bug report: OS, GPU, driver version, backend.

Testing on AMD, Intel and Apple GPUs and on many Linux distributions is one of the most useful
ways to help; see [CONTRIBUTING.md](https://github.com/morelandjo/quickbrick/blob/main/CONTRIBUTING.md).
