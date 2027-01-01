---
'@atlaspack/rust': patch
'@atlaspack/source-map': patch
---

`SourceMap.extends()` now drops the extended map's own sources and their content, because no mapping refers to them once the map is extended. Intermediate sources, such as a library's compiled file or the CSS compiled from Sass, no longer appear in `sources`, and the remaining sources are renumbered. Mappings back to original sources are unchanged.
