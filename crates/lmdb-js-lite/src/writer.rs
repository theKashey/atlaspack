use std::fs::{create_dir_all, remove_dir_all};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::thread::JoinHandle;

use crossbeam::channel::{Receiver, Sender};
use heed::EnvOpenOptions;
use heed::types::{Bytes, Str};
use heed::{Env, RoTxn, RwTxn};
use heed::{EnvFlags, MdbError};
use napi_derive::napi;

type Result<R> = std::result::Result<R, DatabaseWriterError>;

#[derive(thiserror::Error, Debug)]
pub enum DatabaseWriterError {
  #[error("heed error: {0}")]
  Heed(#[from] heed::Error),
  #[error("IO error: {0}")]
  IO(#[from] std::io::Error),
  #[error("Failed to decompress entry {0}")]
  Decompress(#[from] lz4_flex::block::DecompressError),
  #[error("Failed to compress entry {0}")]
  Compress(#[from] lz4_flex::block::CompressError),
  #[error("Failed to compress entry, the compression task did not complete")]
  CompressionTaskFailed,
}

#[derive(Clone, Debug, PartialOrd, PartialEq)]
#[napi(object)]
pub struct LMDBOptions {
  /// The database directory path
  pub path: String,
  /// If enabled, the database writer will set the following flags:
  ///
  /// * MAP_ASYNC - "use asynchronous msync when MDB_WRITEMAP is used"
  /// * NO_SYNC - "don't fsync after commit"
  /// * NO_META_SYNC - "don't fsync metapage after commit"
  ///
  /// `MDB_WRITEMAP` is on by default.
  pub async_writes: bool,
  /// The mmap size, this corresponds to [`mdb_env_set_mapsize`](http://www.lmdb.tech/doc/group__mdb.html#gaa2506ec8dab3d969b0e609cd82e619e5)
  /// if this isn't set it'll default to around 10MB.
  pub map_size: Option<f64>,
}

/// This is a message passing handle into the writer thread.
///
/// There is always a single writer thread per database.
pub struct DatabaseWriterHandle {
  tx: Sender<DatabaseWriterMessage>,
  thread_handle: Option<JoinHandle<()>>,
}

impl DatabaseWriterHandle {
  /// Send a message into the writer thread.
  pub fn send(
    &self,
    message: DatabaseWriterMessage,
  ) -> std::result::Result<(), crossbeam::channel::SendError<DatabaseWriterMessage>> {
    self.tx.send(message)
  }

  pub fn thread_id(&self) -> std::thread::ThreadId {
    self.thread_handle.as_ref().unwrap().thread().id()
  }

  pub fn join(&mut self) -> std::thread::Result<()> {
    if let Some(thread_handle) = self.thread_handle.take() {
      thread_handle.join()
    } else {
      Ok(())
    }
  }
}

impl Drop for DatabaseWriterHandle {
  fn drop(&mut self) {
    let _ = self.tx.send(DatabaseWriterMessage::Stop);
    let _ = self.join();
  }
}

/// Open the database and start the writer thread. Two handles are returned:
///
/// * A raw DB handle that can be used for synchronous reads
/// * A writer handle that can be used to send messages to the writer thread
///
/// The writer handle should be used to create write transactions shared across
/// Node.js threads.
pub fn start_make_database_writer(
  options: &LMDBOptions,
) -> Result<(DatabaseWriterHandle, Arc<DatabaseWriter>)> {
  let (tx, rx) = crossbeam::channel::unbounded();
  let writer = Arc::new(DatabaseWriter::new(options)?);

  let thread_handle = std::thread::spawn({
    let writer = writer.clone();
    move || {
      run_database_writer(rx, writer);
    }
  });

  Ok((
    DatabaseWriterHandle {
      tx,
      thread_handle: Some(thread_handle),
    },
    writer,
  ))
}

/// Upper bounds for how many queued writes, and how many uncompressed bytes,
/// are grouped into one implicit transaction. Batches are only formed from
/// messages that are already queued, so a lone write is never delayed.
const MAX_BATCH_MESSAGES: usize = 1024;
const MAX_BATCH_BYTES: usize = 64 * 1024 * 1024;

/// Main-loop for the database writer thread
fn run_database_writer(rx: Receiver<DatabaseWriterMessage>, writer: Arc<DatabaseWriter>) {
  tracing::debug!(
    "Starting database writer thread {:?}",
    std::thread::current().id()
  );
  let mut current_transaction: Option<RwTxn> = None;
  let mut batch = WriteBatch::default();

  'outer: while let Ok(mut msg) = rx.recv() {
    loop {
      if current_transaction.is_none() {
        match PendingWrite::try_from_message(msg) {
          Ok(write) => {
            batch.push(write);
            if batch.is_full() {
              batch.commit(&writer);
            }
          }
          Err(msg) => {
            batch.commit(&writer);
            if handle_message(&writer, &mut current_transaction, msg) {
              break 'outer;
            }
          }
        }
      } else if handle_message(&writer, &mut current_transaction, msg) {
        break 'outer;
      }

      match rx.try_recv() {
        Ok(next) => msg = next,
        Err(_) => break,
      }
    }

    batch.commit(&writer);
  }

  batch.commit(&writer);

  if let Some(txn) = current_transaction {
    let _ = txn.commit();
  }

  tracing::debug!(
    "Database writer thread {:?} exited",
    std::thread::current().id()
  );
}

#[allow(clippy::needless_lifetimes)]
fn handle_message<'a, 'b>(
  writer: &'a DatabaseWriter,
  current_transaction: &'b mut Option<RwTxn<'a>>,
  msg: DatabaseWriterMessage,
) -> bool {
  match msg {
    DatabaseWriterMessage::Get { key, resolve } => {
      let run = || {
        if let Some(txn) = &current_transaction {
          writer.get(txn, &key)
        } else {
          let txn = writer.environment.read_txn()?;
          let result = writer.get(&txn, &key)?;
          txn.commit()?;
          Ok(result)
        }
      };
      resolve(run());
    }
    DatabaseWriterMessage::Put {
      mut value,
      resolve,
      key,
    } => {
      let mut run = || {
        if let Some(txn) = current_transaction {
          writer.database.put(txn, &key, value.get()?)?;
          Ok(())
        } else {
          let mut txn = writer.environment.write_txn()?;
          writer.database.put(&mut txn, &key, value.get()?)?;
          txn.commit()?;
          Ok(())
        }
      };
      let result = run();
      resolve(result);
    }
    DatabaseWriterMessage::Stop => {
      tracing::debug!(
        "Stopping writer thread {:?}...",
        std::thread::current().id()
      );

      if let Some(txn) = current_transaction.take()
        && let Err(e) = txn.commit()
      {
        tracing::error!("Failed to commit trailing transaction on shutdown: {e}");
      }
      return true;
    }
    DatabaseWriterMessage::StartTransaction { resolve } => {
      if current_transaction.is_none() {
        let mut run = || {
          *current_transaction = Some(writer.environment.write_txn()?);
          Ok(())
        };
        resolve(run())
      } else {
        resolve(Ok(()))
      }
    }
    DatabaseWriterMessage::CommitTransaction { resolve } => {
      if let Some(txn) = current_transaction.take() {
        resolve(txn.commit().map_err(DatabaseWriterError::from))
      } else {
        resolve(Ok(()))
      }
    }
    DatabaseWriterMessage::PutMany {
      mut entries,
      resolve,
    } => {
      let mut run = || {
        let mut txn = if let Some(txn) = current_transaction {
          RwTransaction::Borrowed(txn)
        } else {
          let txn = writer.environment.write_txn()?;
          RwTransaction::Owned(txn)
        };

        for CompressedEntry { key, value } in &mut entries {
          writer.database.put(txn.deref_mut(), key, value.get()?)?;
        }

        if let RwTransaction::Owned(txn) = txn {
          txn.commit()?;
        }

        Ok(())
      };
      let result = run();
      resolve(result);
    }
    DatabaseWriterMessage::Delete { key, resolve } => {
      let mut run = || {
        let mut txn = if let Some(txn) = current_transaction {
          RwTransaction::Borrowed(txn)
        } else {
          let txn = writer.environment.write_txn()?;
          RwTransaction::Owned(txn)
        };

        writer.delete(txn.deref_mut(), &key)?;

        if let RwTransaction::Owned(txn) = txn {
          txn.commit()?;
        }

        Ok(())
      };

      resolve(run());
    }
  }
  false
}

type ResolveCallback<T> = Box<dyn FnOnce(Result<T>) + Send>;

/// Compress a value into the on-disk entry format (lz4 block with the
/// uncompressed size prepended).
pub fn compress(value: &[u8]) -> Vec<u8> {
  lz4_flex::block::compress_prepend_size(value)
}

static COMPRESSION_POOL: LazyLock<rayon::ThreadPool> = LazyLock::new(|| {
  rayon::ThreadPoolBuilder::new()
    .thread_name(|index| format!("lmdb-compression-{index}"))
    .build()
    .expect("Failed to start the LMDB compression thread pool")
});

/// A value that is compressed on a dedicated thread pool after it is sent.
///
/// The writer thread receives values in the order they were sent and waits on
/// each one's compression, so writes are still applied in order while values
/// are compressed in parallel and off the JavaScript threads.
pub struct CompressedValue {
  uncompressed_len: usize,
  state: CompressedValueState,
}

enum CompressedValueState {
  Pending(Receiver<Vec<u8>>),
  Ready(Vec<u8>),
}

impl CompressedValue {
  /// Start compressing `value` (see [`compress`]) on the compression pool
  pub fn compress(value: Vec<u8>) -> Self {
    let uncompressed_len = value.len();
    let (tx, rx) = crossbeam::channel::bounded(1);
    COMPRESSION_POOL.spawn(move || {
      let _ = tx.send(compress(&value));
    });
    Self {
      uncompressed_len,
      state: CompressedValueState::Pending(rx),
    }
  }

  /// Wait for the compressed bytes
  fn get(&mut self) -> Result<&[u8]> {
    if let CompressedValueState::Pending(rx) = &self.state {
      let compressed = rx
        .recv()
        .map_err(|_| DatabaseWriterError::CompressionTaskFailed)?;
      self.state = CompressedValueState::Ready(compressed);
    }
    match &self.state {
      CompressedValueState::Ready(compressed) => Ok(compressed),
      CompressedValueState::Pending(_) => unreachable!(),
    }
  }
}

pub struct CompressedEntry {
  pub key: String,
  pub value: CompressedValue,
}

pub enum DatabaseWriterMessage {
  Get {
    key: String,
    resolve: ResolveCallback<Option<Vec<u8>>>,
  },
  Put {
    key: String,
    value: CompressedValue,
    resolve: ResolveCallback<()>,
  },
  PutMany {
    entries: Vec<CompressedEntry>,
    resolve: ResolveCallback<()>,
  },
  Delete {
    key: String,
    resolve: ResolveCallback<()>,
  },
  StartTransaction {
    resolve: ResolveCallback<()>,
  },
  CommitTransaction {
    resolve: ResolveCallback<()>,
  },
  Stop,
}

enum WriteOp {
  Put { key: String, value: CompressedValue },
  PutMany { entries: Vec<CompressedEntry> },
  Delete { key: String },
}

impl WriteOp {
  fn apply(&mut self, writer: &DatabaseWriter, txn: &mut RwTxn) -> Result<()> {
    match self {
      WriteOp::Put { key, value } => writer.database.put(txn, key, value.get()?)?,
      WriteOp::PutMany { entries } => {
        for CompressedEntry { key, value } in entries {
          writer.database.put(txn, key, value.get()?)?;
        }
      }
      WriteOp::Delete { key } => {
        writer.delete(txn, key)?;
      }
    }
    Ok(())
  }

  fn size(&self) -> usize {
    match self {
      WriteOp::Put { key, value } => key.len() + value.uncompressed_len,
      WriteOp::PutMany { entries } => entries
        .iter()
        .map(|entry| entry.key.len() + entry.value.uncompressed_len)
        .sum(),
      WriteOp::Delete { key } => key.len(),
    }
  }
}

/// A write received outside of an explicit transaction, whose callback is held
/// until the implicit batch transaction it was written in has committed.
struct PendingWrite {
  op: WriteOp,
  resolve: ResolveCallback<()>,
}

impl PendingWrite {
  fn try_from_message(
    message: DatabaseWriterMessage,
  ) -> std::result::Result<Self, DatabaseWriterMessage> {
    match message {
      DatabaseWriterMessage::Put {
        key,
        value,
        resolve,
      } => Ok(Self {
        op: WriteOp::Put { key, value },
        resolve,
      }),
      DatabaseWriterMessage::PutMany { entries, resolve } => Ok(Self {
        op: WriteOp::PutMany { entries },
        resolve,
      }),
      DatabaseWriterMessage::Delete { key, resolve } => Ok(Self {
        op: WriteOp::Delete { key },
        resolve,
      }),
      message => Err(message),
    }
  }
}

#[derive(Default)]
struct WriteBatch {
  writes: Vec<PendingWrite>,
  bytes: usize,
}

impl WriteBatch {
  fn push(&mut self, write: PendingWrite) {
    self.bytes += write.op.size();
    self.writes.push(write);
  }

  fn is_full(&self) -> bool {
    self.writes.len() >= MAX_BATCH_MESSAGES || self.bytes >= MAX_BATCH_BYTES
  }

  /// Write and commit all pending writes in a single transaction, then resolve
  /// their callbacks.
  ///
  /// A failed operation leaves the LMDB transaction unusable, so on failure
  /// the batch is aborted and each write is retried, in order, in its own
  /// transaction. Callers then observe exactly the result they would have
  /// without batching. Retrying is safe even if a commit reported an error after
  /// its data was persisted, since replaying the same puts and deletes in
  /// order produces the same final state.
  fn commit(&mut self, writer: &DatabaseWriter) {
    self.bytes = 0;
    if self.writes.is_empty() {
      return;
    }

    let run_batch = |writes: &mut [PendingWrite]| -> Result<()> {
      let mut txn = writer.environment.write_txn()?;
      for write in writes {
        write.op.apply(writer, &mut txn)?;
      }
      txn.commit()?;
      Ok(())
    };

    match run_batch(&mut self.writes) {
      Ok(()) => {
        for write in self.writes.drain(..) {
          (write.resolve)(Ok(()));
        }
      }
      Err(err) if self.writes.len() == 1 => {
        let write = self.writes.pop().unwrap();
        (write.resolve)(Err(err));
      }
      Err(err) => {
        tracing::debug!(
          "Batched write of {} entries failed, retrying individually: {err}",
          self.writes.len()
        );
        for mut write in self.writes.drain(..) {
          let mut run = || -> Result<()> {
            let mut txn = writer.environment.write_txn()?;
            write.op.apply(writer, &mut txn)?;
            txn.commit()?;
            Ok(())
          };
          let result = run();
          (write.resolve)(result);
        }
      }
    }
  }
}

pub enum RwTransaction<'a, 'b> {
  Owned(RwTxn<'b>),
  Borrowed(&'a mut RwTxn<'b>),
}

impl<'b> RwTransaction<'_, 'b> {
  #[allow(clippy::should_implement_trait)]
  pub fn deref_mut(&mut self) -> &mut RwTxn<'b> {
    match self {
      RwTransaction::Borrowed(txn) => txn,
      RwTransaction::Owned(txn) => txn,
    }
  }
}

pub enum Transaction<'a, 'b> {
  Owned(RoTxn<'b>),
  Borrowed(&'a RoTxn<'b>),
}

impl<'b> Transaction<'_, 'b> {
  #[allow(clippy::should_implement_trait)]
  pub fn deref(&self) -> &RoTxn<'b> {
    match self {
      Transaction::Borrowed(txn) => txn,
      #[allow(clippy::needless_borrow)]
      Transaction::Owned(txn) => &txn,
    }
  }
}

/// Wraps a LMDB database environment.
///
/// This is thread-safe and can be shared across threads. LMDB itself will
/// manage locks.
///
/// It's important that batch writes are done within a single write transaction.
///
/// Entries are individually compressed on read/write. In the future we may
/// want to expose batch write methods that run compression in multiple threads.
///
/// The JavaScript writer thread [`DatabaseWriterHandle`] is doing this
/// internally. The most basic usecases should be covered by this simplistic
/// API.
pub struct DatabaseWriter {
  environment: Env,
  database: heed::Database<Str, Bytes>,
}

impl DatabaseWriter {
  /// Create a new [`DatabaseWriter`] handle see [`LMDBOptions`] for
  /// documentation on the settings.
  pub fn new(options: &LMDBOptions) -> Result<Self> {
    let mut env_open_options = EnvOpenOptions::new();
    let mut flags = EnvFlags::empty();
    let path = Path::new(&options.path);

    create_dir_all(path)?;

    flags.set(EnvFlags::MAP_ASYNC, options.async_writes);
    flags.set(EnvFlags::NO_SYNC, options.async_writes);
    flags.set(EnvFlags::WRITE_MAP, true);
    flags.set(EnvFlags::NO_READ_AHEAD, false);
    flags.set(EnvFlags::NO_META_SYNC, options.async_writes);

    // http://www.lmdb.tech/doc/group__mdb.html#gaa2506ec8dab3d969b0e609cd82e619e5
    // max DB size that will be memory mapped
    if let Some(map_size) = options.map_size {
      env_open_options.map_size(map_size as usize);
    }

    let environment = unsafe {
      env_open_options.flags(flags);

      let mut env = env_open_options.open(path);
      if let Err(heed::Error::Mdb(MdbError::Invalid)) = env {
        // Remove invalid v2 caches and retry opening the database
        tracing::warn!("Clearing incompatible cache {}", path.display());
        remove_dir_all(path)?;
        create_dir_all(path)?;
        env = env_open_options.open(path);
      }

      env
    }?;

    // If processes are terminated, they might leave stale readers on the DB
    // the database will be unusable after it reaches a certain number of
    // readers, so clean-up is useful on start-up.
    environment.clear_stale_readers()?;

    let mut write_txn = environment.write_txn()?;
    let database = environment.create_database(&mut write_txn, None)?;

    write_txn.commit()?;

    Ok(Self {
      database,
      environment,
    })
  }

