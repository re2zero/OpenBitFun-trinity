#!/usr/bin/env node
// Command-surface coverage ratchet: static gap between web-ui command calls and the GPUI web host.
// Usage: node src/apps/gpui/scripts/command-coverage.mjs [--check|--write|--count|--list]
//   --check (default)  compare the uncovered command set with the committed baseline; exit 1 on any drift
//   --write            regenerate command-coverage-baseline.json from the current tree
//   --count            print the number of uncovered commands
//   --list             print the uncovered commands, one per line
// Uncovered = commands the web UI asks for minus host string literals minus dynamically routed families.
//
// The command universe is the Tauri desktop handler registry (the surface this
// host replaces); a command counts as asked for when its name appears as a
// string literal in web-ui sources. Matching names rather than one call shape
// is what keeps wrapper helpers (`invokeWorktree('worktree_list')`,
// `invokePrepared`, generated tables) from hiding whole families: the first
// version matched only `api.invoke('literal')` and missed 112 commands.
//
// The scan is still conservative: a name quoted in a comment counts as asked
// for, so the result can over-report a gap but never hide one.

import { readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const scriptDir = dirname(fileURLToPath(import.meta.url));
const repoRoot = resolve(scriptDir, '..', '..', '..', '..');
const webSrcDir = join(repoRoot, 'src', 'web-ui', 'src');
const hostDir = join(repoRoot, 'src', 'apps', 'gpui');
const desktopLibPath = join(repoRoot, 'src', 'apps', 'desktop', 'src', 'lib.rs');
const baselinePath = join(hostDir, 'command-coverage-baseline.json');
// Commands this host refuses with a named reason (web_host/unsupported.rs
// embeds the same file): answered, so they are not a gap.
const unsupportedPath = join(hostDir, 'command-coverage-unsupported.json');

// One handler entry of the desktop `generate_handler![...]` list:
// `api::commands::name,` or a bare `name,`.
const DESKTOP_HANDLER_RE = /^(?:[a-z_]+::)*([a-z][a-z0-9_]*)\s*,\s*$/;
// Any simple string literal in web-ui sources; kept only when it names a
// registered command.
const WEB_LITERAL_RE = /(['"`])([a-z][a-z0-9_]{1,79})\1/g;
// Any lowercase snake_case string literal in the host sources counts as a
// handled command name.
const HOST_LITERAL_RE = /"([a-z][a-z0-9_]+)"/g;
// A test module at the tail of a host file: its literals name commands the
// tests probe (including documented-missing ones), not served ones.
const HOST_TEST_MODULE_RE = /#\[cfg\(test\)\]\s*\n\s*(?:pub(?:\(crate\))?\s+)?mod\s+\w+\s*\{/;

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

/** The `group` capture of every match of `regex` in `text`. */
function* literals(text, regex, group = 1) {
  regex.lastIndex = 0;
  let match;
  while ((match = regex.exec(text)) !== null) yield match[group];
}

/** The Tauri command names the desktop host registers. */
function desktopCommands() {
  const lib = readFileSync(desktopLibPath, 'utf8');
  const start = lib.indexOf('generate_handler![');
  if (start < 0) {
    throw new Error(`no generate_handler! list in ${desktopLibPath}`);
  }
  const end = lib.indexOf('])', start);
  const commands = new Set();
  for (const line of lib.slice(start, end).split('\n')) {
    const match = line.trim().match(DESKTOP_HANDLER_RE);
    if (match) commands.add(match[1]);
  }
  if (commands.size === 0) {
    throw new Error(`empty generate_handler! list in ${desktopLibPath}`);
  }
  return commands;
}

/** Commands the web UI names, whichever helper carries the invoke. */
function webCommands() {
  const registered = desktopCommands();
  const commands = new Set();
  for (const file of walkFiles(webSrcDir, ['.ts', '.tsx'])) {
    const name = file.slice(file.lastIndexOf('/') + 1);
    if (name.includes('.test.ts') || name.includes('.test.tsx')) continue;
    for (const literal of literals(readFileSync(file, 'utf8'), WEB_LITERAL_RE, 2)) {
      if (registered.has(literal)) commands.add(literal);
    }
  }
  return commands;
}

function hostHandledCommands() {
  const handled = new Set();
  for (const file of walkFiles(hostDir, ['.rs'])) {
    const text = readFileSync(file, 'utf8');
    const testStart = text.search(HOST_TEST_MODULE_RE);
    for (const literal of literals(testStart < 0 ? text : text.slice(0, testStart), HOST_LITERAL_RE)) {
      handled.add(literal);
    }
  }
  return handled;
}

function uncoveredCommands() {
  const handled = hostHandledCommands();
  const web = webCommands();
  const unsupported = unsupportedCommands(desktopCommands());
  // A registered refusal is for a capability the host lacks; a host table
  // that also answers the command means the entry is stale.
  const both = [...unsupported].filter((command) => handled.has(command)).sort();
  if (both.length > 0) {
    throw new Error(
      `commands are both served and registered unsupported (remove the registry entry): ${both.join(', ')}`,
    );
  }
  return [...web]
    .filter(
      (command) =>
        !handled.has(command) && !unsupported.has(command) && !isDynamicFamily(command),
    )
    .sort();
}

/** The commands this host refuses by name, with the file's own invariants enforced. */
function unsupportedCommands(registered) {
  let root;
  try {
    root = JSON.parse(readFileSync(unsupportedPath, 'utf8'));
  } catch (error) {
    throw new Error(
      `cannot read the unsupported-command registry ${unsupportedPath}: ${error.message}`,
    );
  }
  const groups = root.groups ?? {};
  const commands = root.commands ?? {};
  const unsupported = new Set();
  for (const [command, group] of Object.entries(commands)) {
    if (!registered.has(command)) {
      throw new Error(
        `unsupported-command registry lists '${command}', which the desktop host does not register`,
      );
    }
    if (typeof group !== 'string' || typeof groups[group] !== 'string' || !groups[group].trim()) {
      throw new Error(`unsupported-command registry: '${command}' names no known group`);
    }
    unsupported.add(command);
  }
  return unsupported;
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

  if (mode === '--list') {
    for (const command of uncovered) console.log(command);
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
  console.error('usage: command-coverage.mjs [--check|--write|--count|--list]');
  return 2;
}

process.exitCode = main(process.argv.slice(2));
