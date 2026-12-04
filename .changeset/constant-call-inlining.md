---
'@atlaspack/rust': patch
---

With static pre-evaluation enabled, calls to module-level `const` functions that take no arguments and only return a literal (such as `const canUseDOM = () => false`) are inlined, so dead branch and unused bindings removal can drop the code and dependencies behind them.