  /// Check if an entry exists in the database
  pub fn has(&self, txn: &RoTxn, key: &str) -> Result<bool> {
    Ok(self.database.get(txn, key)?.is_some())
  }

  pub fn keys(&self, txn: &RoTxn, skip: usize, limit: usize) -> Result<Vec<String>> {
    self
      .database
      .iter(txn)?
      .skip(skip)
      .take(limit)
      .map(|entry| -> Result<_> { Ok(entry?.0.to_string()) })
      .collect()
  }

  /// Read an entry and decompress it
  pub fn get(&self, txn: &RoTxn, key: &str) -> Result<Option<Vec<u8>>> {
    if let Some(result) = self.database.get(txn, key)? {
      let output_buffer = lz4_flex::block::decompress_size_prepended(result)?;
      Ok(Some(output_buffer))
    } else {
      Ok(None)
    }
  }

  /// Read the stored, still compressed, bytes of an entry (see [`compress`]),
  /// so callers can decompress straight into a buffer they own.
  pub fn get_compressed<'txn>(&self, txn: &'txn RoTxn, key: &str) -> Result<Option<&'txn [u8]>> {
    Ok(self.database.get(txn, key)?)
  }

  /// Compress an entry and store it
  pub fn put(&self, txn: &mut RwTxn, key: &str, data: &[u8]) -> Result<()> {
    let compressed_data = compress(data);
    self.database.put(txn, key, &compressed_data)?;
    Ok(())
  }

  pub fn delete(&self, txn: &mut RwTxn, key: &str) -> Result<()> {
    self.database.delete(txn, key)?;
    Ok(())
  }

  /// Create a write transaction
  pub fn write_txn<'a>(&'a self) -> heed::Result<RwTxn<'a>> {
    self.environment.write_txn()
  }

  /// Create a read transaction
  pub fn read_txn<'a>(&'a self) -> heed::Result<RoTxn<'a>> {
    self.environment.read_txn()
  }

  /// Create a static read transaction that owns a reference counted copy of
  /// the database environment
  pub fn static_read_txn(&self) -> heed::Result<RoTxn<'static>> {
    self.environment.clone().static_read_txn()
  }

  /// Compact the database to the target path
  pub fn compact(&self, target_path: &Path) -> Result<()> {
    self
      .environment
      .copy_to_file(target_path, heed::CompactionOption::Enabled)?;

    Ok(())
  }

  pub fn path(&self) -> &Path {
    self.environment.path()
  }
}

