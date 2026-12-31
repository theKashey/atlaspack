/* eslint-disable no-console */
// Packaging benchmark. Builds the project (warm after the first run), then
// packages every bundle in-process with PackagerRunner, the code path that
// packager workers run. Each round starts from a fresh copy of the bundle
// graph made with the worker-farm serializer, as a worker would receive it.
//
// Usage (from the repo root, after `yarn build-native-release && yarn build:gulp`):
//   node scripts/bench-packaging/generate.js /tmp/pkg-app
//   node scripts/bench-packaging/bench.js /tmp/pkg-app [--rounds N] [--out file.json]
//
// Add --cpu-prof (a node flag) to profile.

const path = require('path');
const fs = require('fs');
const crypto = require('crypto');

function parseArgs(argv) {
  let opts = {projectDir: null, rounds: 3, out: null};
  for (let i = 0; i < argv.length; i++) {
    let arg = argv[i];
    if (arg === '--rounds') opts.rounds = Number(argv[++i]);
    else if (arg === '--out') opts.out = argv[++i];
    else opts.projectDir = path.resolve(arg);
  }
  if (!opts.projectDir) throw new Error('Usage: bench.js <projectDir>');
  return opts;
}

const FEATURE_FLAGS = {
  conditionalBundlingApi: true,
  graphReuseVisitedSets: true,
  bundleGraphHashFast: true,
};

async function main() {
  let opts = parseArgs(process.argv.slice(2));
  // Built output by default (run `yarn build:gulp` after changes). With
  // ATLASPACK_REGISTER_USE_SRC=true and babel-register, load sources instead.
  let dir = process.env.ATLASPACK_REGISTER_USE_SRC === 'true' ? 'src' : 'lib';
  let src = (pkg, file = 'index') => require(`${pkg}/${dir}/${file}`);
  let {Atlaspack} = src('@atlaspack/core');
  let {NodeFS} = src('@atlaspack/fs');
  let InternalBundleGraph = src('@atlaspack/core', 'BundleGraph').default;
  let {bundleGraphToInternalBundleGraph} = src(
    '@atlaspack/core',
    'public/BundleGraph',
  );
  let PackagerRunner = src('@atlaspack/core', 'PackagerRunner').default;
  let {AtlaspackConfig} = src('@atlaspack/core', 'AtlaspackConfig');
  let {loadAtlaspackConfig} = src(
    '@atlaspack/core',
    'requests/AtlaspackConfigRequest',
  );
  let {serialize, deserialize} = src('@atlaspack/build-cache');

  let start = Date.now();
  let atlaspack = new Atlaspack({
    entries: [path.join(opts.projectDir, 'index.js')],
    projectRoot: opts.projectDir,
    defaultConfig: require.resolve('@atlaspack/config-default'),
    cacheDir: path.join(opts.projectDir, '.parcel-cache'),
    mode: 'production',
    shouldDisableCache: false,
    shouldContentHash: true,
    defaultTargetOptions: {
      shouldScopeHoist: true,
      shouldOptimize: false,
      sourceMaps: true,
      distDir: path.join(opts.projectDir, 'dist'),
    },
    featureFlags: FEATURE_FLAGS,
    inputFS: new NodeFS(),
    outputFS: new NodeFS(),
  });

  let event = await atlaspack.run();
  let buildMs = Date.now() - start;
  let bundleGraph = bundleGraphToInternalBundleGraph(event.bundleGraph);
  let options = atlaspack._getResolvedAtlaspackOptions();
  let {config} = await loadAtlaspackConfig(options);
  let atlaspackConfig = new AtlaspackConfig(config, options);

  let allBundles = bundleGraph.getBundles();
  let assetCount = 0;
  bundleGraph._graph.nodes.forEach((n) => {
    if (n?.type === 'asset') assetCount++;
  });
  console.log(
    `build ${buildMs}ms, ${allBundles.length} bundles, ${assetCount} assets, ${bundleGraph._graph.nodes.length} graph nodes`,
  );

  let rounds = [];
  let outputs = null;
  for (let round = 0; round < opts.rounds; round++) {
    // Same transfer a packager worker gets: v8 serialize, then deserialize.
    let t0 = process.hrtime.bigint();
    let buf = serialize(bundleGraph);
    let t1 = process.hrtime.bigint();
    let graph = deserialize(buf);
    let t2 = process.hrtime.bigint();
    if (!(graph instanceof InternalBundleGraph)) {
      throw new Error('Expected a BundleGraph');
    }
    // As runPackage does in a worker (absent on older versions).
    graph.enableReadOnlyCaches?.();
    let bundles = graph.getBundles();

    let roundOutputs = {};
    let packOptions = {...options, shouldDisableCache: true};
    for (let bundle of bundles) {
      let runner = new PackagerRunner({
        config: atlaspackConfig,
        options: packOptions,
        report: () => {},
        previousDevDeps: new Map(),
        previousInvalidations: [],
      });
      let {bundleInfo} = await runner.run(graph, bundle, []);
      let mapHash = '';
      let map = await options.cache.getBlob(bundleInfo.cacheKeys.map).then(
        (b) => b,
        () => null,
      );
      if (map != null) {
        mapHash = crypto.createHash('sha1').update(map).digest('hex');
      }
      roundOutputs[bundle.name ?? bundle.id] = {
        hash: bundleInfo.hash,
        size: bundleInfo.size,
        mapHash,
      };
    }
    let t3 = process.hrtime.bigint();
    let r = {
      serializeMs: Number(t1 - t0) / 1e6,
      deserializeMs: Number(t2 - t1) / 1e6,
      packageMs: Number(t3 - t2) / 1e6,
      graphBytes: buf.length,
    };
    rounds.push(r);
    console.log(
      `round ${round}: package ${r.packageMs.toFixed(0)}ms, serialize ${r.serializeMs.toFixed(0)}ms, deserialize ${r.deserializeMs.toFixed(0)}ms, graph ${(r.graphBytes / 1e6).toFixed(1)}MB`,
    );
    if (outputs == null) {
      outputs = roundOutputs;
    } else if (JSON.stringify(outputs) !== JSON.stringify(roundOutputs)) {
      throw new Error(`Round ${round} output differs from round 0`);
    }
  }

  let digest = crypto
    .createHash('sha1')
    .update(JSON.stringify(outputs))
    .digest('hex');
  let packageMs = rounds.map((r) => r.packageMs).sort((a, b) => a - b);
  console.log(
    `median package ${packageMs[Math.floor(packageMs.length / 2)].toFixed(0)}ms, min ${packageMs[0].toFixed(0)}ms, output digest ${digest}`,
  );
  if (opts.out) {
    fs.writeFileSync(
      opts.out,
      JSON.stringify({rounds, digest, outputs}, null, 2),
    );
  }
  process.exit(0);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
