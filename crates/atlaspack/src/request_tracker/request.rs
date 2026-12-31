use atlaspack_core::database::DatabaseRef;
#[cfg(test)]
use atlaspack_core::database::InMemoryDatabase;
use atlaspack_memoization_cache::CacheHandler;
use atlaspack_memoization_cache::CacheHandlerTrait;
use atlaspack_memoization_cache::InMemoryReaderWriter;
use atlaspack_memoization_cache::LmdbCacheReaderWriter;
use std::fmt::Debug;
use std::future::Future;
use std::hash::Hash;
use std::hash::Hasher;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::task::{Context, Poll};
use tokio::sync::oneshot;

use async_trait::async_trait;
use atlaspack_core::config_loader::ConfigLoaderRef;
use atlaspack_core::types::AtlaspackOptions;
use atlaspack_core::types::Invalidation;
use atlaspack_filesystem::FileSystemRef;
use dyn_hash::DynHash;

use crate::plugins::PluginsRef;
use crate::requests::RequestResult;

// Allow the enum size differential as the smaller variant (InMemory) is only used
// in tests. We also only have a single instance of this enum at a time
#[allow(clippy::large_enum_variant)]
pub enum DynCacheHandler {
  Lmdb(CacheHandler<LmdbCacheReaderWriter>),
  InMemory(CacheHandler<InMemoryReaderWriter>),
}

impl DynCacheHandler {
  pub fn complete_session(&self) -> anyhow::Result<atlaspack_memoization_cache::StatsSnapshot> {
    match self {
      DynCacheHandler::Lmdb(cache) => cache.complete_session(),
      DynCacheHandler::InMemory(cache) => cache.complete_session(),
    }
  }

  pub async fn run<Input, RunFn, Res, FutureResult, Error>(
    &self,
    input: Input,
    run_fn: RunFn,
  ) -> Result<Res, Error>
  where
    Input: atlaspack_memoization_cache::Cacheable + Send,
    Res: atlaspack_memoization_cache::CacheResponse + Send,
    Error: Send,
    FutureResult: Future<Output = Result<Res, Error>> + Send,
    RunFn: FnOnce(Input) -> FutureResult + Send,
  {
    match self {
      DynCacheHandler::Lmdb(cache) => cache.run(input, run_fn).await,
      DynCacheHandler::InMemory(cache) => cache.run(input, run_fn).await,
    }
  }
}

pub type CacheRef = Arc<DynCacheHandler>;

type ChannelRequestResult = anyhow::Result<(Arc<RequestResult>, RequestId, bool)>;
pub type RequestResultReceiver = Receiver<ChannelRequestResult>;
pub type RequestResultSender = Sender<ChannelRequestResult>;

/// Where the result of a queued request is delivered.
#[derive(Debug)]
pub enum RequestResponder {
  /// A channel shared by many requests, drained by a synchronous consumer
  Channel(RequestResultSender),
  /// A single awaiting future, see [`RunRequestContext::execute_request`]
  Oneshot(oneshot::Sender<ChannelRequestResult>),
}

impl RequestResponder {
  pub(crate) fn send(self, result: ChannelRequestResult) {
    match self {
      RequestResponder::Channel(tx) => {
        let _ = tx.send(result);
      }
      RequestResponder::Oneshot(tx) => {
        let _ = tx.send(result);
      }
    }
  }
}

#[derive(Debug)]
pub struct RunRequestMessage {
  pub request: Box<dyn Request>,
  /// `request.id()`, computed once by the sender because hashing a request can be expensive
  pub request_id: RequestId,
  pub parent_request_id: Option<u64>,
  pub response_tx: Option<RequestResponder>,
}

type RunRequestFn = Box<dyn Fn(RunRequestMessage) + Send + Sync>;

pub type ReportFn = Arc<dyn Fn(atlaspack_core::build_progress::BuildProgressEvent) + Send + Sync>;

/// A future that represents an executing request
pub struct ExecuteRequestFuture {
  receiver: oneshot::Receiver<ChannelRequestResult>,
}

impl Future for ExecuteRequestFuture {
  type Output = anyhow::Result<(Arc<RequestResult>, RequestId, bool)>;

  fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
    match Pin::new(&mut self.receiver).poll(cx) {
      Poll::Ready(Ok(result)) => Poll::Ready(result),
      Poll::Ready(Err(_)) => Poll::Ready(Err(anyhow::anyhow!("Request was cancelled or failed"))),
      Poll::Pending => Poll::Pending,
    }
  }
}

/// This is the API for requests to call back onto the `RequestTracker`.
///
/// We want to avoid exposing internals of the request tracker to the implementations so that we
/// can change this.
pub struct RunRequestContext {
  pub db: DatabaseRef,
  config_loader: ConfigLoaderRef,
  file_system: FileSystemRef,
  pub cache: CacheRef,
  pub options: Arc<AtlaspackOptions>,
  parent_request_id: Option<u64>,
  plugins: PluginsRef,
  pub project_root: PathBuf,
  run_request_fn: RunRequestFn,
  report_fn: Option<ReportFn>,
}

impl RunRequestContext {
  /// Create a test context with an in-memory cache
  #[cfg(test)]
  pub fn new_for_testing(plugins: PluginsRef) -> Self {
    use atlaspack_core::config_loader::ConfigLoader;
    use atlaspack_filesystem::in_memory_file_system::InMemoryFileSystem;
    use atlaspack_memoization_cache::CacheMode;

    let fs = Arc::new(InMemoryFileSystem::default());
    let config_loader = Arc::new(ConfigLoader {
      fs: fs.clone(),
      project_root: PathBuf::default(),
      search_path: PathBuf::default(),
    });

    Self {
      db: Arc::new(InMemoryDatabase::default()),
      cache: Arc::new(DynCacheHandler::InMemory(CacheHandler::new(
        InMemoryReaderWriter::default(),
        CacheMode::Off,
      ))),
      config_loader,
      file_system: fs,
      options: Arc::new(AtlaspackOptions::default()),
      parent_request_id: None,
      plugins,
      project_root: PathBuf::default(),
      run_request_fn: Box::new(|_| {}),
      report_fn: None,
    }
  }
}

impl RunRequestContext {
  #[allow(clippy::too_many_arguments)]
  pub(crate) fn new(
    db: DatabaseRef,
    config_loader: ConfigLoaderRef,
    file_system: FileSystemRef,
    options: Arc<AtlaspackOptions>,
    parent_request_id: Option<u64>,
    plugins: PluginsRef,
    project_root: PathBuf,
    cache: CacheRef,
    run_request_fn: RunRequestFn,
    report_fn: Option<ReportFn>,
  ) -> Self {
    Self {
      db,
      cache,
      config_loader,
      file_system,
      options,
      parent_request_id,
      plugins,
      project_root,
      run_request_fn,
      report_fn,
    }
  }

  pub fn report(&self, event: atlaspack_core::build_progress::BuildProgressEvent) {
    if let Some(report_fn) = &self.report_fn {
      report_fn(event);
    }
  }

  /// Run a child request to the current request
  pub fn queue_request(
    &mut self,
    request: impl Request,
    tx: RequestResultSender,
  ) -> anyhow::Result<()> {
    let request_id = request.id();
    self.queue_request_with_id(request, request_id, tx)
  }

  /// Like [`RunRequestContext::queue_request`], for callers that already computed `request.id()`.
  pub(crate) fn queue_request_with_id(
    &mut self,
    request: impl Request,
    request_id: RequestId,
    tx: RequestResultSender,
  ) -> anyhow::Result<()> {
    debug_assert_eq!(request_id, request.id());
    self.send_request(Box::new(request), request_id, RequestResponder::Channel(tx));
    Ok(())
  }

  fn send_request(
    &mut self,
    request: Box<dyn Request>,
    request_id: RequestId,
    response_tx: RequestResponder,
  ) {
    let message = RunRequestMessage {
      request,
      request_id,
      response_tx: Some(response_tx),
      parent_request_id: self.parent_request_id,
    };
    (*self.run_request_fn)(message);
  }

