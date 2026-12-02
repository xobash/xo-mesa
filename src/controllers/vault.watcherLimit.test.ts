// @vitest-environment jsdom
import { expect, it, vi } from 'vitest';
import { createStore } from 'zustand';
import { useAppStore, type AppState } from '../store';
import { TextSaveCoordinator } from '../lib/textSaveCoordinator';
import type { VaultFile } from '../types';
import { createVaultController } from './vault';
const io = vi.hoisted(() => ({ watch: vi.fn(), read: vi.fn(), bytes: vi.fn(), fullRead: vi.fn(), scan: [] as VaultFile[], batches: null as null | ((batch: unknown[]) => Promise<void>) }));
vi.mock('./vaultWatcher', async original => {
  const real = await original<typeof import('./vaultWatcher')>();
  return { ...real, createWatchBatchHandler: (deps: Parameters<typeof real.createWatchBatchHandler>[0]) => {
    const handle = real.createWatchBatchHandler(deps);
    return (...args: Parameters<typeof handle>) => io.batches ? io.batches(args[0]) : handle(...args);
  } };
});
vi.mock('@tauri-apps/api/core', async original => ({ ...await original<object>(), invoke: async (command: string, args: { maxBytes?: number }) => command === 'vault_read_bytes' ? io.bytes(args) : undefined }));
vi.mock('@tauri-apps/plugin-fs', async original => ({ ...await original<object>(), stat: async () => ({ size: 1, mtime: null }) }));
vi.mock('../lib/vault', async original => ({ ...await original<object>(), IN_TAURI: true, authorizeVaultRoot: async () => {}, assertVaultRootAvailable: async () => {}, scanVault: async () => io.scan, readNote: io.fullRead, recoverWriteArtifacts: async () => ({ restored: [], removed: [] }), watchVault: io.watch, readNoteResult: io.fullRead, isValidUtf8Text: async () => true }));
vi.mock('../lib/vaultIndex', async original => ({ ...await original<object>(), loadIndexedNotes: async () => ({ notes: {}, cache: {}, read: 0, reused: 0, skipped: [], failed: [] }) }));
vi.mock('../lib/textRevisionHistory', async original => ({ ...await original<object>(), recordTextRevisionsAsync: async () => [true] }));
vi.mock('../lib/persistedUi', async original => ({ ...await original<object>(), rememberRecentVaultNative: async () => ({ recents: [], last: null }) }));

const file = (rel: string): VaultFile => ({ path: `/v/${rel}`, relPath: rel, name: rel, ext: 'log', isMarkdown: false });

it('does not re-read an 8 MiB or larger text file on every external change', async () => {
  let onChange!: (events: { paths: string[]; kind: string }[]) => void;
  io.watch.mockImplementation(async (_root: string, callback: typeof onChange) => { onChange = callback; return () => {}; });
  const state = createStore<AppState>(() => ({ ...useAppStore.getInitialState(), vaultPath: null, files: [], notes: {}, contentCache: {} }));
  const controller = createVaultController({ get: state.getState, set: state.setState,
    textSaves: new TextSaveCoordinator<VaultFile>({ delayMs: 500, write: async () => {} }), resetDocuments: vi.fn(),
    stopResearch: async () => {}, setupActivityBridge: async () => {}, ensureSyncEventBridge: async () => {},
    stopListening: async () => false, startListening: async () => {} });
  await controller.actions.openVault('/v');
  const big = file('server.log'); const small = file('notes.log');
  state.setState({ files: [big, small], openTabs: ['server.log'], contentCache: { 'server.log': 'old', 'notes.log': 'old' },
    fileFor: rel => state.getState().files.find(f => f.relPath === rel) });
  io.bytes.mockImplementation(async ({ maxBytes }: { maxBytes: number }) => new TextEncoder().encode('x'.repeat(maxBytes)).buffer);
  onChange([{ kind: 'modify', paths: ['/v/server.log'] }]);
  await vi.waitFor(() => expect(state.getState().status).toContain('server.log changed outside Mesa; it is 8 MiB or larger'));
  expect(state.getState().contentCache['server.log']).toBe('old');
  io.bytes.mockImplementation(async () => new TextEncoder().encode('new small text').buffer);
  onChange([{ kind: 'modify', paths: ['/v/notes.log'] }]);
  await vi.waitFor(() => expect(state.getState().contentCache['notes.log']).toBe('new small text'));
  expect(io.bytes).toHaveBeenCalledWith(expect.objectContaining({ maxBytes: 8 * 1024 * 1024 }));
  expect(io.fullRead).not.toHaveBeenCalled();
  controller.dispose();
});

