use anyhow::Context;
use async_trait::async_trait;
use atlaspack_core::cache_key;
use atlaspack_core::plugin::CacheKey;
use atlaspack_core::plugin::CacheStatus;
use atlaspack_package_manager::PackageManagerRef;
use napi::JsBuffer;
use napi::JsObject;
use napi::JsString;
use napi::JsUnknown;
use napi::bindgen_prelude::FromNapiValue;
use std::borrow::Cow;
use std::fmt;
use std::fmt::Debug;
use std::hash::Hash;
use std::hash::Hasher;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::task;

use anyhow::Error;
use atlaspack_core::hash::IdentifierHasher;
use serde::Deserialize;
use serde::Serialize;

use atlaspack_config::PluginNode;
use atlaspack_core::plugin::PluginContext;
use atlaspack_core::plugin::TransformResult;
use atlaspack_core::plugin::TransformerPlugin;
use atlaspack_core::types::Asset;
use atlaspack_core::types::engines::Engines;
use atlaspack_core::types::serialization::extract_asset_meta_fields;
use atlaspack_core::types::*;

use crate::nodejs::conditions::Conditions;
use crate::nodejs::conditions::SerializableTransformerConditions;
use crate::nodejs::plugins::load_plugin::LoadPluginKind;
use crate::nodejs::plugins::load_plugin::LoadPluginOptions;

use super::super::rpc::nodejs_rpc_worker_farm::NodeJsWorkerCollection;
use super::load_plugin::RpcPluginOptions;

pub mod conditions;

pub struct NodejsRpcTransformerPlugin {
  nodejs_workers: Arc<NodeJsWorkerCollection>,
  plugin_node: PluginNode,
  conditions: Conditions,
  project_root: PathBuf,
  cache_key: CacheStatus,
}

impl Debug for NodejsRpcTransformerPlugin {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "RpcTransformerPlugin({})", self.plugin_node.package_name)
  }
}

#[derive(Debug, Deserialize, Hash, PartialEq)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct TransformerSetup {
  conditions: Option<SerializableTransformerConditions>,
  config: Option<JSONObject>,
  env: Option<JSONObject>,
  disable_cache: Option<bool>,
}

#[tracing::instrument(level = "debug", skip_all)]
async fn setup_plugin(
  nodejs_workers: Arc<NodeJsWorkerCollection>,
  rpc_options: RpcPluginOptions,
  plugin_node: &PluginNode,
) -> anyhow::Result<Option<TransformerSetup>> {
  let mut set = vec![];

  let opts = LoadPluginOptions {
    kind: LoadPluginKind::Transformer,
    specifier: plugin_node.package_name.clone(),
    resolve_from: plugin_node.resolve_from.as_ref().clone(),
    options: rpc_options,
  };

  for worker in nodejs_workers.all_workers() {
    let opts = opts.clone();
    set.push(tokio::spawn(async move {
      worker
        .load_plugin_fn
        .call_serde::<LoadPluginOptions, Option<TransformerSetup>>(opts)
        .await
    }));
  }

  let mut transformer_setup = None;

  while let Some(res) = set.pop() {
    let result = res.await??;

    if let Some(existing) = &transformer_setup {
      if existing != &result {
        return Err(anyhow::anyhow!(
          "Plugin {} returned inconsistent state from multiple workers",
          plugin_node.package_name
        ));
      }
    } else {
      transformer_setup = Some(result);
    }
  }

  transformer_setup.ok_or(anyhow::anyhow!(
    "Plugin {} did complete setup correctly",
    plugin_node.package_name
  ))
}

