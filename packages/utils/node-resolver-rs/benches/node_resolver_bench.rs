//! Resolver benchmarks.
//!
//! The single-resolution benchmarks use the small `node-resolver-core` test fixture. The batch
//! benchmarks generate a larger synthetic project (root aliases including globs, a browser map,
//! tsconfig `paths`, `exports` maps, scoped packages and nested `node_modules`) and resolve every
//! import in it:
//!
//! - `cold sequential`: a fresh cache per iteration, resolved on one thread
//! - `cold parallel`: a fresh cache per iteration, resolved with rayon (closest to a cold build)
//! - `warm sequential`: a cache shared across iterations
//! - `cold sequential - no IO`: a fresh cache over a preloaded in-memory file system
//!
//! Set `ATLASPACK_RESOLVER_BENCH_DUMP=<file>` to write every batch result together with its sorted
//! invalidations to a file, which can be diffed to check that a change does not alter behaviour.
use std::collections::HashMap;
use std::fmt::Write as _;
use std::hint::black_box;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use parking_lot::RwLock;
use rayon::prelude::*;

use atlaspack_filesystem::FileSystem;
use atlaspack_filesystem::os_file_system::OsFileSystem;
use atlaspack_resolver::{
  Cache, CacheCow, FileCreateInvalidation, Invalidations, Resolver, SpecifierType,
};

#[derive(Clone)]
enum FileEntry {
  Directory,
  File(String),
}

struct PreloadingFileSystem {
  files: RwLock<HashMap<PathBuf, FileEntry>>,
}

impl Clone for PreloadingFileSystem {
  fn clone(&self) -> Self {
    let files = self.files.read();
    Self {
      files: RwLock::new(files.clone()),
    }
  }
}

impl PreloadingFileSystem {
  fn load(root: &Path) -> Self {
    let mut files = HashMap::new();
    fn load_directory(files: &mut HashMap<PathBuf, FileEntry>, dir: &Path) {
      files.insert(dir.to_path_buf(), FileEntry::Directory);
      let entries = std::fs::read_dir(dir).unwrap();
      for entry in entries {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_file() {
          let string = std::fs::read_to_string(&path).unwrap();
          files.insert(path, FileEntry::File(string));
        } else {
          load_directory(files, &path)
        }
      }
    }
    load_directory(&mut files, root);

    let files = RwLock::new(files);
    Self { files }
  }
}

impl std::fmt::Debug for PreloadingFileSystem {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(f, "PreloadingFileSystem")
  }
}

impl FileSystem for PreloadingFileSystem {
  fn cwd(&self) -> std::io::Result<PathBuf> {
    todo!()
  }

  fn canonicalize_base(&self, path: &Path) -> std::io::Result<PathBuf> {
    let cwd = Path::new("/");
    let mut result = if path.is_absolute() {
      vec![]
    } else {
      cwd.components().collect()
    };

    let components = path.components();
    for component in components {
      match component {
        Component::Prefix(prefix) => {
          result = vec![Component::Prefix(prefix)];
        }
        Component::RootDir => {
          result.push(Component::RootDir);
        }
        Component::CurDir => {}
        Component::ParentDir => {
          result.pop();
        }
        Component::Normal(path) => {
          result.push(Component::Normal(path));
        }
      }
    }

    Ok(PathBuf::from_iter(result))
  }

  fn create_directory(&self, path: &Path) -> std::io::Result<()> {
    self
      .files
      .write()
      .insert(path.to_path_buf(), FileEntry::Directory);
    Ok(())
  }

  fn read(&self, _path: &Path) -> std::io::Result<Vec<u8>> {
    todo!()
  }

  fn read_dir(&self, _path: &Path) -> std::io::Result<std::fs::ReadDir> {
    todo!("PreloadingFileSystem::read_dir")
  }

  fn read_to_string(&self, path: &Path) -> std::io::Result<String> {
    let files = self.files.read();
    match files.get(path) {
      Some(FileEntry::File(contents)) => Ok(contents.to_string()),
      _ => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
    }
  }

