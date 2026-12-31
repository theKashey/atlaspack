/* eslint-disable no-console */
// Benchmarks @atlaspack/optimizer-swc against packaged (unminified) bundles.
//
// Usage:
//   node packages/optimizers/swc/bench/bench.js <dir> [options]
//
// Options:
//   --runs N         repeat the whole corpus N times, report the best (default 3)
//   --workers N      run in N worker threads sharing one libuv pool, like
//                    Atlaspack's default threads backend (default 0 = main thread)
//   --concurrency N  in-flight optimize calls per thread (default 1)
//   --optimizer P    optimizer source to load (default ../src/SwcOptimizer.ts)
//   --no-map         ignore input source maps
//
// <dir> must contain `*.js` files with sibling `*.js.map` files, e.g. the dist
// output of a production build with `optimize: false` and `sourceMap: true`.
// Each bundle goes through the optimizer like PackagerRunner does: the input
// map is an Atlaspack SourceMap and the output map is stringified afterwards.
// Set UV_THREADPOOL_SIZE to change the libuv pool that runs swc.

// eslint-disable-next-line import/no-extraneous-dependencies
require('@atlaspack/babel-register');
const fs = require('fs');
const path = require('path');
const {performance} = require('perf_hooks');
const {
  Worker,
  isMainThread,
  parentPort,
  workerData,
} = require('worker_threads');
const SourceMap = require('@atlaspack/source-map').default;

const CONFIG = Symbol.for('parcel-plugin-config');

function parseArgs(argv) {
  const flag = (name, def) => {
    const i = argv.indexOf(name);
    return i === -1 ? def : argv[i + 1];
  };
  return {
    dir: path.resolve(argv[0]),
    runs: Number(flag('--runs', 3)),
    workers: Number(flag('--workers', 0)),
    concurrency: Number(flag('--concurrency', 1)),
    optimizer: path.resolve(
      flag('--optimizer', path.join(__dirname, '../src/SwcOptimizer.ts')),
    ),
    withMap: !argv.includes('--no-map'),
  };
}

function listBundles(dir) {
  return fs
    .readdirSync(dir)
    .filter((f) => f.endsWith('.js'))
    .sort();
}

async function optimizeOne(optimize, opts, name) {
  const projectRoot = opts.dir;
  const code = fs.readFileSync(path.join(projectRoot, name), 'utf8');
  const mapPath = path.join(projectRoot, name + '.map');
  let map = null;
  if (opts.withMap && fs.existsSync(mapPath)) {
    map = new SourceMap(projectRoot);
    map.addVLQMap(JSON.parse(fs.readFileSync(mapPath, 'utf8')));
  }

  const start = performance.now();
  const result = await optimize({
    contents: code,
    map,
    bundle: {
      name,
      env: {
        shouldOptimize: true,
        sourceMap: map ? {} : null,
        outputFormat: 'esmodule',
      },
    },
    config: undefined,
    options: {projectRoot},
    getSourceMapReference: () => name + '.map',
    logger: console,
  });
  const optimizeMs = performance.now() - start;

  let mapSize = 0;
  const stringifyStart = performance.now();
  if (result.map) {
    const str = await result.map.stringify({
      file: name + '.map',
      rootDir: projectRoot,
      inlineSources: true,
      format: 'string',
    });
    mapSize = str.length;
  }
  const stringifyMs = performance.now() - stringifyStart;
  return {
    name,
    inputSize: code.length,
    optimizeMs,
    stringifyMs,
    codeSize: result.contents.length,
    mapSize,
  };
}

// Threads pull bundle indexes from a shared counter so they split the corpus
// dynamically, like the worker farm does.
async function drain(opts, bundles, counter) {
  const {optimize} = require(opts.optimizer).default[CONFIG];
  const results = [];
  await Promise.all(
    Array.from({length: opts.concurrency}, async () => {
      for (;;) {
        const i = Atomics.add(counter, 0, 1);
        if (i >= bundles.length) return;
        results.push(await optimizeOne(optimize, opts, bundles[i]));
      }
    }),
  );
  return results;
}

async function runOnce(opts, bundles) {
  const counter = new Int32Array(new SharedArrayBuffer(4));
  const start = performance.now();
  let results;
  if (opts.workers > 0) {
    const perWorker = await Promise.all(
      Array.from(
        {length: opts.workers},
        () =>
          new Promise((resolve, reject) => {
            const w = new Worker(__filename, {
              workerData: {opts, bundles, counter},
            });
            w.once('message', resolve);
            w.once('error', reject);
          }),
      ),
    );
    results = perWorker.flat();
  } else {
    results = await drain(opts, bundles, counter);
  }
  return {results, wallMs: performance.now() - start};
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const bundles = listBundles(opts.dir);
  const runs = [];
  for (let r = 0; r < opts.runs; r++) {
    runs.push(await runOnce(opts, bundles));
  }

  const byName = new Map();
  for (const {results} of runs) {
    for (const res of results) {
      const prev = byName.get(res.name);
      byName.set(res.name, {
        ...res,
        optimizeMs: Math.min(res.optimizeMs, prev?.optimizeMs ?? Infinity),
        stringifyMs: Math.min(res.stringifyMs, prev?.stringifyMs ?? Infinity),
      });
    }
  }

  const row = (name, input, opt, str, code, map) =>
    console.log(
      name.slice(0, 28).padEnd(28),
      String(input).padStart(8),
      String(opt).padStart(8),
      String(str).padStart(8),
      String(code).padStart(10),
      String(map).padStart(10),
    );
  const kb = (n) => (n / 1024).toFixed(1);
  const totals = {input: 0, opt: 0, str: 0, code: 0, map: 0};
  const verbose = bundles.length <= 20;
  row('bundle', 'inKB', 'optMs', 'strMs', 'codeKB', 'mapKB');
  for (const name of bundles) {
    const r = byName.get(name);
    totals.input += r.inputSize;
    totals.opt += r.optimizeMs;
    totals.str += r.stringifyMs;
    totals.code += r.codeSize;
    totals.map += r.mapSize;
    if (verbose) {
      row(
        name,
        kb(r.inputSize),
        r.optimizeMs.toFixed(0),
        r.stringifyMs.toFixed(0),
        kb(r.codeSize),
        kb(r.mapSize),
      );
    }
  }
  row(
    `TOTAL (${bundles.length} bundles)`,
    kb(totals.input),
    totals.opt.toFixed(0),
    totals.str.toFixed(0),
    kb(totals.code),
    kb(totals.map),
  );
  const walls = runs.map((r) => r.wallMs).sort((a, b) => a - b);
  console.log(
    `wall: best ${walls[0].toFixed(0)}ms, median ${walls[
      Math.floor(walls.length / 2)
    ].toFixed(0)}ms (runs ${opts.runs}, workers ${opts.workers}, ` +
      `concurrency ${opts.concurrency}, UV_THREADPOOL_SIZE ${
        process.env.UV_THREADPOOL_SIZE ?? 'default'
      })`,
  );
}

if (isMainThread) {
  main().catch((err) => {
    console.error(err);
    process.exitCode = 1;
  });
} else {
  drain(workerData.opts, workerData.bundles, workerData.counter).then(
    (results) => parentPort.postMessage(results),
  );
}
