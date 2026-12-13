#!/usr/bin/env node
// Command-surface coverage ratchet: static gap between web-ui command calls and the GPUI web host.
// Usage: node src/apps/gpui/scripts/command-coverage.mjs [--check|--write|--count]
//   --check (default)  compare the uncovered command set with the committed baseline; exit 1 on any drift
//   --write            regenerate command-coverage-baseline.json from the current tree
//   --count            print the number of uncovered commands
// Uncovered = commands the web UI asks for minus host string literals minus dynamically routed families.
// The regexes are heuristics: they over-count comments/tests and under-count dynamically built names.

import { readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const scriptDir = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(scriptDir, '..', '..', '..', '..');
const webSrcDir = join(repoRoot, 'src', 'web-ui', 'src');
const hostDir = join(repoRoot, 'src', 'apps', 'gpui');
const baselinePath = join(hostDir, 'command-coverage-baseline.json');

// Command names invoked from web-ui: adapter.request('x') / api.invoke('x') / api.invoke<T>('x').
const WEB_COMMAND_RE = /(?:adapter|api)\.(?:request|invoke)(?:<[^>]*>)?\('([a-z0-9_]+)'/g;
// Any lowercase snake_case string literal in the host sources counts as a handled command name.
const HOST_LITERAL_RE = /"([a-z][a-z0-9_]+)"/g;

// Families the host routes by prefix instead of enumerating (see web_host/remote_workspace_commands.rs,
// dispatch_commands.rs, miniapp_commands.rs). remote_connect_ is enumerated and stays literal.
const DYNAMIC_PREFIXES = [
  'ssh_',
  'dispatch_',
  'dispatch_target_',
  'bridge_',
  'miniapp_market_',
  'miniapp_agent_',
];

const SKIP_DIRS = new Set(['node_modules', 'target', '.git', 'dist']);

function isDynamicFamily(command) {
  if (command.startsWith('remote_')) {
    return !command.startsWith('remote_connect_');
  }
  return DYNAMIC_PREFIXES.some((prefix) => command.startsWith(prefix));
}

function* walkFiles(dir, extensions) {
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return; // missing directory: treat as empty so a moved tree fails loudly via the baseline diff
  }
  entries.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  for (const entry of entries) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      if (!SKIP_DIRS.has(entry.name)) yield* walkFiles(full, extensions);
    } else if (entry.isFile() && extensions.some((ext) => entry.name.endsWith(ext))) {
      yield full;
    }
  }
}

function collectMatches(dir, extensions, regex) {
  const found = new Set();
  for (const file of walkFiles(dir, extensions)) {
    const text = readFileSync(file, 'utf8');
    regex.lastIndex = 0;
    let match;
    while ((match = regex.exec(text)) !== null) found.add(match[1]);
  }
  return found;
}

function webCommands() {
  const commands = new Set();
  for (const file of walkFiles(webSrcDir, ['.ts', '.tsx'])) {
    const name = file.slice(file.lastIndexOf('/') + 1);
    if (name.includes('.test.ts') || name.includes('.test.tsx')) continue;
    const text = readFileSync(file, 'utf8');
    WEB_COMMAND_RE.lastIndex = 0;
    let match;
    while ((match = WEB_COMMAND_RE.exec(text)) !== null) commands.add(match[1]);
  }
  return commands;
}

function hostHandledCommands() {
  return collectMatches(hostDir, ['.rs'], HOST_LITERAL_RE);
}

function uncoveredCommands() {
  const handled = hostHandledCommands();
  return [...webCommands()]
    .filter((command) => !handled.has(command) && !isDynamicFamily(command))
    .sort();
}

function readBaseline() {
  try {
    return JSON.parse(readFileSync(baselinePath, 'utf8')).commands ?? [];
  } catch (error) {
    console.error(`cannot read baseline ${baselinePath}: ${error.message}`);
    console.error('run with --write to create it');
    return null;
  }
}

function main(argv) {
  const mode = argv[0] ?? '--check';
  const uncovered = uncoveredCommands();

  if (mode === '--count') {
    console.log(uncovered.length);
    return 0;
  }

  if (mode === '--write') {
    const payload = { generatedAt: new Date().toISOString(), commands: uncovered };
    writeFileSync(baselinePath, `${JSON.stringify(payload, null, 2)}\n`);
    console.log(`wrote ${uncovered.length} commands to ${baselinePath}`);
    return 0;
  }

  if (mode === '--check') {
    const baseline = readBaseline();
    if (baseline === null) return 1;
    const current = new Set(uncovered);
    const known = new Set(baseline);
    const added = uncovered.filter((command) => !known.has(command));
    const removed = baseline.filter((command) => !current.has(command));
    if (added.length === 0 && removed.length === 0) {
      console.log(`command coverage matches baseline (${uncovered.length} uncovered)`);
      return 0;
    }
    for (const command of added) console.error(`+ ${command}`);
    for (const command of removed) console.error(`- ${command}`);
    console.error(
      `command coverage drifted from baseline (+${added.length} / -${removed.length}); ` +
        'run --write only after confirming the change is intentional',
    );
    return 1;
  }

  console.error(`unknown argument: ${mode}`);
  console.error('usage: command-coverage.mjs [--check|--write|--count]');
  return 2;
}

process.exitCode = main(process.argv.slice(2));