#[cfg(test)]
mod tests {
  use std::env::temp_dir;
  use std::sync::mpsc::channel;

  use pretty_assertions::assert_eq;

  use super::*;

  fn random() -> String {
    let value = rand::random::<i32>();
    format!("{value}")
  }

  #[test]
  fn database_writer_can_read_and_write() {
    let db_path = temp_dir()
      .join("lmdb-js-lite")
      .join(random())
      .join("lmdb-cache-tests.db");
    let _ = std::fs::remove_dir_all(&db_path);

    let options = LMDBOptions {
      path: db_path.to_str().unwrap().to_string(),
      async_writes: false,
      map_size: None,
    };

    let writer = DatabaseWriter::new(&options).unwrap();
    let mut write_txn = writer.environment.write_txn().unwrap();
    writer
      .put(&mut write_txn, "key", &[1, 2, 3, 3, 3, 3, 3, 3, 4])
      .unwrap();
    write_txn.commit().unwrap();

    let read_txn = writer.environment.read_txn().unwrap();
    let value = writer.get(&read_txn, "key").unwrap().unwrap();
    assert_eq!(&value, &vec![1, 2, 3, 3, 3, 3, 3, 3, 4]);
    drop(read_txn);
    let read_txn = writer.environment.read_txn().unwrap();
    let value = writer.get(&read_txn, "other-key").unwrap();
    assert_eq!(&value, &None);
  }

