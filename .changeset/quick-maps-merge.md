---
'@atlaspack/rust': patch
---

Speed up source map merging and serialisation during packaging. `addSourceMap` moves the merged map's strings instead of copying them, source paths are normalised without intermediate allocations, VLQ mappings are encoded and decoded without per-byte iterator overhead, `toBuffer` serialises straight into the returned buffer, and serialising a map no longer clones it. Emitted source maps are byte-for-byte unchanged.
