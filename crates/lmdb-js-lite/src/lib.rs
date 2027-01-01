//! This crate implements a LMDB wrapper for Node.js using N-API.
//!
//! The wrapper is designed to be used from multi-threaded Node.js applications
//! that use transactions sparingly or not at all.
//!
//! A global mutex holds a map of reference counted open database handles.
//!
//! This is because, by contract, we can’t open the same database multiple times
//! on a single process, even though we can access it from multiple
//! threads/processes.
//!
//! When JavaScript opens a database, the handle is created and added to the
//! map.
//!
//! Each database handle consists of 2 parts, the native LMDB handle and a
//! message channel into a writer thread. These are the respectively:
//!
//! - [`DatabaseWriter`] - The native LMDB handle
//! - [`DatabaseWriterHandle`] - The message channel onto a writer thread
//!
//! Because we want to avoid blocking JavaScript threads waiting on write
//! compression and acquiring the write lock, all writes are sent to a single
//! writer thread. Values are copied on the calling thread and compressed in
//! parallel on a dedicated thread pool, while the writer thread applies writes
//! in the order they were sent. Writes that queue up on the writer thread while
//! no explicit write transaction is open are committed together in a single
//! transaction, and resolved only after that transaction commits.
//!
//! Reads will never lock, and it’s faster to de-compress on the main-thread
//! than the writer thread, since we avoid both message passing overhead,
//! waiting on other threads and creating JavaScript promises for the reads.
//!
//! We use a rust implementation of lz4, which is many times faster than the
//! native version - [`lz4_flex`].
//!
//! If `async_writes` is turned on, we turn off fsync / msync after commits ;
//! this means that the database will have lower durability guarantees, but
//! it should still be consistent in memory and within transactions.
#![deny(clippy::all)]

use parking_lot::Mutex;
use std::collections::HashMap;
use std::fmt::Debug;
use std::ops::DerefMut;
use std::path::Path;
use std::sync::LazyLock;
use std::sync::{Arc, Weak};

use anyhow::anyhow;
use napi::JsUnknown;
use napi::bindgen_prelude::Env;
use napi_derive::napi;
use tracing::Level;

pub use crate::writer::LMDBOptions;
pub mod writer;
use crate::writer::{
  CompressedEntry, CompressedValue, DatabaseWriterError, DatabaseWriterMessage,
  start_make_database_writer,
};
pub use crate::writer::{DatabaseWriter, DatabaseWriterHandle};

#[cfg(not(test))]
type Buffer = napi::bindgen_prelude::Buffer;
#[cfg(test)]
type Buffer = Vec<u8>;

fn napi_error(err: impl Debug) -> napi::Error {
  napi::Error::from_reason(format!("[napi] {err:?}"))
}

#[derive(Clone)]
pub struct DatabaseHandle {
  /// This is a handle into the writer thread
  writer_thread_handle: Arc<DatabaseWriterHandle>,
  /// This is a raw handle to the LMDB database
  ///
  /// ATTENTION: Leaking this handle may cause problems where the same database is opened twice.
  /// All access MUST go through the `Arc<DatabaseHandle>` construct, otherwise our clean-up routines will
  /// break.
  database: Arc<DatabaseWriter>,
}

impl DatabaseHandle {
  /// This should only be used if you need to share transaction state with
  /// JavaScript writers, as in, use the same transaction for multiple threads.
  pub fn writer_thread_handle(&self) -> &DatabaseWriterHandle {
    &self.writer_thread_handle
  }

  /// Get the raw database handle. Prefer using this for reads and writes on
  /// native.
  pub fn database(&self) -> &DatabaseWriter {
    &self.database
  }
}

impl Drop for DatabaseHandle {
  fn drop(&mut self) {
    let _ = self.writer_thread_handle.send(DatabaseWriterMessage::Stop);
    tracing::debug!("Dropping LMDB database handle");
  }
}

struct LMDBGlobalState {
  /// Grows unbounded. It will not be cleaned-up as that complicates things. Opening and closing
  /// many databases on the same process will cause this to grow.
  databases: HashMap<String, Weak<DatabaseHandle>>,
}

