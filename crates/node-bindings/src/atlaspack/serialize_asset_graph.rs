use std::collections::HashMap;
use std::sync::Arc;

use napi::{Env, JsObject};
use rayon::iter::{IndexedParallelIterator, IntoParallelRefIterator, ParallelIterator};
use serde::{Serialize, Serializer};

use anyhow::anyhow;

use atlaspack_core::asset_graph::{
  AssetGraph, AssetGraphNode, DependencyState, FinalizedSymbolTracker, UsedSymbol,
};
use atlaspack_core::types::{Asset, Dependency, Environment};

/// Returns
/// ```typescript
/// type SerializedAssetGraph = {
///   edges: Array<number>,
///   nodes: Array<JsBuffer>,
///   updates: Array<JsBuffer>,
///   // Asset and dependency nodes reference their environment by index into this table
///   environments: Array<JsBuffer>,
///   safeToSkipBundling: boolean,
///   hadPreviousGraph: boolean,
/// }
/// ```
#[tracing::instrument(level = "info", skip_all)]
pub fn serialize_asset_graph(
  env: &Env,
  symbol_tracker: Option<&FinalizedSymbolTracker>,
  asset_graph: &AssetGraph,
  had_previous_graph: bool,
) -> anyhow::Result<JsObject> {
  let mut napi_asset_graph = env.create_object()?;
  let mut environments = EnvironmentTable::default();

  let new_nodes: Vec<&AssetGraphNode> = asset_graph.new_nodes().collect();
  let new_node_envs = environments.index_nodes(&new_nodes)?;
  let updated_nodes: Vec<&AssetGraphNode> = asset_graph.updated_nodes().collect();
  let updated_node_envs = environments.index_nodes(&updated_nodes)?;

  napi_asset_graph.set_named_property(
    "nodes",
    serialize_asset_graph_nodes(env, symbol_tracker, asset_graph, &new_nodes, &new_node_envs)?,
  )?;

  napi_asset_graph.set_named_property(
    "updates",
    serialize_asset_graph_nodes(
      env,
      symbol_tracker,
      asset_graph,
      &updated_nodes,
      &updated_node_envs,
    )?,
  )?;

  napi_asset_graph.set_named_property("environments", to_js_buffers(env, environments.entries)?)?;

  if !asset_graph.safe_to_skip_bundling {
    napi_asset_graph.set_named_property("edges", asset_graph.edges())?;
  }

  napi_asset_graph.set_named_property("safeToSkipBundling", asset_graph.safe_to_skip_bundling)?;
  napi_asset_graph.set_named_property("hadPreviousGraph", had_previous_graph)?;

  Ok(napi_asset_graph)
}

fn serialize_asset_graph_nodes(
  env: &Env,
  symbol_tracker: Option<&FinalizedSymbolTracker>,
  asset_graph: &AssetGraph,
  nodes: &[&AssetGraphNode],
  node_envs: &[u32],
) -> anyhow::Result<JsObject> {
  // Serialize graph nodes in parallel
  let serialized_nodes = nodes
    .par_iter()
    .zip(node_envs.par_iter())
    .map(|(item, env_index)| serialize_node(symbol_tracker, asset_graph, item, *env_index))
    .collect::<anyhow::Result<Vec<_>>>()?;

  to_js_buffers(env, serialized_nodes)
}

fn serialize_node(
  symbol_tracker: Option<&FinalizedSymbolTracker>,
  asset_graph: &AssetGraph,
  node: &AssetGraphNode,
  env_index: u32,
) -> anyhow::Result<Vec<u8>> {
  Ok(serde_json::to_vec(&match node {
    AssetGraphNode::Root => SerializedAssetGraphNode::Root,
    AssetGraphNode::Entry => SerializedAssetGraphNode::Entry,
    AssetGraphNode::Asset(asset) => SerializedAssetGraphNode::Asset {
      value: WithEnvIndex {
        value: asset.as_ref(),
        env: env_index,
      },
    },
    AssetGraphNode::Dependency(dependency) => {
      let Some(dep_node_id) = asset_graph.get_node_id_by_content_key(&dependency.id()) else {
        return Err(anyhow!(
          "Dependency node not found for id: {}",
          dependency.id()
        ));
      };

      let dep_state = asset_graph.get_dependency_state(dep_node_id);

      let used_symbols_up: Option<Vec<&UsedSymbol>> = symbol_tracker
        .and_then(|tracker| tracker.get_used_symbols_for_dependency(&dependency.id))
        .map(|u| u.values().collect());

      SerializedAssetGraphNode::Dependency {
        value: SerializedDependency {
          id: dependency.id(),
          dependency: WithEnvIndex {
            value: dependency.as_ref(),
            env: env_index,
          },
        },
        has_deferred: *dep_state == DependencyState::Deferred,
        used_symbols_up,
      }
    }
  })?)
}

fn to_js_buffers(env: &Env, buffers: Vec<Vec<u8>>) -> anyhow::Result<JsObject> {
  // Collect the results into a JavaScript Array
  // TODO NAPI3 allows removing this
  let mut js_buffers = env.create_array_with_length(buffers.len())?;

  for (i, bytes) in buffers.into_iter().enumerate() {
    let js_buffer = env.create_buffer_with_data(bytes)?;
    js_buffers.set_element(i as u32, js_buffer.into_unknown())?;
  }

  Ok(js_buffers)
}

