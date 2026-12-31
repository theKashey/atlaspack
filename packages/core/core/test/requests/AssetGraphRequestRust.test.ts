import assert from 'assert';
import {getAssetGraph} from '../../src/requests/AssetGraphRequestRust';
import {createEnvironment} from '../../src/Environment';
import {fromEnvironmentId} from '../../src/EnvironmentManager';
import {DEFAULT_FEATURE_FLAGS, setFeatureFlags} from '@atlaspack/feature-flags';

describe('AssetGraphRequestRust -> getAssetGraph', function () {
  it('should create a valid AssetGraph', () => {
    const {assetGraph} = getAssetGraph(getSerializedGraph());

    const indexAsset = assetGraph.getNodeByContentKey('79c128d4f549c408');
    const libraryDep = assetGraph.getNodeByContentKey('cfe74f65a41af1a7');

    if (indexAsset?.type !== 'asset') return assert(false);
    if (libraryDep?.type !== 'dependency') return assert(false);

    assert.equal(indexAsset.value.filePath, '/index.ts');
    assert.equal(libraryDep.value.specifier, './library');
    assert.deepEqual(
      indexAsset.value.dependencies.get('cfe74f65a41af1a7')?.specifier,
      './library',
    );

    const indexAssetNodeId =
      assetGraph.getNodeIdByContentKey('79c128d4f549c408');
    const libraryDepNodeId =
      assetGraph.getNodeIdByContentKey('cfe74f65a41af1a7');
    assert.deepEqual(assetGraph.getNodeIdsConnectedFrom(indexAssetNodeId), [
      libraryDepNodeId,
    ]);
  });

  it('should resolve environments from the environments table', () => {
    const inline = getAssetGraph(getSerializedGraph()).assetGraph;
    const serializedWithTable = withEnvironmentTable(getSerializedGraph());
    const withTable = getAssetGraph(serializedWithTable).assetGraph;

    assert.equal(serializedWithTable.environments.length, 2);
    assert.equal(withTable.nodes.length, inline.nodes.length);

    let envNodes = 0;
    for (const node of inline.nodes) {
      if (node?.type !== 'asset' && node?.type !== 'dependency') continue;

      const tableNode = withTable.getNodeByContentKey(node.id);
      assert.equal(tableNode?.type, node.type);
      assert.deepEqual(tableNode?.value.env, node.value.env);
      envNodes++;
    }
    assert.equal(envNodes, 6);
  });

  it('should give each node its own environment object without environment deduplication', () => {
    const {assetGraph} = getAssetGraph(
      withEnvironmentTable(getSerializedGraph()),
    );

    const indexAsset = assetGraph.getNodeByContentKey('79c128d4f549c408');
    const libraryAsset = assetGraph.getNodeByContentKey('13fc7969eb974fe3');
    if (indexAsset?.type !== 'asset') return assert(false);
    if (libraryAsset?.type !== 'asset') return assert(false);

    assert.equal(typeof indexAsset.value.env, 'object');
    assert.notStrictEqual(indexAsset.value.env, libraryAsset.value.env);
    assert.deepEqual(indexAsset.value.env, libraryAsset.value.env);
  });

  it('should share environment ids with environment deduplication', () => {
    setFeatureFlags({...DEFAULT_FEATURE_FLAGS, environmentDeduplication: true});
    try {
      const {assetGraph} = getAssetGraph(
        withEnvironmentTable(getSerializedGraph()),
      );

      const indexAsset = assetGraph.getNodeByContentKey('79c128d4f549c408');
      const libraryAsset = assetGraph.getNodeByContentKey('13fc7969eb974fe3');
      if (indexAsset?.type !== 'asset') return assert(false);
      if (libraryAsset?.type !== 'asset') return assert(false);

      assert.equal(typeof indexAsset.value.env, 'string');
      assert.equal(indexAsset.value.env, libraryAsset.value.env);
    } finally {
      setFeatureFlags(DEFAULT_FEATURE_FLAGS);
    }
  });
});

function withEnvironmentTable(
  serializedGraph: ReturnType<typeof getSerializedGraph>,
) {
  const environments: Array<string> = [];
  const toIndex = (env: unknown) => {
    const json = JSON.stringify(env);
    let index = environments.indexOf(json);
    if (index === -1) {
      index = environments.push(json) - 1;
    }
    return index;
  };

  const nodes = serializedGraph.nodes.map((json) => {
    const node = JSON.parse(json);
    if (node.type === 'asset') {
      node.value.env = toIndex(node.value.env);
    } else if (node.type === 'dependency') {
      node.value.dependency.env = toIndex(node.value.dependency.env);
    }
    return JSON.stringify(node);
  });

  return {...serializedGraph, nodes, environments};
}

