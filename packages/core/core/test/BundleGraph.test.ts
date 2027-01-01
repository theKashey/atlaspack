import assert from 'assert';
import BundleGraph, {bundleGraphEdgeTypes} from '../src/BundleGraph';
import {ContentGraph} from '@atlaspack/graph';
import {Hash, hashString} from '@atlaspack/rust';
import {DEFAULT_FEATURE_FLAGS, setFeatureFlags} from '@atlaspack/feature-flags';
import {DEFAULT_ENV, DEFAULT_TARGETS} from './test-utils';
import AssetGraph, {nodeFromAssetGroup} from '../src/AssetGraph';
import {createAsset as _createAsset, AssetOptions} from '../src/assetUtils';
import {createDependency as _createDependency} from '../src/Dependency';
import {toProjectPath} from '../src/projectPath';

function createAsset(opts: AssetOptions) {
  return _createAsset('/', opts);
}

function createDependency(opts: any) {
  return _createDependency('/', opts);
}

const id1 = '0123456789abcdef0123456789abcdef';
const id2 = '9876543210fedcba9876543210fedcba';

describe('BundleGraph', () => {
  it('assigns publicIds to assets', () => {
    let bundleGraph = BundleGraph.fromAssetGraph(
      createMockAssetGraph([id1, id2]),
      false,
    );
    assert.deepEqual(
      getAssets(bundleGraph).map((a: any) => bundleGraph.getAssetPublicId(a)),
      ['296TI', '4DGUq'],
    );
  });

  it('uses a longer publicId if there is a collision', () => {
    let bundleGraph = BundleGraph.fromAssetGraph(
      createMockAssetGraph([id1, id1.slice(0, 16) + '7' + id1.slice(17)]),
      false,
    );
    assert.deepEqual(
      getAssets(bundleGraph).map((a: any) => bundleGraph.getAssetPublicId(a)),
      ['296TI', '296TII'],
    );
  });

  describe('getContentHash', () => {
    [false, true].forEach((bundleGraphHashFast) => {
      describe(`bundleGraphHashFast ${String(bundleGraphHashFast)}`, () => {
        beforeEach(() => {
          setFeatureFlags({...DEFAULT_FEATURE_FLAGS, bundleGraphHashFast});
        });

        afterEach(() => {
          setFeatureFlags({...DEFAULT_FEATURE_FLAGS});
        });

        it('uses the fast walk only when the flag is on', () => {
          let g = new ContentGraphBuilder();
          let bundle = g.bundle('b', []);
          let a1 = g.asset('a1', 'h1');
          g.edge(bundle, a1);
          g.edge(bundle, a1, bundleGraphEdgeTypes.contains);
          let bundleGraph = g.build();

          assert.equal(
            bundleGraph.getContentHash(g.bundles[0]),
            hashString('p1:a1:h1'),
          );
          assert.equal(
            bundleGraph._contentHashEpoch,
            bundleGraphHashFast ? 1 : 0,
          );
        });

        it('hashes contained assets in entry order, then depth-first', () => {
          let g = new ContentGraphBuilder();
          let [a1, a2, a3, a4, a5, a6, a7] = [1, 2, 3, 4, 5, 6, 7].map((i) =>
            g.asset(`a${i}`, i === 1 ? null : `h${i}`),
          );
          let [d1, d2, d3, d4, d5] = [1, 2, 3, 4, 5].map((i) =>
            g.dependency(`d${i}`),
          );
          let bundle = g.bundle('b', ['a2', 'a1']);
          g.edge(bundle, a1);
          g.edge(bundle, a3);
          g.edge(bundle, a2);
          g.edge(a1, d1);
          g.edge(d1, a4);
          g.edge(a2, d2);
          g.edge(a2, d5);
          g.edge(d2, a4);
          g.edge(a4, d3);
          g.edge(d3, a5);
          g.edge(a5, d4);
          g.edge(d4, a6);
          g.edge(d5, a7);
          for (let node of [a1, a2, a3, a4, a6, a7, d1, d2, d3, d4]) {
            g.edge(bundle, node, bundleGraphEdgeTypes.contains);
          }

          let bundleGraph = g.build();
          let parts = ['p2:a2:h2', 'p4:a4:h4', 'p1:a1:', 'p3:a3:h3'];
          let streamed = new Hash();
          for (let part of parts) {
            streamed.writeString(part);
          }
          let expected = streamed.finish();

          assert.equal(hashString(parts.join('')), expected);
          assert.equal(bundleGraph.getContentHash(g.bundles[0]), expected);
          assert.equal(stockContentHash(bundleGraph, g.bundles[0]), expected);
        });

        it('matches the traverseAssets definition on random graphs', () => {
          let random = mulberry32(0x5eed);
          for (let round = 0; round < 300; round++) {
            let g = randomGraph(random, round % 3 === 0 ? 3 : 30);
            let bundleGraph = g.build();
            let check = () => {
              for (let bundle of g.bundles) {
                assert.equal(
                  bundleGraph.getContentHash(bundle),
                  stockContentHash(bundleGraph, bundle),
                  `round ${round}, bundle ${bundle.id}`,
                );
              }
            };
            check();

            // Grow the graph after the scratch arrays were sized, then hash again.
            extendRandomGraph(random, g, 20);
            bundleGraph._bundleContentHashes.clear();
            check();
          }
        });

        it('returns the cached hash until it is invalidated', () => {
          let g = new ContentGraphBuilder();
          let bundle = g.bundle('b', []);
          let a1 = g.asset('a1', 'h1');
          g.edge(bundle, a1);
          g.edge(bundle, a1, bundleGraphEdgeTypes.contains);
          let bundleGraph = g.build();

          let first = bundleGraph.getContentHash(g.bundles[0]);
          g.asset('a2', 'h2');
          g.edge(bundle, g.graph.getNodeIdByContentKey('a2'));
          g.edge(
            bundle,
            g.graph.getNodeIdByContentKey('a2'),
            bundleGraphEdgeTypes.contains,
          );
          assert.equal(bundleGraph.getContentHash(g.bundles[0]), first);

          bundleGraph._bundleContentHashes.delete('b');
          assert.equal(
            hashString('p1:a1:h1p2:a2:h2'),
            bundleGraph.getContentHash(g.bundles[0]),
          );
        });
      });
    });
  });

  describe('getReferencedAssets', () => {
    it('matches a traversal from every sibling bundle on random graphs', () => {
      let random = mulberry32(0xbead);
      let referencedCount = 0;
      for (let round = 0; round < 200; round++) {
        let bundleGraph = randomBundleGraph(random, 10 + (round % 40));
        let bundles = bundleGraph._graph.nodes.flatMap((node: any) =>
          node?.type === 'bundle' ? [node.value] : [],
        );
        for (let bundle of bundles) {
          let expected = stockReferencedAssets(bundleGraph, bundle);
          let actual = bundleGraph.getReferencedAssets(bundle);
          assert.deepEqual(
            [...actual].map((a) => a.id).sort(),
            [...expected].map((a) => a.id).sort(),
            `round ${round}, bundle ${bundle.id}`,
          );
          referencedCount += actual.size;
        }
      }
      assert(referencedCount > 0);
    });
  });
});

