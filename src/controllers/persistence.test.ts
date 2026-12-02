// @vitest-environment jsdom
import { expect, it, vi } from 'vitest';
import { createStore } from 'zustand';
import { useAppStore } from '../store';
import { confirmAction } from '../lib/confirmAction';
import { createPersistenceController } from './persistence';
vi.mock('../lib/confirmAction', () => ({ confirmAction: vi.fn(async () => false) }));
const io = vi.hoisted(() => ({ write: vi.fn(), history: vi.fn(async () => ({ id: 'test' })), list: vi.fn(), read: vi.fn(), valid: vi.fn(async () => true), disk: vi.fn(async () => "disk text") }));
vi.mock('../lib/vault', async original => ({ ...await original<object>(), writeNote: io.write, readNoteResult: io.read, readNote: io.disk, isValidUtf8Text: io.valid }));
vi.mock('../lib/textRevisionHistory', async original => ({ ...await original<object>(), recordTextRevisionAsync: io.history, listTextRevisionsAsync: io.list }));
it('retains failed drafts independently and retries their exact disk baselines', async () => {
  const files = ['a', 'b'].map(name => ({ path: `/vault/${name}.md`, relPath: `${name}.md`, name, ext: 'md', isMarkdown: true }));
  const state = createStore(() => ({ ...useAppStore.getInitialState(), vaultPath: '/vault', files, notes: {}, contentCache: {}, fileFor: (rel: string) => files.find(f => f.relPath === rel) }));
  const controller = createPersistenceController({ get: state.getState, set: state.setState, getGeneration: () => 0, refreshMissingExternalFiles: async () => { }, vanishedFromDisk: async () => false, removeExternalFiles: () => {} });
  io.write.mockRejectedValueOnce(Error('locked')).mockResolvedValue(undefined);
  await controller.saveTextMutation(files[0], 'draft a', 'disk a');
  await controller.saveTextMutation(files[1], 'draft b', 'disk b');
  expect(controller.textSaves.isDirty(files[0].path)).toBe(true);
  expect(controller.textSaves.isDirty(files[1].path)).toBe(false);
  expect(Object.keys(state.getState().textSaveIssues)).toEqual([files[0].path]);
  await controller.actions.useDiskTextForSaveIssue(files[0].path);
  expect(controller.textSaves.isDirty(files[0].path)).toBe(true);
  expect(state.getState().status).toContain('Kept local changes');
  await controller.actions.retryTextSaveIssue(files[0].path);
  expect(io.write).toHaveBeenLastCalledWith(files[0], 'draft a', 'disk a');
  expect(controller.textSaves.isDirty(files[0].path)).toBe(false);
  expect(state.getState().textSaveIssues).toEqual({});
  state.setState({ activePath: 'a.md', content: 'disk before restore', contentCache: { 'a.md': 'disk before restore' } });
  io.list.mockResolvedValue([{ id: 'older', content: 'restored text' }]);
  io.read.mockResolvedValue({ ok: true, text: 'disk before restore' });
  io.write.mockRejectedValueOnce(Error('locked')).mockResolvedValue(undefined);
  await expect(controller.actions.restoreTextRevision('older')).rejects.toThrow('locked');
  await controller.actions.retryTextSaveIssue(files[0].path);
  expect(io.history).toHaveBeenLastCalledWith('/vault', 'a.md', 'disk before restore', expect.any(Number), { source: 'restore' });
});

it('retains a held draft and does not publish a delayed confirmation into a new vault', async () => {
  const file = { path: '/vault/a.md', relPath: 'a.md', name: 'a', ext: 'md', isMarkdown: true };
  const state = createStore(() => ({ ...useAppStore.getInitialState(), vaultPath: '/vault', files: [file], content: 'local text', fileFor: () => file }));
  let generation = 0;
  const controller = createPersistenceController({ get: state.getState, set: state.setState, getGeneration: () => generation, refreshMissingExternalFiles: async () => {}, vanishedFromDisk: async () => false, removeExternalFiles: () => {} });
  io.write.mockRejectedValueOnce(Error('locked'));
  await controller.saveTextMutation(file, 'local text', 'disk text');
  vi.mocked(confirmAction).mockClear();
  let answer: (value: boolean) => void = () => {};
  vi.mocked(confirmAction).mockImplementationOnce(() => new Promise(resolve => { answer = resolve; }));
  const pending = controller.actions.useDiskTextForSaveIssue(file.path);
  await vi.waitFor(() => expect(state.getState().textSaveIssues[file.path].busy).toBe('disk'));
  await vi.waitFor(() => expect(confirmAction).toHaveBeenCalled());
  generation++; state.setState({ vaultPath: '/other', status: 'New vault' });
  answer(true); await pending;
  expect(controller.textSaves.isDirty(file.path)).toBe(true);
  expect(state.getState().content).toBe('local text');
  expect(state.getState().status).toBe('New vault');
});