impl LMDBGlobalState {
  fn new() -> Self {
    Self {
      databases: HashMap::new(),
    }
  }

  fn get_database(
    &mut self,
    options: LMDBOptions,
  ) -> Result<Arc<DatabaseHandle>, DatabaseWriterError> {
    if let Some(database) = self
      .databases
      .get(&options.path)
      .and_then(|database| database.upgrade())
    {
      return Ok(database);
    }

    let (writer, database) = start_make_database_writer(&options)?;
    tracing::debug!(
      "Spawned new database writer thread {:?} for {}",
      writer.thread_id(),
      options.path
    );
    let handle = Arc::new(DatabaseHandle {
      writer_thread_handle: Arc::new(writer),
      database,
    });
    self.databases.insert(options.path, Arc::downgrade(&handle));
    Ok(handle)
  }
}

static STATE: LazyLock<Mutex<LMDBGlobalState>> =
  LazyLock::new(|| Mutex::new(LMDBGlobalState::new()));

#[napi]
pub fn init_tracing_subscriber() {
  let _ = tracing_subscriber::FmtSubscriber::builder()
    .with_max_level(Level::DEBUG)
    .try_init();
}

#[napi(object)]
pub struct Entry {
  pub key: String,
  pub value: Buffer,
}

pub fn get_database(options: LMDBOptions) -> anyhow::Result<Arc<DatabaseHandle>> {
  let mut state = STATE.lock();
  state
    .get_database(options)
    .map_err(|err| anyhow!("Failed to get database: {err}"))
}

#[napi]
pub struct LMDBJsLite {
  inner: Arc<DatabaseHandle>,
  read_transaction: Option<heed::RoTxn<'static>>,
}

#[napi]
impl LMDBJsLite {
  #[napi(constructor)]
  pub fn new(options: LMDBOptions) -> napi::Result<Self> {
    let database = get_database(options).map_err(napi_error)?;
    Ok(Self {
      inner: database,
      read_transaction: None,
    })
  }

  #[napi(ts_return_type = "Promise<Buffer | null | undefined>")]
  pub fn get(&self, env: Env, key: String) -> napi::Result<napi::JsObject> {
    let database_handle = &self.inner;
    let (deferred, promise) = env.create_deferred()?;

    database_handle
      .writer_thread_handle()
      .send(DatabaseWriterMessage::Get {
        key,
        resolve: Box::new(|value| match value {
          Ok(value) => deferred.resolve(move |_| Ok(value.map(Buffer::from))),
          Err(err) => deferred.reject(napi_error(err)),
        }),
      })
      .map_err(|err| napi_error(anyhow!("Failed to send {err}")))?;

    Ok(promise)
  }

  #[napi(ts_return_type = "boolean")]
  pub fn has_sync(&self, key: String) -> napi::Result<bool> {
    let database_handle = &self.inner;
    let database = &database_handle.database;
    let txn = self.read_txn()?;

    database.has(txn.deref(), &key).map_err(napi_error)
  }

  #[napi]
  pub fn keys_sync(&self, skip: i32, limit: i32) -> napi::Result<Vec<String>> {
    let database_handle = &self.inner;
    let database = &database_handle.database;
    let txn = self.read_txn()?;

    database
      .keys(txn.deref(), skip as usize, limit as usize)
      .map_err(napi_error)
  }

  #[napi(ts_return_type = "Buffer | null")]
  pub fn get_sync(&self, env: Env, key: String) -> napi::Result<JsUnknown> {
    let database_handle = &self.inner;
    let database = &database_handle.database;

    let txn = self.read_txn()?;
    let compressed = database.get_compressed(txn.deref(), &key);
    let Some(compressed) = compressed.map_err(|err| napi_error(anyhow!(err)))? else {
      return Ok(env.get_null()?.into_unknown());
    };

    let result = match decompress_entry(compressed, |size| env.create_buffer(size))? {
      // Empty files that exist in the db have no size. We must avoid calling
      // create_buffer with a size of 0 as it will panic
      DecompressedEntry::Empty => env.create_buffer_with_data(Vec::new())?,
      DecompressedEntry::Allocated(buffer) => buffer,
      DecompressedEntry::Truncated(value) => env.create_buffer_with_data(value)?,
    };
    Ok(result.into_unknown())
  }