describe('BundleGraph read-only caches', () => {
  it('resolve symbols the same as without caches on random graphs', () => {
    let random = mulberry32(0xcafe);
    let symbols = ['e0', 'e1', 'e2', 'e3', 'default', '*', 'missing'];
    let resolutions = 0;
    for (let round = 0; round < 100; round++) {
      let {opts, assets, bundles} = randomSymbolGraph(random, 6 + (round % 10));
      let uncached = new BundleGraph(opts);
      let cached = new BundleGraph(opts);
      cached.enableReadOnlyCaches();

      let describe = (r: any) => ({...r, asset: r.asset.id});
      // Twice, so the second pass is served from the caches.
      for (let pass = 0; pass < 2; pass++) {
        for (let boundary of [null, ...bundles]) {
          for (let asset of assets) {
            for (let symbol of symbols) {
              assert.deepEqual(
                describe(cached.getSymbolResolution(asset, symbol, boundary)),
                describe(uncached.getSymbolResolution(asset, symbol, boundary)),
                `round ${round}, ${asset.id} ${symbol} in ${boundary?.id}`,
              );
              resolutions++;
            }
          }
        }
      }
    }
    assert(resolutions > 0);
  });
});

// Assets whose dependencies only point at later assets (so reexports can't
// cycle), with reexported, renamed, wildcard, non-static and excluded
// dependencies, and two bundles containing random subsets of the assets.
function randomSymbolGraph(random: () => number, size: number) {
  let graph: ContentGraph<any, number> = new ContentGraph();
  let pick = <T>(list: Array<T>): T => list[Math.floor(random() * list.length)];
  let assets: Array<any> = [];
  let assetNodeIds: Array<number> = [];
  for (let i = 0; i < size; i++) {
    let id = `a${i}`;
    let assetSymbols = new Map<string, any>();
    for (let k = 0; k < 4; k++) {
      if (random() < 0.8) {
        let local = random() < 0.5 ? `$a${i}$v${k}` : `$a${i}$r${pick([0, 1])}`;
        assetSymbols.set(`e${k}`, {local, loc: {k}});
      }
    }
    if (random() < 0.2) {
      assetSymbols.set('*', {local: `$a${i}$exports`, loc: null});
    }
    let value = {id, symbols: random() < 0.05 ? null : assetSymbols};
    assets.push(value);
    assetNodeIds.push(
      graph.addNodeByContentKey(id, {id, type: 'asset', value}),
    );
  }

  for (let i = 0; i < size - 1; i++) {
    let count = Math.floor(random() * 8);
    for (let n = 0; n < count; n++) {
      let id = `a${i}d${n}`;
      let depSymbols: Map<string, any> | null = null;
      if (random() < 0.9) {
        depSymbols = new Map();
        if (random() < 0.2) {
          depSymbols.set('*', {local: '*', loc: null});
        }
        for (let m = 0; m < 3; m++) {
          depSymbols.set(pick(['e0', 'e1', 'e2', 'e3', 'default']), {
            local:
              random() < 0.6 ? `$a${i}$r${pick([0, 1])}` : `$a${i}$x${n}${m}`,
            loc: null,
          });
        }
      }
      let depNodeId = graph.addNodeByContentKey(id, {
        id,
        type: 'dependency',
        value: {id, symbols: depSymbols, meta: {hasExportStar: random() < 0.1}},
        excluded: random() < 0.1,
      });
      graph.addEdge(assetNodeIds[i], depNodeId);
      let target = i + 1 + Math.floor(random() * (size - i - 1));
      if (random() < 0.95) {
        graph.addEdge(depNodeId, assetNodeIds[target]);
      }
    }
  }

  let bundles: Array<any> = [];
  for (let b = 0; b < 2; b++) {
    let id = `b${b}`;
    let value = {id};
    bundles.push(value);
    let bundleNodeId = graph.addNodeByContentKey(id, {
      id,
      type: 'bundle',
      value,
    });
    for (let assetNodeId of assetNodeIds) {
      if (random() < 0.6) {
        graph.addEdge(bundleNodeId, assetNodeId, bundleGraphEdgeTypes.contains);
      }
    }
  }

  return {
    opts: {
      graph,
      publicIdByAssetId: new Map(),
      assetPublicIds: new Set<string>(),
      bundleContentHashes: new Map(),
      conditions: new Map(),
    },
    assets,
    bundles,
  };
}