  #[test]
  fn database_writer_thread_write() {
    let db_path = temp_dir()
      .join("lmdb-js-lite")
      .join(random())
      .join("lmdb-cache-tests.db");
    let _ = std::fs::remove_dir_all(&db_path);

    let options = LMDBOptions {
      path: db_path.to_str().unwrap().to_string(),
      async_writes: false,
      map_size: None,
    };

    let (writer, _) = start_make_database_writer(&options).unwrap();
    put_sync(&writer, "key1", vec![1, 2, 3, 3, 3, 3, 3, 3, 4]);
    put_sync(&writer, "key2", vec![1, 2, 3]);
  }

  #[test]
  fn database_writer_thread_read_after_write() {
    let db_path = temp_dir()
      .join("lmdb-js-lite")
      .join(random())
      .join("lmdb-cache-tests.db");
    let _ = std::fs::remove_dir_all(&db_path);

    let options = LMDBOptions {
      path: db_path.to_str().unwrap().to_string(),
      async_writes: false,
      map_size: None,
    };

    let (writer, _) = start_make_database_writer(&options).unwrap();
    put_sync(&writer, "key1", vec![1, 2, 3, 3, 3, 3, 3, 3, 4]);
    let result = get_sync(&writer, "key1");
    assert_eq!(result, Some(vec![1, 2, 3, 3, 3, 3, 3, 3, 4]));
    put_sync(&writer, "key2", vec![1, 2, 3, 3, 3, 3, 3, 3, 4]);
    let result = get_sync(&writer, "key2");
    assert_eq!(result, Some(vec![1, 2, 3, 3, 3, 3, 3, 3, 4]));
  }