  /// Execute a child request and return a future that resolves to its result.
  /// This is an async version of queue_request that doesn't require managing channels manually.
  pub fn execute_request(&mut self, request: impl Request) -> ExecuteRequestFuture {
    let (tx, rx) = oneshot::channel();
    let request_id = request.id();
    self.send_request(Box::new(request), request_id, RequestResponder::Oneshot(tx));

    ExecuteRequestFuture { receiver: rx }
  }

  pub fn file_system(&self) -> &FileSystemRef {
    &self.file_system
  }

  pub fn plugins(&self) -> &PluginsRef {
    &self.plugins
  }

  pub fn config(&self) -> &ConfigLoaderRef {
    &self.config_loader
  }
}

// We can type this properly
pub type RunRequestError = anyhow::Error;
pub type RequestId = u64;

/// Hasher for request IDs.
///
/// Requests such as `PathRequest` hash deep structures made of many small fields. Feeding those to
/// a streaming xxh3 state one at a time is far slower than buffering the bytes and hashing them in
/// one pass. One-shot xxh3 over the same bytes gives the same result as the streaming
/// [`atlaspack_core::hash::IdentifierHasher`], so request IDs keep their values.
struct RequestIdHasher {
  buffer: Vec<u8>,
}

impl Hasher for RequestIdHasher {
  fn write(&mut self, bytes: &[u8]) {
    self.buffer.extend_from_slice(bytes);
  }

  fn finish(&self) -> u64 {
    xxhash_rust::xxh3::xxh3_64(&self.buffer)
  }
}

#[async_trait]
pub trait Request: DynHash + Send + Sync + Debug + 'static {
  fn id(&self) -> RequestId {
    let mut hasher = RequestIdHasher {
      buffer: Vec::with_capacity(1024),
    };
    std::any::type_name::<Self>().hash(&mut hasher);
    self.dyn_hash(&mut hasher);
    hasher.finish()
  }

  /// Returns a short, stable name for this request type used in tracing and diagnostics.
  ///
  /// The default implementation uses [`std::any::type_name`], which returns the fully-qualified
  /// Rust path. Override this to return a shorter, more readable name.
  fn request_type(&self) -> &'static str {
    std::any::type_name::<Self>()
  }

  async fn run(
    &self,
    request_context: RunRequestContext,
  ) -> Result<ResultAndInvalidations, RunRequestError>;
}

dyn_hash::hash_trait_object!(Request);

#[derive(Debug, Clone, PartialEq)]
pub struct ResultAndInvalidations {
  pub result: RequestResult,
  pub invalidations: Vec<Invalidation>,
}

#[cfg(test)]
mod tests {
  use pretty_assertions::assert_eq;

  use super::*;

  #[derive(Debug, Hash)]
  struct NestedRequest {
    specifier: String,
    resolve_from: Option<PathBuf>,
    conditions: Vec<(String, u64)>,
    priority: u8,
  }

  #[async_trait]
  impl Request for NestedRequest {
    async fn run(
      &self,
      _request_context: RunRequestContext,
    ) -> Result<ResultAndInvalidations, RunRequestError> {
      unreachable!()
    }
  }

  fn streaming_id<R: Request + Hash>(request: &R) -> RequestId {
    let mut hasher = atlaspack_core::hash::IdentifierHasher::default();
    std::any::type_name::<R>().hash(&mut hasher);
    request.hash(&mut hasher);
    hasher.finish()
  }

  #[test]
  fn request_id_matches_streaming_identifier_hash() {
    let requests = [
      NestedRequest {
        specifier: String::new(),
        resolve_from: None,
        conditions: Vec::new(),
        priority: 0,
      },
      NestedRequest {
        specifier: "./library".into(),
        resolve_from: Some(PathBuf::from("/project/src/index.ts")),
        conditions: (0..200).map(|i| (format!("condition-{i}"), i)).collect(),
        priority: 2,
      },
    ];

    let ids: Vec<(RequestId, RequestId)> = requests
      .iter()
      .map(|request| (request.id(), streaming_id(request)))
      .collect();
    let expected: Vec<(RequestId, RequestId)> = ids
      .iter()
      .map(|(_, streaming)| (*streaming, *streaming))
      .collect();

    assert_eq!(ids, expected);
  }
}
