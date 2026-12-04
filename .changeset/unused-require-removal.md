---
'@atlaspack/rust': minor
'@atlaspack/optimizer-swc': minor
'@atlaspack/feature-flags': minor
---

Add the `unusedRequireRemoval` feature flag. After minifying a scope-hoisted bundle, the SWC optimizer removes `parcelRequire` calls whose result is unused when the target asset has `sideEffects: false`, then removes the registrations of assets that are no longer required.