// Reference definition of getReferencedAssets: check every candidate asset
// against every bundle reachable from each sibling bundle.
function stockReferencedAssets(bundleGraph: BundleGraph, bundle: any) {
  let referencedAssets = new Set<any>();
  let assetDependenciesMap = new Map<any, Array<any>>();
  bundleGraph.traverseAssets(bundle, (asset) => {
    if (bundleGraph.isAssetReferencedFastCheck(bundle, asset) === true) {
      referencedAssets.add(asset);
      return;
    }
    let dependencies = bundleGraph._graph
      .getNodeIdsConnectedTo(bundleGraph._graph.getNodeIdByContentKey(asset.id))
      .map((id) => bundleGraph._graph.getNode(id))
      .filter((node: any) => node.type === 'dependency')
      .map((node: any) => node.value);
    if (dependencies.length > 0) {
      assetDependenciesMap.set(asset, dependencies);
    }
  });

  let siblingBundles = new Set(
    bundleGraph
      .getBundleGroupsContainingBundle(bundle)
      .flatMap((bundleGroup) =>
        bundleGraph.getBundlesInBundleGroup(bundleGroup, {includeInline: true}),
      ),
  );
  let visitedBundles = new Set();
  for (let referencer of siblingBundles) {
    bundleGraph.traverseBundles((descendant, _, actions) => {
      if (descendant.id === bundle.id) {
        return;
      }
      if (visitedBundles.has(descendant)) {
        actions.skipChildren();
        return;
      }
      visitedBundles.add(descendant);
      if (
        descendant.type !== bundle.type ||
        (descendant.env as any).context !== (bundle.env as any).context
      ) {
        return;
      }
      for (let [asset, dependencies] of assetDependenciesMap) {
        if (
          !bundleGraph.bundleHasAsset(descendant, asset) &&
          dependencies.some((dependency) =>
            bundleGraph.bundleHasDependency(descendant, dependency),
          )
        ) {
          referencedAssets.add(asset);
        }
      }
    }, referencer);
  }
  return referencedAssets;
}