function getSerializedGraph() {
  let nodes = [
    {
      type: 'root',
    },
    {
      type: 'dependency',
      value: {
        id: 'b01a088f112fa82f',
        dependency: {
          bundleBehavior: null,
          env: structuredClone(
            fromEnvironmentId(
              createEnvironment({
                context: 'browser',
                engines: {
                  browsers: [
                    'last 1 Chrome version',
                    'last 1 Safari version',
                    'last 1 Firefox version',
                    'last 1 Edge version',
                  ],
                },
                includeNodeModules: true,
                isLibrary: false,
                loc: null,
                outputFormat: 'global',
                shouldScopeHoist: true,
                shouldOptimize: false,
                sourceMap: {},
                sourceType: 'module',
              }),
            ),
          ),
          loc: null,
          meta: {},
          pipeline: null,
          priority: 0,
          range: null,
          resolveFrom: null,
          sourceAssetId: null,
          sourcePath: null,
          specifier: '/index.html',
          specifierType: 2,
          symbols: null,
          target: {
            distDir: '/dist',
            distEntry: null,
            env: structuredClone(
              fromEnvironmentId(
                createEnvironment({
                  context: 'browser',
                  engines: {
                    browsers: [
                      'last 1 Chrome version',
                      'last 1 Safari version',
                      'last 1 Firefox version',
                      'last 1 Edge version',
                    ],
                  },
                  includeNodeModules: true,
                  isLibrary: false,
                  loc: null,
                  outputFormat: 'global',
                  shouldScopeHoist: true,
                  shouldOptimize: false,
                  sourceMap: {},
                  sourceType: 'module',
                }),
              ),
            ),
            loc: null,
            name: 'default',
            publicUrl: '/',
          },
          isEntry: true,
          isOptional: false,
          needsStableName: true,
          shouldWrap: false,
          isEsm: false,
          placeholder: null,
        },
      },
      has_deferred: false,
    },
    {
      type: 'asset',
      value: {
        id: 'e2056518260d7dc7',
        bundleBehavior: 1,
        env: structuredClone(
          fromEnvironmentId(
            createEnvironment({
              context: 'browser',
              engines: {
                browsers: [
                  'last 1 Chrome version',
                  'last 1 Safari version',
                  'last 1 Firefox version',
                  'last 1 Edge version',
                ],
              },
              includeNodeModules: true,
              isLibrary: false,
              loc: null,
              outputFormat: 'global',
              shouldScopeHoist: true,
              shouldOptimize: false,
              sourceMap: {},
              sourceType: 'module',
            }),
          ),
        ),
        filePath: '/index.html',
        type: 'html',
        meta: {},
        pipeline: null,
        query: null,
        stats: {
          size: 93,
          time: 2,
        },
        symbols: null,
        sideEffects: true,
        isBundleSplittable: true,
        isSource: true,
        hasCjsExports: false,
        staticExports: false,
        shouldWrap: false,
        hasNodeReplacements: false,
        isConstantModule: false,
        conditions: [],
        configPath: null,
        configKeyPath: null,
      },
    },
    {
      type: 'dependency',
      value: {
        id: 'aece0f57a78d1ef8',
        dependency: {
          bundleBehavior: null,
          env: structuredClone(
            fromEnvironmentId(
              createEnvironment({
                context: 'browser',
                engines: {
                  browsers: [
                    'last 1 Chrome version',
                    'last 1 Safari version',
                    'last 1 Firefox version',
                    'last 1 Edge version',
                  ],
                },
                includeNodeModules: true,
                isLibrary: false,
                loc: null,
                outputFormat: 'esmodule',
                shouldScopeHoist: true,
                shouldOptimize: false,
                sourceMap: {},
                sourceType: 'module',
              }),
            ),
          ),
          loc: null,
          meta: {},
          pipeline: null,
          priority: 1,
          range: null,
          resolveFrom: null,
          sourceAssetId: 'e2056518260d7dc7',
          sourcePath: '/index.html',
          specifier: './index.ts',
          specifierType: 2,
          sourceAssetType: 'html',
          symbols: null,
          target: null,
          isEntry: false,
          isOptional: false,
          needsStableName: false,
          shouldWrap: false,
          isEsm: true,
          placeholder: null,
        },
      },
      has_deferred: false,
    },
    {
      type: 'asset',
      value: {
        id: '79c128d4f549c408',
        bundleBehavior: null,
        env: structuredClone(
          fromEnvironmentId(
            createEnvironment({
              context: 'browser',
              engines: {
                browsers: [
                  'last 1 Chrome version',
                  'last 1 Safari version',
                  'last 1 Firefox version',
                  'last 1 Edge version',
                ],
              },
              includeNodeModules: true,
              isLibrary: false,
              loc: null,
              outputFormat: 'esmodule',
              shouldScopeHoist: true,
              shouldOptimize: false,
              sourceMap: {},
              sourceType: 'module',
            }),
          ),
        ),
        filePath: '/index.ts',
        type: 'js',
        meta: {
          hasCJSExports: false,
          staticExports: true,
          shouldWrap: false,
          id: 'cc346b5b74d3d478',
        },
        pipeline: null,
        query: null,
        stats: {
          size: 121,
          time: 39,
        },
        symbols: [],
        sideEffects: true,
        isBundleSplittable: true,
        isSource: true,
        hasCjsExports: false,
        staticExports: true,
        shouldWrap: false,
        hasNodeReplacements: false,
        isConstantModule: false,
        conditions: [],
        configPath: null,
        configKeyPath: null,
      },
    },
    {
      type: 'dependency',
      value: {
        id: 'cfe74f65a41af1a7',
        dependency: {
          bundleBehavior: null,
          env: structuredClone(
            fromEnvironmentId(
              createEnvironment({
                context: 'browser',
                engines: {
                  browsers: [
                    'last 1 Chrome version',
                    'last 1 Safari version',
                    'last 1 Firefox version',
                    'last 1 Edge version',
                  ],
                },
                includeNodeModules: true,
                isLibrary: false,
                loc: null,
                outputFormat: 'esmodule',
                shouldScopeHoist: true,
                shouldOptimize: false,
                sourceMap: {},
                sourceType: 'module',
              }),
            ),
          ),
          loc: {
            filePath: '/index.ts',
            start: {
              line: 1,
              column: 21,
            },
            end: {
              line: 1,
              column: 32,
            },
          },
          meta: {
            kind: 'Import',
          },
          pipeline: null,
          priority: 0,
          range: null,
          resolveFrom: null,
          sourceAssetId: 'cc346b5b74d3d478',
          sourcePath: '/index.ts',
          specifier: './library',
          specifierType: 0,
          sourceAssetType: 'ts',
          symbols: [
            {
              local:
                '$cc346b5b74d3d478$import$b83d1a328c413a1a$2e2bcd8739ae039',
              exported: 'default',
              loc: {
                filePath: '/index.ts',
                start: {
                  line: 1,
                  column: 8,
                },
                end: {
                  line: 1,
                  column: 15,
                },
              },
              isWeak: false,
              isEsmExport: false,
              selfReferenced: false,
            },
          ],
          target: null,
          isEntry: false,
          isOptional: false,
          needsStableName: false,
          shouldWrap: false,
          isEsm: true,
          placeholder: null,
        },
      },
      has_deferred: false,
    },
    {
      type: 'asset',
      value: {
        id: '13fc7969eb974fe3',
        bundleBehavior: null,
        env: structuredClone(
          fromEnvironmentId(
            createEnvironment({
              context: 'browser',
              engines: {
                browsers: [
                  'last 1 Chrome version',
                  'last 1 Safari version',
                  'last 1 Firefox version',
                  'last 1 Edge version',
                ],
              },
              includeNodeModules: true,
              isLibrary: false,
              loc: null,
              outputFormat: 'esmodule',
              shouldScopeHoist: true,
              shouldOptimize: false,
              sourceMap: {},
              sourceType: 'module',
            }),
          ),
        ),
        filePath: '/library.ts',
        type: 'js',
        meta: {
          hasCJSExports: false,
          staticExports: true,
          shouldWrap: false,
          id: '579fff58dabc69a5',
        },
        pipeline: null,
        query: null,
        stats: {
          size: 58,
          time: 1,
        },
        symbols: [
          {
            local: '$579fff58dabc69a5$export$2e2bcd8739ae039',
            exported: 'default',
            loc: {
              filePath: '/library.ts',
              start: {
                line: 1,
                column: 1,
              },
              end: {
                line: 1,
                column: 26,
              },
            },
            isWeak: false,
            isEsmExport: true,
            selfReferenced: false,
          },
        ],
        sideEffects: true,
        isBundleSplittable: true,
        isSource: true,
        hasCjsExports: false,
        staticExports: true,
        shouldWrap: false,
        hasNodeReplacements: false,
        isConstantModule: false,
        conditions: [],
        configPath: null,
        configKeyPath: null,
      },
    },
  ];

  return {
    edges: [0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6],
    nodes: nodes.map((n) => JSON.stringify(n)),
    updates: [],
  };
}