  #[test]
  fn database_writer_thread_read_after_bulk_write() {
    let db_path = temp_dir()
      .join("lmdb-js-lite")
      .join(random())
      .join("lmdb-cache-tests.db");
    let _ = std::fs::remove_dir_all(&db_path);

    let options = LMDBOptions {
      path: db_path.to_str().unwrap().to_string(),
      async_writes: false,
      map_size: None,
    };

    let (writer, _) = start_make_database_writer(&options).unwrap();
    let (tx, rx) = channel();
    writer
      .send(DatabaseWriterMessage::PutMany {
        entries: vec![
          CompressedEntry {
            key: "key1".into(),
            value: CompressedValue::compress(vec![1, 2, 3, 3, 3, 3, 3, 3, 4]),
          },
          CompressedEntry {
            key: "key2".into(),
            value: CompressedValue::compress(vec![1, 2, 3, 3, 3, 3, 3, 3, 4]),
          },
        ],
        resolve: Box::new(move |result| {
          tx.send(result).unwrap();
        }),
      })
      .unwrap();
    rx.recv().unwrap().unwrap();

    let result = get_sync(&writer, "key1");
    assert_eq!(result, Some(vec![1, 2, 3, 3, 3, 3, 3, 3, 4]));
    put_sync(&writer, "key2", vec![1, 2, 3, 3, 3, 3, 3, 3, 4]);
    let result = get_sync(&writer, "key2");
    assert_eq!(result, Some(vec![1, 2, 3, 3, 3, 3, 3, 3, 4]));
  }

