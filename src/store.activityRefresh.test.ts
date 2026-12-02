// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { useAppStore } from './store';
import type { VaultFile } from './types';
import { rememberSniffedText } from './lib/vaultFileKinds';
import { activeRecords } from './lib/activity';
const boundary = vi.hoisted(() => ({ handlers: new Map<string, (event: {payload:unknown})=>Promise<void>>(), scan: vi.fn(), read: vi.fn(), invoke: vi.fn(async (_name: string, _args?: unknown): Promise<unknown> => undefined) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async (name:string, callback:(event:{payload:unknown})=>Promise<void>) => { boundary.handlers.set(name,callback);return ()=>boundary.handlers.delete(name); } }));
vi.mock('@tauri-apps/api/core', async original => ({...await original<object>(), invoke: (name:string,args?:unknown)=>boundary.invoke(name,args)}));
const folders = vi.hoisted(() => ({ names: null as Record<string, string[]> | null, hold: null as Promise<void> | null }));
vi.mock('@tauri-apps/plugin-fs', async original => ({...await original<object>(),stat:async()=>({size:1,mtime:null}),readDir:async(dir:string)=>{ if (folders.hold) await folders.hold; const names = folders.names?.[dir]; if (!names) throw new Error('not listable'); return names.map(name => ({ name })); }}));
vi.mock('./lib/vault', async original => ({...await original<object>(), IN_TAURI:true,authorizeVaultRoot:async()=>{},assertVaultRootAvailable:async()=>{},scanVault:boundary.scan,readNote:boundary.read,readNoteResult:async()=>({ok:true,text:'text'}),recoverWriteArtifacts:async()=>({restored:[],removed:[]}),watchVault:async()=>()=>{}}));
vi.mock('./lib/vaultIndex',async original=>({...await original<object>(),loadIndexedNotes:async()=>({notes:{},cache:{},read:0,reused:0,skipped:[],failed:[]})}));
const initial=useAppStore.getState();
afterEach(()=>{useAppStore.setState(initial,true);vi.useRealTimers();});
it('50 activity writes to known paths in a 5000-file vault cause no full scan',async()=>{
  vi.useFakeTimers();
  const files:VaultFile[]=Array.from({length:5000},(_,i)=>({path:`/v/N${i}.md`,relPath:`N${i}.md`,name:`N${i}`,ext:'md',isMarkdown:true}));
  boundary.scan.mockResolvedValue(files);boundary.read.mockResolvedValue('text');
  await useAppStore.getState().openVault('/v');await vi.advanceTimersByTimeAsync(2000);
  expect(boundary.handlers.has('activity')).toBe(true);boundary.scan.mockClear();
  for(let i=0;i<50;i++) {
    await boundary.handlers.get('activity')!({payload:{path:`/v/N${i}.md`,op:'write',status:'ok'}});
    await vi.advanceTimersByTimeAsync(200);
  }
  expect(boundary.scan).not.toHaveBeenCalled();
});

it('drops an activity registration whose read finishes after the vault changed', async () => {
  boundary.scan.mockResolvedValue([]);
  await useAppStore.getState().openVault('/v');
  let finish!: (value: ArrayBuffer) => void;
  boundary.invoke.mockImplementation(async (name: string) => name === 'vault_read_bytes' ? new Promise(resolve => { finish = resolve; }) : undefined);
  const event = boundary.handlers.get('activity')!({ payload: { path: '/v/New.md', op: 'create', status: 'ok' } });
  await vi.waitFor(() => expect(finish).toBeTypeOf('function'));
  useAppStore.setState({ vaultPath: '/other', files: [], notes: {} });
  finish(new TextEncoder().encode('old vault text').buffer);
  await event;
  expect(useAppStore.getState().files).toEqual([]);
  expect(useAppStore.getState().notes).toEqual({});
});

it('registers an unknown path only for create or write; a read of a missing file adds nothing', async () => {
  boundary.scan.mockResolvedValue([]);
  await useAppStore.getState().openVault('/v');
  boundary.invoke.mockImplementation(async (name: string, args?: unknown) => {
    if (name !== 'vault_read_bytes') return undefined;
    if ((args as { path: string }).path === '/v/Present.md') return new TextEncoder().encode('present').buffer;
    throw new Error('missing');
  });
  const activity = boundary.handlers.get('activity')!;
  await activity({ payload: { path: '/v/Missing.md', op: 'read', status: 'ok' } });
  await activity({ payload: { path: '/v/Missing.md', op: 'edit', status: 'ok' } });
  expect(useAppStore.getState().fileFor('Missing.md')).toBeUndefined();
  await activity({ payload: { path: '/v/Present.md', op: 'read', status: 'ok' } });
  expect(useAppStore.getState().fileFor('Present.md')).toBeDefined();
  await activity({ payload: { path: '/v/Announced.md', op: 'create', status: 'ok' } });
  expect(useAppStore.getState().fileFor('Announced.md')).toBeDefined();
  boundary.invoke.mockImplementation(async () => undefined);
});

