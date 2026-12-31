import os from 'os';

// libuv sizes its threadpool from UV_THREADPOOL_SIZE once, when the pool first
// starts, and defaults to 4 threads. Async native work such as @swc/core
// minify in the optimizers runs on that pool, and with the threads worker
// backend every worker shares the one pool, which caps minification at 4
// concurrent bundles regardless of core count. This must run before anything
// in the process uses the pool.
if (process.env.UV_THREADPOOL_SIZE == null) {
  let cpus =
    typeof os.availableParallelism === 'function'
      ? os.availableParallelism()
      : os.cpus().length;
  process.env.UV_THREADPOOL_SIZE = String(Math.min(Math.max(cpus, 4), 1024));
}