  #[test]
  fn database_writer_thread_read_within_transaction() {
    let db_path = temp_dir()
      .join("lmdb-js-lite")
      .join(random())
      .join("lmdb-cache-tests.db");
    let _ = std::fs::remove_dir_all(&db_path);

    let options = LMDBOptions {
      path: db_path.to_str().unwrap().to_string(),
      async_writes: false,
      map_size: None,
    };

    let (writer, reader) = start_make_database_writer(&options).unwrap();
    writer
      .send(DatabaseWriterMessage::StartTransaction {
        resolve: Box::new(|_| {}),
      })
      .unwrap();
    put_sync(&writer, "key1", vec![1, 2, 3, 3, 3, 3, 3, 3, 4]);
    let result = get_sync(&writer, "key1");
    assert_eq!(result, Some(vec![1, 2, 3, 3, 3, 3, 3, 3, 4]));
    put_sync(&writer, "key2", vec![1, 2, 3, 3, 3, 3, 3, 3, 4]);
    let result = get_sync(&writer, "key2");
    assert_eq!(result, Some(vec![1, 2, 3, 3, 3, 3, 3, 3, 4]));

    let main_txn = reader.read_txn().unwrap();
    let result = reader.get(&main_txn, "key1").unwrap();
    assert_eq!(result, None);
    drop(main_txn);

    // After commit
    let (tx, rx) = channel();
    writer
      .send(DatabaseWriterMessage::CommitTransaction {
        resolve: Box::new(move |result| tx.send(result).unwrap()),
      })
      .unwrap();
    rx.recv().unwrap().unwrap();

    let main_txn = reader.read_txn().unwrap();
    let result = reader.get(&main_txn, "key1").unwrap();
    assert_eq!(result, Some(vec![1, 2, 3, 3, 3, 3, 3, 3, 4]));
  }

  fn put_sync(writer: &DatabaseWriterHandle, key: impl Into<String>, value: Vec<u8>) {
    let (tx, rx) = channel();
    writer
      .send(DatabaseWriterMessage::Put {
        key: key.into(),
        value: CompressedValue::compress(value),
        resolve: Box::new(move |result| {
          tx.send(result).unwrap();
        }),
      })
      .unwrap();
    rx.recv().unwrap().unwrap();
  }

  fn get_sync(writer: &DatabaseWriterHandle, key: impl Into<String>) -> Option<Vec<u8>> {
    let (tx, rx) = channel();
    writer
      .send(DatabaseWriterMessage::Get {
        key: key.into(),
        resolve: Box::new(move |result| {
          tx.send(result).unwrap();
        }),
      })
      .unwrap();
    rx.recv().unwrap().unwrap()
  }

