---
'@atlaspack/rust': patch
---

Stop copying optimizer input into production source maps. The inline-requires optimizer no longer inlines the whole unminified bundle as `sourcesContent` for an `<anon>` source, and `SourceMap.extends()` now drops the extended map's own sources, which no mapping refers to once it is extended. Mappings back to original sources are unchanged.
