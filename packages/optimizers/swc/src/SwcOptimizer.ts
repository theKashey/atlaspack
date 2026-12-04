import nullthrows from 'nullthrows';
import {transform} from '@swc/core';
import {Optimizer} from '@atlaspack/plugin';
import type {Asset, BundleGraph, NamedBundle} from '@atlaspack/types';
import {blobToString, stripAnsi} from '@atlaspack/utils';
import SourceMap from '@atlaspack/source-map';
import ThrowableDiagnostic, {escapeMarkdown} from '@atlaspack/diagnostic';
import {getFeatureFlag} from '@atlaspack/feature-flags';
import {runUnusedRequiresOptimizerAsync} from '@atlaspack/rust';
import path from 'path';

/**
 * Requires of `sideEffects: false` assets can be dropped when their result is
 * unused. Registrations can be dropped for assets of this bundle that nothing
 * outside the bundle can require.
 */
function getUnusedRequireCandidates(
  bundle: NamedBundle,
  bundleGraph: BundleGraph<NamedBundle>,
): {sideEffectFreeModuleIds: Array<string>; removableModuleIds: Array<string>} {
  let sideEffectFree = new Set<string>();
  let removable: Array<string> = [];
  let entries = new Set(bundle.getEntryAssets().map((asset) => asset.id));

  // The packager only emits a by-id `parcelRequire` for an asset in another
  // bundle when that bundle has a dependency on the asset but does not contain
  // it. Bundles that contain the asset register their own copy, so being
  // duplicated across bundles is not a reference.
  let isRequiredFromOtherBundles = (asset: Asset) =>
    bundleGraph
      .getIncomingDependencies(asset)
      .some((dependency) =>
        bundleGraph
          .getBundlesWithDependency(dependency)
          .some((other) => other.id !== bundle.id && !other.hasAsset(asset)),
      );

  bundle.traverseAssets((asset) => {
    let publicId = bundleGraph.getAssetPublicId(asset);
    if (!asset.sideEffects) {
      sideEffectFree.add(publicId);
    }
    if (!entries.has(asset.id) && !isRequiredFromOtherBundles(asset)) {
      removable.push(publicId);
    }
    for (let dependency of bundleGraph.getDependencies(asset)) {
      let resolved = bundleGraph.getResolvedAsset(dependency, bundle);
      if (resolved && !resolved.sideEffects) {
        sideEffectFree.add(bundleGraph.getAssetPublicId(resolved));
      }
    }
  });

  // Entries are required for their effect, which must never be dropped.
  for (let entry of bundle.getEntryAssets()) {
    sideEffectFree.delete(bundleGraph.getAssetPublicId(entry));
  }

  return {
    sideEffectFreeModuleIds: [...sideEffectFree],
    removableModuleIds: removable,
  };
}

export default new Optimizer({
  async loadConfig({config, options}) {
    let userConfig = await config.getConfigFrom(
      path.join(options.projectRoot, 'index'),
      ['.terserrc', '.terserrc.js', '.terserrc.cjs', '.terserrc.mjs'],
    );

    return userConfig?.contents;
  },
  async optimize({
    contents,
    map: originalMap,
    bundle,
    bundleGraph,
    config: userConfig,
    options,
    getSourceMapReference,
  }) {
    if (!bundle.env.shouldOptimize) {
      return {contents, map: originalMap};
    }

    let code = await blobToString(contents);
    let result;
    try {
      result = await transform(code, {
        jsc: {
          target: 'es2022',
          minify: {
            mangle: true,
            compress: true,
            // @ts-expect-error TS2698
            ...userConfig,
            toplevel:
              bundle.env.outputFormat === 'esmodule' ||
              bundle.env.outputFormat === 'commonjs',
            module: bundle.env.outputFormat === 'esmodule',
          },
        },
        minify: true,
        sourceMaps: !!bundle.env.sourceMap,
        configFile: false,
        swcrc: false,
      });
    } catch (err: any) {
      // SWC doesn't give us nice error objects, so we need to parse the message.
      let message = escapeMarkdown(
        (
          stripAnsi(err.message)
            .split('\n')
            .find((line) => line.trim().length > 0) || ''
        )
          .trim()
          .replace(/^(×|x)\s+/, ''),
      );
      let location = err.message.match(/(?:╭─|,-)\[(\d+):(\d+)\]/);
      if (location) {
        let line = Number(location[1]);
        let col = Number(location[1]);
        let mapping = originalMap?.findClosestMapping(line, col);
        if (mapping && mapping.original && mapping.source) {
          let {source, original} = mapping;
          let filePath = path.resolve(options.projectRoot, source);
          throw new ThrowableDiagnostic({
            diagnostic: {
              message,
              origin: '@atlaspack/optimizer-swc',
              codeFrames: [
                {
                  language: 'js',
                  filePath,
                  codeHighlights: [{start: original, end: original}],
                },
              ],
            },
          });
        }

        let loc = {
          line: line,
          column: col,
        };

        throw new ThrowableDiagnostic({
          diagnostic: {
            message,
            origin: '@atlaspack/optimizer-swc',
            codeFrames: [
              {
                language: 'js',
                filePath: undefined,
                code,
                codeHighlights: [{start: loc, end: loc}],
              },
            ],
          },
        });
      }

      throw err;
    }

    let sourceMap = null;
    let minifiedContents: string = nullthrows(result.code);
    let resultMap = result.map;
    if (resultMap) {
      sourceMap = new SourceMap(options.projectRoot);
      sourceMap.addVLQMap(JSON.parse(resultMap));
      if (originalMap) {
        sourceMap.extends(originalMap);
      }
    }

    if (getFeatureFlag('unusedRequireRemoval') && bundle.env.shouldScopeHoist) {
      let {sideEffectFreeModuleIds, removableModuleIds} =
        getUnusedRequireCandidates(bundle, bundleGraph);
      let removal = await runUnusedRequiresOptimizerAsync({
        code: minifiedContents,
        sourceMaps: !!bundle.env.sourceMap,
        sideEffectFreeModuleIds,
        removableModuleIds,
      });
      minifiedContents = removal.code;
      if (removal.sourceMap != null && sourceMap != null) {
        let removalMap = new SourceMap(options.projectRoot);
        removalMap.addVLQMap(JSON.parse(removal.sourceMap));
        removalMap.extends(sourceMap);
        sourceMap = removalMap;
      }
    }

    if (sourceMap) {
      let sourcemapReference = await getSourceMapReference(sourceMap);
      if (sourcemapReference) {
        minifiedContents += `\n//# sourceMappingURL=${sourcemapReference}\n`;
      }
    }

    return {contents: minifiedContents, map: sourceMap};
  },
}) as Optimizer<unknown, unknown>;
