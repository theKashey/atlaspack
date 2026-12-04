use atlaspack_plugin_optimizer_unused_requires::UnusedRequiresOptimizer;
use atlaspack_swc_runner::runner::{RunWithTransformationOptions, run_visit_with_options};
use napi::{Env, JsObject};
use napi_derive::napi;
use swc_core::atoms::Atom;

#[napi(object)]
pub struct UnusedRequiresOptimizerInput {
  pub code: String,
  pub source_maps: bool,
  pub side_effect_free_module_ids: Vec<String>,
  pub removable_module_ids: Vec<String>,
}

#[napi(object)]
pub struct UnusedRequiresOptimizerResult {
  pub code: String,
  /// Unset when nothing was removed, in which case `code` is the input unchanged
  pub source_map: Option<String>,
  pub removed_requires: u32,
  pub removed_modules: u32,
}

#[napi]
pub fn run_unused_requires_optimizer(
  input: UnusedRequiresOptimizerInput,
) -> napi::Result<UnusedRequiresOptimizerResult> {
  let UnusedRequiresOptimizerInput {
    code,
    source_maps,
    side_effect_free_module_ids,
    removable_module_ids,
  } = input;

  let result = run_visit_with_options(
    RunWithTransformationOptions {
      code: &code,
      minify: true,
      ..Default::default()
    },
    |_| {
      UnusedRequiresOptimizer::new(
        side_effect_free_module_ids
          .into_iter()
          .map(Atom::from)
          .collect(),
        removable_module_ids.into_iter().map(Atom::from).collect(),
      )
    },
  )
  .map_err(|err| {
    napi::Error::from_reason(format!(
      "[napi] Failed to run unused requires optimizer: {}",
      err
    ))
  })?;

  let removed_requires = result.visitor.removed_requires() as u32;
  let removed_modules = result.visitor.removed_modules().len() as u32;
  if removed_requires == 0 && removed_modules == 0 {
    return Ok(UnusedRequiresOptimizerResult {
      code,
      source_map: None,
      removed_requires,
      removed_modules,
    });
  }

  Ok(UnusedRequiresOptimizerResult {
    code: result.output_code,
    source_map: if source_maps {
      let source_map = String::from_utf8(result.source_map).map_err(|err| {
        napi::Error::from_reason(format!("[napi] Invalid utf-8 source map output: {}", err))
      })?;
      Some(source_map)
    } else {
      None
    },
    removed_requires,
    removed_modules,
  })
}

/// Runs in the rayon thread pool
#[napi]
pub fn run_unused_requires_optimizer_async(
  env: Env,
  input: UnusedRequiresOptimizerInput,
) -> napi::Result<JsObject> {
  let (deferred, promise) = env.create_deferred()?;

  rayon::spawn(move || match run_unused_requires_optimizer(input) {
    Ok(result) => {
      deferred.resolve(move |_env| Ok(result));
    }
    Err(err) => {
      deferred.reject(napi::Error::new(
        napi::Status::GenericFailure,
        format!("[napi] Failed to run unused requires optimizer: {}", err),
      ));
    }
  });

  Ok(promise)
}
