---
'@atlaspack/rust': patch
---

Speed up LMDB cache writes: values are compressed on the calling thread instead of the single writer thread, queued writes outside an explicit transaction are committed together, and `getSync` decompresses directly into the returned buffer.
