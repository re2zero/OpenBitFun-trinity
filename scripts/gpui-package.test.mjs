import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';

import {
  BIN_NAME,
  PACKAGE_NAME,
  WEBUI_DIST_DIR_NAME,
  WORKER_HOST_RELATIVE,
  cargoProfileName,
  createArchive,
  createDeb,
  debianArchitecture,
  debianControl,
  debianVersion,
  desktopEntry,
  hostTargetTriple,
  profileOutputDir,
  resolveWebUiDist,
  resolveWorkerHost,
  workspaceVersion,
} from './gpui-package.mjs';

const repositoryRoot = process.cwd();
const hostTarget = hostTargetTriple();

function temporaryRoot() {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'gpui-package-'));
}

// The tests exercise staging around a stand-in executable: packaging itself
// only copies and describes the release binary, so a shell script with the
// expected name proves the layout without a 20-minute release build.
function fakeBinary(root, { version = '1.0.3' } = {}) {
  const binary = path.join(root, BIN_NAME);
  fs.writeFileSync(binary, `#!/bin/sh\necho "${BIN_NAME} ${version}"\n`, 'utf8');
  fs.chmodSync(binary, 0o755);
  return binary;
}

/** The web face bundle: an entry document plus one nested asset. */
function fakeWebUiDist(root) {
  const dist = path.join(root, WEBUI_DIST_DIR_NAME);
  fs.mkdirSync(path.join(dist, 'assets'), { recursive: true });
  fs.writeFileSync(path.join(dist, 'index.html'), '<!doctype html>', 'utf8');
  fs.writeFileSync(path.join(dist, 'assets', 'app.js'), '// app', 'utf8');
  return dist;
}

function fakeWorkerHost(root) {
  const file = path.join(root, 'worker_host.js');
  fs.writeFileSync(file, '// worker host', 'utf8');
  return file;
}

test('workspaceVersion reads the shared workspace version', () => {
  const version = workspaceVersion(repositoryRoot);
  assert.match(version, /^\d+\.\d+\.\d+/);
});

test('resolveWebUiDist accepts an explicit bundle and requires index.html', () => {
  const root = temporaryRoot();
  const dist = fakeWebUiDist(root);
  assert.equal(resolveWebUiDist({ explicit: dist, root, env: {} }), dist);
  assert.equal(resolveWebUiDist({ explicit: WEBUI_DIST_DIR_NAME, root, env: {} }), dist);
  assert.throws(
    () => resolveWebUiDist({ explicit: path.join(root, 'missing'), root, env: {} }),
    /Web UI dist not found/,
  );
});

test('resolveWebUiDist honors the env override then the repository default', () => {
  const root = temporaryRoot();
  const envDist = path.join(root, 'elsewhere');
  fs.mkdirSync(envDist, { recursive: true });
  fs.writeFileSync(path.join(envDist, 'index.html'), '<!doctype html>', 'utf8');
  assert.equal(resolveWebUiDist({ root, env: { OPENBITFUN_GPUI_WEBUI_DIST: envDist } }), envDist);

  // A stale env override falls through to the conventional build output; with
  // neither present the packaging fails loudly instead of shipping no face.
  assert.throws(() => resolveWebUiDist({ root, env: { OPENBITFUN_GPUI_WEBUI_DIST: path.join(root, 'gone') } }), /Web UI dist not found/);
  const dist = fakeWebUiDist(root);
  assert.equal(resolveWebUiDist({ root, env: {} }), dist);
});

test('resolveWorkerHost reads the desktop-owned worker host and tolerates absence', () => {
  const root = temporaryRoot();
  assert.equal(resolveWorkerHost(root), null);
  const file = path.join(root, WORKER_HOST_RELATIVE);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, '// worker host', 'utf8');
  assert.equal(resolveWorkerHost(root), file);
});

test('debianVersion maps SemVer pre-release dashes to Debian tildes', () => {
  assert.equal(debianVersion('1.0.3'), '1.0.3');
  assert.equal(debianVersion('1.0.3-beta.2'), '1.0.3~beta.2');
});

test('cargoProfileName keeps debug reserved for the CLI only', () => {
  assert.equal(cargoProfileName('debug'), 'dev');
  assert.equal(cargoProfileName('dev'), 'dev');
  assert.equal(cargoProfileName('release'), 'release');
  assert.equal(cargoProfileName('release-fast'), 'release-fast');
  assert.equal(profileOutputDir('debug'), 'debug');
  assert.equal(profileOutputDir('dev'), 'debug');
  assert.equal(profileOutputDir('release'), 'release');
});

test('debianArchitecture maps supported Rust targets only', () => {
  assert.equal(debianArchitecture('x86_64-unknown-linux-gnu'), 'amd64');
  assert.equal(debianArchitecture('aarch64-unknown-linux-gnu'), 'arm64');
  assert.throws(() => debianArchitecture('x86_64-apple-darwin'), /Unsupported Debian architecture/);
});

