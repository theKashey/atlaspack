---
'@atlaspack/optimizer-swc': minor
'@atlaspack/core': patch
---

Speed up JavaScript minification in `@atlaspack/optimizer-swc`:

- Minified source maps no longer include the unminified bundle as an extra `<anon>` source, which made output maps ~40% larger than needed.
- Use `@swc/core`'s `minify()` instead of `transform()`, skipping the transform pipeline that ran before minification.
- Default to a single compress pass (`compress.passes: 1`). Set `compress.passes` in `.terserrc` to restore swc's default of 2.

`@atlaspack/core` now sizes the libuv threadpool to the CPU count unless `UV_THREADPOOL_SIZE` is set, so async minification is no longer capped at 4 bundles at a time across all workers.
