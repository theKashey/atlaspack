---
'@atlaspack/rust': patch
'@atlaspack/optimizer-inline-requires': patch
---

Stop inlining the whole input bundle as `sourcesContent` in the inline-requires optimizer's source map. The map is only used to extend the packager's map, so the content was a copy of the bundle under an `<anon>` source.
