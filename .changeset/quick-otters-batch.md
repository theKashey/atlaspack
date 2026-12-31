---
'@atlaspack/core': patch
'@atlaspack/rust': patch
---

Reduce the cost of running Node.js transformers in V3: send asset code to workers without copying it, send each environment to a worker once, and stop sending asset fields that workers do not read. Setting `ATLASPACK_BATCH_JS_TRANSFORMERS=true` runs consecutive Node.js transformers in a pipeline in a single call to one worker.