impl NodejsRpcTransformerPlugin {
  #[tracing::instrument(level = "info", skip_all, fields(plugin = %plugin_node.package_name))]
  pub async fn new(
    nodejs_workers: Arc<NodeJsWorkerCollection>,
    ctx: &PluginContext,
    plugin_node: &PluginNode,
    package_manager: PackageManagerRef,
  ) -> Result<Self, anyhow::Error> {
    // Calculate Dev dep hash on seperate thread
    let dev_dep_hash = task::spawn_blocking({
      let plugin_node = plugin_node.clone();
      move || {
        package_manager.resolve_dev_dependency(
          &plugin_node.package_name,
          &plugin_node.resolve_from,
          // WARNING: Ignore startup invalidations for compiled as it has a bunch of
          // dynamic requires that aren't used. This allows compiled to be
          // cached but it's a bit dodgy.
          plugin_node.package_name == "@atlaspack/transformer-compiled",
        )
      }
    });

    let rpc_options = RpcPluginOptions {
      hmr_options: ctx.options.hmr_options.clone(),
      project_root: ctx.options.project_root.clone(),
      mode: ctx.options.mode.clone(),
      feature_flags: ctx.options.feature_flags.clone(),
    };

    let transformer_setup = setup_plugin(nodejs_workers.clone(), rpc_options, plugin_node).await?;

    let project_root = ctx.options.project_root.clone();

    let (conditions, cache_key) = if let Some(setup) = transformer_setup {
      let cache_key = if setup.disable_cache == Some(true) {
        tracing::info!(
          "Transformer {} has caching disabled via disableCache flag",
          plugin_node.package_name
        );
        CacheStatus::Uncachable
      } else {
        match dev_dep_hash.await??.hash {
          Some(dev_dep_hash) => {
            cache_key!(setup, dev_dep_hash, plugin_node, project_root)
          }
          None => CacheStatus::Uncachable,
        }
      };

      let conditions = Conditions::try_from(setup.conditions)?;
      tracing::debug!("Loaded transformer with conditions: {:?}", conditions);

      (conditions, cache_key)
    } else {
      tracing::warn!(
        "Plugin {} did not return any setup information, defaulting to no conditions and uncachable",
        plugin_node.package_name
      );
      (Conditions::default(), CacheStatus::Uncachable)
    };

    Ok(Self {
      nodejs_workers,
      project_root,
      plugin_node: plugin_node.clone(),
      conditions,
      cache_key,
    })
  }
}

impl CacheKey for NodejsRpcTransformerPlugin {
  fn cache_key(&self) -> Cow<'_, CacheStatus> {
    Cow::Borrowed(&self.cache_key)
  }
}

#[async_trait]
impl TransformerPlugin for NodejsRpcTransformerPlugin {
  fn id(&self) -> u64 {
    let mut hasher = IdentifierHasher::new();
    self.plugin_node.hash(&mut hasher);
    hasher.finish()
  }

  #[tracing::instrument(level = "trace", skip_all)]
  fn should_skip(&self, asset: &Asset) -> anyhow::Result<bool> {
    self.conditions.should_skip(asset)
  }

