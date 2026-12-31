/* eslint-disable no-console */
// Summarizes a .cpuprofile by self time per function and per package.
// Usage: node scripts/bench-packaging/summarize-profile.js <file.cpuprofile> [topN]

const fs = require('fs');

let [file, topArg] = process.argv.slice(2);
let top = Number(topArg ?? 40);
let profile = JSON.parse(fs.readFileSync(file, 'utf8'));

let nodesById = new Map(profile.nodes.map((n) => [n.id, n]));
let selfTime = new Map();
let dt = profile.timeDeltas;
for (let i = 0; i < profile.samples.length; i++) {
  let id = profile.samples[i];
  selfTime.set(id, (selfTime.get(id) ?? 0) + (dt[i] ?? 0));
}

let total = 0;
let byFn = new Map();
let byPkg = new Map();
for (let [id, us] of selfTime) {
  let node = nodesById.get(id);
  let {functionName, url, lineNumber} = node.callFrame;
  total += us;
  let pkgMatch = url.match(/packages\/([^/]+\/[^/]+)\//);
  let pkg = pkgMatch
    ? pkgMatch[1]
    : url
      ? url.includes('node_modules')
        ? 'node_modules'
        : url.startsWith('node:')
          ? 'node'
          : url
      : functionName || '(native)';
  let fnKey = `${functionName || '(anon)'} ${url.replace(/.*packages\//, '')}:${lineNumber + 1}`;
  byFn.set(fnKey, (byFn.get(fnKey) ?? 0) + us);
  byPkg.set(pkg, (byPkg.get(pkg) ?? 0) + us);
}

let fmt = (us) =>
  `${(us / 1000).toFixed(0).padStart(8)}ms ${((us / total) * 100).toFixed(1).padStart(5)}%`;
console.log(`Total ${(total / 1000).toFixed(0)}ms\n\nBy package:`);
for (let [k, v] of [...byPkg].sort((a, b) => b[1] - a[1]).slice(0, 20)) {
  console.log(`${fmt(v)}  ${k}`);
}
console.log('\nBy function (self):');
for (let [k, v] of [...byFn].sort((a, b) => b[1] - a[1]).slice(0, top)) {
  console.log(`${fmt(v)}  ${k}`);
}
