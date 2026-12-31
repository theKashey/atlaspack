---
'@atlaspack/rust': patch
---

Reduce CPU overhead per resolver probe: alias lookups no longer allocate per alias entry or glob-match literal keys, the nearest `package.json` and `tsconfig.json` lookups and canonicalized paths are memoized in the resolver cache, and file and directory checks are cached by raw path bytes. Resolution results and invalidations are unchanged.