  async fn transform(&self, mut asset: Asset) -> Result<TransformResult, Error> {
    let code = std::mem::take(asset.code.get_mut());
    let source_map = match asset.map.as_mut() {
      Some(map) => Some(map.to_json(None)?),
      None => None,
    };

    let env_key = {
      let mut hasher = IdentifierHasher::new();
      asset.env.hash(&mut hasher);
      hasher.finish()
    };

    let worker = self.nodejs_workers.next_worker();
    let sent_environments = worker.sent_environments.clone();
    let shared_asset = Arc::new(asset);
    let key = &self.plugin_node.package_name;

    let outcome = worker
      .transformer_register_fn
      .call(
        {
          let asset = shared_asset.clone();
          let key = key.clone();
          move |env| {
            // This runs on the JS thread immediately before the worker is called, so the worker
            // has cached the environment by the time any later call for this key is mapped.
            let mut sent_environments = sent_environments.lock();
            let is_new_env = !sent_environments.contains(&env_key);

            let run_transformer_opts = env.to_js_value(&RpcTransformerOpts {
              key: &key,
              env_key: format!("{:016x}", env_key),
              env: is_new_env.then(|| asset.env.as_ref()),
              asset: RpcAssetView(&asset),
            })?;

            // An external buffer is used even for empty code, as `create_buffer(0)` panics.
            let contents = env.create_buffer_with_data(code)?;

            let map = if let Some(map) = source_map {
              env.create_string(&map)?.into_unknown()
            } else {
              env.get_undefined()?.into_unknown()
            };

            let args = vec![run_transformer_opts, contents.into_unknown(), map];
            sent_environments.insert(env_key);

            Ok(args)
          }
        },
        |env, return_value| {
          let return_value = JsObject::from_unknown(return_value)?;

          let transform_result = return_value.get_element::<JsUnknown>(0)?;
          let transform_result = env.from_js_value::<RpcAssetResult, _>(transform_result)?;

          let contents = return_value.get_element::<JsUnknown>(1)?;

          // If there was nothing returned from an asset transform, then the
          // buffer will be empty, which causes napi to panic. If it is empty,
          // the worker will return `null` instead of an empty buffer, which
          // means we can check for it here and use an empty Vec.
          let contents = if contents.is_buffer()? {
            JsBuffer::from_unknown(contents)?.into_value()?.to_vec()
          } else {
            vec![]
          };

          let map = return_value.get_element::<JsString>(2)?.into_utf8()?;
          let map = if map.is_empty() {
            None
          } else {
            Some(map.take())
          };

          let bailouts = return_value.get_element::<JsUnknown>(3)?;
          let bailouts = env.from_js_value::<Vec<String>, _>(bailouts)?;

          Ok((transform_result, contents, map, bailouts))
        },
      )
      .await;

    drop(worker);

    let asset = Arc::try_unwrap(shared_asset).unwrap_or_else(|asset| (*asset).clone());

    let (result, contents, map, cache_bailouts) = outcome.with_context(|| {
      format!(
        "Failed to transform asset '{}' with transformer '{}'",
        asset.file_path.display(),
        key
      )
    })?;

    let map = match map {
      Some(json) => {
        let json = String::from_utf8(json).context("Source map returned by transformer")?;
        Some(SourceMap::from_json(&self.project_root, &json)?)
      }
      None => asset.map,
    };

    // Extract meta fields into struct fields to match the serialization/deserialization behavior.
    // The JS transformer sets values in meta, but Rust serialization expects them as struct fields.
    // After deserialization these fields are extracted from meta, so we need to do the same here
    // to ensure cache validation succeeds (comparing computed vs cached values).
    let mut meta = result.meta;
    let extracted = extract_asset_meta_fields(&mut meta);

    let transformed_asset = Asset {
      id: result.id,
      code: Code::new(contents),
      bundle_behavior: result.bundle_behavior,
      file_path: result.file_path,
      file_type: result.file_type,
      map,
      meta,
      pipeline: result.pipeline,
      query: result.query,
      symbols: result.symbols,
      unique_key: result.unique_key,
      side_effects: result.side_effects,
      is_bundle_splittable: result.is_bundle_splittable,
      is_source: result.is_source,
      conditions: extracted.conditions,
      has_cjs_exports: extracted.has_cjs_exports,
      has_node_replacements: extracted.has_node_replacements,
      is_constant_module: extracted.is_constant_module,
      should_wrap: extracted.should_wrap,
      static_exports: extracted.static_exports,
      css_dependency_type: extracted.css_dependency_type,
      empty_file_star_reexport: extracted.empty_file_star_reexport,
      has_dependencies: extracted.has_dependencies,
      has_references: extracted.has_references,
      inline_type: extracted.inline_type,
      interpreter: extracted.interpreter,
      packaging_id: extracted.packaging_id,
      ..asset
    };

    let cache_bailout = !cache_bailouts.is_empty();
    if cache_bailout {
      tracing::debug!(
        "Transformer({}) bailout for asset '{}'\n{}",
        key,
        transformed_asset.file_path.display(),
        cache_bailouts
          .iter()
          .map(|b| format!("- {}", b))
          .collect::<Vec<String>>()
          .join("\n")
      );
    }

    Ok(TransformResult {
      // Adding dependencies from Node plugins isn't yet supported
      // TODO: Handle invalidations
      asset: transformed_asset,
      cache_bailout,
      ..Default::default()
    })
  }
}