/// Distinct serialized environments of the graph's assets and dependencies.
///
/// Most nodes share a handful of environments, so sending each one once instead of inline
/// with every node removes most of the JSON the JavaScript side has to parse.
#[derive(Default)]
struct EnvironmentTable {
  /// Fast path for nodes sharing the same `Arc<Environment>`
  by_ptr: HashMap<*const Environment, u32>,
  /// Environments are deduplicated by their exact serialized form so that the
  /// JavaScript side reconstructs exactly what inline serialization would send
  by_json: HashMap<Vec<u8>, u32>,
  entries: Vec<Vec<u8>>,
}

impl EnvironmentTable {
  /// Returns the environment index for each node. Nodes without an environment get `u32::MAX`.
  fn index_nodes(&mut self, nodes: &[&AssetGraphNode]) -> anyhow::Result<Vec<u32>> {
    nodes
      .iter()
      .map(|node| match node {
        AssetGraphNode::Asset(asset) => self.index_of(&asset.env),
        AssetGraphNode::Dependency(dependency) => self.index_of(&dependency.env),
        AssetGraphNode::Root | AssetGraphNode::Entry => Ok(u32::MAX),
      })
      .collect()
  }

  fn index_of(&mut self, env: &Arc<Environment>) -> anyhow::Result<u32> {
    // Pointers stay valid because the graph holding these Arcs outlives the table
    let ptr = Arc::as_ptr(env);
    if let Some(index) = self.by_ptr.get(&ptr) {
      return Ok(*index);
    }

    let json = serde_json::to_vec(env.as_ref())?;
    let index = match self.by_json.get(&json) {
      Some(index) => *index,
      None => {
        let index = u32::try_from(self.entries.len())?;
        self.entries.push(json.clone());
        self.by_json.insert(json, index);
        index
      }
    };

    self.by_ptr.insert(ptr, index);
    Ok(index)
  }
}

struct WithEnvIndex<'a, T> {
  value: &'a T,
  env: u32,
}

impl Serialize for WithEnvIndex<'_, Asset> {
  fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
    self.value.serialize_with_env(serializer, &self.env)
  }
}

impl Serialize for WithEnvIndex<'_, Dependency> {
  fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
    self.value.serialize_with_env(serializer, &self.env)
  }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SerializedDependency<'a> {
  id: String,
  dependency: WithEnvIndex<'a, Dependency>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum SerializedAssetGraphNode<'a> {
  Root,
  Entry,
  Asset {
    value: WithEnvIndex<'a, Asset>,
  },
  Dependency {
    value: SerializedDependency<'a>,
    has_deferred: bool,
    used_symbols_up: Option<Vec<&'a UsedSymbol>>,
  },
}

#[cfg(test)]
mod tests {
  use super::*;

  use atlaspack_core::types::{DependencyBuilder, EnvironmentContext, Priority, SpecifierType};
  use pretty_assertions::assert_eq;
  use serde_json::Value;

  fn inline_json(node: &AssetGraphNode, asset_graph: &AssetGraph) -> Value {
    let mut table = EnvironmentTable::default();
    let env_index = table.index_nodes(&[node]).unwrap()[0];
    let mut value: Value =
      serde_json::from_slice(&serialize_node(None, asset_graph, node, env_index).unwrap()).unwrap();

    let env_slot = match node {
      AssetGraphNode::Asset(_) => &mut value["value"]["env"],
      _ => &mut value["value"]["dependency"]["env"],
    };
    *env_slot = serde_json::from_slice(&table.entries[env_index as usize]).unwrap();
    value
  }

  #[test]
  fn environment_table_dedupes_equal_environments() {
    let browser = Arc::new(Environment::default());
    let browser_copy = Arc::new(Environment::default());
    let node = Arc::new(Environment {
      context: EnvironmentContext::Node,
      ..Environment::default()
    });

    let mut table = EnvironmentTable::default();
    let indexes = [&browser, &browser_copy, &node, &browser]
      .into_iter()
      .map(|env| table.index_of(env).unwrap())
      .collect::<Vec<_>>();

    assert_eq!(indexes, vec![0, 0, 1, 0]);
    assert_eq!(
      table.entries,
      vec![
        serde_json::to_vec(browser.as_ref()).unwrap(),
        serde_json::to_vec(node.as_ref()).unwrap(),
      ]
    );
  }

  #[test]
  fn nodes_with_resolved_env_index_match_inline_serialization() {
    let env = Arc::new(Environment {
      context: EnvironmentContext::Node,
      ..Environment::default()
    });

    let mut asset_graph = AssetGraph::new();
    let asset = Arc::new(Asset {
      id: "asset-id".to_string(),
      env: env.clone(),
      ..Asset::default()
    });
    let dependency = Arc::new(
      DependencyBuilder::default()
        .env(env.clone())
        .specifier("./a.js".to_string())
        .specifier_type(SpecifierType::Esm)
        .priority(Priority::Sync)
        .build(),
    );
    asset_graph.add_asset(asset.clone(), false);
    asset_graph.add_dependency(dependency.clone(), false);

    assert_eq!(
      inline_json(&AssetGraphNode::Asset(asset.clone()), &asset_graph),
      serde_json::json!({ "type": "asset", "value": serde_json::to_value(asset.as_ref()).unwrap() })
    );
    assert_eq!(
      inline_json(
        &AssetGraphNode::Dependency(dependency.clone()),
        &asset_graph
      ),
      serde_json::json!({
        "type": "dependency",
        "value": {
          "id": dependency.id(),
          "dependency": serde_json::to_value(dependency.as_ref()).unwrap(),
        },
        "has_deferred": false,
        "used_symbols_up": null,
      })
    );
  }
}
