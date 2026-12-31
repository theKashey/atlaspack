//! Cold asset graph build timing harness.
//!
//! Generates a synthetic multi-thousand-module project on disk and builds its asset graph through
//! the request tracker with the native resolver and JS transformer, the same path used by
//! `atlaspackV3` builds. It prints wall time per run and a fingerprint of the resulting graph so
//! that performance changes can be checked for identical output.
//!
//! ```sh
//! ATLASPACK_BENCH_MODULES=5000 ATLASPACK_BENCH_RUNS=3 \
//!   cargo test --release -p atlaspack asset_graph_build_timing -- --ignored --nocapture
//! ```

use std::fmt::Write as _;
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use atlaspack_core::asset_graph::{AssetGraph, AssetGraphNode};
use atlaspack_core::hash::IdentifierHasher;
use atlaspack_core::types::{AtlaspackOptions, BuildMode};
use atlaspack_filesystem::os_file_system::OsFileSystem;
use petgraph::visit::{EdgeRef, IntoEdgeReferences};

use crate::requests::{AssetGraphRequest, RequestResult};
use crate::test_utils::{RequestTrackerTestOptions, request_tracker};

const LIBRARIES: usize = 20;
const LIBRARY_FILES: usize = 30;

fn env_usize(name: &str, default: usize) -> usize {
  std::env::var(name)
    .ok()
    .and_then(|v| v.parse().ok())
    .unwrap_or(default)
}

struct Lcg(u64);

impl Lcg {
  fn next(&mut self) -> usize {
    self.0 = self
      .0
      .wrapping_mul(6364136223846793005)
      .wrapping_add(1442695040888963407);
    (self.0 >> 33) as usize
  }
}

fn module_ext(i: usize) -> &'static str {
  if i % 5 == 4 { "ts" } else { "js" }
}

fn module_body(i: usize, imports: &str, uses: &str, typed: bool) -> String {
  let (arg, ret) = if typed {
    (": number", ": number")
  } else {
    ("", "")
  };
  format!(
    r#"{imports}
export const V{i} = {i};

export function f{i}(a{arg}){ret} {{
  let total = a + V{i};
  for (let k = 0; k < 3; k++) {{
    total += k * {i};
  }}
  {uses}
  return total;
}}

export class C{i} {{
  constructor(value{arg}) {{
    this.value = value;
  }}

  get doubled() {{
    return this.value * 2;
  }}

  async load() {{
    const res = await Promise.resolve({{ id: {i}, value: this.value }});
    return {{ ...res, label: `module-{i}` }};
  }}
}}

export default function main{i}() {{
  return new C{i}(f{i}({i})).doubled;
}}
"#
  )
}