// Bundles of two types and two contexts in bundle groups, with references
// between bundles (including cycles), lazy dependencies and assets that are
// contained in several bundles.
function randomBundleGraph(random: () => number, size: number): BundleGraph {
  let graph: ContentGraph<any, number> = new ContentGraph();
  let pick = <T>(list: Array<T>): T => list[Math.floor(random() * list.length)];
  let target = {name: 't', distDir: '/dist'};
  let envs = [{context: 'browser'}, {context: 'web-worker'}];

  let assets: Array<number> = [];
  let dependencies: Array<number> = [];
  for (let i = 0; i < size; i++) {
    let id = `a${i}`;
    assets.push(
      graph.addNodeByContentKey(id, {id, type: 'asset', value: {id}}),
    );
    let depId = `d${i}`;
    let r = random();
    dependencies.push(
      graph.addNodeByContentKey(depId, {
        id: depId,
        type: 'dependency',
        value: {
          id: depId,
          priority: r < 0.1 ? 2 : 0,
          specifierType: r < 0.05 ? 2 : 0,
        },
      }),
    );
  }
  for (let i = 0; i < size * 2; i++) {
    graph.addEdge(pick(assets), pick(dependencies));
    let dep = pick(dependencies);
    let asset = pick(assets);
    graph.addEdge(dep, asset);
    if (random() < 0.2) {
      graph.addEdge(dep, asset, bundleGraphEdgeTypes.references);
    }
  }

  let bundles: Array<number> = [];
  let bundleCount = Math.max(2, Math.floor(size / 4));
  for (let i = 0; i < bundleCount; i++) {
    let id = `b${i}`;
    bundles.push(
      graph.addNodeByContentKey(id, {
        id,
        type: 'bundle',
        value: {
          id,
          type: random() < 0.8 ? 'js' : 'css',
          env: random() < 0.85 ? envs[0] : envs[1],
          target,
          entryAssetIds: [],
          bundleBehavior: random() < 0.1 ? 0 : null,
        },
      }),
    );
  }

  let groups: Array<number> = [];
  for (let i = 0; i < Math.max(1, bundleCount / 3); i++) {
    let entryAssetId = `a${i}`;
    let id = 'bundle_group:' + target.name + entryAssetId;
    groups.push(
      graph.addNodeByContentKey(id, {
        id,
        type: 'bundle_group',
        value: {target, entryAssetId},
      }),
    );
  }

  for (let bundle of bundles) {
    graph.addEdge(pick(groups), bundle, bundleGraphEdgeTypes.bundle);
    if (random() < 0.4) {
      graph.addEdge(bundle, pick(groups), bundleGraphEdgeTypes.bundle);
    }
    if (random() < 0.4) {
      graph.addEdge(bundle, pick(bundles), bundleGraphEdgeTypes.references);
    }
    let roots = 1 + Math.floor(random() * 3);
    for (let j = 0; j < roots; j++) {
      graph.addEdge(bundle, pick(assets));
    }
    for (let node of [...assets, ...dependencies]) {
      if (random() < 0.3) {
        graph.addEdge(bundle, node, bundleGraphEdgeTypes.contains);
      }
    }
  }

  return new BundleGraph({
    graph,
    publicIdByAssetId: new Map(),
    assetPublicIds: new Set(),
    bundleContentHashes: new Map(),
    conditions: new Map(),
  });
}

