import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
const trackedWarnings = new Set([
  'RUSTSEC-2024-0429:glib:0.18.5:unsound', 'RUSTSEC-2024-0370:proc-macro-error:1.0.4:unmaintained',
  'RUSTSEC-2026-0370:zvariant:5.15.0:unmaintained', 'RUSTSEC-2026-0371:zbus_names:4.3.4:unmaintained', 'RUSTSEC-2026-0372:zvariant_derive:5.15.0:unmaintained',
]);
// Registry review 2026-11-28: no vulnerabilities; all five warnings are
// informational and Linux-only. Locked Tauri 2.12.1 / wry 0.57.0 requires glib
// 0.18.5; Tauri 2.13.0 with wry 0.58 moved to gtk 0.19 and glib 0.22, so that
// upgrade plus Linux native acceptance removes the two GTK warnings. The zbus 5
// crates moved into zbus 6 (2026-10-16); keyring 4.2.0 (through
// zbus-secret-service-keyring-store 1.0.1 and secret-service 5) and the latest
// tauri-plugin-opener 2.7.3 and tauri-plugin-single-instance 2.5.5 still
// require zbus 5 (locked: 2.5.5 and 2.5.2).
// Cargo locks every optional dependency, so a crate can be in the lock and in
// the audit without ever being built. These are admitted only while cargo tree
// finds no use on any target, feature or edge kind; a failed proof rejects them.
// chrono: optional in serde_with (via tauri-utils), never enabled (2026-11-22).
const lockedOnlyWarnings = new Set(['RUSTSEC-2026-0543:chrono:0.4.45:unmaintained']);
// Vulnerabilities are admitted only for an exact advisory:crate:version whose
// proof holds on every run; a false, thrown or missing proof fails.
// curve25519-dalek 4.1.3 (spake2 0.4.0, sync pairing), reviewed 2026-12-01: the
// AVX-512 code is built only under cfg(nightly) (src/backend/mod.rs,
// src/backend/vector/mod.rs), which its build.rs sets only for a nightly rustc.
// No fix: curve25519-dalek 4.2.0 is yanked, spake2 0.5 is pre-release only.
const provenVulnerabilities = new Map([['RUSTSEC-2026-0620:curve25519-dalek:4.1.3', root => avx512BackendUnbuilt(root)]]);
export const nativeAdvisoryReview = { reviewedOn: '2026-11-28', reviewBy: '2027-01-27', removal: 'Upgrade the complete Tauri/wry/GTK binding chain (Tauri 2.13.0 uses gtk 0.19 and glib 0.22) and repeat Linux native acceptance; move secret-service and the opener/single-instance plugins to zbus 6 once upstream releases them; move spake2 to a stable release on curve25519-dalek >= 5.1.0.' };
function assertReviewCurrent(now) {
  if (!(now instanceof Date) || !Number.isFinite(now.getTime()) || now.toISOString().slice(0,10) > nativeAdvisoryReview.reviewBy) throw new Error('Tracked native advisory review expired; reassess the compatible upstream upgrade and Linux acceptance.');
}
// `proveUnaffected(key)` runs the exception's proof; only `true` admits it.
export function validateNativeAudit(report, now = new Date(), isCompiled = () => true, proveUnaffected = () => false) {
  if (!report?.vulnerabilities || !report.warnings) throw new Error('Incomplete native audit output.');
  const { found, count, list } = report.vulnerabilities;
  if (!Array.isArray(list ?? []) || (list?.length ?? 0) !== (count ?? 0) || Boolean(found) !== (count ?? 0) > 0) throw new Error('Native dependency vulnerability found (inconsistent audit report).');
  for (const item of list ?? []) {
    const key = `${item.advisory?.id}:${item.package?.name}:${item.package?.version}`;
    if (!provenVulnerabilities.has(key)) throw new Error(`Native dependency vulnerability found: ${key}`);
    assertReviewCurrent(now);
    if (proveUnaffected(key) !== true) throw new Error(`Reviewed native vulnerability is no longer proven unaffected: ${key}`);
  }
  for (const [kind, warnings] of Object.entries(report.warnings)) for (const warning of warnings) {
    const key = `${warning.advisory?.id}:${warning.package?.name}:${warning.package?.version}:${kind}`;
    assertReviewCurrent(now);
    if (trackedWarnings.has(key)) continue;
    if (!lockedOnlyWarnings.has(key)) throw new Error(`Unreviewed native advisory: ${key}`);
    if (isCompiled(warning.package.name, warning.package.version) !== false) throw new Error(`Locked-only native advisory is now compiled: ${key}`);
  }
  return Object.values(report.warnings).flat().length;
}
// True when any target, feature set or edge kind builds the crate; throws when
// cargo tree cannot answer, so the caller never treats a failure as "unused".
export function compiledInNativeBuild(name, version) {
  const spec = `${name}@${version}`;
  const run = spawnSync('cargo', ['tree', '--locked', '--manifest-path', 'src-tauri/Cargo.toml', '--target', 'all', '--all-features', '--edges', 'normal,build,dev', '--prefix', 'none', '--invert', spec], { encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 });
  if (run.error || run.status !== 0) throw new Error(`Could not prove ${spec} is not compiled (cargo tree exit ${run.status ?? run.signal}).${run.error ? ` ${run.error.message}` : ''}${run.stderr?.trim() ? `\n${run.stderr.trim()}` : ''}`);
  return run.stdout.trim().length > 0;
}
// Runs the proof registered for an exact vulnerability key in the checkout at `root`.
export function proveReviewedVulnerability(key, root = process.cwd()) {
  const proof = provenVulnerabilities.get(key);
  if (!proof) throw new Error(`No proof registered for ${key}`);
  return proof(root);
}
const dalekCfg = /curve25519_dalek_backend|--cfg["'\s,=]*nightly\b/;
const cargoConfigs = ['.cargo/config.toml', '.cargo/config', 'src-tauri/.cargo/config.toml', 'src-tauri/.cargo/config'];
// Build inputs that could pass rustc flags: Cargo configs, CI workflows, root
// package/launcher files and build scripts (not checks, which name the cfgs).
function buildFlagSources(root) {
  const list = (dir, keep) => existsSync(join(root, dir)) ? readdirSync(join(root, dir)).filter(keep).map(name => join(dir, name)) : [];
  return [...cargoConfigs.filter(file => existsSync(join(root, file))), 'rust-toolchain.toml', 'package.json',
    ...list('.github/workflows', name => /\.ya?ml$/.test(name)),
    ...list('.', name => /^(run|install)\.(sh|cmd|ps1)$/.test(name)),
    ...list('scripts', name => /\.(sh|ps1|cmd|bat|mjs|js)$/.test(name) && !/\.check\.mjs$/.test(name) && name !== 'native-advisory-check.mjs')];
}
// Toolchain files that rustup prefers over the root pin for a build in src-tauri.
const toolchainOverrides = ['rust-toolchain', 'src-tauri/rust-toolchain', 'src-tauri/rust-toolchain.toml'];
// Environment that picks the compiler or wraps it; any value voids the pin.
const compilerEnv = ['RUSTC', 'RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER', 'CARGO_BUILD_RUSTC', 'CARGO_BUILD_RUSTC_WRAPPER', 'CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER'];
const compilerConfig = /^\s*rustc(-wrapper|-workspace-wrapper)?\s*=/m;
// The one non-shipping nightly use: the parser fuzz workflow runs cargo-fuzz.
const fuzzWorkflow = '.github/workflows/parser-fuzz.yml';
// A toolchain name equal to the pin, optionally with a host triple.
const isPinned = (name, pin) => name === pin || (name.startsWith(`${pin}-`) && /^[a-z0-9_]+-[a-z0-9_]+-[a-z0-9_-]+$/.test(name.slice(pin.length + 1)));
// `cargo +<toolchain>` in a build input must name the pin; only the fuzz
// workflow may run `cargo +nightly... fuzz`.
function unpinnedCargoToolchain(file, text, pin) {
  for (const match of text.matchAll(/\bcargo\s+\+([^\s'"`]+)(?:\s+([^\s'"`]+))?/g)) {
    const [, toolchain, command] = match;
    if (isPinned(toolchain, pin)) continue;
    if (file.replaceAll('\\', '/') === fuzzWorkflow && toolchain.startsWith('nightly') && command === 'fuzz') continue;
    return toolchain;
  }
  return null;
}
// RUSTSEC-2026-0620 proof: the pinned toolchain is an exact stable release (so
// the crate's build.rs never sets cfg(nightly)), nothing selects another
// compiler (toolchain files, `cargo +`, compiler environment or config) and no
// build input or rustc flag environment sets cfg(nightly) or a
// curve25519_dalek_backend. Throws when unprovable.
export function avx512BackendUnbuilt(root = process.cwd(), env = process.env) {
  const fail = reason => { throw new Error(`Could not prove the curve25519-dalek AVX-512 backend is unbuilt: ${reason}`); };
  let toolchain = '';
  try { toolchain = readFileSync(join(root, 'rust-toolchain.toml'), 'utf8'); } catch (error) { fail(`rust-toolchain.toml unreadable (${error.code || error.message}).`); }
  const channels = [...toolchain.matchAll(/^\s*channel\s*=\s*"([^"]*)"\s*$/gm)].map(match => match[1]);
  if (channels.length !== 1 || !/^\d+\.\d+\.\d+$/.test(channels[0])) fail(`rust-toolchain.toml must pin one exact stable release, found ${JSON.stringify(channels)}.`);
  const pin = channels[0];
  for (const file of toolchainOverrides) if (existsSync(join(root, file))) fail(`${file} overrides the root rust-toolchain.toml.`);
  for (const file of buildFlagSources(root)) {
    let text = '';
    try { text = readFileSync(join(root, file), 'utf8'); } catch (error) { fail(`${file} unreadable (${error.code || error.message}).`); }
    if (dalekCfg.test(text)) fail(`${file} sets cfg(nightly) or curve25519_dalek_backend.`);
    if (cargoConfigs.includes(file) && compilerConfig.test(text)) fail(`${file} selects a compiler (rustc or a rustc wrapper).`);
    const other = unpinnedCargoToolchain(file, text, pin);
    if (other) fail(`${file} runs cargo +${other} instead of the pinned ${pin}.`);
  }
  for (const [name, value] of Object.entries(env)) if (/RUSTFLAGS$/.test(name) && dalekCfg.test(String(value).replaceAll('\x1f', ' '))) fail(`${name} sets cfg(nightly) or curve25519_dalek_backend.`);
  if (env.RUSTUP_TOOLCHAIN && !isPinned(env.RUSTUP_TOOLCHAIN, pin)) fail(`RUSTUP_TOOLCHAIN selects ${env.RUSTUP_TOOLCHAIN} instead of the pinned ${pin}.`);
  for (const name of compilerEnv) if (env[name]) fail(`${name} selects a compiler (${env[name]}).`);
  return true;
}
// Fails once the review date is at most `days` days away (UTC dates).
export function reviewExpiryWarning(now = new Date(), days = 7) {
  const left = Math.round((Date.parse(`${nativeAdvisoryReview.reviewBy}T00:00:00Z`) - Date.parse(`${now.toISOString().slice(0, 10)}T00:00:00Z`)) / 86400000);
  return left <= days ? `Tracked native advisory review expires on ${nativeAdvisoryReview.reviewBy} (${left} days). Re-review the exceptions now: ${nativeAdvisoryReview.removal}` : null;
}
// Readable lines for every vulnerability and warning in a cargo audit report.
export function auditFindings(report) {
  const entry = (item, kind) => {
    const advisory = item.advisory || {};
    const patched = item.versions?.patched?.length ? `; patched: ${item.versions.patched.join(', ')}` : '';
    return `${kind} ${advisory.id || 'unknown advisory'} ${item.package?.name || '?'} ${item.package?.version || '?'}: ${advisory.title || 'no title'}${patched}`;
  };
  const lines = (report?.vulnerabilities?.list || []).map(item => entry(item, 'vulnerability'));
  for (const [kind, warnings] of Object.entries(report?.warnings || {})) for (const item of warnings) lines.push(entry(item, kind));
  return lines;
}
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const flag = process.argv.indexOf('--fail-days-before-expiry');
  const warnDays = flag > 0 ? Number(process.argv[flag + 1]) : null;
  const run = spawnSync('cargo', ['audit', '--file', 'src-tauri/Cargo.lock', '--json'], { encoding: 'utf8', maxBuffer: 16 * 1024 * 1024 });
  let report = null;
  try { report = JSON.parse(run.stdout); } catch { report = null; }
  try {
    if (flag > 0 && !Number.isInteger(warnDays)) throw new Error('--fail-days-before-expiry needs a whole number of days.');
    if (run.error || !report) throw new Error(`Native registry audit failed.${run.error ? ` ${run.error.message}` : ''}${run.stderr ? `\n${run.stderr.trim()}` : ''}`);
    // cargo audit exits 1 when it reports vulnerabilities; validation decides those.
    if (run.status !== 0 && !(run.status === 1 && report.vulnerabilities?.found === true)) throw new Error(`Native registry audit failed (exit ${run.status ?? run.signal}).${run.stderr?.trim() ? `\n${run.stderr.trim()}` : ''}`);
    const tracked = validateNativeAudit(report, new Date(), compiledInNativeBuild, key => proveReviewedVulnerability(key));
    console.log(`Native audit: ${report.vulnerabilities.list?.length ?? 0} reviewed vulnerabilities proven unaffected; ${tracked} specifically tracked upstream warnings.`);
    const warning = warnDays === null ? null : reviewExpiryWarning(new Date(), warnDays);
    if (warning) throw new Error(warning);
  } catch (error) {
    console.error(error.message);
    const findings = auditFindings(report);
    if (findings.length) console.error(`cargo audit reported:\n${findings.map(line => `  ${line}`).join('\n')}`);
    process.exitCode = 1;
  }
}
