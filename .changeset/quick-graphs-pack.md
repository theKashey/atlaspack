---
'@atlaspack/graph': patch
'@atlaspack/core': patch
'@atlaspack/packager-js': patch
---

Speed up packaging: avoid allocations in graph edge lookups and typed traversals, find referenced assets by walking up from the bundles that contain their dependencies, cache `shouldBundleQueue` per bundle, and cache symbol resolutions in packager workers.