  #[napi]
  pub fn get_many_sync(&self, keys: Vec<String>) -> napi::Result<Vec<Option<Buffer>>> {
    let database_handle = &self.inner;
    let database = &database_handle.database;

    let mut results = vec![];
    let txn = database
      .read_txn()
      .map_err(|err| napi_error(anyhow!(err)))?;

    for key in keys {
      let buffer = database
        .get(&txn, &key)
        .map_err(|err| napi_error(anyhow!(err)))?
        .map(Buffer::from);
      results.push(buffer);
    }

    Ok(results)
  }

  #[napi(ts_return_type = "Promise<void>")]
  pub fn put_many(&self, env: Env, entries: Vec<Entry>) -> napi::Result<napi::JsObject> {
    let database_handle = &self.inner;
    let (deferred, promise) = env.create_deferred()?;

    let message = DatabaseWriterMessage::PutMany {
      entries: entries
        .into_iter()
        .map(|entry| CompressedEntry {
          // Copied so that the stored value can't change if JavaScript mutates
          // the buffer after this call
          value: CompressedValue::compress(entry.value.to_vec()),
          key: entry.key,
        })
        .collect(),
      resolve: Box::new(|value| {
        deferred.resolve(|_| value.map_err(|err| napi_error(anyhow!("Failed to write {err}"))))
      }),
    };
    database_handle
      .writer_thread_handle()
      .send(message)
      .map_err(|err| napi_error(anyhow!("Failed to send {err}")))?;

    Ok(promise)
  }

  #[napi(ts_return_type = "Promise<void>")]
  pub fn put(&self, env: Env, key: String, data: Buffer) -> napi::Result<napi::JsObject> {
    let database_handle = &self.inner;
    // This costs us 70% over the round-trip time after arg. conversion
    let (deferred, promise) = env.create_deferred()?;

    let message = DatabaseWriterMessage::Put {
      key,
      value: CompressedValue::compress(data.to_vec()),
      resolve: Box::new(|value| match value {
        Ok(value) => deferred.resolve(move |_| Ok(value)),
        Err(err) => deferred.reject(napi_error(anyhow!("Failed to write {err}"))),
      }),
    };
    database_handle
      .writer_thread_handle()
      .send(message)
      .map_err(|err| napi_error(anyhow!("Failed to send {err}")))?;

    Ok(promise)
  }

  #[napi]
  pub fn put_no_confirm(&self, key: String, data: Buffer) -> napi::Result<()> {
    let database_handle = &self.inner;

    let message = DatabaseWriterMessage::Put {
      key,
      value: CompressedValue::compress(data.to_vec()),
      resolve: Box::new(|_| {}),
    };
    database_handle
      .writer_thread_handle()
      .send(message)
      .map_err(|err| napi_error(anyhow!("Failed to send {err}")))?;

    Ok(())
  }

  #[napi(ts_return_type = "Promise<void>")]
  pub fn delete(&self, env: Env, key: String) -> napi::Result<napi::JsObject> {
    let database_handle = &self.inner;
    let (deferred, promise) = env.create_deferred()?;

    let message = DatabaseWriterMessage::Delete {
      key,
      resolve: Box::new(|value| match value {
        Ok(_) => deferred.resolve(|_| Ok(())),
        Err(err) => deferred.reject(napi_error(anyhow!("Failed to delete {err}"))),
      }),
    };
    database_handle
      .writer_thread_handle()
      .send(message)
      .map_err(|err| napi_error(anyhow!("Failed to send {err}")))?;

    Ok(promise)
  }

  #[napi]
  pub fn start_read_transaction(&mut self) -> napi::Result<()> {
    if self.read_transaction.is_some() {
      return Ok(());
    }
    let database_handle = &self.inner;
    let txn = database_handle
      .database
      .static_read_txn()
      .map_err(|err| napi_error(anyhow!(err)))?;
    self.read_transaction = Some(txn);
    Ok(())
  }

