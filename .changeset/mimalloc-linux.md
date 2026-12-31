---
'@atlaspack/rust': patch
---

Use mimalloc as the global allocator on Linux. glibc malloc was a significant share of native build CPU.
