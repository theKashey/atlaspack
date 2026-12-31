---
'@atlaspack/rust': patch
'@atlaspack/core': patch
---

Speed up native asset graph builds: run the graph builder off the async runtime, compute request IDs once with a cheaper hasher, share dependencies between requests and the graph, and send each distinct environment to JavaScript once instead of inline with every asset and dependency.