// The content hash as defined by traverseAssets: one streamed part per asset.
function stockContentHash(bundleGraph: BundleGraph, bundle: any): string {
  let hash = new Hash();
  bundleGraph.traverseAssets(bundle, (asset) => {
    hash.writeString(
      [bundleGraph.getAssetPublicId(asset), asset.id, asset.outputHash].join(
        ':',
      ),
    );
  });
  return hash.finish();
}

class ContentGraphBuilder {
  graph: ContentGraph<any, number> = new ContentGraph();
  publicIdByAssetId: Map<string, string> = new Map();
  bundles: Array<any> = [];
  assets: Array<number> = [];
  dependencies: Array<number> = [];
  others: Array<number> = [];

  asset(id: string, outputHash: string | null | undefined): number {
    this.publicIdByAssetId.set(id, 'p' + id.slice(1));
    let nodeId = this.graph.addNodeByContentKey(id, {
      id,
      type: 'asset',
      value: {id, outputHash},
    });
    this.assets.push(nodeId);
    return nodeId;
  }

  dependency(id: string): number {
    let nodeId = this.graph.addNodeByContentKey(id, {
      id,
      type: 'dependency',
      value: {id},
    });
    this.dependencies.push(nodeId);
    return nodeId;
  }

  bundleGroup(id: string): number {
    let nodeId = this.graph.addNodeByContentKey(id, {
      id,
      type: 'bundle_group',
      value: {},
    });
    this.others.push(nodeId);
    return nodeId;
  }

  bundle(id: string, entryAssetIds: Array<string>): number {
    let value = {id, entryAssetIds};
    this.bundles.push(value);
    return this.graph.addNodeByContentKey(id, {id, type: 'bundle', value});
  }

  edge(from: number, to: number, type: number = bundleGraphEdgeTypes.null) {
    this.graph.addEdge(from, to, type);
  }

  build(): BundleGraph {
    return new BundleGraph({
      graph: this.graph,
      publicIdByAssetId: this.publicIdByAssetId,
      assetPublicIds: new Set(this.publicIdByAssetId.values()),
      bundleContentHashes: new Map(),
      conditions: new Map(),
    });
  }
}

