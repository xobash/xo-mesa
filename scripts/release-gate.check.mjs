import { it } from 'node:test';
import assert from 'node:assert/strict';
import { verifyRelease, requiredChecks } from './release-gate.mjs';
import { validateAcceptance, candidateProducts } from './release-acceptance.mjs';
import { matrixTargets, requiredWorkflows } from './native-acceptance-contract.mjs';
import { MACOS_RELEASE_TARGET, releaseTargetDir } from './tauri-targets.mjs';
const sha = 'a'.repeat(40), tag = 'v0.1.0', hash = 'b'.repeat(64);
function api(overrides = {}) {
  const responses = { [`contents/package.json?ref=${sha}`]: { content: Buffer.from(JSON.stringify({ version: "0.1.0" })).toString("base64") }, [`git/ref/tags/${tag}`]: { object: { type: 'tag', sha: 'c'.repeat(40) } }, [`git/tags/${'c'.repeat(40)}`]: { object: { type: 'commit', sha }, verification: { verified: true } }, 'branches/main': { protected: true, commit: { sha } }, [`compare/${sha}...${sha}`]: { status: 'identical' }, [`actions/workflows/build.yml/runs?head_sha=${sha}&status=success&per_page=100`]: { workflow_runs: [{ id: 1, head_sha: sha, head_branch: 'main', event: 'push', conclusion: 'success' }] }, 'actions/runs/1/jobs?per_page=100': { jobs: requiredChecks.map(name => ({ name, conclusion: 'success' })) }, ...overrides };
  return async url => ({ ok: true, json: async () => responses[url.split('/xo-mesa/')[1]] });
}
it('accepts only a verified signed tag on protected main with the entire exact-commit CI matrix', async () => {
  assert.deepEqual(await verifyRelease({ tag, sha, request: api() }), { tag, commit: sha, buildRun: 1 });
  for (const overrides of [{ [`git/ref/tags/${tag}`]: { object: { type: 'commit', sha } } }, { [`git/tags/${'c'.repeat(40)}`]: { object: { type: 'commit', sha }, verification: { verified: false } } }, { 'branches/main': { protected: false } }, { 'actions/runs/1/jobs?per_page=100': { jobs: [] } }]) await assert.rejects(verifyRelease({ tag, sha, request: api(overrides) }));
  await assert.rejects(verifyRelease({ tag: 'main', sha, request: api() }));
});
const products = ['macos', 'windows', 'linux'].map(platform => ({ name: `${platform}.dmg`, sha256: hash, platform }));
function summary() { return { schema: 1, commit: sha, tag, artifacts: products.map(({ name, sha256 }) => ({ name, sha256 })), targets: matrixTargets.map(target => ({ target, artifactSha256: hash, recordSha256: hash, workflows: requiredWorkflows.map(name => ({ name, result: 'pass', evidenceSha256: hash })) })) }; }
it('requires every native target and row and rejects stale, failed or private evidence', () => {
  const context = { commit: sha, tag, products };
  assert.deepEqual(validateAcceptance(summary(), context), summary());
  const stale = summary(); stale.commit = 'd'.repeat(40); assert.throws(() => validateAcceptance(stale, context));
  const failed = summary(); failed.targets[0].workflows[0].result = 'fail'; assert.throws(() => validateAcceptance(failed, context));
  const missing = summary(); missing.targets.pop(); assert.throws(() => validateAcceptance(missing, context));
  const privateRecord = summary(); privateRecord.targets[0].machine = 'private host'; assert.throws(() => validateAcceptance(privateRecord, context));
  const changed = summary(); changed.artifacts[0].sha256 = 'e'.repeat(64); assert.throws(() => validateAcceptance(changed, context));
});