  fn is_file(&self, path: &Path) -> bool {
    let files = self.files.read();
    let file = files.get(path);
    matches!(file, Some(FileEntry::File(_)))
  }

  fn is_dir(&self, path: &Path) -> bool {
    let files = self.files.read();
    let file = files.get(path);
    matches!(file, Some(FileEntry::Directory))
  }
}

fn root() -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR"))
    .parent()
    .unwrap()
    .join("node-resolver-core/test/fixture")
}

const FEATURES: usize = 16;
const COMPONENTS: usize = 24;
const SCOPED_PACKAGES: usize = 12;

struct Request {
  specifier: String,
  from: PathBuf,
  specifier_type: SpecifierType,
}

fn write(path: &Path, contents: &str) {
  std::fs::create_dir_all(path.parent().unwrap()).unwrap();
  std::fs::write(path, contents).unwrap();
}

fn write_json(path: &Path, value: serde_json::Value) {
  write(path, &serde_json::to_string_pretty(&value).unwrap());
}

/// Generates a deterministic project under the system temp directory and returns its root and
/// the list of imports to resolve.
fn generate_fixture() -> (PathBuf, Vec<Request>) {
  let root = std::env::temp_dir().join("atlaspack-resolver-bench-fixture");
  let _ = std::fs::remove_dir_all(&root);

  let mut alias = serde_json::Map::new();
  alias.insert("react".into(), "preact/compat".into());
  alias.insert("react-dom".into(), "preact/compat".into());
  alias.insert("@app/*".into(), "./src/shared/$1".into());
  alias.insert("./src/legacy/*".into(), "./src/shared/$1".into());
  alias.insert("old-utils".into(), "./src/shared/util0.ts".into());
  alias.insert("process".into(), false.into());
  for i in 0..24 {
    alias.insert(
      format!("@internal/lib{i}/*"),
      format!("./src/lib/lib{i}/$1").into(),
    );
    alias.insert(
      format!("legacy-pkg-{i}"),
      format!("@scope/pkg{}", i % SCOPED_PACKAGES).into(),
    );
  }
  write_json(
    &root.join("package.json"),
    serde_json::json!({
      "name": "bench-app",
      "version": "1.0.0",
      "alias": alias,
      "browser": { "./src/shared/node-only.ts": "./src/shared/browser-only.ts" },
    }),
  );
  write_json(
    &root.join("tsconfig.json"),
    serde_json::json!({
      "compilerOptions": { "baseUrl": ".", "paths": { "@lib/*": ["src/lib/*"] } }
    }),
  );

  for i in 0..8 {
    write(&root.join(format!("src/shared/util{i}.ts")), "");
  }
  write(&root.join("src/shared/node-only.ts"), "");
  write(&root.join("src/shared/browser-only.ts"), "");
  for i in 0..24 {
    write(&root.join(format!("src/lib/lib{i}/index.ts")), "");
    write(&root.join(format!("src/lib/lib{i}/helpers.tsx")), "");
  }

  // node_modules
  let nm = root.join("node_modules");
  write_json(
    &nm.join("preact/package.json"),
    serde_json::json!({
      "name": "preact",
      "version": "10.0.0",
      "main": "dist/preact.js",
      "module": "dist/preact.mjs",
      "exports": {
        ".": { "import": "./dist/preact.mjs", "require": "./dist/preact.js" },
        "./compat": { "import": "./compat/dist/compat.mjs", "require": "./compat/dist/compat.js" },
        "./hooks": { "import": "./hooks/dist/hooks.mjs", "require": "./hooks/dist/hooks.js" },
        "./package.json": "./package.json"
      }
    }),
  );
  for f in [
    "dist/preact.js",
    "dist/preact.mjs",
    "compat/dist/compat.js",
    "compat/dist/compat.mjs",
    "hooks/dist/hooks.js",
    "hooks/dist/hooks.mjs",
  ] {
    write(&nm.join("preact").join(f), "");
  }
  write_json(
    &nm.join("lodash/package.json"),
    serde_json::json!({ "name": "lodash", "version": "4.17.21", "main": "lodash.js" }),
  );
  write(&nm.join("lodash/lodash.js"), "");
  for f in ["get", "set", "merge", "debounce", "_baseGet", "_toKey"] {
    write(&nm.join(format!("lodash/{f}.js")), "");
  }
  write_json(
    &nm.join("pkg-exports/package.json"),
    serde_json::json!({
      "name": "pkg-exports",
      "exports": { ".": "./lib/index.js", "./*": "./lib/*.js", "./internal/*": null }
    }),
  );
  write(&nm.join("pkg-exports/lib/index.js"), "");
  for i in 0..8 {
    write(&nm.join(format!("pkg-exports/lib/sub{i}.js")), "");
  }
  for i in 0..SCOPED_PACKAGES {
    let dir = nm.join(format!("@scope/pkg{i}"));
    write_json(
      &dir.join("package.json"),
      serde_json::json!({
        "name": format!("@scope/pkg{i}"),
        "version": "1.0.0",
        "main": "./dist/index.js",
        "module": "./dist/index.esm.js",
        "browser": { "./dist/node.js": "./dist/browser.js" },
        "sideEffects": false
      }),
    );
    for f in [
      "dist/index.js",
      "dist/index.esm.js",
      "dist/node.js",
      "dist/browser.js",
    ] {
      write(&dir.join(f), "");
    }
    // Nested dependency with a different version than the hoisted one.
    let nested = dir.join("node_modules/tslib");
    write_json(
      &nested.join("package.json"),
      serde_json::json!({ "name": "tslib", "version": format!("1.{i}.0"), "main": "tslib.js" }),
    );
    write(&nested.join("tslib.js"), "");
  }
  write_json(
    &nm.join("tslib/package.json"),
    serde_json::json!({ "name": "tslib", "version": "2.0.0", "main": "tslib.js", "module": "tslib.es6.js" }),
  );
  write(&nm.join("tslib/tslib.js"), "");
  write(&nm.join("tslib/tslib.es6.js"), "");
  // A deep dependency chain: a -> b -> c, each nested under the previous one.
  let a = nm.join("chain-a");
  let b = a.join("node_modules/chain-b");
  let c = b.join("node_modules/chain-c");
  for (dir, name) in [(&a, "chain-a"), (&b, "chain-b"), (&c, "chain-c")] {
    write_json(
      &dir.join("package.json"),
      serde_json::json!({ "name": name, "main": "lib/index" }),
    );
    write(&dir.join("lib/index.js"), "");
    write(&dir.join("lib/util.js"), "");
  }

  let mut requests = Vec::new();
  let mut add = |specifier: &str, from: &Path, specifier_type: SpecifierType| {
    requests.push(Request {
      specifier: specifier.to_string(),
      from: from.to_path_buf(),
      specifier_type,
    });
  };

  for f in 0..FEATURES {
    for c in 0..COMPONENTS {
      let ext = if c % 3 == 0 { "ts" } else { "tsx" };
      let file = root.join(format!("src/feature{f}/components/c{c}.{ext}"));
      write(&file, "");
      let esm = SpecifierType::Esm;
      if c > 0 {
        add(&format!("./c{}", c - 1), &file, esm);
      }
      add(&format!("../../shared/util{}", c % 8), &file, esm);
      add("react", &file, esm);
      add("preact/hooks", &file, esm);
      add(
        &format!("lodash/{}", ["get", "set", "merge", "debounce"][c % 4]),
        &file,
        esm,
      );
      add(
        &format!("@scope/pkg{}", (f + c) % SCOPED_PACKAGES),
        &file,
        esm,
      );
      add(&format!("@app/util{}", (f * c) % 8), &file, esm);
      add(&format!("pkg-exports/sub{}", c % 8), &file, esm);
      add(&format!("@lib/lib{}", c % 24), &file, esm);
      add(
        &format!("@internal/lib{}/helpers", (f + c) % 24),
        &file,
        esm,
      );
      add(&format!("legacy-pkg-{}", c % 24), &file, esm);
      add("tslib", &file, esm);
      add("../../shared/node-only", &file, esm);
      add("./does-not-exist", &file, esm);
    }
  }

  for f in 0..FEATURES {
    let file = root.join(format!("src/feature{f}/index.js"));
    write(&file, "");
    add("./components/c0", &file, SpecifierType::Cjs);
    add("chain-a", &file, SpecifierType::Cjs);
    add("lodash", &file, SpecifierType::Cjs);
    add("old-utils", &file, SpecifierType::Cjs);
  }

  let compat = nm.join("preact/compat/dist/compat.mjs");
  add("preact", &compat, SpecifierType::Esm);
  add("preact/hooks", &compat, SpecifierType::Esm);
  let get = nm.join("lodash/get.js");
  add("./_baseGet", &get, SpecifierType::Cjs);
  add("./_toKey.js", &get, SpecifierType::Cjs);
  for i in 0..SCOPED_PACKAGES {
    let from = nm.join(format!("@scope/pkg{i}/dist/index.esm.js"));
    add("tslib", &from, SpecifierType::Esm);
    add("./node", &from, SpecifierType::Esm);
    add("lodash/get", &from, SpecifierType::Esm);
  }
  add("chain-b", &a.join("lib/index.js"), SpecifierType::Cjs);
  add("chain-c", &b.join("lib/index.js"), SpecifierType::Cjs);
  add("./util", &c.join("lib/index.js"), SpecifierType::Cjs);
  add("lodash", &c.join("lib/util.js"), SpecifierType::Cjs);

  (root, requests)
}

