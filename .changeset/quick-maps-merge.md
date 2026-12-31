---
'@atlaspack/rust': patch
---

Speed up source map merging and serialisation. `addSourceMap` takes the merged map's strings instead of copying them, source paths are normalised without intermediate allocations, VLQ mappings are written through a buffer, `toBuffer` serialises straight into the returned buffer, and serialising a map no longer clones it. Emitted source maps are unchanged.