import { validateNativeAudit, nativeAdvisoryReview } from './native-advisory-check.mjs';
const reviewDay = offset => new Date(Date.parse(`${nativeAdvisoryReview.reviewBy}T12:00:00Z`) + offset * 86400000);
const reviewDate = offset => reviewDay(offset).toISOString().slice(0, 10);
it('permits only the exact tracked upstream warning versions and fails on new vulnerabilities', () => {
  const clean = { vulnerabilities: { found: false, count: 0, list: [] }, warnings: {} };
  assert.equal(validateNativeAudit(clean), 0);
  const old = { ...clean, warnings: { unsound: [{ advisory: { id: 'RUSTSEC-2024-0429' }, package: { name: 'glib', version: '0.18.5' } }] } };
  assert.equal(validateNativeAudit(old, reviewDay(-1)), 1);
  assert.throws(() => validateNativeAudit(old, reviewDay(1)), /expired/);
  old.warnings.unsound[0].package.version = '0.18.6';
  assert.throws(() => validateNativeAudit(old));
  const zbus = { ...clean, warnings: { unmaintained: [{ advisory: { id: 'RUSTSEC-2026-0371' }, package: { name: 'zbus_names', version: '4.3.4' } }] } };
  assert.equal(validateNativeAudit(zbus, reviewDay(-1)), 1);
  zbus.warnings.unmaintained[0].package.version = '4.3.5';
  assert.throws(() => validateNativeAudit(zbus, reviewDay(-1)), /Unreviewed/);
  assert.throws(() => validateNativeAudit({ ...clean, vulnerabilities: { found: true, count: 1 } }));
});
it('admits a locked-only warning only while no build compiles that crate', () => {
  const chrono = { vulnerabilities: { found: false, count: 0, list: [] }, warnings: { unmaintained: [{ advisory: { id: 'RUSTSEC-2026-0543' }, package: { name: 'chrono', version: '0.4.45' } }] } };
  const asked = [];
  assert.equal(validateNativeAudit(chrono, reviewDay(-1), (name, version) => { asked.push(`${name}@${version}`); return false; }), 1);
  assert.deepEqual(asked, ['chrono@0.4.45']);
  assert.throws(() => validateNativeAudit(chrono, reviewDay(-1), () => true), /now compiled.*chrono/);
  assert.throws(() => validateNativeAudit(chrono, reviewDay(-1)), /now compiled/);
  assert.throws(() => validateNativeAudit(chrono, reviewDay(1), () => false), /expired/);
  chrono.warnings.unmaintained[0].package.version = '0.4.46';
  assert.throws(() => validateNativeAudit(chrono, reviewDay(-1), () => false), /Unreviewed/);
});
const dalekVulnerability = (version = '4.1.3', id = 'RUSTSEC-2026-0620') => ({ vulnerabilities: { found: true, count: 1, list: [{ advisory: { id, title: 'Scalar Multiplication Arithmetic Bug in AVX-512 Backend' }, package: { name: 'curve25519-dalek', version }, versions: { patched: ['>=5.1.0'] } }] }, warnings: {} });
it('admits the exact curve25519-dalek vulnerability only while its proof holds and the review is current', () => {
  const asked = [];
  assert.equal(validateNativeAudit(dalekVulnerability(), reviewDay(-1), () => true, key => { asked.push(key); return true; }), 0);
  assert.deepEqual(asked, ['RUSTSEC-2026-0620:curve25519-dalek:4.1.3']);
  assert.throws(() => validateNativeAudit(dalekVulnerability(), reviewDay(-1)), /no longer proven unaffected/);
  assert.throws(() => validateNativeAudit(dalekVulnerability(), reviewDay(-1), () => true, () => 'yes'), /no longer proven unaffected/);
  assert.throws(() => validateNativeAudit(dalekVulnerability(), reviewDay(-1), () => true, () => { throw new Error('proof broke'); }), /proof broke/);
  assert.throws(() => validateNativeAudit(dalekVulnerability('4.1.2'), reviewDay(-1), () => true, () => true), /vulnerability found: RUSTSEC-2026-0620:curve25519-dalek:4\.1\.2/);
  assert.throws(() => validateNativeAudit(dalekVulnerability('4.1.3', 'RUSTSEC-2026-0621'), reviewDay(-1), () => true, () => true), /vulnerability found/);
  assert.throws(() => validateNativeAudit(dalekVulnerability(), reviewDay(1), () => true, () => true), /expired/);
  const hidden = dalekVulnerability();
  hidden.vulnerabilities.count = 2;
  assert.throws(() => validateNativeAudit(hidden, reviewDay(-1), () => true, () => true), /inconsistent/);
});
import { avx512BackendUnbuilt } from './native-advisory-check.mjs';
it('proves the curve25519-dalek AVX-512 backend unbuilt only on a stable pin without dalek cfg flags', () => {
  const root = mkdtempSync(join(tmpdir(), 'mesa-dalek-proof-'));
  const pin = channel => writeFileSync(join(root, 'rust-toolchain.toml'), `[toolchain]\nchannel = "${channel}"\nprofile = "minimal"\n`);
  try {
    assert.throws(() => avx512BackendUnbuilt(root, {}), /rust-toolchain\.toml unreadable/);
    pin('1.96.0');
    assert.throws(() => avx512BackendUnbuilt(root, {}), /package\.json unreadable/);
    writeFileSync(join(root, 'package.json'), '{"scripts":{"tauri":"tauri"}}\n');
    assert.equal(avx512BackendUnbuilt(root, {}), true);
    for (const channel of ['nightly', 'nightly-2026-11-01', 'beta', 'stable', '1.96.0-nightly']) {
      pin(channel);
      assert.throws(() => avx512BackendUnbuilt(root, {}), /exact stable release/, channel);
    }
    pin('1.96.0');
    assert.throws(() => avx512BackendUnbuilt(root, { RUSTFLAGS: '--cfg curve25519_dalek_backend="simd"' }), /RUSTFLAGS sets/);
    assert.throws(() => avx512BackendUnbuilt(root, { CARGO_ENCODED_RUSTFLAGS: '--cfg\x1fnightly' }), /CARGO_ENCODED_RUSTFLAGS sets/);
    mkdirSync(join(root, 'src-tauri/.cargo'), { recursive: true });
    writeFileSync(join(root, 'src-tauri/.cargo/config.toml'), '[build]\nrustflags = ["--cfg", "nightly"]\n');
    assert.throws(() => avx512BackendUnbuilt(root, {}), /src-tauri\/\.cargo\/config\.toml sets/);
    rmSync(join(root, 'src-tauri'), { recursive: true });
    mkdirSync(join(root, '.github/workflows'), { recursive: true });
    writeFileSync(join(root, '.github/workflows/build.yml'), 'env:\n  RUSTFLAGS: --cfg curve25519_dalek_backend="simd"\n');
    assert.throws(() => avx512BackendUnbuilt(root, {}), /build\.yml sets/);
    rmSync(join(root, '.github'), { recursive: true });
    assert.equal(avx512BackendUnbuilt(root, {}), true);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

// The crate's build.rs sets cfg(nightly) from the rustc it is compiled with,
// so anything that selects another compiler voids the stable-pin proof.
it('fails the curve25519-dalek proof when the build can select a nightly compiler', () => {
  const root = mkdtempSync(join(tmpdir(), 'mesa-dalek-toolchain-'));
  writeFileSync(join(root, 'rust-toolchain.toml'), '[toolchain]\nchannel = "1.96.0"\n');
  writeFileSync(join(root, 'package.json'), '{"scripts":{"tauri":"tauri"}}\n');
  const workflow = (name, text) => {
    mkdirSync(join(root, '.github/workflows'), { recursive: true });
    writeFileSync(join(root, '.github/workflows', name), text);
  };
  try {
    assert.equal(avx512BackendUnbuilt(root, { RUSTUP_TOOLCHAIN: '1.96.0', RUSTC_WRAPPER: '' }), true);
    assert.equal(avx512BackendUnbuilt(root, { RUSTUP_TOOLCHAIN: '1.96.0-x86_64-unknown-linux-gnu' }), true);
    for (const value of ['nightly', 'nightly-2026-10-06', 'stable', '1.95.0', '1.96.0-nightly']) {
      assert.throws(() => avx512BackendUnbuilt(root, { RUSTUP_TOOLCHAIN: value }), /RUSTUP_TOOLCHAIN selects/, value);
    }
    for (const name of ['RUSTC', 'RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER', 'CARGO_BUILD_RUSTC', 'CARGO_BUILD_RUSTC_WRAPPER']) {
      assert.throws(() => avx512BackendUnbuilt(root, { [name]: '/opt/rust-nightly/bin/rustc' }), new RegExp(`${name} selects`), name);
    }
    for (const file of ['rust-toolchain', 'src-tauri/rust-toolchain', 'src-tauri/rust-toolchain.toml']) {
      mkdirSync(join(root, 'src-tauri'), { recursive: true });
      writeFileSync(join(root, file), 'nightly\n');
      assert.throws(() => avx512BackendUnbuilt(root, {}), /overrides the root rust-toolchain\.toml/, file);
      rmSync(join(root, file));
    }
    mkdirSync(join(root, '.cargo'), { recursive: true });
    writeFileSync(join(root, '.cargo/config.toml'), '[build]\nrustc-wrapper = "nightly-rustc"\n');
    assert.throws(() => avx512BackendUnbuilt(root, {}), /config\.toml selects a compiler/);
    rmSync(join(root, '.cargo'), { recursive: true });
    workflow('build.yml', 'steps:\n  - run: cargo +nightly tauri build\n');
    assert.throws(() => avx512BackendUnbuilt(root, {}), /build\.yml runs cargo \+nightly/);
    workflow('build.yml', 'steps:\n  - run: cargo +1.96.0 build --locked\n');
    assert.equal(avx512BackendUnbuilt(root, {}), true);
    workflow('parser-fuzz.yml', 'steps:\n  - run: cargo +1.96.0 install cargo-fuzz\n  - run: cargo +nightly-2026-10-06 fuzz run sync_input\n');
    assert.equal(avx512BackendUnbuilt(root, {}), true);
    workflow('parser-fuzz.yml', 'steps:\n  - run: cargo +nightly-2026-10-06 build --release\n');
    assert.throws(() => avx512BackendUnbuilt(root, {}), /parser-fuzz\.yml runs cargo \+nightly-2026-10-06/);
    rmSync(join(root, '.github/workflows/parser-fuzz.yml'));
    workflow('release.yml', 'steps:\n  - run: cargo +nightly-2026-10-06 fuzz run sync_input\n');
    assert.throws(() => avx512BackendUnbuilt(root, {}), /release\.yml runs cargo \+nightly/);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

import { mkdtempSync, writeFileSync, rmSync, appendFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createHash } from 'node:crypto';
it('admits exact package inventories and rejects changed bytes or unapproved extra products', () => {
  const dir = mkdtempSync(join(tmpdir(), 'mesa-release-inventory-'));
  const payload = 'reviewed package';
  const checksum = createHash('sha256').update(payload).digest('hex');
  try {
    for (const [platform, names] of Object.entries({ macos: ['Mesa.dmg', 'Mesa.app.tar.gz', 'Mesa.app.tar.gz.sig'], windows: ['Mesa.msi', 'Mesa-setup.exe', 'Mesa-setup.exe.sig'], linux: ['Mesa.AppImage', 'Mesa.deb', 'Mesa.AppImage.sig'], source: [`Mesa-${tag}-source.tar.gz`, `Mesa-${tag}-sbom-npm.cdx.json`, `Mesa-${tag}-sbom-cargo.cdx.json`], updater: ['latest.json'] })) {
      writeFileSync(join(dir, `candidate-${platform}.json`), JSON.stringify({ schema: 1, platform, commit: sha, tag }));
      writeFileSync(join(dir, `checksums-${platform}.txt`), names.map(name => `${checksum}  ${name}`).join('\n') + '\n');
      for (const name of names) writeFileSync(join(dir, name), payload);
    }
    assert.equal(candidateProducts(dir, sha, tag).length, 13);
    rmSync(join(dir, `Mesa-${tag}-sbom-cargo.cdx.json`));
    assert.throws(() => candidateProducts(dir, sha, tag));
    // A release without its update feed or a package signature is incomplete.
    writeFileSync(join(dir, `Mesa-${tag}-sbom-cargo.cdx.json`), payload);
    rmSync(join(dir, 'latest.json'));
    assert.throws(() => candidateProducts(dir, sha, tag), /checksum|ENOENT/);
    writeFileSync(join(dir, 'latest.json'), payload);
    writeFileSync(join(dir, 'checksums-windows.txt'), ['Mesa.msi', 'Mesa-setup.exe'].map(name => `${checksum}  ${name}`).join('\n') + '\n');
    assert.throws(() => candidateProducts(dir, sha, tag), /product/);
    writeFileSync(join(dir, 'checksums-windows.txt'), ['Mesa.msi', 'Mesa-setup.exe', 'Mesa-setup.exe.sig'].map(name => `${checksum}  ${name}`).join('\n') + '\n');
    assert.equal(candidateProducts(dir, sha, tag).length, 13);
    writeFileSync(join(dir, `Mesa-${tag}-sbom-cargo.cdx.json`), payload);
    writeFileSync(join(dir, 'Mesa.dmg'), 'changed');
    assert.throws(() => candidateProducts(dir, sha, tag));
    writeFileSync(join(dir, 'Mesa.dmg'), payload);
    writeFileSync(join(dir, 'unapproved.txt'), payload);
    appendFileSync(join(dir, 'checksums-linux.txt'), `${checksum}  unapproved.txt\n`);
    assert.throws(() => candidateProducts(dir, sha, tag));
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

import { mkdirSync, readFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
it('CI builds and tests Windows the way release does; the Windows frontend job cannot fail the run', () => {
  const build = readFileSync(fileURLToPath(new URL('../.github/workflows/build.yml', import.meta.url)), 'utf8').replace(/\r\n/g, '\n');
  // The desktop job builds each platform with the command its release runs
  // (the launcher and native bundlers, no wrapper action) and uploads from
  // the release folder. The launcher adds the Windows target triple and bundles.
  const desktopJob = build.slice(build.indexOf('\n  desktop:\n'));
  assert.match(desktopJob, /\n {6}- name: Build the desktop app\n {8}run: npm run mesa:build -- \$\{\{ matrix\.args \}\}\n/);
  assert.doesNotMatch(build, /tauri-action/);
  assert.match(desktopJob, /name: windows\n {12}args: ''\n/);
  assert.match(desktopJob, new RegExp(`name: macos\\n {12}args: --target ${MACOS_RELEASE_TARGET}\\n`));
  assert.match(desktopJob, /name: linux\n {12}args: --bundles appimage,deb\n/);
  const launcher = readFileSync(fileURLToPath(new URL('./dev.mjs', import.meta.url)), 'utf8');
  assert.match(launcher, /tauriArgs\.push\("--target", WINDOWS_TARGET\);/);
  assert.match(launcher, /tauriArgs\.push\("--bundles", "msi", "nsis"\);/);
  for (const platform of ['windows', 'macos']) assert.ok(build.includes(`${releaseTargetDir(platform)}/bundle/**/*`), platform);
  assert.ok(build.includes(`${releaseTargetDir('linux')}/bundle/**/*`));
  // The Linux release builds the same two bundles.
  const candidate = readFileSync(fileURLToPath(new URL('../.github/workflows/release-candidate.yml', import.meta.url)), 'utf8');
  assert.match(candidate, /npm run mesa:build -- --bundles appimage,deb /);
  // Stock Windows runs the JS gates, and the installer check runs under PowerShell 7.
  const windowsJob = build.slice(build.indexOf('\n  frontend-windows:\n'), build.indexOf('\n  rust:\n'));
  assert.match(windowsJob, /runs-on: windows-latest\n/);
  for (const step of ['npm test', 'npm run test:toolchains', 'npm run test:release']) assert.ok(windowsJob.includes(`- run: ${step}\n`), step);
  assert.match(build, /shell: pwsh\n\s+run: \.\/scripts\/windows-installer-behavior\.check\.ps1/);
  // The Windows frontend job is advisory. The gate admits only a run whose overall
  // conclusion is success, so the job must not be able to fail the workflow:
  // continue-on-error at job level, and no job waits on it.
  const job = windowsJob.split('\n    steps:\n')[0] + '\n';
  assert.match(job, /\n    continue-on-error: true\n/);
  assert.match(windowsJob, /fetch-depth: 0\n/);
  assert.doesNotMatch(build, /needs:[^\n]*frontend-windows/);
  assert.deepEqual(requiredChecks, ['frontend', 'rust (ubuntu-latest)', 'rust (windows-latest)', 'rust (macos-latest)', 'rust-advisory', 'desktop (macos-latest, macos)', 'desktop (ubuntu-latest, linux)', 'desktop (windows-latest, windows)']);
  assert.match(readFileSync(fileURLToPath(new URL('./release-gate.mjs', import.meta.url)), 'utf8'), /run\.conclusion === 'success'/, 'if the gate stops requiring a successful run, revisit this job');
});

it('the Linux frontend job builds the production bundle once, through the Docker-context notice check', () => {
  const build = readFileSync(fileURLToPath(new URL('../.github/workflows/build.yml', import.meta.url)), 'utf8').replace(/\r\n/g, '\n');
  const frontend = build.slice(build.indexOf('\n  frontend:\n'), build.indexOf('\n  frontend-windows:\n'));
  assert.ok(frontend.includes('- run: npm run test:notices\n'));
  assert.doesNotMatch(frontend, /- run: npm run build\b/);
  // The notice check must keep running the image's own build script.
  const notices = readFileSync(fileURLToPath(new URL('./third-party-notices.check.mjs', import.meta.url)), 'utf8');
  assert.match(notices, /spawnSync\(process\.execPath, \[npm, 'run', scripts\[0\]\]/);
  assert.match(readFileSync(fileURLToPath(new URL('../Dockerfile', import.meta.url)), 'utf8'), /^RUN npm run build$/m);
});

it('packages Windows products from the target-triple folder that the launcher builds into', () => {
  const root = mkdtempSync(join(tmpdir(), 'mesa-release-windows-'));
  try {
    const bundle = join(root, 'src-tauri', 'target', 'x86_64-pc-windows-msvc', 'release', 'bundle');
    mkdirSync(join(bundle, 'msi'), { recursive: true });
    mkdirSync(join(bundle, 'nsis'), { recursive: true });
    writeFileSync(join(bundle, 'msi', 'Mesa_0.1.0_x64_en-US.msi'), 'msi bytes');
    writeFileSync(join(bundle, 'nsis', 'Mesa_0.1.0_x64-setup.exe'), 'nsis bytes');
    writeFileSync(join(bundle, 'nsis', 'Mesa_0.1.0_x64-setup.exe.sig'), 'nsis signature');
    // MSI installs never update silently; their updater signature is not shipped.
    writeFileSync(join(bundle, 'msi', 'Mesa_0.1.0_x64_en-US.msi.sig'), 'msi signature');
    const script = fileURLToPath(new URL('./release-products.mjs', import.meta.url));
    const result = spawnSync(process.execPath, [script, 'windows'], { cwd: root, encoding: 'utf8', env: { ...process.env, MESA_RELEASE_SHA: sha, MESA_RELEASE_TAG: tag } });
    assert.equal(result.status, 0, result.stderr);
    const output = join(root, 'output', 'release-windows');
    const listed = readFileSync(join(output, 'checksums-windows.txt'), 'utf8').trim().split('\n').map(line => line.split('  ')[1]);
    assert.deepEqual(listed.sort(), ['Mesa_0.1.0_x64-setup.exe', 'Mesa_0.1.0_x64-setup.exe.sig', 'Mesa_0.1.0_x64_en-US.msi']);
    assert.deepEqual(JSON.parse(readFileSync(join(output, 'candidate-windows.json'), 'utf8')), { schema: 1, platform: 'windows', commit: sha, tag });
  } finally { rmSync(root, { recursive: true, force: true }); }
});

// Skipped on Windows: a 300-level path exceeds the 260-character MAX_PATH.
it('packages products nested 300 folders deep on a small stack', { skip: process.platform === 'win32' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'mesa-release-deep-'));
  try {
    const bundle = join(root, 'src-tauri', 'target', 'x86_64-pc-windows-msvc', 'release', 'bundle');
    const deep = join(bundle, ...Array(300).fill('d'));
    mkdirSync(deep, { recursive: true });
    mkdirSync(join(bundle, 'msi'));
    writeFileSync(join(bundle, 'msi', 'Mesa_0.1.0_x64_en-US.msi'), 'msi bytes');
    writeFileSync(join(deep, 'Mesa_0.1.0_x64-setup.exe'), 'nsis bytes');
    writeFileSync(join(deep, 'Mesa_0.1.0_x64-setup.exe.sig'), 'nsis signature');
    const script = fileURLToPath(new URL('./release-products.mjs', import.meta.url));
    // 80 KB is enough for Node itself but not for one JS frame per folder level.
    const result = spawnSync(process.execPath, ['--stack-size=80', script, 'windows'], { cwd: root, encoding: 'utf8', env: { ...process.env, MESA_RELEASE_SHA: sha, MESA_RELEASE_TAG: tag } });
    assert.equal(result.status, 0, result.stderr);
    const listed = readFileSync(join(root, 'output', 'release-windows', 'checksums-windows.txt'), 'utf8').trim().split('\n').map(line => line.split('  ')[1]);
    assert.deepEqual(listed.sort(), ['Mesa_0.1.0_x64-setup.exe', 'Mesa_0.1.0_x64-setup.exe.sig', 'Mesa_0.1.0_x64_en-US.msi']);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

it('keeps the acceptance contract, template and native acceptance guide on the same row names', () => {
  const tableNames = (text, heading) => {
    const section = text.slice(text.indexOf(`\n${heading}\n`) + 1).split(/\n#{2,3} /)[0];
    return [...section.matchAll(/^\| ([^|]+?) \|/gm)].map(match => match[1]).slice(1).filter(name => !/^-+$/.test(name));
  };
  const guide = readFileSync(fileURLToPath(new URL('../docs/native-acceptance.md', import.meta.url)), 'utf8').replace(/\r\n/g, '\n');
  // A row marked "(pending)" in the guide is not yet required.
  const required = names => names.filter(name => !name.endsWith(' (pending)'));
  assert.deepEqual(tableNames(guide, '## Support Matrix'), matrixTargets);
  assert.deepEqual(required(tableNames(guide, '## Required Workflows')), requiredWorkflows);
  const template = spawnSync(process.execPath, [fileURLToPath(new URL('./native-acceptance-template.mjs', import.meta.url))], { encoding: 'utf8' });
  assert.equal(template.status, 0, template.stderr);
  assert.deepEqual(tableNames(template.stdout, '## Supported Matrix Targets'), matrixTargets);
  assert.deepEqual(tableNames(template.stdout, '## Required Rows'), requiredWorkflows);
});

import { chmodSync } from 'node:fs';
import { dirname } from 'node:path';
import { reviewExpiryWarning } from './native-advisory-check.mjs';
function runAdvisoryCheck(report, status, args = [], today = null, tree = { status: 0, out: '' }) {
  const bin = mkdtempSync(join(tmpdir(), 'mesa-fake-cargo-'));
  try {
    writeFileSync(join(bin, 'report.json'), JSON.stringify(report));
    writeFileSync(join(bin, 'tree.txt'), tree.out);
    writeFileSync(join(bin, 'cargo'), `#!/bin/sh\nif [ "$1" = tree ]; then printf '%s\\n' "$*" >> "${join(bin, 'tree-args.txt')}"; cat "${join(bin, 'tree.txt')}"; echo "tree diagnostic" >&2; exit ${tree.status}; fi\ncat "${join(bin, 'report.json')}"\nexit ${status}\n`);
    chmodSync(join(bin, 'cargo'), 0o755);
    const clock = today ? ['--import', 'data:text/javascript,' + encodeURIComponent(`const Real = Date; globalThis.Date = class extends Real { constructor(...a) { super(...(a.length ? a : ['${today}T12:00:00Z'])); } };`)] : [];
    const script = fileURLToPath(new URL('./native-advisory-check.mjs', import.meta.url));
    return spawnSync(process.execPath, [...clock, script, ...args], { encoding: 'utf8', env: { PATH: `${bin}:${dirname(process.execPath)}:/usr/bin:/bin` } });
  } finally { rmSync(bin, { recursive: true, force: true }); }
}
it('prints the cargo audit vulnerability list when the native audit fails', { skip: process.platform === 'win32' && 'uses a POSIX fake cargo' }, () => {
  const report = { vulnerabilities: { found: true, count: 1, list: [{ advisory: { id: 'RUSTSEC-2099-0001', title: 'Example flaw' }, package: { name: 'example-crate', version: '1.2.3' }, versions: { patched: ['>=1.2.4'] } }] }, warnings: {} };
  const result = runAdvisoryCheck(report, 1);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /vulnerability RUSTSEC-2099-0001 example-crate 1\.2\.3: Example flaw; patched: >=1\.2\.4/);
});
it('passes the reviewed curve25519-dalek vulnerability end to end when cargo audit exits 1, and only that one', { skip: process.platform === 'win32' && 'uses a POSIX fake cargo' }, () => {
  const today = reviewDate(-30);
  const passed = runAdvisoryCheck(dalekVulnerability(), 1, [], today);
  assert.equal(passed.status, 0, passed.stderr);
  assert.match(passed.stdout, /1 reviewed vulnerabilities proven unaffected/);
  const other = runAdvisoryCheck(dalekVulnerability('4.1.4'), 1, [], today);
  assert.equal(other.status, 1);
  assert.match(other.stderr, /vulnerability found: RUSTSEC-2026-0620:curve25519-dalek:4\.1\.4/);
  assert.equal(runAdvisoryCheck(dalekVulnerability(), 1, [], reviewDate(1)).status, 1);
  assert.equal(runAdvisoryCheck(dalekVulnerability(), 2, [], today).status, 1);
});
it('proves a locked-only warning with cargo tree and fails closed', { skip: process.platform === 'win32' && 'uses a POSIX fake cargo' }, () => {
  const report = { vulnerabilities: { found: false, count: 0, list: [] }, warnings: { unmaintained: [{ advisory: { id: 'RUSTSEC-2026-0543', title: 'chrono is unmaintained' }, package: { name: 'chrono', version: '0.4.45' } }] } };
  const today = reviewDate(-30);
  assert.equal(runAdvisoryCheck(report, 0, [], today).status, 0);
  const built = runAdvisoryCheck(report, 0, [], today, { status: 0, out: 'chrono v0.4.45\n' });
  assert.equal(built.status, 1);
  assert.match(built.stderr, /now compiled: RUSTSEC-2026-0543:chrono/);
  const broken = runAdvisoryCheck(report, 0, [], today, { status: 101, out: '' });
  assert.equal(broken.status, 1);
  assert.match(broken.stderr, /Could not prove chrono@0\.4\.45 is not compiled[\s\S]*tree diagnostic/);
});
it('prints cargo audit diagnostics when the audit exits without a usable report', { skip: process.platform === 'win32' && 'uses a POSIX fake cargo' }, () => {
  const bin = mkdtempSync(join(tmpdir(), 'mesa-fake-cargo-'));
  try {
    writeFileSync(join(bin, 'cargo'), '#!/bin/sh\necho "error: advisory database fetch failed" >&2\nexit 2\n');
    chmodSync(join(bin, 'cargo'), 0o755);
    const script = fileURLToPath(new URL('./native-advisory-check.mjs', import.meta.url));
    const result = spawnSync(process.execPath, [script], { encoding: 'utf8', env: { PATH: `${bin}:${dirname(process.execPath)}:/usr/bin:/bin` } });
    assert.equal(result.status, 1);
    assert.match(result.stderr, /advisory database fetch failed/);
  } finally { rmSync(bin, { recursive: true, force: true }); }
});
it('fails the scheduled review seven days before the advisory exception expires', { skip: process.platform === 'win32' && 'uses a POSIX fake cargo' }, () => {
  const due7 = reviewDate(-7), by = escapeRegExp(nativeAdvisoryReview.reviewBy);
  assert.equal(reviewExpiryWarning(new Date(`${reviewDate(-8)}T23:59:00Z`)), null);
  assert.match(reviewExpiryWarning(new Date(`${due7}T00:00:00Z`)), new RegExp(`expires on ${by} \\(7 days\\)`));
  const clean = { vulnerabilities: { found: false, count: 0, list: [] }, warnings: {} };
  assert.equal(runAdvisoryCheck(clean, 0, ['--fail-days-before-expiry', '7'], reviewDate(-8)).status, 0);
  const due = runAdvisoryCheck(clean, 0, ['--fail-days-before-expiry', '7'], reviewDate(-6));
  assert.equal(due.status, 1);
  assert.match(due.stderr, new RegExp(`expires on ${by} \\(6 days\\)`));
  assert.equal(runAdvisoryCheck(clean, 0, [], reviewDate(-6)).status, 0);
});

import { validateReleaseNotes, releaseNotesPath } from './release-notes.mjs';
it('publishes only completed reviewed release notes for the exact tag', () => {
  const sections = ['Known limitations', 'OS and runtime requirements', 'Test matrix', 'Security notes', 'SBOM scope'];
  const notes = (title = `# Mesa ${tag}`, omit = '') => [title, '', 'Early alpha.', ...sections.filter(name => name !== omit).flatMap(name => ['', `## ${name}`, '', `${name} details.`])].join('\n') + '\n';
  assert.equal(validateReleaseNotes(notes(), tag), true);
  assert.throws(() => validateReleaseNotes(notes('# Mesa v0.2.0'), tag), /start with/);
  for (const name of sections) assert.throws(() => validateReleaseNotes(notes(undefined, name), tag), new RegExp(name));
  assert.throws(() => validateReleaseNotes(notes().replace('Early alpha.', 'TBD: summary'), tag), /placeholders/);
  const template = readFileSync(fileURLToPath(new URL('../.github/release-notes/TEMPLATE.md', import.meta.url)), 'utf8');
  assert.throws(() => validateReleaseNotes(template.replace('vX.Y.Z', tag), tag), /placeholders/);
  assert.equal(releaseNotesPath('v0.1.0-alpha.1'), '.github/release-notes/v0.1.0-alpha.1.md');
  assert.throws(() => releaseNotesPath('../v0.1.0'));
});

import { labelSbom } from './release-source.mjs';
const escapeRegExp = (value) => value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
it('builds the source archive and scope-labeled SBOMs from the clean release commit only', { skip: process.platform === 'win32' && 'uses POSIX fake npm and cargo' }, () => {
  const root = mkdtempSync(join(tmpdir(), 'mesa-release-source-'));
  const bin = mkdtempSync(join(tmpdir(), 'mesa-release-tools-'));
  const git = (...args) => { const result = spawnSync('git', args, { cwd: root, encoding: 'utf8', env: { ...process.env, GIT_AUTHOR_NAME: 'xobash', GIT_AUTHOR_EMAIL: 'xobash@users.noreply.github.com', GIT_COMMITTER_NAME: 'xobash', GIT_COMMITTER_EMAIL: 'xobash@users.noreply.github.com' } }); assert.equal(result.status, 0, result.stderr); return result.stdout.trim(); };
  try {
    mkdirSync(join(root, 'src-tauri'));
    writeFileSync(join(root, 'README.md'), '# Mesa\n');
    writeFileSync(join(root, 'src-tauri', 'Cargo.lock'), 'version = 4\n');
    writeFileSync(join(root, 'package.json'), '{"name":"xo-mesa"}\n');
    git('init', '-q'); git('add', '.'); git('-c', 'commit.gpgsign=false', 'commit', '-qm', 'Release fixture');
    const commit = git('rev-parse', 'HEAD');
    writeFileSync(join(bin, 'npm'), '#!/bin/sh\nprintf \'{"bomFormat":"CycloneDX","metadata":{"component":{"name":"%s"}},"components":[]}\' "${PWD##*/}"\n');
    writeFileSync(join(bin, 'cargo'), `#!/bin/sh\nprintf '{"bomFormat":"CycloneDX","metadata":{"component":{"bom-ref":"path+file://%s/src-tauri#mesa@0.1.0"}},"components":[]}' "$PWD" > src-tauri/mesa-cargo-sbom.json\n`);
    for (const tool of ['npm', 'cargo']) chmodSync(join(bin, tool), 0o755);
    const script = fileURLToPath(new URL('./release-source.mjs', import.meta.url));
    const env = { ...process.env, PATH: `${bin}:${dirname(process.execPath)}:/usr/bin:/bin`, MESA_RELEASE_SHA: commit, MESA_RELEASE_TAG: tag };
    const result = spawnSync(process.execPath, [script], { cwd: root, encoding: 'utf8', env });
    assert.equal(result.status, 0, result.stderr);
    const output = join(root, 'output', 'release-source');
    const cargo = readFileSync(join(output, `Mesa-${tag}-sbom-cargo.cdx.json`), 'utf8');
    assert.match(cargo, /path\+file:\/\/\/xo-mesa\/src-tauri/);
    assert.doesNotMatch(cargo, new RegExp(root.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
    assert.match(cargo, /mesa:sbom-scope/);
    assert.equal(JSON.parse(readFileSync(join(output, `Mesa-${tag}-sbom-npm.cdx.json`), 'utf8')).metadata.component.name, 'xo-mesa');
    assert.match(spawnSync('tar', ['-tzf', join(output, `Mesa-${tag}-source.tar.gz`)], { encoding: 'utf8' }).stdout, new RegExp(`^Mesa-${tag}/README\\.md$`, 'm'));
    assert.deepEqual(JSON.parse(readFileSync(join(output, 'candidate-source.json'), 'utf8')), { schema: 1, platform: 'source', commit, tag });
    assert.equal(readFileSync(join(output, 'checksums-source.txt'), 'utf8').trim().split('\n').length, 3);
    assert.equal(spawnSync('git', ['status', '--porcelain', '--', '.', ':(exclude)output'], { cwd: root, encoding: 'utf8' }).stdout, '');
    rmSync(join(root, 'output'), { recursive: true });
    writeFileSync(join(root, 'README.md'), '# Changed\n');
    const dirty = spawnSync(process.execPath, [script], { cwd: root, encoding: 'utf8', env });
    assert.equal(dirty.status, 1);
    assert.match(dirty.stderr, /uncommitted/);
    git('checkout', '--', 'README.md');
    const other = spawnSync(process.execPath, [script], { cwd: root, encoding: 'utf8', env: { ...env, MESA_RELEASE_SHA: 'f'.repeat(40) } });
    assert.equal(other.status, 1);
    assert.match(other.stderr, /not the release commit/);
  } finally { rmSync(root, { recursive: true, force: true }); rmSync(bin, { recursive: true, force: true }); }
  assert.throws(() => labelSbom('{"bomFormat":"SPDX"}', 'scope', '/x'), /CycloneDX/);
});

// A Windows checkout may turn LF into CRLF; these checks read text, not line endings.
function checkSigningCleanup(windows, candidate) {
  [windows, candidate] = [windows, candidate].map(text => text.replace(/\r\n/g, '\n'));
  const build = windows.indexOf('npm run mesa:build');
  assert.ok(build > 0);
  for (const step of ['Remove-Item -LiteralPath $pfx -Force', '$password = $null', 'Remove-Item Env:WINDOWS_CERTIFICATE_BASE64, Env:WINDOWS_CERTIFICATE_PASSWORD']) {
    const at = windows.indexOf(step);
    assert.ok(at > windows.indexOf('Signing identity mismatch') && at < build, step);
  }
  const removed = candidate.indexOf('rm -f "$RUNNER_TEMP/mesa-release.p12"\n');
  assert.ok(removed > candidate.indexOf('security import "$RUNNER_TEMP/mesa-release.p12"'));
  assert.ok(removed < candidate.indexOf('scripts/release-macos.sh'));
}
it('removes transient signing material before any release build runs', () => {
  const windows = readFileSync(fileURLToPath(new URL('./release-windows.ps1', import.meta.url)), 'utf8');
  const candidate = readFileSync(fileURLToPath(new URL('../.github/workflows/release-candidate.yml', import.meta.url)), 'utf8');
  checkSigningCleanup(windows, candidate);
  const crlf = text => text.replace(/\r?\n/g, '\r\n');
  checkSigningCleanup(crlf(windows), crlf(candidate));
});

it('registers every security control exactly once, with no gaps', async () => {
  const { readFileSync } = await import('node:fs');
  const ids = [...readFileSync('docs/security-controls.md', 'utf8').matchAll(/^\| CONTROL-(\d{3}) \|/gm)].map((m) => Number(m[1]));
  const duplicates = ids.filter((id, i) => ids.indexOf(id) !== i);
  assert.deepEqual(duplicates, [], `duplicate control IDs: ${duplicates.join(', ')}`);
  assert.deepEqual([...ids].sort((a, b) => a - b), Array.from({ length: ids.length }, (_, i) => i + 1));
});