it('rescans and registrations read new text through the 8 MiB cap and keep oversized files catalogue-only', async () => {
  io.watch.mockImplementation(async () => () => {});
  io.fullRead.mockReset(); io.bytes.mockReset(); io.fullRead.mockImplementation(async () => 'unbounded full read');
  const state = createStore<AppState>(() => ({ ...useAppStore.getInitialState(), vaultPath: null, files: [], notes: {}, contentCache: {} }));
  const controller = createVaultController({ get: state.getState, set: state.setState,
    textSaves: new TextSaveCoordinator<VaultFile>({ delayMs: 500, write: async () => {} }), resetDocuments: vi.fn(),
    stopResearch: async () => {}, setupActivityBridge: async () => {}, ensureSyncEventBridge: async () => {},
    stopListening: async () => false, startListening: async () => {} });
  io.scan = [];
  await controller.actions.openVault('/v');
  state.setState({ fileFor: rel => state.getState().files.find(f => f.relPath === rel) });
  io.bytes.mockImplementation(async ({ path, maxBytes }: { path: string; maxBytes: number }) =>
    new TextEncoder().encode(path.includes('huge') ? 'x'.repeat(maxBytes) : 'small text').buffer);

  io.scan = [file('huge.log'), file('small.log')];
  await controller.refreshMissingExternalFiles('/v');
  await controller.registerExternalFile('huge2.log');

  const s = state.getState();
  expect(s.files.map(f => f.relPath)).toEqual(['huge.log', 'huge2.log', 'small.log']);
  expect(s.contentCache['small.log']).toBe('small text');
  expect('huge.log' in s.contentCache).toBe(false);
  expect('huge2.log' in s.contentCache).toBe(false);
  expect(s.unreadableTextReasons).toEqual({ 'huge.log': 'skipped', 'huge2.log': 'skipped' });
  expect(s.skippedTextFiles).toBe(2);
  expect(s.unindexedTextFiles).toBe(2);
  expect(io.fullRead).not.toHaveBeenCalled();
  expect(io.bytes).toHaveBeenCalledWith(expect.objectContaining({ maxBytes: 8 * 1024 * 1024 }));
  controller.dispose();
});

it('delivers every queued watcher event when a busy batch is followed by very large bursts', async () => {
  let onChange!: (events: { paths: string[]; kind: string }[]) => void;
  io.watch.mockImplementation(async (_root: string, callback: typeof onChange) => { onChange = callback; return () => {}; });
  let release!: () => void;
  const delivered: number[] = [];
  io.batches = async batch => { delivered.push(batch.length); if (delivered.length === 1) await new Promise<void>(resolve => { release = resolve; }); };
  const state = createStore<AppState>(() => ({ ...useAppStore.getInitialState(), vaultPath: null, files: [], notes: {}, contentCache: {} }));
  const controller = createVaultController({ get: state.getState, set: state.setState,
    textSaves: new TextSaveCoordinator<VaultFile>({ delayMs: 500, write: async () => {} }), resetDocuments: vi.fn(),
    stopResearch: async () => {}, setupActivityBridge: async () => {}, ensureSyncEventBridge: async () => {},
    stopListening: async () => false, startListening: async () => {} });
  io.scan = [];
  await controller.actions.openVault('/v');
  const burst = (from: number) => Array.from({ length: 200_000 }, (_, i) => ({ kind: 'create', paths: [`/v/f${from + i}.md`] }));
  onChange([{ kind: 'modify', paths: ['/v/first.md'] }]);
  await vi.waitFor(() => expect(delivered).toEqual([1]));
  onChange(burst(0));
  onChange(burst(200_000));
  release();
  await vi.waitFor(() => expect(delivered).toEqual([1, 400_000]));
  io.batches = null;
  controller.dispose();
});

it('commits one watcher batch of interleaved removes and modifies with one catalogue update', async () => {
  let onChange!: (events: { paths: string[]; kind: string }[]) => void;
  io.watch.mockImplementation(async (_root: string, callback: typeof onChange) => { onChange = callback; return () => {}; });
  const state = createStore<AppState>(() => ({ ...useAppStore.getInitialState(), vaultPath: null, files: [], notes: {}, contentCache: {} }));
  const controller = createVaultController({ get: state.getState, set: state.setState,
    textSaves: new TextSaveCoordinator<VaultFile>({ delayMs: 500, write: async () => {} }), resetDocuments: vi.fn(),
    stopResearch: async () => {}, setupActivityBridge: async () => {}, ensureSyncEventBridge: async () => {},
    stopListening: async () => false, startListening: async () => {} });
  io.scan = [];
  await controller.actions.openVault('/v');
  const removed = Array.from({ length: 50 }, (_, i) => file(`gone-${i}.log`));
  const modified = Array.from({ length: 50 }, (_, i) => file(`kept-${i}.log`));
  const all = [...removed, ...modified];
  state.setState({ files: all, openTabs: ['gone-0.log', 'kept-0.log'], contentCache: Object.fromEntries(all.map(f => [f.relPath, 'same'])),
    fileFor: rel => state.getState().files.find(f => f.relPath === rel) });
  io.bytes.mockReset().mockImplementation(async () => new TextEncoder().encode('same').buffer);
  let commits = 0;
  const stop = state.subscribe((next, previous) => { if (next.files !== previous.files) commits++; });
  onChange(removed.map((gone, i) => [{ kind: 'remove', paths: [gone.path] }, { kind: 'modify', paths: [modified[i].path] }]).flat());
  await vi.waitFor(() => expect(state.getState().files).toHaveLength(50));
  await new Promise(resolve => setTimeout(resolve, 20));
  const s = state.getState();
  expect(commits).toBeLessThanOrEqual(2);
  expect(s.files.map(f => f.relPath)).toEqual(modified.map(f => f.relPath));
  expect(s.openTabs).toEqual(['kept-0.log']);
  expect(removed.some(f => s.contentCache[f.relPath] !== undefined)).toBe(false);
  expect(modified.every(f => s.contentCache[f.relPath] === 'same')).toBe(true);
  stop(); controller.dispose();
});