it('confirmed disk-copy recovery retains invalid UTF-8 as read-only', async () => {
  const file = { path: '/vault/a.md', relPath: 'a.md', name: 'a', ext: 'md', isMarkdown: true };
  const state = createStore(() => ({ ...useAppStore.getInitialState(), vaultPath: '/vault', files: [file], activePath: 'a.md', content: 'draft', fileFor: () => file }));
  const controller = createPersistenceController({ get: state.getState, set: state.setState, getGeneration: () => 1, refreshMissingExternalFiles: async () => {}, vanishedFromDisk: async () => false, removeExternalFiles: () => {} });
  io.write.mockRejectedValueOnce(Error('changed')); await controller.saveTextMutation(file, 'draft', 'original');
  io.disk.mockResolvedValue('caf\uFFFD'); io.valid.mockResolvedValue(false);
  vi.mocked(confirmAction).mockResolvedValueOnce(true);
  await controller.actions.useDiskTextForSaveIssue(file.path);
  expect(state.getState().content).toBe('caf\uFFFD');
  expect(state.getState().activeContentState).toBe('invalid-encoding');
  expect(controller.textSaves.isDirty(file.path)).toBe(false);
  io.valid.mockResolvedValue(true);
});

/** A dirty note whose file was deleted outside Mesa; the watcher kept its entry. `disk` models the vault. */
async function goneTargetFixture() {
  const file = { path: '/vault/x.md', relPath: 'x.md', name: 'x', ext: 'md', isMarkdown: true };
  const disk = new Map<string, string>();
  const state = createStore(() => ({ ...useAppStore.getInitialState(), vaultPath: '/vault', files: [file], activePath: 'x.md', openTabs: ['x.md'],
    content: 'local text', contentCache: { 'x.md': 'local text' }, notes: {}, fileFor: (rel: string) => state.getState().files.find(f => f.relPath === rel) }));
  const removed: string[][] = [];
  const controller = createPersistenceController({ get: state.getState, set: state.setState, getGeneration: () => 0, refreshMissingExternalFiles: async () => {},
    vanishedFromDisk: async (path: string) => !disk.has(path),
    removeExternalFiles: (rels: ReadonlySet<string>) => { removed.push([...rels]); state.setState({ files: state.getState().files.filter(f => !rels.has(f.relPath)) }); } });
  // The verified write: null expects a missing target; text expects exactly those bytes.
  io.write.mockReset().mockImplementation(async (target: typeof file, content: string, expected?: string | null) => {
    if (expected === null ? disk.has(target.path) : expected !== undefined && disk.get(target.path) !== expected) throw new Error('bytes changed');
    disk.set(target.path, content);
  });
  await controller.saveTextMutation(file, 'local text', 'disk text');
  expect(controller.textSaves.isDirty(file.path)).toBe(true);
  await expect(controller.textSaves.flushAll()).rejects.toThrow('bytes changed');
  vi.mocked(confirmAction).mockReset();
  return { file, disk, state, controller, removed };
}

it('re-creates a note deleted outside Mesa from its unsaved text after confirmation, then saves normally', async () => {
  const f = await goneTargetFixture();
  vi.mocked(confirmAction).mockResolvedValueOnce(true);
  await f.controller.actions.retryTextSaveIssue(f.file.path);
  expect(vi.mocked(confirmAction).mock.calls[0][0]).toContain('deleted or renamed outside Mesa');
  expect(io.write).toHaveBeenLastCalledWith(f.file, 'local text', null);
  expect(f.disk.get(f.file.path)).toBe('local text');
  expect(f.controller.textSaves.isDirty(f.file.path)).toBe(false);
  expect(f.state.getState().textSaveIssues).toEqual({});
  await expect(f.controller.textSaves.flushAll()).resolves.toBeUndefined();
  // The next edit uses the re-created text as its baseline.
  await f.controller.saveTextMutation(f.file, 'more text', 'local text');
  expect(f.disk.get(f.file.path)).toBe('more text');
});

it('never replaces a file that reappeared before the confirmed re-create, and keeps the unsaved text', async () => {
  const f = await goneTargetFixture();
  vi.mocked(confirmAction).mockImplementationOnce(async () => { f.disk.set(f.file.path, 'newer text from elsewhere'); return true; });
  await f.controller.actions.retryTextSaveIssue(f.file.path);
  expect(io.write).toHaveBeenLastCalledWith(f.file, 'local text', null);
  expect(f.disk.get(f.file.path)).toBe('newer text from elsewhere');
  expect(f.controller.textSaves.isDirty(f.file.path)).toBe(true);
  expect(Object.keys(f.state.getState().textSaveIssues)).toEqual([f.file.path]);
});

it('cancelling the re-create keeps the unsaved text and writes nothing', async () => {
  const f = await goneTargetFixture();
  io.write.mockClear();
  vi.mocked(confirmAction).mockResolvedValueOnce(false);
  await f.controller.actions.retryTextSaveIssue(f.file.path);
  expect(io.write).not.toHaveBeenCalled();
  expect(f.controller.textSaves.isDirty(f.file.path)).toBe(true);
});

it('offers to discard the unsaved text of a note deleted outside Mesa instead of loading a disk copy that does not exist', async () => {
  const f = await goneTargetFixture();
  vi.mocked(confirmAction).mockResolvedValueOnce(true);
  await f.controller.actions.useDiskTextForSaveIssue(f.file.path);
  expect(vi.mocked(confirmAction).mock.calls[0][0]).toContain('deleted or renamed outside Mesa');
  expect(f.controller.textSaves.isDirty(f.file.path)).toBe(false);
  expect(f.state.getState().textSaveIssues).toEqual({});
  expect(f.removed).toEqual([['x.md']]);
  expect(f.state.getState().files).toEqual([]);
  expect(f.disk.has(f.file.path)).toBe(false);
  await expect(f.controller.textSaves.flushAll()).resolves.toBeUndefined();
});