  #[napi]
  pub fn commit_read_transaction(&mut self) -> napi::Result<()> {
    if let Some(txn) = self.read_transaction.take() {
      txn.commit().map_err(|err| napi_error(anyhow!(err)))?;
      Ok(())
    } else {
      Ok(())
    }
  }

  #[napi(ts_return_type = "Promise<void>")]
  pub fn start_write_transaction(&self, env: Env) -> napi::Result<napi::JsObject> {
    let database_handle = &self.inner;
    let (deferred, promise) = env.create_deferred()?;

    let message = DatabaseWriterMessage::StartTransaction {
      resolve: Box::new(|value| {
        deferred.resolve(|_| {
          value.map_err(|err| napi_error(anyhow!("Failed to start write transaction {err}")))
        })
      }),
    };
    database_handle
      .writer_thread_handle()
      .send(message)
      .map_err(|err| napi_error(anyhow!("Failed to send {err}")))?;

    Ok(promise)
  }

  #[napi(ts_return_type = "Promise<void>")]
  pub fn commit_write_transaction(&self, env: Env) -> napi::Result<napi::JsObject> {
    let database_handle = &self.inner;
    let (deferred, promise) = env.create_deferred()?;

    let message = DatabaseWriterMessage::CommitTransaction {
      resolve: Box::new(|_| deferred.resolve(|_| Ok(()))),
    };
    database_handle
      .writer_thread_handle()
      .send(message)
      .map_err(|err| napi_error(anyhow!("Failed to send {err}")))?;

    Ok(promise)
  }

  /// Compact the database to the target path
  #[napi]
  pub fn compact(&self, target_path: String) -> napi::Result<()> {
    let database_handle = &self.inner;
    database_handle
      .database()
      .compact(Path::new(&target_path))
      .map_err(|err| {
        napi::Error::from_reason(format!(
          "[napi] Failed to compact database at {target_path}: {err:?}"
        ))
      })?;
    Ok(())
  }

  pub fn get_database(&self) -> &Arc<DatabaseHandle> {
    &self.inner
  }
}

#[derive(Debug, PartialEq)]
enum DecompressedEntry<B> {
  Empty,
  Allocated(B),
  /// The entry decompressed to fewer bytes than its recorded size.
  /// `DatabaseWriter::get` returns the decompressed bytes in that case, so this
  /// does too.
  Truncated(Vec<u8>),
}

/// Decompress a stored entry directly into a buffer from `allocate`, which is
/// called with the entry's recorded uncompressed size unless it is empty.
fn decompress_entry<B: DerefMut<Target = [u8]>>(
  compressed: &[u8],
  allocate: impl FnOnce(usize) -> napi::Result<B>,
) -> napi::Result<DecompressedEntry<B>> {
  let decompress_error = |err| napi_error(anyhow!(DatabaseWriterError::from(err)));
  let (size, block) = lz4_flex::block::uncompressed_size(compressed).map_err(decompress_error)?;
  if size == 0 {
    lz4_flex::block::decompress_into(block, &mut []).map_err(decompress_error)?;
    return Ok(DecompressedEntry::Empty);
  }

  let mut buffer = allocate(size)?;
  let written = lz4_flex::block::decompress_into(block, &mut buffer).map_err(decompress_error)?;
  if written != size {
    return Ok(DecompressedEntry::Truncated(buffer[..written].to_vec()));
  }
  Ok(DecompressedEntry::Allocated(buffer))
}

