import assert from 'assert';
import path from 'path';
import {
  bundle,
  describe,
  fsFixture,
  it,
  overlayFS,
  run,
} from '@atlaspack/test-utils';

describe('unused require removal', () => {
  const fixture = async () => {
    await fsFixture(overlayFS, __dirname)`
      unused-require-removal
        index.js:
          const lib = require('./lib');
          output(lib.run());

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

        package.json:
          {
            "sideEffects": ["index.js", "effect.js"]
          }

        yarn.lock:
    `;
  };

  const build = (unusedRequireRemoval: boolean) =>
    bundle(path.join(__dirname, 'unused-require-removal/index.js'), {
      inputFS: overlayFS,
      mode: 'production',
      defaultTargetOptions: {
        shouldScopeHoist: true,
        shouldOptimize: true,
      },
      featureFlags: {unusedRequireRemoval},
    });

  const execute = async (bundleGraph: any) => {
    const out: Array<string> = [];
    await run(bundleGraph, {
      output(value: string) {
        out.push(value);
      },
    });
    return out;
  };

  it('keeps unused requires when disabled', async () => {
    await fixture();
    const bundleGraph = await build(false);
    const [mainBundle] = bundleGraph.getBundles();
    const contents = overlayFS.readFileSync(mainBundle.filePath, 'utf8');

    assert(contents.includes('heavy-module'));
    assert(contents.includes('heavy-dep-module'));
    assert.deepEqual(await execute(bundleGraph), ['effect-module', 'light']);
  });

  it('removes unused requires of side effect free modules and the modules behind them', async () => {
    await fixture();
    const bundleGraph = await build(true);
    const [mainBundle] = bundleGraph.getBundles();
    const contents = overlayFS.readFileSync(mainBundle.filePath, 'utf8');

    assert(!contents.includes('heavy-module'));
    assert(!contents.includes('heavy-dep-module'));
    assert(contents.includes('effect-module'));
    assert.deepEqual(await execute(bundleGraph), ['effect-module', 'light']);
  });
});
