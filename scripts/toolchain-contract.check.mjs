import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
const escapeRegExp = (value) => value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
// A Windows checkout may turn LF into CRLF; the contract reads text, not line endings.
const lf = text => text.replace(/\r\n/g, '\n');
const read = file => lf(readFileSync(file, 'utf8'));
function checkToolchains(readRaw) {
  const read = file => lf(readRaw(file));
  const node = read('.node-version').trim();
  const rust = /channel = "([^"]+)"/.exec(read('rust-toolchain.toml'))?.[1];
  assert.equal(node, '22.22.3');
  assert.equal(rust, '1.96.0');
  const nodePin = escapeRegExp(node), rustPin = escapeRegExp(rust);
  assert.match(read('Dockerfile'), new RegExp(`node:${nodePin}-bookworm-slim@sha256:[a-f0-9]{64}`));
  for (const file of readdirSync('.github/workflows').filter(name => name.endsWith('.yml')).map(name => `.github/workflows/${name}`)) {
    const workflow = read(file);
    assert.doesNotMatch(workflow, /node-version: /, `${file} names a Node version instead of .node-version`);
    for (const block of workflow.split('- uses: dtolnay/rust-toolchain').slice(1)) assert.match(block.split('- uses:')[0], new RegExp(`toolchain: ${rustPin}\\n`), `${file} installs an unpinned Rust toolchain`);
    for (const [, toolchain] of workflow.matchAll(/\bcargo \+(\S+)/g)) assert.ok(toolchain === rust || /^nightly-\d{4}-\d{2}-\d{2}$/.test(toolchain), `${file} uses unpinned toolchain ${toolchain}`);
    for (const [, tool, version] of workflow.matchAll(/cargo (?:\+\S+ )?install (\S+)(?: --version (\S+))?/g)) {
      assert.match(version ?? '', /^\d+\.\d+\.\d+$/, `${file} installs ${tool} without an exact version`);
      assert.match(workflow, new RegExp(`install ${escapeRegExp(tool)} --version ${escapeRegExp(version)} --locked`), `${file} installs ${tool} without --locked`);
    }
  }
  for (const file of ['.github/workflows/build.yml', '.github/workflows/release-candidate.yml', '.github/workflows/release.yml']) {
    assert.match(read(file), /node-version-file: \.node-version/);
  }
  // Dependency lifecycle scripts stay off. CI rebuilds only esbuild; fsevents ships its macOS binary prebuilt.
  const installScripts = Object.entries(JSON.parse(read('package-lock.json')).packages).filter(([, entry]) => entry.hasInstallScript).map(([path]) => path);
  assert.deepEqual(installScripts.filter(path => path !== 'node_modules/fsevents'), ['node_modules/esbuild'], 'review the new install script before allowing it in CI');
  for (const file of ['.github/workflows/build.yml', '.github/workflows/release-candidate.yml', '.github/workflows/release.yml']) {
    for (const [line] of read(file).matchAll(/^\s+- run: npm (?:ci|install)\b.*$/gm)) assert.match(line, /npm ci --ignore-scripts$/, `${file} runs dependency install scripts`);
  }
  const dockerInstalls = [...read('Dockerfile').matchAll(/^RUN npm (?!run ).*$/gm)].map(([line]) => line);
  assert.deepEqual(dockerInstalls, ['RUN npm ci --ignore-scripts', 'RUN npm rebuild esbuild'], 'Dockerfile runs dependency install scripts');
  // Jobs that hold signing secrets or id-token must not restore shared caches.
  for (const file of ['.github/workflows/release-candidate.yml', '.github/workflows/release.yml']) {
    const workflow = read(file);
    assert.doesNotMatch(workflow, /^\s*cache:/m, `${file} restores a package cache`);
    assert.doesNotMatch(workflow, /rust-cache|actions\/cache/, `${file} restores a shared cache`);
  }
  assert.match(read('run.sh'), /MESA_NODE_VERSION="\$\(cat \.node-version\)"/);
  assert.match(read('run.sh'), /source scripts\/posix-node\.sh\n[^\n]*\nmesa_ensure_node "\$MESA_NODE_VERSION"/);
  assert.doesNotMatch(read('run.sh'), /\bnvm\b/, 'run.sh must not install or modify nvm');
  assert.match(read('run.sh'), /source scripts\/posix-rust\.sh\nMESA_RUST_VERSION="[^\n]*rust-toolchain\.toml\)"\nmesa_ensure_rust "\$MESA_RUST_VERSION"/);
  // Changing .node-version must fail until each platform digest is re-reviewed.
  const posixNode = read('scripts/posix-node.sh');
  assert.match(posixNode, new RegExp(`\\[ "\\$version" = "${nodePin}" \\]`));
  assert.match(posixNode, /https:\/\/nodejs\.org\/dist\/v\$version\/\$name\.tar\.gz/);
  const posixDigests = [...posixNode.matchAll(/^\s+(darwin|linux)-(arm64|x64)\) printf '([0-9a-f]{64})' ;;$/gm)];
  const windowsDigests = [...read('scripts/windows-node.ps1').matchAll(/^\s+(?:x64|arm64) = '([0-9a-f]{64})'$/gm)];
  assert.equal(posixDigests.length, 4); assert.equal(windowsDigests.length, 2);
  assert.equal(new Set([...posixDigests.map(match => match[3]), ...windowsDigests.map(match => match[1])]).size, 6, 'Node archive digests must be distinct');
  assert.match(read('run.cmd'), /set \/p MESA_NODE_VERSION=<\.node-version/);
  assert.match(read('run.cmd'), /scripts\\windows-node\.ps1/);
  assert.match(read('run.cmd'), new RegExp(`rustup default ${rustPin}-msvc`));
  assert.doesNotMatch(read('run.cmd'), /rustup default stable/);
  assert.match(read('scripts/windows-node.ps1'), new RegExp(`if \\(\\$version -ne '${nodePin}'\\)`));
  // Relaunch reuses an installed pinned Node instead of downloading again.
  assert.match(read('scripts/windows-node.ps1'), /node\.exe'\) --version\) -eq "v\$version"\) \{ exit 0 \}/);
  assert.match(posixNode, /bin\/node" -v 2>\/dev\/null \|\| true\)" != "v\$version" \]; then/);
  assert.match(read('run.cmd'), />"%STAMP%" echo !CD!/);
}
test('development, CI and release use the exact reviewed toolchains', () => checkToolchains(file => readFileSync(file, 'utf8')));
test('the toolchain contract holds in a CRLF checkout', () => checkToolchains(file => readFileSync(file, 'utf8').replace(/\r?\n/g, '\r\n')));
test('every text file checks out with LF except cmd.exe batch files', () => {
  const attr = (name, file) => new RegExp(`: ${name}: (\\S+)$`).exec(execFileSync('git', ['check-attr', name, '--', file], { encoding: 'utf8' }).trim())?.[1];
  const eol = file => attr('eol', file);
  for (const file of ['.github/workflows/build.yml', 'docs/activity-api.md', 'scripts/toolchain-contract.check.mjs', 'scripts/windows-node.ps1', 'install.ps1', 'install.sh', 'package.json']) assert.equal(eol(file), 'lf', file);
  for (const file of ['run.cmd', 'example.bat']) assert.equal(eol(file), 'crlf', file);
  assert.equal(attr('text', 'public/THIRD_PARTY_NOTICES.txt'), 'unset', 'upstream license bytes are never converted');
});

