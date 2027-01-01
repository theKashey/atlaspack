---
'@atlaspack/optimizer-swc': patch
---

Stop `@atlaspack/optimizer-swc` from inlining the unminified bundle into its intermediate source map, which was serialised, parsed and copied into the final map as `<anon>` source content.

`@atlaspack/optimizer-swc` now uses `@swc/core`'s `minify()` instead of `transform()` and defaults to a single compress pass. Set `compress.passes` in `.terserrc` to override it. Classic script output is parsed as a script rather than a module.