function mulberry32(seed: number): () => number {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function randomGraph(random: () => number, size: number): ContentGraphBuilder {
  let g = new ContentGraphBuilder();
  extendRandomGraph(random, g, size);
  return g;
}

// Adds assets, dependencies, bundle groups and bundles, with edges that may form
// cycles and may point back at nodes added earlier.
function extendRandomGraph(
  random: () => number,
  g: ContentGraphBuilder,
  size: number,
) {
  let pick = (list: Array<number>) => list[Math.floor(random() * list.length)];
  let start = g.assets.length;
  for (let i = 0; i < size; i++) {
    let r = random();
    let n = start + i;
    g.asset(`a${n}`, r < 0.1 ? null : r < 0.2 ? undefined : `h${n}`);
    g.dependency(`d${n}`);
    if (random() < 0.2) {
      g.bundleGroup(`g${n}`);
    }
  }
  for (let i = 0; i < size * 2; i++) {
    g.edge(pick(g.assets), pick(g.dependencies));
    let target = random() < 0.1 && g.others.length ? g.others : g.assets;
    g.edge(pick(g.dependencies), pick(target));
    if (g.others.length) {
      g.edge(pick(g.others), pick(g.assets));
    }
  }
  for (let i = 0; i < Math.max(1, size / 6); i++) {
    let bundle = g.bundle(`b${g.bundles.length}`, []);
    let entryAssetIds = g.bundles[g.bundles.length - 1].entryAssetIds;
    let roots = Math.floor(random() * 5);
    for (let j = 0; j < roots; j++) {
      let asset = pick(g.assets);
      g.edge(bundle, asset);
      if (random() < 0.6) {
        entryAssetIds.push(g.graph.getNode(asset).id);
      }
    }
    if (random() < 0.2) {
      entryAssetIds.push('not-in-graph');
    }
    for (let node of [...g.assets, ...g.dependencies, ...g.others]) {
      if (random() < 0.6) {
        g.edge(bundle, node, bundleGraphEdgeTypes.contains);
      }
    }
  }
}

function getAssets(bundleGraph: any) {
  let assets: Array<any> = [];
  bundleGraph.traverse((node: any) => {
    if (node.type === 'asset') {
      assets.push(node.value);
    }
  });
  return assets;
}

const stats = {size: 0, time: 0} as const;
function createMockAssetGraph(ids: [string, string]) {
  let graph = new AssetGraph();
  graph.setRootConnections({entries: [toProjectPath('/', '/index')]});

  graph.resolveEntry(
    toProjectPath('/', '/index'),
    [
      {
        filePath: toProjectPath('/', '/path/to/index/src/main.js'),
        packagePath: toProjectPath('/', '/path/to/index'),
      },
    ],
    '1',
  );
  graph.resolveTargets(
    {
      filePath: toProjectPath('/', '/path/to/index/src/main.js'),
      packagePath: toProjectPath('/', '/path/to/index'),
    },
    DEFAULT_TARGETS,
    '2',
  );

  let dep = createDependency({
    specifier: 'path/to/index/src/main.js',
    specifierType: 'url',
    env: DEFAULT_ENV,
    target: DEFAULT_TARGETS[0],
  });
  let sourcePath = '/index.js';
  let filePath = toProjectPath('/', sourcePath);
  let req = {filePath, env: DEFAULT_ENV};
  graph.resolveDependency(dep, nodeFromAssetGroup(req).value, '3');

  let dep1 = createDependency({
    specifier: 'dependent-asset-1',
    specifierType: 'esm',
    env: DEFAULT_ENV,
    sourcePath,
  });

  let assets = [
    createAsset({
      id: ids[0],
      code: null,
      filePath,
      type: 'js',
      isSource: true,
      stats,
      dependencies: new Map([['dep1', dep1]]),
      env: DEFAULT_ENV,
    }),
    createAsset({
      id: ids[1],
      code: null,
      filePath,
      type: 'js',
      isSource: true,
      stats,
      dependencies: new Map([['dep1', dep1]]),
      env: DEFAULT_ENV,
    }),
  ];
  graph.resolveAssetGroup(req, assets, '4');

  return graph;
}