fn make_resolver(root: &Path, fs: atlaspack_filesystem::FileSystemRef) -> Resolver<'static> {
  Resolver::atlaspack(root.to_path_buf().into(), CacheCow::Owned(Cache::new(fs)))
}

fn resolve_batch(resolver: &Resolver, requests: &[Request]) -> usize {
  requests
    .iter()
    .filter(|r| {
      resolver
        .resolve(&r.specifier, &r.from, r.specifier_type)
        .result
        .is_ok()
    })
    .count()
}

fn resolve_batch_parallel(resolver: &Resolver, requests: &[Request]) -> usize {
  requests
    .par_iter()
    .filter(|r| {
      resolver
        .resolve(&r.specifier, &r.from, r.specifier_type)
        .result
        .is_ok()
    })
    .count()
}

fn describe_invalidations(root: &Path, invalidations: &Invalidations) -> Vec<String> {
  let strip = |p: &Path| p.strip_prefix(root).unwrap_or(p).display().to_string();
  let mut lines: Vec<String> = invalidations
    .invalidate_on_file_change
    .read()
    .iter()
    .map(|p| format!("change {}", strip(p)))
    .collect();
  lines.extend(
    invalidations
      .invalidate_on_file_create
      .read()
      .iter()
      .map(|i| match i {
        FileCreateInvalidation::Path(p) => format!("create {}", strip(p)),
        FileCreateInvalidation::FileName { file_name, above } => {
          format!("create {file_name} above {}", strip(above))
        }
        FileCreateInvalidation::Glob(glob) => format!("create glob {glob}"),
      }),
  );
  lines.sort();
  lines
}

