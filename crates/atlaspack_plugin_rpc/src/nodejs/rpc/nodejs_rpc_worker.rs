use std::collections::HashSet;
use std::sync::Arc;

use atlaspack_napi_helpers::js_callable::JsCallable;
use napi::JsObject;
use parking_lot::Mutex;

/// NodejsWorker is the connection to a single JavaScript worker thread
pub struct NodejsWorker {
  pub load_plugin_fn: JsCallable,
  pub run_resolver_resolve_fn: JsCallable,
  pub transformer_register_fn: JsCallable,
  /// Keys of the environments this worker has already received and cached.
  ///
  /// Only read and written from the worker's JavaScript thread, while building the
  /// arguments of a call, so a key is never recorded before the worker has seen it.
  pub sent_environments: Arc<Mutex<HashSet<u64>>>,
}

impl NodejsWorker {
  pub fn new(delegate: JsObject) -> napi::Result<Self> {
    let bind = |method_name: &str| JsCallable::new_method_bound(method_name, &delegate);

    Ok(Self {
      load_plugin_fn: bind("loadPlugin")?,
      run_resolver_resolve_fn: bind("runResolverResolve")?,
      transformer_register_fn: bind("runTransformerTransform")?,
      sent_environments: Default::default(),
    })
  }
}
