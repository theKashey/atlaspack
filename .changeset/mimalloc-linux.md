---
'@atlaspack/rust': patch
---

Use mimalloc as the global allocator for the native bindings on Linux, as on Windows, to reduce allocation overhead in native build work.