fn dump_batch(path: &Path, root: &Path, requests: &[Request]) {
  let resolver = make_resolver(root, Arc::new(OsFileSystem));
  let mut out = String::new();
  for r in requests {
    let res = resolver.resolve(&r.specifier, &r.from, r.specifier_type);
    let from = r.from.strip_prefix(root).unwrap().display();
    let result = format!("{:?}", res.result).replace(&root.display().to_string(), "<root>");
    writeln!(out, "{} from {from} ({:?})", r.specifier, r.specifier_type).unwrap();
    writeln!(out, "  => {result}").unwrap();
    for line in describe_invalidations(root, &res.invalidations) {
      writeln!(out, "  {line}").unwrap();
    }
  }
  std::fs::write(path, out).unwrap();
}

fn single_resolution_benchmarks(c: &mut Criterion) {
  let make_resolver = || {
    Resolver::atlaspack(
      root().into(),
      CacheCow::Owned(Cache::new(Arc::new(OsFileSystem))),
    )
  };
  c.bench_function(
    "FileSystem - check for non existent file using stat (exists)",
    |b| {
      let target = root().join("do-not-exist");
      b.iter(|| black_box(target.exists()));
    },
  );

  c.bench_function(
    "FileSystem - check for non existent file open (read_to_string)",
    |b| {
      let target = root().join("do-not-exist");
      b.iter(|| black_box(std::fs::read_to_string(&target).is_err()));
    },
  );

  c.bench_function("Run resolver simple OsFileSystem", |b| {
    b.iter_with_setup(&make_resolver, |resolver| {
      let result = resolver
        .resolve("./bar.js", &root().join("foo.js"), SpecifierType::Esm)
        .result
        .unwrap();
      black_box(result)
    });
  });

  c.bench_function("Run resolver modules OsFileSystem", |b| {
    b.iter_with_setup(&make_resolver, |resolver| {
      let result = resolver
        .resolve("@scope/pkg", &root().join("foo.js"), SpecifierType::Cjs)
        .result
        .unwrap();
      black_box(result)
    });
  });

  let preloading_fs = PreloadingFileSystem::load(&root());
  let make_resolver = || {
    Resolver::atlaspack(
      root().into(),
      CacheCow::Owned(Cache::new(Arc::new(preloading_fs.clone()))),
    )
  };

  c.bench_function("Run resolver simple - PreloadingFileSystem - No IO", |b| {
    b.iter_with_setup(&make_resolver, |resolver| {
      let result = resolver
        .resolve("./bar.js", &root().join("foo.js"), SpecifierType::Esm)
        .result
        .unwrap();
      black_box(result)
    });
  });

  c.bench_function("Run resolver modules - PreloadingFileSystem - No IO", |b| {
    b.iter_with_setup(&make_resolver, |resolver| {
      let result = resolver
        .resolve("@scope/pkg", &root().join("foo.js"), SpecifierType::Cjs)
        .result
        .unwrap();
      black_box(result)
    });
  });
}

