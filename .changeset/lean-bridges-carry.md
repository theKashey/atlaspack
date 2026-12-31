---
'@atlaspack/core': patch
'@atlaspack/rust': patch
---

Reduce the per-call cost of Node.js transformers and resolvers in V3: asset code is passed to and from workers without copying, each environment is sent to a worker once and cached by key, asset fields that workers do not read are no longer serialised, and redundant asset and dependency clones are removed.