test('debianControl carries the identity, architecture, and dependencies', () => {
  const control = debianControl({
    version: '1.0.3',
    architecture: 'amd64',
    depends: ['libc6', 'libgcc-s1', 'libx11-6'],
    installedSizeKb: 42000,
  });
  assert.match(control, new RegExp(`^Package: ${PACKAGE_NAME}$`, 'm'));
  assert.match(control, /^Version: 1\.0\.3$/m);
  assert.match(control, /^Architecture: amd64$/m);
  assert.match(control, /^Depends: libc6, libgcc-s1, libx11-6$/m);
  assert.match(control, /^Installed-Size: 42000$/m);
  assert.match(control, /^Maintainer: .+@.+$/m);
  assert.ok(control.endsWith('\n'));
});

test('desktopEntry launches the packaged binary and icon', () => {
  const entry = desktopEntry();
  assert.match(entry, new RegExp(`^Exec=${BIN_NAME}$`, 'm'));
  assert.match(entry, new RegExp(`^Icon=${PACKAGE_NAME}$`, 'm'));
  assert.match(entry, /^Type=Application$/m);
  assert.match(entry, /^Terminal=false$/m);
});

test('createArchive stages the binary, web face bundle, and worker host with checksums', () => {
  const root = temporaryRoot();
  const outputDir = path.join(root, 'out');
  const stagingRoot = path.join(root, 'stage');
  fs.mkdirSync(outputDir, { recursive: true });
  fs.mkdirSync(stagingRoot, { recursive: true });
  const binary = fakeBinary(root);
  const webUiDist = fakeWebUiDist(root);
  const workerHost = fakeWorkerHost(root);

  const { archivePath, stageDir } = createArchive({
    binary,
    version: '1.0.3',
    target: hostTarget,
    outputDir,
    stagingRoot,
    webUiDist,
    workerHost,
  });

  assert.ok(fs.existsSync(archivePath));
  assert.ok(fs.existsSync(path.join(stageDir, BIN_NAME)));
  assert.ok(fs.existsSync(path.join(stageDir, 'LICENSE')));
  assert.ok(fs.existsSync(path.join(stageDir, WEBUI_DIST_DIR_NAME, 'index.html')));
  assert.ok(fs.existsSync(path.join(stageDir, WEBUI_DIST_DIR_NAME, 'assets', 'app.js')));
  assert.ok(fs.existsSync(path.join(stageDir, 'resources', 'worker_host.js')));
  const listing = spawnSync('tar', ['-tzf', archivePath], { encoding: 'utf8' });
  assert.equal(listing.status, 0);
  assert.ok(listing.stdout.includes(`${path.basename(stageDir)}/${WEBUI_DIST_DIR_NAME}/index.html`));
  const checksum = fs.readFileSync(`${archivePath}.sha256`, 'utf8');
  assert.match(checksum, new RegExp(`^[0-9a-f]{64}  ${PACKAGE_NAME}-1\\.0\\.3-${hostTarget}\\.tar\\.gz\\n$`));
});

test('createDeb builds a package that unpacks into a runnable tree', { skip: process.platform !== 'linux' }, () => {
  const root = temporaryRoot();
  const outputDir = path.join(root, 'out');
  const stagingRoot = path.join(root, 'stage');
  fs.mkdirSync(outputDir, { recursive: true });
  fs.mkdirSync(stagingRoot, { recursive: true });
  const binary = fakeBinary(root);
  const webUiDist = fakeWebUiDist(root);
  const workerHost = fakeWorkerHost(root);

  const { debPath, tree } = createDeb({
    binary,
    version: '1.0.3',
    target: hostTarget,
    outputDir,
    stagingRoot,
    webUiDist,
    workerHost,
  });

  assert.ok(fs.existsSync(debPath));
  assert.ok(fs.existsSync(path.join(tree, 'usr/bin', BIN_NAME)));
  assert.ok(fs.existsSync(path.join(tree, 'usr/share/applications', `${PACKAGE_NAME}.desktop`)));
  assert.ok(fs.existsSync(path.join(tree, 'usr/share/icons/hicolor/256x256/apps', `${PACKAGE_NAME}.png`)));
  assert.ok(fs.existsSync(path.join(tree, 'usr/share/openbitfun', WEBUI_DIST_DIR_NAME, 'index.html')));
  assert.ok(fs.existsSync(path.join(tree, 'usr/share', BIN_NAME, 'resources', 'worker_host.js')));
  assert.ok(fs.existsSync(path.join(tree, 'DEBIAN/control')));

  const listing = spawnSync('dpkg-deb', ['-c', debPath], { encoding: 'utf8' });
  assert.equal(listing.status, 0);
  assert.ok(listing.stdout.includes(`./usr/bin/${BIN_NAME}`));
  assert.ok(listing.stdout.includes('./usr/share/icons/hicolor/256x256/apps/'));
  assert.ok(listing.stdout.includes(`./usr/share/openbitfun/${WEBUI_DIST_DIR_NAME}/index.html`));
  assert.ok(listing.stdout.includes(`./usr/share/${BIN_NAME}/resources/worker_host.js`));
});