fn batch_benchmarks(c: &mut Criterion) {
  let (fixture, requests) = generate_fixture();
  if let Some(path) = std::env::var_os("ATLASPACK_RESOLVER_BENCH_DUMP") {
    dump_batch(Path::new(&path), &fixture, &requests);
  }

  let ok = resolve_batch(&make_resolver(&fixture, Arc::new(OsFileSystem)), &requests);
  eprintln!(
    "resolver batch: {} requests, {} resolved",
    requests.len(),
    ok
  );

  let mut group = c.benchmark_group("resolver batch");
  group.sample_size(20);

  group.bench_function("cold sequential", |b| {
    b.iter_with_setup(
      || make_resolver(&fixture, Arc::new(OsFileSystem)),
      |resolver| black_box(resolve_batch(&resolver, &requests)),
    );
  });

  group.bench_function("cold parallel", |b| {
    b.iter_with_setup(
      || make_resolver(&fixture, Arc::new(OsFileSystem)),
      |resolver| black_box(resolve_batch_parallel(&resolver, &requests)),
    );
  });

  let warm = make_resolver(&fixture, Arc::new(OsFileSystem));
  resolve_batch(&warm, &requests);
  group.bench_function("warm sequential", |b| {
    b.iter(|| black_box(resolve_batch(&warm, &requests)));
  });

  let preloading_fs = PreloadingFileSystem::load(&fixture);
  group.bench_function("cold sequential - no IO", |b| {
    b.iter_with_setup(
      || make_resolver(&fixture, Arc::new(preloading_fs.clone())),
      |resolver| black_box(resolve_batch(&resolver, &requests)),
    );
  });

  group.finish();
}

criterion_group!(benches, single_resolution_benchmarks, batch_benchmarks);
criterion_main!(benches);
