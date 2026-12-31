/* eslint-disable no-console */
// Generates a large synthetic ESM/CJS app for benchmarking the JS packaging
// path (scope hoisting). Output is deterministic for a given seed and size.
//
// Usage: node scripts/bench-packaging/generate.js <outDir> [--libs N]
//   [--modules N] [--features N] [--pages N] [--seed N]

const fs = require('fs');
const path = require('path');

function parseArgs(argv) {
  let opts = {
    outDir: null,
    libs: 80,
    modules: 40,
    features: 4000,
    pages: 1200,
    seed: 1,
  };
  for (let i = 0; i < argv.length; i++) {
    let arg = argv[i];
    if (arg.startsWith('--')) {
      opts[arg.slice(2)] = Number(argv[++i]);
    } else {
      opts.outDir = arg;
    }
  }
  if (!opts.outDir) {
    throw new Error('Usage: generate.js <outDir> [--libs N] ...');
  }
  return opts;
}

function mulberry32(a) {
  return function () {
    let t = (a += 0x6d2b79f5);
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function generate(opts) {
  let rand = mulberry32(opts.seed);
  let randInt = (n) => Math.floor(rand() * n);
  // Skewed towards low indices so some modules are shared very widely.
  let skewed = (n) => Math.floor(Math.pow(rand(), 2.2) * n);
  let pickDistinct = (count, n, pick) => {
    let set = new Set();
    for (let i = 0; i < count * 3 && set.size < count; i++) {
      set.add(pick(n));
    }
    return [...set];
  };

  let files = new Map();
  let write = (rel, contents) => files.set(rel, contents);

  let filler = (name, lines) => {
    let out = [];
    for (let i = 0; i < lines; i++) {
      out.push(
        `  if (input && input.k${i} !== undefined) { acc.push(${JSON.stringify(
          name,
        )} + ':' + input.k${i} * ${i + 1}); }`,
      );
    }
    return out.join('\n');
  };

  // Libraries: a barrel index re-exporting from many modules. Some modules are
  // CommonJS, some import from other modules in the same lib or from other libs.
  let libExports = [];
  for (let l = 0; l < opts.libs; l++) {
    let exportsOfLib = [];
    let barrel = [];
    for (let m = 0; m < opts.modules; m++) {
      let id = `l${l}m${m}`;
      let isCjs = m % 7 === 3;
      let body = [];
      let localImports = [];
      if (m > 0 && rand() < 0.5) {
        let target = randInt(m);
        if ((target % 7 === 3) === false) {
          localImports.push(
            `import {${`l${l}m${target}_a`} as dep${target}} from './m${target}.js';`,
          );
          body.push(`  acc.push(String(dep${target}));`);
        }
      }
      if (l > 0 && rand() < 0.25) {
        let otherLib = randInt(l);
        let otherMod = randInt(opts.modules);
        if (otherMod % 7 !== 3) {
          localImports.push(
            `import {l${otherLib}m${otherMod}_b as ext} from '../lib${otherLib}/index.js';`,
          );
          body.push(`  acc.push(String(ext));`);
        }
      }
      if (isCjs) {
        write(
          `libs/lib${l}/m${m}.js`,
          `${
            m > 0 ? `const prev = require('./m${m - 1}.js');\n` : ''
          }function ${id}_fn(input) {\n  const acc = [];\n${filler(
            id,
            8,
          )}\n  return acc;\n}\nexports.${id}_fn = ${id}_fn;\nexports.${id}_value = ${m};\nmodule.exports.${id}_other = function () { return ${
            m > 0 ? 'prev' : 'null'
          }; };\n`,
        );
        barrel.push(`export {${id}_fn, ${id}_value} from './m${m}.js';`);
        exportsOfLib.push(`${id}_fn`, `${id}_value`);
      } else {
        write(
          `libs/lib${l}/m${m}.js`,
          `${localImports.join('\n')}\nexport const ${id}_a = ${m};\nexport const ${id}_b = '${id}';\nexport function ${id}_fn(input) {\n  const acc = [];\n${body.join(
            '\n',
          )}\n${filler(
            id,
            10,
          )}\n  return acc;\n}\nexport class ${id}_Cls {\n  run(x) { return ${id}_fn(x); }\n}\nexport default function ${id}_default() { return ${id}_a + 1; }\n`,
        );
        exportsOfLib.push(`${id}_a`, `${id}_b`, `${id}_fn`, `${id}_Cls`);
        if (m % 5 === 0) {
          // `export *` does not re-export the default export.
          barrel.push(`export * from './m${m}.js';`);
        } else {
          barrel.push(
            `export {${id}_a, ${id}_b, ${id}_fn, ${id}_Cls, default as ${id}_default} from './m${m}.js';`,
          );
          exportsOfLib.push(`${id}_default`);
        }
      }
    }
    write(`libs/lib${l}/index.js`, barrel.join('\n') + '\n');
    libExports.push(exportsOfLib);
  }

  // Features: import named symbols (and sometimes namespaces) from libs, plus
  // a few lower-index features.
  for (let f = 0; f < opts.features; f++) {
    let imports = [];
    let uses = [];
    for (let l of pickDistinct(2 + randInt(4), opts.libs, skewed)) {
      let names = pickDistinct(
        1 + randInt(4),
        libExports[l].length,
        randInt,
      ).map((i) => libExports[l][i]);
      if (rand() < 0.1) {
        imports.push(`import * as ns${l} from '../libs/lib${l}/index.js';`);
        uses.push(`  out.push(ns${l}.${names[0]});`);
      } else {
        imports.push(
          `import {${names.join(', ')}} from '../libs/lib${l}/index.js';`,
        );
        for (let n of names) {
          uses.push(`  out.push(${n});`);
        }
      }
    }
    if (f > 0) {
      for (let other of pickDistinct(randInt(3), f, skewed)) {
        imports.push(`import {feature${other}} from './f${other}.js';`);
        uses.push(`  out.push(feature${other});`);
      }
    }
    write(
      `features/f${f}.js`,
      `${imports.join('\n')}\nexport function feature${f}(input) {\n  const out = [];\n${uses.join(
        '\n',
      )}\n  return out.map((x) => typeof x === 'function' ? x.name : String(x)).join(',') + input;\n}\nexport const feature${f}Meta = {id: ${f}};\n`,
    );
  }

  // Pages: lazy-loaded, import a handful of features and lazily load others.
  for (let p = 0; p < opts.pages; p++) {
    let imports = [];
    let uses = [];
    let pickFeature = (n) => (rand() < 0.5 ? skewed(n) : randInt(n));
    for (let f of pickDistinct(3 + randInt(8), opts.features, pickFeature)) {
      imports.push(`import {feature${f}} from '../features/f${f}.js';`);
      uses.push(`  feature${f}(name),`);
    }
    // Pages form a tree of lazy imports so every page is reachable, plus a
    // random lazy edge to any page.
    let lazyTargets = new Set([3 * p + 1, 3 * p + 2, 3 * p + 3]);
    if (rand() < 0.5) lazyTargets.add(randInt(opts.pages));
    let lazy = [];
    for (let other of lazyTargets) {
      if (other < opts.pages && other !== p) {
        lazy.push(`  () => import('./p${other}.js'),`);
      }
    }
    write(
      `pages/p${p}.js`,
      `${imports.join('\n')}\nexport default function page${p}(name) {\n  return [\n${uses.join(
        '\n',
      )}\n  ];\n}\nexport const children = [\n${lazy.join('\n')}\n];\n`,
    );
  }

  let entryLazy = [];
  for (let p = 0; p < Math.min(opts.pages, 10); p++) {
    entryLazy.push(`  p${p}: () => import('./pages/p${p}.js'),`);
  }
  write(
    'index.js',
    `import {feature0} from './features/f0.js';\nimport {feature1} from './features/f1.js';\nexport const routes = {\n${entryLazy.join(
      '\n',
    )}\n};\nconsole.log(feature0('a'), feature1('b'));\n`,
  );

  write(
    'package.json',
    JSON.stringify(
      {
        name: 'packaging-bench-app',
        private: true,
        browserslist: ['last 2 Chrome versions'],
        '@atlaspack/bundler-default': {
          minBundles: 1,
          minBundleSize: 1000,
          maxParallelRequests: 30,
        },
      },
      null,
      2,
    ),
  );

  return files;
}

function main() {
  let opts = parseArgs(process.argv.slice(2));
  let files = generate(opts);
  let outDir = path.resolve(opts.outDir);
  fs.rmSync(outDir, {recursive: true, force: true});
  for (let [rel, contents] of files) {
    let filePath = path.join(outDir, rel);
    fs.mkdirSync(path.dirname(filePath), {recursive: true});
    fs.writeFileSync(filePath, contents);
  }
  console.log(`Wrote ${files.size} files to ${outDir}`);
}

main();