/// Writes a project of `modules` app modules arranged as a 4-ary tree with extra cross edges,
/// plus `LIBRARIES` side-effect free barrel packages that are mostly deferred.
fn generate_project(root: &Path, modules: usize) {
  let _ = std::fs::remove_dir_all(root);
  let src = root.join("src");
  std::fs::create_dir_all(&src).unwrap();
  std::fs::write(
    root.join("package.json"),
    r#"{"name":"bench-app","version":"1.0.0"}"#,
  )
  .unwrap();

  let core_path = root.join("atlaspack_core");
  let transformer_path = core_path
    .join("node_modules")
    .join("@atlaspack/transformer-js");
  std::fs::create_dir_all(transformer_path.join("src")).unwrap();
  std::fs::write(transformer_path.join("package.json"), "{}").unwrap();
  std::fs::write(
    transformer_path.join("src").join("esmodule-helpers.js"),
    "exports.interopDefault = function (a) { return a && a.__esModule ? a : { default: a }; };\n\
     exports.defineInteropFlag = function (a) { Object.defineProperty(a, '__esModule', { value: true }); };\n\
     exports.exportAll = function (source, dest) { return dest; };\n\
     exports.export = function (dest, name, get) { Object.defineProperty(dest, name, { enumerable: true, get }); };\n",
  )
  .unwrap();

  for lib in 0..LIBRARIES {
    let lib_dir = root.join("node_modules").join(format!("lib{lib}"));
    std::fs::create_dir_all(&lib_dir).unwrap();
    std::fs::write(
      lib_dir.join("package.json"),
      format!(r#"{{"name":"lib{lib}","version":"1.0.0","main":"index.js","sideEffects":false}}"#),
    )
    .unwrap();
    let mut index = String::new();
    for file in 0..LIBRARY_FILES {
      writeln!(index, "export * from './u{file}.js';").unwrap();
      std::fs::write(
        lib_dir.join(format!("u{file}.js")),
        format!(
          "export function u{lib}_{file}(x) {{ return x * {file} + {lib}; }}\nexport const k{lib}_{file} = {file};\n"
        ),
      )
      .unwrap();
    }
    std::fs::write(lib_dir.join("index.js"), index).unwrap();
  }

  let mut rng = Lcg(0x5eed);
  for i in 0..modules {
    let mut targets = Vec::new();
    for child in (4 * i + 1)..=(4 * i + 4) {
      if child < modules {
        targets.push(child);
      }
    }
    if i + 1 < modules {
      for _ in 0..2 {
        let t = i + 1 + rng.next() % (modules - i - 1);
        if !targets.contains(&t) {
          targets.push(t);
        }
      }
    }

    let mut imports = String::new();
    let mut uses = String::new();
    for (n, t) in targets.iter().enumerate() {
      let ext = module_ext(*t);
      if n == 0 && i % 50 == 0 {
        writeln!(uses, "import('./m{t}.{ext}').then((m) => m.f{t}(1));").unwrap();
      } else if n % 3 == 2 {
        writeln!(imports, "import * as ns{t} from './m{t}.{ext}';").unwrap();
        writeln!(uses, "total += ns{t}.f{t}(total);").unwrap();
      } else {
        writeln!(imports, "import {{ f{t}, C{t} }} from './m{t}.{ext}';").unwrap();
        writeln!(uses, "total += f{t}(total) + new C{t}(1).doubled;").unwrap();
      }
    }
    let lib = rng.next() % LIBRARIES;
    let file = rng.next() % LIBRARY_FILES;
    writeln!(imports, "import {{ u{lib}_{file} }} from 'lib{lib}';").unwrap();
    writeln!(uses, "total += u{lib}_{file}(total);").unwrap();

    std::fs::write(
      src.join(format!("m{i}.{}", module_ext(i))),
      module_body(i, &imports, &uses, module_ext(i) == "ts"),
    )
    .unwrap();
  }

  std::fs::write(
    src.join("index.js"),
    "import main0 from './m0.js';\nconsole.log(main0());\n",
  )
  .unwrap();
}

fn node_key(graph: &AssetGraph, node_id: usize) -> String {
  match graph.get_node(&node_id) {
    Some(AssetGraphNode::Asset(asset)) => format!("a:{}", asset.id),
    Some(AssetGraphNode::Dependency(dep)) => format!("d:{}", dep.id),
    Some(AssetGraphNode::Entry) => String::from("entry"),
    Some(AssetGraphNode::Root) | None => String::from("root"),
  }
}

/// Order-independent fingerprint of the asset graph contents: every node's serialized value
/// (with the nondeterministic transform timing zeroed), dependency states, requested symbols, and
/// edges keyed by content key.
fn fingerprint(graph: &AssetGraph) -> (u64, usize, usize, usize) {
  let mut lines = Vec::new();
  let mut assets = 0;
  let mut dependencies = 0;

  for (node_id, node) in graph.nodes().enumerate() {
    let mut requested = graph
      .get_requested_symbols(&node_id)
      .map(|s| s.iter().cloned().collect::<Vec<_>>())
      .unwrap_or_default();
    requested.sort();

    let value = match node {
      AssetGraphNode::Asset(asset) => {
        assets += 1;
        let mut asset = asset.as_ref().clone();
        asset.stats = Default::default();
        serde_json::to_string(&asset).unwrap()
      }
      AssetGraphNode::Dependency(dep) => {
        dependencies += 1;
        format!(
          "{}|{:?}",
          serde_json::to_string(dep.as_ref()).unwrap(),
          graph.get_dependency_state(&node_id)
        )
      }
      AssetGraphNode::Entry => String::from("entry"),
      AssetGraphNode::Root => String::from("root"),
    };

    lines.push(format!(
      "{}|{}|{}",
      node_key(graph, node_id),
      value,
      requested.join(",")
    ));
  }

  let edges = graph.graph.edge_references().count();
  for edge in graph.graph.edge_references() {
    let from = graph.graph[edge.source()];
    let to = graph.graph[edge.target()];
    lines.push(format!(
      "edge|{}|{}",
      node_key(graph, from),
      node_key(graph, to)
    ));
  }

  lines.sort();
  let mut hasher = IdentifierHasher::default();
  for line in &lines {
    hasher.write(line.as_bytes());
    hasher.write_u8(0);
  }

  (hasher.finish(), assets, dependencies, edges)
}

fn build_once(project_root: &Path, threads: usize) -> (Duration, Arc<AssetGraph>) {
  let runtime = tokio::runtime::Builder::new_multi_thread()
    .enable_all()
    .worker_threads(threads)
    .build()
    .unwrap();

  let project_root = project_root.to_path_buf();
  runtime.block_on(async move {
    let mut request_tracker = request_tracker(RequestTrackerTestOptions {
      fs: Arc::new(OsFileSystem),
      atlaspack_options: AtlaspackOptions {
        core_path: project_root.join("atlaspack_core"),
        entries: vec![
          project_root
            .join("src/index.js")
            .to_str()
            .unwrap()
            .to_string(),
        ],
        mode: BuildMode::Production,
        threads: Some(threads),
        ..AtlaspackOptions::default()
      },
      project_root: project_root.clone(),
      search_path: project_root.clone(),
      ..RequestTrackerTestOptions::default()
    });

    let start = Instant::now();
    let result = request_tracker
      .run_request(AssetGraphRequest::default())
      .await
      .expect("asset graph build failed");
    let elapsed = start.elapsed();

    let RequestResult::AssetGraph(output) = result.as_ref() else {
      panic!("unexpected request result");
    };
    (elapsed, output.graph.clone())
  })
}

#[test]
fn builds_identical_graphs_with_one_or_many_runtime_workers() {
  let project_root = std::env::temp_dir()
    .join("atlaspack-asset-graph-bench")
    .join("single-worker");
  generate_project(&project_root, 200);

  let (tx, rx) = std::sync::mpsc::channel();
  std::thread::spawn({
    let project_root = project_root.clone();
    move || {
      let _ = tx.send(fingerprint(&build_once(&project_root, 1).1));
    }
  });
  let single_worker = rx
    .recv_timeout(Duration::from_secs(120))
    .expect("asset graph build with a single runtime worker did not finish");

  let many_workers = fingerprint(&build_once(&project_root, 4).1);

  assert_eq!(single_worker, many_workers);
  assert_eq!(single_worker.1, 821);
}

#[test]
#[ignore = "timing harness, run explicitly with --ignored --nocapture"]
fn asset_graph_build_timing() {
  let modules = env_usize("ATLASPACK_BENCH_MODULES", 5000);
  let runs = env_usize("ATLASPACK_BENCH_RUNS", 3);
  let threads = env_usize("ATLASPACK_BENCH_THREADS", num_cpus::get());

  let project_root: PathBuf = std::env::temp_dir()
    .join("atlaspack-asset-graph-bench")
    .join(format!("m{modules}"));
  generate_project(&project_root, modules);

  let mut times = Vec::new();
  let mut expected = None;
  for run in 0..runs {
    let (elapsed, graph) = build_once(&project_root, threads);
    let print = fingerprint(&graph);
    println!(
      "run {run}: {:>8.1} ms  assets={} dependencies={} edges={} fingerprint={:016x}",
      elapsed.as_secs_f64() * 1000.0,
      print.1,
      print.2,
      print.3,
      print.0
    );
    if let Some(expected) = expected {
      assert_eq!(expected, print, "asset graph differs between runs");
    }
    expected = Some(print);
    times.push(elapsed.as_secs_f64() * 1000.0);
  }

  times.sort_by(|a, b| a.partial_cmp(b).unwrap());
  println!(
    "modules={modules} threads={threads} runs={runs} min={:.1} ms median={:.1} ms",
    times[0],
    times[times.len() / 2]
  );
}
