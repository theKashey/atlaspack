import assert from 'assert';
import path from 'path';
import vm from 'vm';
import {
  bundle,
  describe,
  fsFixture,
  it,
  overlayFS,
  run,
  runBundle,
} from '@atlaspack/test-utils';

describe('unused require removal', () => {
  // `lib` keeps `heavy` behind a dead branch that the minifier folds, which
  // leaves an orphaned `parcelRequire` of `heavy` in the wrapped `lib`.
  // `module.wrapped` forces wrapping, so that `heavy` is required by id.
  const modules = async (dir: string) => {
    await fsFixture(overlayFS, __dirname)`
      ${dir}
        lib.js:
          const heavy = require('./heavy');
          const effect = require('./effect');
          const enabled = () => false;
          module.wrapped = true;
          module.exports = {
            run() {
              if (enabled()) {
                return heavy.value + effect.value;
              }
              return 'light';
            },
          };

        heavy.js:
          const dep = require('./heavy-dep');
          module.wrapped = true;
          module.exports = {value: 'heavy-module ' + dep.value};

        heavy-dep.js:
          module.exports = {value: 'heavy-dep-module'};

        effect.js:
          output('effect-module');
          module.exports = {value: 'effect'};

        yarn.lock:
    `;
  };

  const build = (
    entries: Array<string>,
    unusedRequireRemoval: boolean = true,
  ) =>
    bundle(
      entries.map((entry) => path.join(__dirname, entry)),
      {
        inputFS: overlayFS,
        mode: 'production',
        defaultTargetOptions: {
          shouldScopeHoist: true,
          shouldOptimize: true,
        },
        featureFlags: {unusedRequireRemoval},
      },
    );

  const contentsOf = (bundle: any) =>
    overlayFS.readFileSync(bundle.filePath, 'utf8');

  const collectOutput = () => {
    const out: Array<unknown> = [];
    return {
      out,
      globals: {
        output(value: unknown) {
          out.push(value);
        },
      },
    };
  };

  describe('single entry', () => {
    const fixture = async () => {
      await modules('unused-require-removal');
      await fsFixture(overlayFS, __dirname)`
        unused-require-removal
          index.js:
            const lib = require('./lib');
            output(lib.run());

          package.json:
            {
              "sideEffects": ["index.js", "effect.js"]
            }
      `;
    };

    it('keeps unused requires when disabled', async () => {
      await fixture();
      const bundleGraph = await build(
        ['unused-require-removal/index.js'],
        false,
      );
      const contents = contentsOf(bundleGraph.getBundles()[0]);

      assert(contents.includes('heavy-module'));
      assert(contents.includes('heavy-dep-module'));
      const {out, globals} = collectOutput();
      await run(bundleGraph, globals);
      assert.deepEqual(out, ['effect-module', 'light']);
    });

    it('removes unused requires of side effect free modules and the modules behind them', async () => {
      await fixture();
      const bundleGraph = await build(['unused-require-removal/index.js']);
      const contents = contentsOf(bundleGraph.getBundles()[0]);

      assert(!contents.includes('heavy-module'));
      assert(!contents.includes('heavy-dep-module'));
      assert(contents.includes('effect-module'));
      const {out, globals} = collectOutput();
      await run(bundleGraph, globals);
      assert.deepEqual(out, ['effect-module', 'light']);
    });
  });

  it('removes modules duplicated across independent entries', async () => {
    const dir = 'unused-require-removal-duplicated';
    await modules(dir);
    await fsFixture(overlayFS, __dirname)`
      ${dir}
        a.js:
          const lib = require('./lib');
          output('a ' + lib.run());

        b.js:
          const lib = require('./lib');
          output('b ' + lib.run());

        package.json:
          {
            "sideEffects": ["a.js", "b.js", "effect.js"]
          }
    `;

    const bundleGraph = await build([`${dir}/a.js`, `${dir}/b.js`]);
    const bundles = bundleGraph.getBundles();
    assert.equal(bundles.length, 2);

    for (const b of bundles) {
      const contents = contentsOf(b);
      assert(!contents.includes('heavy-module'), contents);
      assert(!contents.includes('heavy-dep-module'), contents);

      const {out, globals} = collectOutput();
      await runBundle(bundleGraph, b, globals);
      const name = path.basename(b.getMainEntry()?.filePath ?? '', '.js');
      assert.deepEqual(out, ['effect-module', `${name} light`]);
    }
  });

  it('keeps modules that a lazy bundle requires by id', async () => {
    const dir = 'unused-require-removal-lazy';
    await modules(dir);
    await fsFixture(overlayFS, __dirname)`
      ${dir}
        index.js:
          const lib = require('./lib');
          output(lib.run());
          output(import('./lazy').then((lazy) => lazy.value));

        lazy.js:
          const heavy = require('./heavy');
          module.wrapped = true;
          module.exports = {value: heavy.value};

        package.json:
          {
            "sideEffects": ["index.js", "effect.js"]
          }
    `;

    const bundleGraph = await build([`${dir}/index.js`]);
    const bundles = bundleGraph.getBundles();
    const main = bundles.find((b) =>
      b.getMainEntry()?.filePath.endsWith('index.js'),
    );
    const lazy = bundles.find((b) =>
      b.getMainEntry()?.filePath.endsWith('lazy.js'),
    );
    assert(main && lazy);
    // `lazy` requires `heavy` from the main bundle by id, so its
    // registration stays even though the main bundle no longer requires it.
    assert(contentsOf(main).includes('heavy-module'));
    assert(!contentsOf(lazy).includes('heavy-module'));

    const {out, globals} = collectOutput();
    await run(bundleGraph, globals);
    assert.equal(out[0], 'effect-module');
    assert.equal(out[1], 'light');
    assert.equal(await out[2], 'heavy-module heavy-dep-module');
  });

  it('handles inline bundles with their own registry', async () => {
    const dir = 'unused-require-removal-inline';
    await modules(dir);
    await fsFixture(overlayFS, __dirname)`
      ${dir}
        index.js:
          import fallback from 'bundle-text:./fallback.js';
          const lib = require('./lib');
          output('main ' + lib.run());
          output(fallback);

        fallback.js:
          const lib = require('./lib');
          output('fallback ' + lib.run());

        package.json:
          {
            "sideEffects": ["index.js", "fallback.js", "effect.js"]
          }
    `;

    const bundleGraph = await build([`${dir}/index.js`]);
    const bundles = bundleGraph.getBundles({includeInline: true});
    assert(bundles.some((b) => b.bundleBehavior === 'inline'));

    const contents = contentsOf(bundleGraph.getBundles()[0]);
    assert(!contents.includes('heavy-module'), contents);
    assert(!contents.includes('heavy-dep-module'), contents);

    const {out, globals} = collectOutput();
    await run(bundleGraph, globals);
    const [, , fallback] = out;
    assert.deepEqual(out, ['effect-module', 'main light', fallback]);
    assert.equal(typeof fallback, 'string');
    assert(!String(fallback).includes('heavy-module'));

    // On its own, the fallback sets up and uses its own registry.
    const fallbackOut: Array<unknown> = [];
    vm.runInNewContext(String(fallback), {
      globalThis: {},
      output: (value: unknown) => fallbackOut.push(value),
    });
    assert.deepEqual(fallbackOut, ['effect-module', 'fallback light']);
  });
});
