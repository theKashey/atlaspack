use std::collections::BTreeMap;
use std::fmt::Write;

use atlaspack_js_swc_core::Config;
use atlaspack_js_swc_core::SourceType;
use atlaspack_js_swc_core::transform;
use criterion::BenchmarkId;
use criterion::Criterion;
use criterion::Throughput;
use criterion::criterion_group;
use criterion::criterion_main;

/// A small ESM TypeScript module, typical of application source files.
fn small_ts_module() -> String {
  r#"import { createRequest, type Request } from './request';
import * as utils from './utils';
import defaultOptions from './options';

export interface SummaryOptions {
  verbose?: boolean;
  limit: number;
}

export const DEFAULT_LIMIT = 10;

export default async function summarize(
  input: Request,
  options: SummaryOptions = { limit: DEFAULT_LIMIT },
): Promise<string[]> {
  const merged = { ...defaultOptions, ...options };
  const request = createRequest(input, process.env.NODE_ENV);
  const results: string[] = [];
  for (const item of await request.items()) {
    if (results.length >= merged.limit) {
      break;
    }
    results.push(utils.format(item, merged.verbose ?? false));
  }
  return results;
}

export class Summarizer {
  #cache = new Map<string, string[]>();

  constructor(private readonly options: SummaryOptions) {}

  async run(input: Request): Promise<string[]> {
    const key = utils.key(input);
    const cached = this.#cache.get(key);
    if (cached) {
      return cached;
    }
    const value = await summarize(input, this.options);
    this.#cache.set(key, value);
    return value;
  }
}
"#
  .to_string()
}

/// A large TypeScript module built from repeated, varied declarations.
fn large_ts_module(count: usize) -> String {
  let mut code = String::from(
    "import { Graph, type NodeId } from './graph';\nimport * as path from 'path';\nimport { hash } from './hash';\n\n",
  );
  for i in 0..count {
    write!(
      code,
      r#"export type Node{i} = {{ id: NodeId; name: string; weight: number; children?: Node{i}[] }};

export function visit{i}(graph: Graph, node: Node{i}, seen: Set<NodeId> = new Set()): number {{
  if (seen.has(node.id)) {{
    return 0;
  }}
  seen.add(node.id);
  let total = node.weight;
  for (const child of node.children ?? []) {{
    total += visit{i}(graph, child, seen);
  }}
  const label = `${{path.basename(node.name)}}:${{hash(node.name)}}`;
  graph.setLabel(node.id, label);
  return total;
}}

export class Store{i} {{
  private items: Map<string, Node{i}> = new Map();
  get size(): number {{
    return this.items.size;
  }}
  add(node: Node{i}): void {{
    const {{ id, name, ...rest }} = node;
    this.items.set(String(id), {{ id, name: name.trim(), ...rest }});
  }}
  find(predicate: (node: Node{i}) => boolean): Node{i} | undefined {{
    return [...this.items.values()].find(predicate);
  }}
}}

"#
    )
    .unwrap();
  }
  code
}

/// A React component module using JSX.
fn tsx_component() -> String {
  r#"import React, { useCallback, useMemo, useState } from 'react';
import { Button } from './Button';
import styles from './List.module.css';

type Item = { id: string; label: string; done: boolean };

export function List({ items, onToggle }: { items: Item[]; onToggle: (id: string) => void }) {
  const [filter, setFilter] = useState<'all' | 'done' | 'open'>('all');
  const visible = useMemo(
    () => items.filter((item) => filter === 'all' || (filter === 'done') === item.done),
    [items, filter],
  );
  const toggle = useCallback((id: string) => () => onToggle(id), [onToggle]);

  return (
    <div className={styles.list}>
      <header>
        {(['all', 'done', 'open'] as const).map((value) => (
          <Button key={value} active={filter === value} onClick={() => setFilter(value)}>
            {value}
          </Button>
        ))}
      </header>
      <ul>
        {visible.map((item) => (
          <li key={item.id} className={item.done ? styles.done : undefined} onClick={toggle(item.id)}>
            {item.label}
          </li>
        ))}
      </ul>
      {visible.length === 0 && <p>Nothing to show</p>}
    </div>
  );
}

export default React.memo(List);
"#
  .to_string()
}

/// A CommonJS module, similar to many dependencies in node_modules.
fn cjs_module(count: usize) -> String {
  let mut code = String::from(
    "'use strict';\nvar util = require('util');\nvar EventEmitter = require('events').EventEmitter;\n\n",
  );
  for i in 0..count {
    write!(
      code,
      r#"function Worker{i}(options) {{
  if (!(this instanceof Worker{i})) return new Worker{i}(options);
  EventEmitter.call(this);
  this.options = Object.assign({{ retries: 3, debug: process.env.DEBUG === 'true' }}, options);
  this.queue = [];
}}
util.inherits(Worker{i}, EventEmitter);
Worker{i}.prototype.push = function (job) {{
  var self = this;
  self.queue.push(job);
  if (typeof setImmediate === 'function') setImmediate(function () {{ self.emit('job', job); }});
  return self.queue.length;
}};
exports.Worker{i} = Worker{i};

"#
    )
    .unwrap();
  }
  code
}

fn make_config(filename: &str, code: &str, scope_hoist: bool) -> Config {
  let is_type_script = filename.ends_with(".ts") || filename.ends_with(".tsx");
  let is_jsx = filename.ends_with(".tsx") || filename.ends_with(".jsx");
  let mut env = BTreeMap::new();
  env.insert("NODE_ENV".into(), "production".into());

  Config {
    filename: format!("/project/src/{filename}"),
    code: code.as_bytes().to_vec(),
    module_id: "d1f0f7e2c1a3b4c5".into(),
    project_root: "/project".into(),
    source_type: SourceType::Module,
    is_type_script,
    is_jsx,
    jsx_pragma: Some("React.createElement".into()),
    jsx_pragma_frag: Some("React.Fragment".into()),
    automatic_jsx_runtime: is_jsx,
    is_browser: true,
    replace_env: true,
    env,
    inline_fs: true,
    insert_node_globals: true,
    source_maps: true,
    scope_hoist,
    inline_constants: scope_hoist,
    magic_comments: true,
    conditional_bundling: true,
    ..Default::default()
  }
}

fn bench_transform(c: &mut Criterion) {
  let fixtures = [
    ("small.ts", small_ts_module()),
    ("large.ts", large_ts_module(100)),
    ("component.tsx", tsx_component()),
    ("commonjs.js", cjs_module(150)),
  ];

  let mut group = c.benchmark_group("transform");
  for (name, code) in &fixtures {
    group.throughput(Throughput::Bytes(code.len() as u64));
    for (mode, scope_hoist) in [("hoist", true), ("dev", false)] {
      let config = make_config(name, code, scope_hoist);
      // Fail fast if a fixture stops parsing instead of benchmarking the error path.
      let result = transform(&config, None).unwrap();
      assert!(
        result.diagnostics.is_none(),
        "{name}: {:?}",
        result.diagnostics
      );
      group.bench_with_input(BenchmarkId::new(mode, name), &config, |b, config| {
        b.iter(|| transform(config, None).unwrap())
      });
    }
  }
  group.finish();
}

criterion_group!(benches, bench_transform);
criterion_main!(benches);