/// This Asset mostly replicates the core Asset type however it only features
/// fields that can be modified by transformers
#[derive(PartialEq, Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcAssetResult {
  pub id: String,
  pub bundle_behavior: Option<BundleBehavior>,
  pub file_path: PathBuf,
  #[serde(rename = "type")]
  pub file_type: FileType,
  pub meta: JSONObject,
  pub pipeline: Option<String>,
  pub query: Option<String>,
  pub symbols: Option<Vec<Symbol>>,
  pub unique_key: Option<String>,
  pub side_effects: bool,
  pub is_bundle_splittable: bool,
  pub is_source: bool,
}

// This Environment mostly replicates the core Environment but makes everything
// optional as it is merged into the Asset Environment later.
// Similar to packages/core/types-internal/src/index.js#EnvironmnetOptions
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcEnvironmentResult {
  pub context: Option<EnvironmentContext>,
  pub engines: Option<Engines>,
  pub include_node_modules: Option<IncludeNodeModules>,
  pub is_library: Option<bool>,
  pub loc: Option<SourceLocation>,
  pub output_format: Option<OutputFormat>,
  pub should_scope_hoist: Option<bool>,
  pub should_optimize: Option<bool>,
  pub source_type: Option<SourceType>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RpcTransformerOpts<'a> {
  key: &'a str,
  /// The worker caches environments by this key, so `env` is only sent the first time a worker
  /// sees an environment
  env_key: String,
  #[serde(skip_serializing_if = "Option::is_none")]
  env: Option<&'a Environment>,
  asset: RpcAssetView<'a>,
}

/// Serializes the asset fields that the Node.js worker reads, with the same values as the
/// `Asset` serializer. `code` and `map` are sent separately and `env` is sent by key.
struct RpcAssetView<'a>(&'a Asset);

impl Serialize for RpcAssetView<'_> {
  fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
  where
    S: serde::Serializer,
  {
    use serde::ser::SerializeStruct;

    let asset = self.0;
    let mut state = serializer.serialize_struct("Asset", 13)?;
    state.serialize_field("bundleBehavior", &asset.bundle_behavior)?;
    state.serialize_field("filePath", &asset.file_path)?;
    state.serialize_field("id", &asset.id)?;
    state.serialize_field("isBundleSplittable", &asset.is_bundle_splittable)?;
    state.serialize_field("isSource", &asset.is_source)?;
    state.serialize_field("pipeline", &asset.pipeline)?;
    state.serialize_field("query", &asset.query)?;
    state.serialize_field("sideEffects", &asset.side_effects)?;
    state.serialize_field("stats", &asset.stats)?;
    state.serialize_field("symbols", &asset.symbols)?;
    state.serialize_field("type", &asset.file_type)?;
    if let Some(unique_key) = &asset.unique_key {
      state.serialize_field("uniqueKey", unique_key)?;
    }
    state.serialize_field("meta", &asset.serialized_meta())?;
    state.end()
  }
}

#[cfg(test)]
mod tests {
  use pretty_assertions::assert_eq;
  use serde_json::json;

  use super::*;

  #[test]
  fn rpc_asset_view_matches_asset_serialization_without_unused_fields() {
    let mut meta = JSONObject::new();
    meta.insert("custom".into(), json!({"nested": [1, 2]}));

    let asset = Asset {
      id: "asset-id".into(),
      file_path: PathBuf::from("/project/src/index.js"),
      file_type: FileType::Js,
      code: Code::from("ignored"),
      meta,
      query: Some("a=b".into()),
      unique_key: Some("unique".into()),
      symbols: Some(vec![Symbol {
        local: "local".into(),
        exported: "exported".into(),
        ..Symbol::default()
      }]),
      config_path: Some("config".into()),
      content_key: Some("content".into()),
      has_cjs_exports: true,
      packaging_id: Some("packaging".into()),
      ..Asset::default()
    };

    let mut expected = serde_json::to_value(&asset).unwrap();
    let expected_fields = expected.as_object_mut().unwrap();
    for unused in [
      "env",
      "configKeyPath",
      "configPath",
      "contentKey",
      "outputHash",
    ] {
      expected_fields.remove(unused);
    }

    assert_eq!(
      serde_json::to_value(RpcAssetView(&asset)).unwrap(),
      expected
    );
  }
}