  /// Hold the writer thread inside a `Get` callback so that every message sent
  /// before the returned sender is dropped is queued, and handled as one batch.
  fn pause_writer(writer: &DatabaseWriterHandle) -> std::sync::mpsc::Sender<()> {
    let (paused_tx, paused_rx) = channel();
    let (resume_tx, resume_rx) = channel::<()>();
    writer
      .send(DatabaseWriterMessage::Get {
        key: "pause".into(),
        resolve: Box::new(move |_| {
          paused_tx.send(()).unwrap();
          let _ = resume_rx.recv();
        }),
      })
      .unwrap();
    paused_rx.recv().unwrap();
    resume_tx
  }

  fn send_put(
    writer: &DatabaseWriterHandle,
    key: &str,
    value: &[u8],
  ) -> std::sync::mpsc::Receiver<Result<()>> {
    let (tx, rx) = channel();
    writer
      .send(DatabaseWriterMessage::Put {
        key: key.into(),
        value: CompressedValue::compress(value.to_vec()),
        resolve: Box::new(move |result| tx.send(result).unwrap()),
      })
      .unwrap();
    rx
  }

  fn send_delete(
    writer: &DatabaseWriterHandle,
    key: &str,
  ) -> std::sync::mpsc::Receiver<Result<()>> {
    let (tx, rx) = channel();
    writer
      .send(DatabaseWriterMessage::Delete {
        key: key.into(),
        resolve: Box::new(move |result| tx.send(result).unwrap()),
      })
      .unwrap();
    rx
  }

  fn test_options(map_size: Option<f64>) -> LMDBOptions {
    let db_path = temp_dir()
      .join("lmdb-js-lite")
      .join(random())
      .join("lmdb-cache-tests.db");
    let _ = std::fs::remove_dir_all(&db_path);
    LMDBOptions {
      path: db_path.to_str().unwrap().to_string(),
      async_writes: false,
      map_size,
    }
  }

  #[test]
  fn database_writer_thread_batches_queued_writes_in_order() {
    let (writer, reader) = start_make_database_writer(&test_options(None)).unwrap();
    put_sync(&writer, "deleted", vec![0]);

    let resume = pause_writer(&writer);
    let puts: Vec<_> = (0..100)
      .map(|i| send_put(&writer, &format!("key{i}"), &[i as u8; 64]))
      .collect();
    let overwritten = send_put(&writer, "key0", &[42; 8]);
    let delete = send_delete(&writer, "deleted");
    let (many_tx, many_rx) = channel();
    writer
      .send(DatabaseWriterMessage::PutMany {
        entries: vec![CompressedEntry {
          key: "many".into(),
          value: CompressedValue::compress(vec![7; 16]),
        }],
        resolve: Box::new(move |result| many_tx.send(result).unwrap()),
      })
      .unwrap();
    let read_after_write = {
      let (tx, rx) = channel();
      writer
        .send(DatabaseWriterMessage::Get {
          key: "key99".into(),
          resolve: Box::new(move |result| tx.send(result).unwrap()),
        })
        .unwrap();
      rx
    };
    drop(resume);

    for put in puts {
      put.recv().unwrap().unwrap();
    }
    overwritten.recv().unwrap().unwrap();
    delete.recv().unwrap().unwrap();
    many_rx.recv().unwrap().unwrap();
    assert_eq!(
      read_after_write.recv().unwrap().unwrap(),
      Some(vec![99; 64])
    );

    let txn = reader.read_txn().unwrap();
    assert_eq!(
      (
        reader.get(&txn, "key0").unwrap(),
        reader.get(&txn, "key50").unwrap(),
        reader.get(&txn, "deleted").unwrap(),
        reader.get(&txn, "many").unwrap(),
      ),
      (
        Some(vec![42; 8]),
        Some(vec![50; 64]),
        None,
        Some(vec![7; 16])
      )
    );
  }

  #[test]
  fn database_writer_thread_failed_batch_only_fails_the_failing_write() {
    let (writer, reader) =
      start_make_database_writer(&test_options(Some((1024 * 1024) as f64))).unwrap();
    let too_large: Vec<u8> = (0..4 * 1024 * 1024).map(|_| rand::random()).collect();

    put_sync(&writer, "deleted-after", vec![3]);

    let resume = pause_writer(&writer);
    let before = send_put(&writer, "before", &[1; 32]);
    let overwritten = send_put(&writer, "overwritten", &[1; 32]);
    let failing = send_put(&writer, "too-large", &too_large);
    let after = send_put(&writer, "after", &[2; 32]);
    let overwrite = send_put(&writer, "overwritten", &[2; 32]);
    let delete = send_delete(&writer, "deleted-after");
    drop(resume);

    before.recv().unwrap().unwrap();
    overwritten.recv().unwrap().unwrap();
    assert!(matches!(
      failing.recv().unwrap(),
      Err(DatabaseWriterError::Heed(heed::Error::Mdb(
        heed::MdbError::MapFull
      )))
    ));
    after.recv().unwrap().unwrap();
    overwrite.recv().unwrap().unwrap();
    delete.recv().unwrap().unwrap();

    let txn = reader.read_txn().unwrap();
    assert_eq!(
      (
        reader.get(&txn, "before").unwrap(),
        reader.get(&txn, "too-large").unwrap(),
        reader.get(&txn, "after").unwrap(),
        reader.get(&txn, "overwritten").unwrap(),
        reader.get(&txn, "deleted-after").unwrap(),
      ),
      (
        Some(vec![1; 32]),
        None,
        Some(vec![2; 32]),
        Some(vec![2; 32]),
        None
      )
    );
  }

