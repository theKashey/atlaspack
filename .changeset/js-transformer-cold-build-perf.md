---
'@atlaspack/rust': patch
---

Speed up the native JS transformer without changing its output: skip constructing the preset-env pass when no browser targets apply, stop deep-cloning every variable declarator when inlining `process.env`, cache mangled names during scope hoisting, use FxHash maps for per-identifier bookkeeping, and avoid allocations when matching member expressions and globals.
