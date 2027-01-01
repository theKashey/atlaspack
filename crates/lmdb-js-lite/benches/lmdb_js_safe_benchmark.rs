//! Put-heavy benchmark shaped like a cold build: several producer threads (the
//! JS worker farm) concurrently send `put`s of 10KB-1MB values through the
//! shared writer thread, then wait for every confirmation.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use lmdb_js_lite::writer::{
  CompressedValue, DatabaseWriterHandle, DatabaseWriterMessage, LMDBOptions,
  start_make_database_writer,
};

const PRODUCERS: usize = 8;

/// Text-like, compressible payload resembling transformed JavaScript.
fn make_value(rng: &mut StdRng, size: usize) -> Vec<u8> {
  const WORDS: &[&str] = &[
    "function",
    "return",
    "const",
    "import",
    "export",
    "default",
    "require",
    "module",
    "exports",
    "undefined",
    "this",
    "props",
    "state",
    "=>",
    "{",
    "}",
    "(",
    ")",
    ";",
    "\n",
  ];
  let mut out = Vec::with_capacity(size + 32);
  while out.len() < size {
    if rng.gen_bool(0.2) {
      let n: u64 = rng.r#gen();
      out.extend_from_slice(format!("_{n:x}").as_bytes());
    } else {
      out.extend_from_slice(WORDS[rng.gen_range(0..WORDS.len())].as_bytes());
    }
    out.push(b' ');
  }
  out.truncate(size);
  out
}

/// ~1000 entries, ~45MB total: mostly 10-50KB, some 100-200KB, a few 1MB.
fn make_workload(count: usize) -> Vec<Vec<u8>> {
  let mut rng = StdRng::seed_from_u64(42);
  (0..count)
    .map(|i| {
      let size = match i % 20 {
        0 => 1024 * 1024,
        1..=4 => rng.gen_range(100 * 1024..200 * 1024),
        _ => rng.gen_range(10 * 1024..50 * 1024),
      };
      make_value(&mut rng, size)
    })
    .collect()
}

/// Every load runs against a fresh, empty database, like a cold build.
fn open_empty(name: &str, async_writes: bool) -> DatabaseWriterHandle {
  let path = PathBuf::from("benchmark-databases").join(name);
  let _ = std::fs::remove_dir_all(&path);
  std::fs::create_dir_all(&path).unwrap();
  let (handle, _) = start_make_database_writer(&LMDBOptions {
    path: path.to_str().unwrap().to_string(),
    async_writes,
    map_size: Some((1024 * 1024 * 1024) as f64),
  })
  .unwrap();
  handle
}

/// Mirrors `LMDBJsLite::put` for a JS Buffer borrowed as `value`.
fn send_put(
  handle: &DatabaseWriterHandle,
  key: String,
  value: &[u8],
  resolve: Box<dyn FnOnce(Result<(), lmdb_js_lite::writer::DatabaseWriterError>) + Send>,
) {
  handle
    .send(DatabaseWriterMessage::Put {
      key,
      value: CompressedValue::compress(value.to_vec()),
      resolve,
    })
    .unwrap();
}

fn run_load(handle: &Arc<DatabaseWriterHandle>, values: &Arc<Vec<Vec<u8>>>) {
  let pending = Arc::new(AtomicUsize::new(values.len()));
  let (done_tx, done_rx) = crossbeam::channel::bounded::<()>(1);

  std::thread::scope(|scope| {
    for producer in 0..PRODUCERS {
      let handle = handle.clone();
      let values = values.clone();
      let pending = pending.clone();
      let done_tx = done_tx.clone();
      scope.spawn(move || {
        for (i, value) in values.iter().enumerate().skip(producer).step_by(PRODUCERS) {
          let pending = pending.clone();
          let done_tx = done_tx.clone();
          send_put(
            &handle,
            format!("asset:{i}"),
            value,
            Box::new(move |result| {
              result.unwrap();
              if pending.fetch_sub(1, Ordering::AcqRel) == 1 {
                let _ = done_tx.send(());
              }
            }),
          );
        }
      });
    }
  });

  done_rx.recv().unwrap();
}

fn criterion_benchmark(c: &mut Criterion) {
  let values = Arc::new(make_workload(1000));
  let total_bytes: usize = values.iter().map(Vec::len).sum();

  let mut group = c.benchmark_group("cold_build_puts");
  group.sample_size(10);
  group.measurement_time(Duration::from_secs(20));
  group.throughput(Throughput::Bytes(total_bytes as u64));

  for async_writes in [true, false] {
    let name = if async_writes {
      "async_writes"
    } else {
      "sync_writes"
    };
    group.bench_function(BenchmarkId::new("put_8_producers", name), |b| {
      b.iter_custom(|iters| {
        let mut elapsed = Duration::ZERO;
        for _ in 0..iters {
          let handle = Arc::new(open_empty(name, async_writes));
          let start = Instant::now();
          run_load(&handle, &values);
          elapsed += start.elapsed();
        }
        elapsed
      })
    });
  }

  group.finish();
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);