// GitHub resolves `uses:` pins as commits. docs/release.md records each pin
// after `gh api repos/<repo>/commits/<sha>` confirmed it is a commit, not an
// annotated tag object.
export function actionPins(workflow) {
  return [...workflow.matchAll(/^\s*(?:-\s+)?uses:\s*(\S+)/gm)].map(([, ref]) => ref);
}
export function unreviewedPins(refs, reviewedTable) {
  const reviewed = new Set([...reviewedTable.matchAll(/^\| `([\w.-]+\/[\w.-]+)` \| `([0-9a-f]{40})` \|/gm)].map(([, repo, sha]) => `${repo.toLowerCase()}@${sha}`));
  return refs.filter(ref => {
    const match = /^([\w.-]+\/[\w.-]+)(?:\/[\w./-]+)?@([0-9a-f]{40})$/.exec(ref);
    return !match || !reviewed.has(`${match[1].toLowerCase()}@${match[2]}`);
  });
}
test('every workflow action is pinned to a reviewed commit SHA', () => {
  const table = read('docs/release.md');
  const refs = readdirSync('.github/workflows').filter(name => name.endsWith('.yml')).flatMap(name => actionPins(read(`.github/workflows/${name}`)));
  assert.ok(refs.length > 20);
  assert.deepEqual(unreviewedPins(refs, table), []);
  // The v3 annotated tag object of attest-build-provenance is not a commit.
  assert.deepEqual(unreviewedPins(['actions/attest-build-provenance@43d14bc2b83dec42d39ecae14e916627a18bb661', 'actions/checkout@v7', 'github/codeql-action/init@6f2ac81f5cd81fe351a197ba0b00d91d03cd2aee'], table), ['actions/attest-build-provenance@43d14bc2b83dec42d39ecae14e916627a18bb661', 'actions/checkout@v7']);
});
test('npm run typecheck covers every TypeScript file in scripts/', () => {
  // A script outside every tsconfig include escapes `npm run typecheck`.
  const included = new Set(['tsconfig.json', 'tsconfig.node.json'].flatMap(file => JSON.parse(read(file)).include));
  const scripts = readdirSync('scripts').filter(name => /\.(?:c|m)?tsx?$/.test(name)).map(name => `scripts/${name}`);
  assert.ok(scripts.includes('scripts/document-fuzz.entry.ts'));
  assert.deepEqual(scripts.filter(file => !included.has(file) && !included.has('scripts')), []);
});
test('the minimatch override keeps every locked copy above its advisories', () => {
  // GHSA-g3hv-75wg-m249 affects minimatch >=7.0.0 <11.0.1, every 10.x included.
  // GHSA-cf2h-pxjq-68xw affects 11.0.0 to 11.0.6 (quadratic pattern compile).
  // eslint and typescript-eslint still ask for ^10.2, so without the override
  // the lock resolves 10.x and `npm audit --audit-level=moderate` fails CI.
  assert.equal(JSON.parse(read('package.json')).overrides.minimatch, '^11.0.7');
  const lock = JSON.parse(read('package-lock.json'));
  const copies = Object.entries(lock.packages).filter(([path]) => /(?:^|\/)node_modules\/minimatch$/.test(path));
  assert.ok(copies.length > 0);
  for (const [path, { version }] of copies) {
    const [major, minor, patch] = version.split('.').map(Number);
    assert.ok(major > 11 || (major === 11 && (minor > 0 || patch >= 7)), `${path} ${version}`);
  }
});
