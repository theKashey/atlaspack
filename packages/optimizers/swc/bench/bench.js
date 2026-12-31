/* eslint-disable no-console */
// Benchmarks @atlaspack/optimizer-swc against packaged (unminified) bundles.
//
// Usage:
//   ATLASPACK_REGISTER_USE_SRC=true node packages/optimizers/swc/bench/bench.js <dir> [--runs N] [--concurrency N] [--no-map]
//
// <dir> must contain `*.js` files with sibling `*.js.map` files, e.g. the dist
// output of a production build with `optimize: false` and `sourceMap: true`.
// Each bundle goes through the optimizer exactly like PackagerRunner does
// (input map as an Atlaspack SourceMap, output map stringified afterwards).

// eslint-disable-next-line import/no-extraneous-dependencies
require('@atlaspack/babel-register');
const fs = require('fs');
const path = require('path');
const {performance} = require('perf_hooks');
const SourceMap = require('@atlaspack/source-map').default;
const optimizer = require('../src/SwcOptimizer.ts').default;

const CONFIG = Symbol.for('parcel-plugin-config');
const {optimize} = optimizer[CONFIG];

const args = process.argv.slice(2);
const dir = args[0];
const flag = (name, def) => {
  const i = args.indexOf(name);
  return i === -1 ? def : Number(args[i + 1]);
};
const runs = flag('--runs', 3);
const concurrency = flag('--concurrency', 1);
const withMap = !args.includes('--no-map');
const projectRoot = path.resolve(dir);

const files = fs
  .readdirSync(dir)
  .filter((f) => f.endsWith('.js'))
  .sort();

const inputs = files.map((name) => {
  const code = fs.readFileSync(path.join(dir, name), 'utf8');
  const mapPath = path.join(dir, name + '.map');
  const rawMap =
    withMap && fs.existsSync(mapPath)
      ? JSON.parse(fs.readFileSync(mapPath, 'utf8'))
      : null;
  return {name, code, rawMap};
});

async function runOne({name, code, rawMap}) {
  let map = null;
  if (rawMap) {
    map = new SourceMap(projectRoot);
    map.addVLQMap(rawMap);
  }
  const start = performance.now();
  const result = await optimize({
    contents: code,
    map,
    bundle: {
      name,
      env: {
        shouldOptimize: true,
        sourceMap: rawMap ? {} : null,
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
  return {optimizeMs, stringifyMs, codeSize: result.contents.length, mapSize};
}

async function runAll() {
  const results = new Array(inputs.length);
  let next = 0;
  const wallStart = performance.now();
  await Promise.all(
    Array.from({length: concurrency}, async () => {
      while (next < inputs.length) {
        const i = next++;
        results[i] = await runOne(inputs[i]);
      }
    }),
  );
  return {results, wallMs: performance.now() - wallStart};
}

(async () => {
  const all = [];
  for (let r = 0; r < runs; r++) {
    all.push(await runAll());
  }
  const best = (i, key) => Math.min(...all.map((a) => a.results[i][key]));
  let totals = {opt: 0, str: 0, code: 0, map: 0, input: 0};
  console.log(
    'bundle'.padEnd(28),
    'inKB'.padStart(8),
    'optMs'.padStart(8),
    'strMs'.padStart(8),
    'codeKB'.padStart(8),
    'mapKB'.padStart(8),
  );
  inputs.forEach((input, i) => {
    const res = all[0].results[i];
    const opt = best(i, 'optimizeMs');
    const str = best(i, 'stringifyMs');
    totals.opt += opt;
    totals.str += str;
    totals.code += res.codeSize;
    totals.map += res.mapSize;
    totals.input += input.code.length;
    console.log(
      input.name.slice(0, 28).padEnd(28),
      (input.code.length / 1024).toFixed(0).padStart(8),
      opt.toFixed(0).padStart(8),
      str.toFixed(0).padStart(8),
      (res.codeSize / 1024).toFixed(1).padStart(8),
      (res.mapSize / 1024).toFixed(0).padStart(8),
    );
  });
  console.log(
    'TOTAL'.padEnd(28),
    (totals.input / 1024).toFixed(0).padStart(8),
    totals.opt.toFixed(0).padStart(8),
    totals.str.toFixed(0).padStart(8),
    (totals.code / 1024).toFixed(1).padStart(8),
    (totals.map / 1024).toFixed(0).padStart(8),
  );
  console.log(
    `wall (best of ${runs}, concurrency ${concurrency}): ${Math.min(
      ...all.map((a) => a.wallMs),
    ).toFixed(0)}ms`,
  );
})();