impl LMDBJsLite {
  /// On the main thread, we either start a new read transaction on each read, or use the currently
  /// active read transaction.
  fn read_txn<'a, 'b>(&'b self) -> napi::Result<writer::Transaction<'a, 'b>> {
    if let Some(txn) = &self.read_transaction {
      Ok(writer::Transaction::Borrowed(txn))
    } else {
      let database = &self.inner;
      Ok(writer::Transaction::Owned(
        database.database.read_txn().map_err(napi_error)?,
      ))
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::writer::compress;
  use pretty_assertions::assert_eq;
  use std::env::temp_dir;
  use std::sync::mpsc::channel;

  fn with_recorded_size(compressed: &[u8], size: u32) -> Vec<u8> {
    let mut entry = compressed.to_vec();
    entry[..4].copy_from_slice(&size.to_le_bytes());
    entry
  }

  #[test]
  fn decompress_entry_decompresses_into_allocated_buffer() {
    let value: Vec<u8> = (0..10_000u32).map(|i| (i % 7) as u8).collect();
    let compressed = compress(&value);

    let mut allocated_size = None;
    let result = decompress_entry(&compressed, |size| {
      allocated_size = Some(size);
      Ok(vec![0; size])
    })
    .unwrap();

    assert_eq!(
      (result, allocated_size),
      (DecompressedEntry::Allocated(value), Some(10_000))
    );
  }

  #[test]
  fn decompress_entry_does_not_allocate_for_empty_values() {
    let result = decompress_entry(&compress(&[]), |_| -> napi::Result<Vec<u8>> {
      panic!("should not allocate")
    })
    .unwrap();

    assert_eq!(result, DecompressedEntry::Empty);
  }

  #[test]
  fn decompress_entry_truncates_when_recorded_size_is_larger() {
    let value = vec![1, 2, 3, 3, 3, 3, 3, 3, 4];
    let entry = with_recorded_size(&compress(&value), value.len() as u32 + 10);

    let result = decompress_entry(&entry, |size| Ok(vec![0; size])).unwrap();

    assert_eq!(result, DecompressedEntry::Truncated(value.clone()));
    assert_eq!(
      lz4_flex::block::decompress_size_prepended(&entry).unwrap(),
      value
    );
  }

  #[test]
  fn decompress_entry_fails_when_recorded_size_is_smaller() {
    let value = vec![1, 2, 3, 3, 3, 3, 3, 3, 4];
    let entry = with_recorded_size(&compress(&value), value.len() as u32 - 1);

    assert!(decompress_entry(&entry, |size| Ok(vec![0; size])).is_err());
    assert!(lz4_flex::block::decompress_size_prepended(&entry).is_err());
  }

  #[test]
  fn create_database() {
    let db_path = temp_dir()
      .join("lmdb-js-lite")
      .join("create_database")
      .join("lmdb-cache-tests.db");
    let _ = std::fs::remove_dir_all(&db_path);
    let options = LMDBOptions {
      path: db_path.to_str().unwrap().to_string(),
      async_writes: false,
      map_size: None,
    };
    let lmdb = LMDBJsLite::new(options).unwrap();
    drop(lmdb);
  }

  #[test]
  fn consistency_test() {
    let db_path = temp_dir()
      .join("lmdb-js-lite")
      .join("consistency_test")
      .join("lmdb-cache-tests.db");
    let _ = std::fs::remove_dir_all(&db_path);
    let options = LMDBOptions {
      path: db_path.to_str().unwrap().to_string(),
      async_writes: false,
      map_size: None,
    };
    let (write, read) = start_make_database_writer(&options).unwrap();

    let (tx, rx) = channel();
    write
      .send(DatabaseWriterMessage::StartTransaction {
        resolve: Box::new(|_| {}),
      })
      .unwrap();
    write
      .send(DatabaseWriterMessage::Put {
        key: String::from("key"),
        value: CompressedValue::compress(vec![1, 2, 3, 4]),
        resolve: Box::new(|_| {}),
      })
      .unwrap();
    // If we don't commit the reader will not see the writes.
    write
      .send(DatabaseWriterMessage::CommitTransaction {
        resolve: Box::new(move |_| {
          tx.send(()).unwrap();
        }),
      })
      .unwrap();
    rx.recv().unwrap();

    let read_txn = read.read_txn().unwrap();
    let value = read.get(&read_txn, "key").unwrap().unwrap();
    read_txn.commit().unwrap();
    assert_eq!(value, [1, 2, 3, 4]);
  }
}