  #[test]
  fn database_writer_thread_batched_writes_are_visible_to_readers_once_resolved() {
    let (writer, reader) = start_make_database_writer(&test_options(None)).unwrap();

    let resume = pause_writer(&writer);
    let (tx, rx) = channel();
    for i in 0..10u8 {
      let reader = reader.clone();
      let tx = tx.clone();
      let key = format!("key{i}");
      writer
        .send(DatabaseWriterMessage::Put {
          key: key.clone(),
          value: CompressedValue::compress(vec![i]),
          resolve: Box::new(move |result| {
            result.unwrap();
            let txn = reader.read_txn().unwrap();
            tx.send(reader.get(&txn, &key).unwrap()).unwrap();
          }),
        })
        .unwrap();
    }
    drop(tx);
    drop(resume);

    assert_eq!(
      rx.iter().collect::<Vec<_>>(),
      (0..10u8).map(|i| Some(vec![i])).collect::<Vec<_>>()
    );
  }

  #[test]
  fn database_writer_thread_commits_batch_before_explicit_transaction() {
    let (writer, reader) = start_make_database_writer(&test_options(None)).unwrap();

    let resume = pause_writer(&writer);
    let batched = send_put(&writer, "batched", &[1]);
    let (started_tx, started_rx) = channel();
    writer
      .send(DatabaseWriterMessage::StartTransaction {
        resolve: Box::new({
          let reader = reader.clone();
          move |result| {
            result.unwrap();
            let txn = reader.read_txn().unwrap();
            started_tx
              .send(reader.get(&txn, "batched").unwrap())
              .unwrap();
          }
        }),
      })
      .unwrap();
    let in_transaction = send_put(&writer, "in-transaction", &[2]);
    drop(resume);

    batched.recv().unwrap().unwrap();
    assert_eq!(started_rx.recv().unwrap(), Some(vec![1]));
    in_transaction.recv().unwrap().unwrap();
    {
      let txn = reader.read_txn().unwrap();
      assert_eq!(reader.get(&txn, "in-transaction").unwrap(), None);
    }

    let (tx, rx) = channel();
    writer
      .send(DatabaseWriterMessage::CommitTransaction {
        resolve: Box::new(move |result| tx.send(result).unwrap()),
      })
      .unwrap();
    rx.recv().unwrap().unwrap();

    let txn = reader.read_txn().unwrap();
    assert_eq!(reader.get(&txn, "in-transaction").unwrap(), Some(vec![2]));
  }

  #[test]
  fn test_filling_up_the_database() {
    let _ = tracing_subscriber::fmt::try_init();
    let db_path = temp_dir()
      .join("lmdb-js-lite")
      .join("test_filling_up_the_database")
      .join("lmdb-cache-tests.db");
    tracing::info!("db_path={db_path:?}");
    let _ = std::fs::remove_dir_all(&db_path);
    let mut current_size = 10485760;
    let options = LMDBOptions {
      path: db_path.to_str().unwrap().to_string(),
      async_writes: false,
      map_size: None,
    };
    let (_, read) = start_make_database_writer(&options).unwrap();

    // 1MB entry
    let mut buffer: Vec<u8> = vec![];
    for _j in 0..(1024 * 1024) {
      buffer.push(rand::random());
    }
    // 1GB writes +/-
    for i in 0..1024 {
      let mut write_txn = read.environment.write_txn().unwrap();
      let error = (|| -> std::result::Result<(), DatabaseWriterError> {
        read.put(&mut write_txn, &format!("{i}"), &buffer)?;
        write_txn.commit()?;
        Ok(())
      })();
      if let Err(DatabaseWriterError::Heed(heed::Error::Mdb(heed::MdbError::MapFull))) = error {
        current_size *= 2;
        tracing::info!("Resizing database {current_size}");
        unsafe { read.environment.resize(current_size).unwrap() }
      }
    }
  }
}
