use std::collections::BTreeMap;
use std::path::Path;

use atlaspack_js_swc_core::Config;
use atlaspack_js_swc_core::SourceType;
use atlaspack_js_swc_core::transform;
use criterion::BenchmarkId;
use criterion::Criterion;
use criterion::Throughput;
use criterion::criterion_group;
use criterion::criterion_main;

/// Real-world sized sources from this repository, relative to the workspace root.
const FIXTURES: &[&str] = &[
  "packages/core/core/src/summarizeRequest.ts",
  "packages/core/core/src/BundleGraph.ts",
  "packages/packagers/js/src/ScopeHoistingPackager.ts",
  "packages/dev/atlaspack-inspector/src/frontend/src/ui/app/treemap/ui/TreemapRenderer/TreemapRenderer.tsx",
  "packages/reporters/bundle-analyzer/client/vendor/foamtree/carrotsearch.foamtree.js",
];

fn make_config(path: &Path, code: Vec<u8>, scope_hoist: bool) -> Config {
  let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("js");
  let is_jsx = matches!(ext, "jsx" | "tsx");
  let mut env = BTreeMap::new();
  env.insert("NODE_ENV".into(), "production".into());

  Config {
    filename: path.to_string_lossy().to_string(),
    code,
    module_id: "d1f0f7e2c1a3b4c5".into(),
    project_root: env!("CARGO_MANIFEST_DIR").into(),
    source_type: SourceType::Module,
    is_type_script: matches!(ext, "ts" | "tsx"),
    is_jsx,
    jsx_pragma: Some("React.createElement".into()),
    jsx_pragma_frag: Some("React.Fragment".into()),
    automatic_jsx_runtime: is_jsx,
    is_browser: true,
    replace_env: true,
    env,
    inline_fs: true,
    insert_node_globals: true,
    source_maps: true,
    scope_hoist,
    inline_constants: scope_hoist,
    magic_comments: true,
    conditional_bundling: true,
    ..Default::default()
  }
}

fn bench_transform(c: &mut Criterion) {
  let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..");
  let mut group = c.benchmark_group("transform");

  for fixture in FIXTURES {
    let path = root.join(fixture);
    let code = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    group.throughput(Throughput::Bytes(code.len() as u64));

    for (mode, scope_hoist) in [("hoist", true), ("dev", false)] {
      let config = make_config(&path, code.clone(), scope_hoist);
      group.bench_with_input(BenchmarkId::new(mode, &name), &config, |b, config| {
        b.iter(|| transform(config, None).unwrap())
      });
    }
  }

  group.finish();
}

criterion_group!(benches, bench_transform);
criterion_main!(benches);
