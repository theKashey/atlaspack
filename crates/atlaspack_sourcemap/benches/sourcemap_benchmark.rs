use std::hint::black_box;
use std::path::Path;

use atlaspack_sourcemap::{OriginalLocation, SourceMap};
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};

const ROOT: &str = "/app";
const ASSETS: usize = 2000;
const LINES_PER_ASSET: u32 = 40;
const MAPPINGS_PER_LINE: u32 = 8;
const NAME_POOL: u64 = 5000;

struct Rng(u64);

impl Rng {
  fn next(&mut self) -> u64 {
    self.0 ^= self.0 << 13;
    self.0 ^= self.0 >> 7;
    self.0 ^= self.0 << 17;
    self.0
  }
}

/// One transformed asset's map, shaped like a packager input: an absolute source path under
/// the project root, a few hundred mappings, names drawn from a shared pool, and its content.
fn asset_map(i: usize, rng: &mut Rng) -> SourceMap {
  let mut sm = SourceMap::new(Path::new(ROOT));
  let source = sm.add_source(&format!(
    "{ROOT}/node_modules/pkg{}/src/dir{}/file{i}.js",
    i % 50,
    i % 7
  ));
  sm.set_source_content(source as usize, &"x".repeat(8192))
    .unwrap();
  for line in 0..LINES_PER_ASSET {
    for m in 0..MAPPINGS_PER_LINE {
      let name = if rng.next().is_multiple_of(3) {
        Some(sm.add_name(&format!("name_{}", rng.next() % NAME_POOL)))
      } else {
        None
      };
      sm.add_mapping(
        line,
        m * 6,
        Some(OriginalLocation::new(line, m * 4, source, name)),
      );
    }
  }
  sm
}

fn asset_buffers() -> Vec<Vec<u8>> {
  let mut rng = Rng(0x9e3779b97f4a7c15);
  (0..ASSETS)
    .map(|i| asset_map(i, &mut rng).to_buffer_vec().unwrap())
    .collect()
}

/// The packager's concatenation: each asset map is read back from its buffer and appended.
fn concat(buffers: &[Vec<u8>], name_index: bool) -> SourceMap {
  let root = Path::new(ROOT);
  let mut bundle = SourceMap::new(root);
  bundle.set_name_index(name_index);
  for (i, buf) in buffers.iter().enumerate() {
    let mut asset = SourceMap::from_buffer(root, buf).unwrap();
    asset.set_name_index(name_index);
    bundle
      .add_sourcemap(&mut asset, (i as i64) * LINES_PER_ASSET as i64)
      .unwrap();
  }
  bundle
}

struct VlqInput {
  mappings: String,
  sources: Vec<String>,
  sources_content: Vec<String>,
  names: Vec<String>,
}

fn vlq_input(bundle: &mut SourceMap) -> VlqInput {
  let json: serde_json::Value = serde_json::from_str(&bundle.to_json(None).unwrap()).unwrap();
  let strings = |key: &str| -> Vec<String> {
    json[key]
      .as_array()
      .unwrap()
      .iter()
      .map(|v| v.as_str().unwrap().to_string())
      .collect()
  };
  VlqInput {
    mappings: json["mappings"].as_str().unwrap().to_string(),
    sources: strings("sources"),
    sources_content: strings("sourcesContent"),
    names: strings("names"),
  }
}

fn benchmarks(c: &mut Criterion) {
  let buffers = asset_buffers();
  let mut bundle = concat(&buffers, false);
  let input = vlq_input(&mut bundle);
  let bundle_buffer = bundle.to_buffer_vec().unwrap();
  let root = Path::new(ROOT);

  let mut group = c.benchmark_group("sourcemap");
  group.sample_size(10);

  for name_index in [false, true] {
    group.bench_function(
      format!("add_sourcemap_{ASSETS}_assets/name_index={name_index}"),
      |b| b.iter(|| black_box(concat(&buffers, name_index))),
    );
  }

  group.bench_function(format!("from_buffer_{ASSETS}_assets"), |b| {
    b.iter(|| {
      for buf in buffers.iter() {
        black_box(SourceMap::from_buffer(root, buf).unwrap());
      }
    })
  });

  for name_index in [false, true] {
    group.bench_function(format!("add_vlq_map/name_index={name_index}"), |b| {
      b.iter(|| {
        let mut sm = SourceMap::new(root);
        sm.set_name_index(name_index);
        sm.add_vlq_map(
          input.mappings.as_bytes(),
          input.sources.iter().map(String::as_str).collect(),
          input.sources_content.iter().map(String::as_str).collect(),
          input.names.iter().map(String::as_str).collect(),
          0,
          0,
        )
        .unwrap();
        black_box(sm)
      })
    });
  }

  // The optimizer's shape: a minified single-line map remapped through the bundle map.
  let mut minified = SourceMap::new(root);
  minified.set_name_index(true);
  let mut column = 0;
  for mapping in bundle.get_mappings().iter().step_by(2) {
    minified.add_mapping(
      0,
      column,
      Some(OriginalLocation::new(
        mapping.generated_line,
        mapping.generated_column,
        0,
        None,
      )),
    );
    column += 5;
  }
  minified.add_source("/app/bundle.js");
  group.bench_function("extends", |b| {
    b.iter_batched(
      || (minified.clone(), bundle.clone()),
      |(mut minified, mut bundle)| {
        minified.extends(&mut bundle).unwrap();
        black_box(minified)
      },
      BatchSize::LargeInput,
    )
  });

  group.bench_function("write_vlq", |b| {
    b.iter(|| {
      let mut out = Vec::new();
      bundle.write_vlq(&mut out).unwrap();
      black_box(out)
    })
  });

  group.bench_function("to_json", |b| {
    b.iter(|| black_box(bundle.to_json(None).unwrap()))
  });

  group.bench_function("serde_serialize", |b| {
    b.iter(|| black_box(serde_json::to_string(&bundle).unwrap()))
  });

  group.bench_function("to_buffer", |b| {
    b.iter(|| black_box(bundle.to_buffer_vec().unwrap()))
  });

  group.bench_function("from_buffer", |b| {
    b.iter_batched(
      || bundle_buffer.clone(),
      |buf| black_box(SourceMap::from_buffer(root, &buf).unwrap()),
      BatchSize::LargeInput,
    )
  });

  group.bench_function("add_empty_map", |b| {
    let content = "const a = 1;\n".repeat(20_000);
    b.iter(|| {
      let mut sm = SourceMap::new(root);
      sm.add_empty_map("/app/src/big.js", &content, 0).unwrap();
      black_box(sm)
    })
  });

  group.finish();
}

criterion_group!(benches, benchmarks);
criterion_main!(benches);
