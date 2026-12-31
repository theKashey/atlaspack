---
'@atlaspack/graph': patch
'@atlaspack/core': patch
'@atlaspack/packager-js': patch
---

Speed up packaging large bundle graphs: avoid per-call allocations in graph edge lookups and typed traversals, find referenced assets by walking up from the bundles that contain their dependencies, avoid rebuilding a symbol lookup per dependency in `getSymbolResolution`, and compute `shouldBundleQueue` once per bundle in the JS packager.