it('50 activity events outside the vault or in hidden folders cause at most one scan', async () => {
  vi.useFakeTimers();
  boundary.scan.mockResolvedValue([]);
  await useAppStore.getState().openVault('/v'); await vi.advanceTimersByTimeAsync(2000);
  boundary.scan.mockClear();
  const activity = boundary.handlers.get('activity')!;
  for (let i = 0; i < 25; i++) {
    await activity({ payload: { path: `/elsewhere/x${i}.md`, op: 'read', status: 'ok' } });
    await activity({ payload: { path: `/v/.git/x${i}`, op: 'write', status: 'ok' } });
  }
  await vi.advanceTimersByTimeAsync(1000);
  expect(boundary.scan.mock.calls.length).toBeLessThanOrEqual(1);
  expect(useAppStore.getState().files).toEqual([]);
});

it('Pi activity on a file sniffed as text loads its excerpt', async () => {
  const file: VaultFile = { path: '/v/app.zzz', relPath: 'app.zzz', name: 'app', ext: 'zzz', isMarkdown: false };
  boundary.scan.mockResolvedValue([file]);
  await useAppStore.getState().openVault('/v');
  const ensurePeek = vi.fn(async () => 'text');
  useAppStore.setState({ ensurePeek });
  const activity = boundary.handlers.get('activity')!;
  await activity({ payload: { path: '/v/app.zzz', op: 'read', status: 'ok' } });
  expect(ensurePeek).not.toHaveBeenCalled();
  rememberSniffedText('/v/app.zzz');
  await activity({ payload: { path: '/v/app.zzz', op: 'read', status: 'ok' } });
  expect(ensurePeek).toHaveBeenCalledWith('app.zzz');
});

it('Pi activity spelled with another case or Unicode form resolves to the listed file and adds no second entry', async () => {
  const nfd = 'Café.md';
  const listed: VaultFile[] = [
    { path: `/v/${nfd}`, relPath: nfd, name: nfd.slice(0, -3), ext: 'md', isMarkdown: true },
    { path: '/v/Notes/Foo.md', relPath: 'Notes/Foo.md', name: 'Foo', ext: 'md', isMarkdown: true },
  ];
  boundary.scan.mockResolvedValue(listed);
  await useAppStore.getState().openVault('/v');
  // A case- and normalization-insensitive volume answers the read for any spelling.
  boundary.invoke.mockImplementation(async (name: string) => name === 'vault_read_bytes' ? new TextEncoder().encode('text').buffer : undefined);
  const activity = boundary.handlers.get('activity')!;
  await activity({ payload: { path: '/v/Café.md', op: 'write', status: 'ok' } });
  await activity({ payload: { path: '/v/notes/foo.md', op: 'create', status: 'ok' } });
  expect(useAppStore.getState().files.map(file => file.relPath)).toEqual([nfd, 'Notes/Foo.md']);
  boundary.invoke.mockImplementation(async () => undefined);
});

it('two files that differ only by case on a case-sensitive volume stay two files', async () => {
  const listed: VaultFile[] = [
    { path: '/v/notes/README.md', relPath: 'notes/README.md', name: 'README', ext: 'md', isMarkdown: true },
  ];
  boundary.scan.mockResolvedValue(listed);
  await useAppStore.getState().openVault('/v');
  boundary.invoke.mockImplementation(async (name: string) => name === 'vault_read_bytes' ? new TextEncoder().encode('text').buffer : undefined);
  // The folder lists both names, so Pi's new file is its own entry.
  folders.names = { '/v/notes': ['README.md', 'readme.md'] };
  try {
    await boundary.handlers.get('activity')!({ payload: { path: '/v/notes/readme.md', op: 'create', status: 'ok' } });
    expect(useAppStore.getState().files.map(file => file.relPath).sort()).toEqual(['notes/README.md', 'notes/readme.md']);
  } finally {
    folders.names = null;
    boundary.invoke.mockImplementation(async () => undefined);
  }
});

it('a spelling check that outlives the vault resolves nothing', async () => {
  boundary.scan.mockResolvedValue([{ path: '/v/notes/todo.md', relPath: 'notes/todo.md', name: 'todo', ext: 'md', isMarkdown: true }]);
  await useAppStore.getState().openVault('/v');
  // The folder listing is still pending when the vault changes.
  let finish!: () => void;
  folders.hold = new Promise<void>(resolve => { finish = resolve; });
  folders.names = { '/v/notes': ['todo.md'] };
  try {
    const event = boundary.handlers.get('activity')!({ payload: { path: '/v/notes/Todo.md', op: 'write', status: 'ok' } });
    useAppStore.setState({ vaultPath: '/other' });
    finish();
    await event;
    expect(activeRecords(0).some(({ id }) => id === 'notes/todo.md')).toBe(false);
  } finally {
    folders.names = null; folders.hold = null;
  }
});

it('two spellings of one new file announced together add one entry', async () => {
  boundary.scan.mockResolvedValue([]);
  await useAppStore.getState().openVault('/v');
  // A case-insensitive volume answers the read for either spelling.
  boundary.invoke.mockImplementation(async (name: string) => name === 'vault_read_bytes' ? new TextEncoder().encode('text').buffer : undefined);
  folders.names = { '/v/a': ['Note.md'] };
  try {
    const activity = boundary.handlers.get('activity')!;
    await Promise.all([
      activity({ payload: { path: '/v/a/Note.md', op: 'create', status: 'ok' } }),
      activity({ payload: { path: '/v/a/note.md', op: 'create', status: 'ok' } }),
    ]);
    expect(useAppStore.getState().files.map(file => file.relPath)).toHaveLength(1);
  } finally {
    folders.names = null;
    boundary.invoke.mockImplementation(async () => undefined);
  }
});
