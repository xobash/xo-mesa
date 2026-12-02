import { describe, expect, it } from "vitest";
import { deflateSync, zipSync } from "fflate";
import { inspectZipForImport, unzipForImport, ZIP_IMPORT_LIMITS } from "./zipCodec";

function centralDirectory(names: Array<{ name: string; expanded?: number; symlink?: boolean }>): Uint8Array {
  const encoder = new TextEncoder();
  const entries = names.map(({ name, expanded = 1, symlink = false }) => {
    const nameBytes = encoder.encode(name);
    const entry = new Uint8Array(46 + nameBytes.length);
    const view = new DataView(entry.buffer);
    view.setUint32(0, 0x02014b50, true);
    view.setUint32(20, 1, true);
    view.setUint32(24, expanded, true);
    view.setUint16(28, nameBytes.length, true);
    if (symlink) view.setUint32(38, 0o120777 * 0x1_0000, true);
    entry.set(nameBytes, 46);
    return entry;
  });
  const size = entries.reduce((total, entry) => total + entry.length, 0);
  const out = new Uint8Array(size + 22);
  let at = 0;
  for (const entry of entries) { out.set(entry, at); at += entry.length; }
  const view = new DataView(out.buffer);
  view.setUint32(at, 0x06054b50, true);
  view.setUint16(at + 8, entries.length, true);
  view.setUint16(at + 10, entries.length, true);
  view.setUint32(at + 12, size, true);
  view.setUint32(at + 16, 0, true);
  return out;
}

/** One real record plus `hidden` central records placed after the declared
 *  directory and before the end record, each declaring `hiddenExpanded` bytes. */
function hiddenRecordArchive(hidden: number, hiddenExpanded: number, end: { diskEntries?: number; zip64Locator?: boolean } = {}): Uint8Array {
  const data = deflateSync(new Uint8Array(0));
  const parts: Uint8Array[] = [];
  const le = (value: number, width: number) => {
    const out = new Uint8Array(width);
    for (let i = 0; i < width; i++) out[i] = Math.floor(value / 2 ** (8 * i)) & 255;
    return out;
  };
  const name = new TextEncoder().encode("a.txt");
  parts.push(le(0x04034b50, 4), le(20, 2), le(0, 2), le(8, 2), le(0, 4), le(0, 4), le(data.length, 4), le(0, 4), le(name.length, 2), le(0, 2), name, data);
  const directoryStart = parts.reduce((n, p) => n + p.length, 0);
  const central = (entryName: string, expanded: number) => {
    const bytes = new TextEncoder().encode(entryName);
    return [le(0x02014b50, 4), le(20, 2), le(20, 2), le(0, 2), le(8, 2), le(0, 4), le(0, 4), le(data.length, 4), le(expanded, 4),
      le(bytes.length, 2), le(0, 8), le(0, 4), le(0, 4), bytes];
  };
  const first = central("a.txt", 0);
  parts.push(...first);
  for (let i = 0; i < hidden; i++) parts.push(...central(`h/${i}`, hiddenExpanded));
  if (end.zip64Locator) parts.push(le(0x07064b50, 4), le(0, 16));
  const firstBytes = first.reduce((n, p) => n + p.length, 0);
  parts.push(le(0x06054b50, 4), le(0, 4), le(end.diskEntries ?? hidden + 1, 2), le(1, 2), le(firstBytes, 4), le(directoryStart, 4), le(0, 2));
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const part of parts) { out.set(part, at); at += part.length; }
  return out;
}

describe("ZIP import end record", () => {
  it("refuses an end record whose two entry counts disagree", () => {
    expect(() => inspectZipForImport(hiddenRecordArchive(20, 1000))).toThrow("ZIP central directory");
  });

  it("refuses records hidden between the declared directory and the end record", () => {
    expect(() => inspectZipForImport(hiddenRecordArchive(20, 1000, { diskEntries: 1 }))).toThrow("does not end at its end record");
  });

  it("refuses a ZIP64 locator even when the end record has no sentinel fields", () => {
    expect(() => inspectZipForImport(hiddenRecordArchive(0, 0, { diskEntries: 1, zip64Locator: true }))).toThrow("ZIP64");
  });

  it("accepts an ordinary archive with an archive comment", () => {
    const archive = zipSync({ "notes/a.md": new TextEncoder().encode("hi") });
    const comment = new TextEncoder().encode("archive comment");
    const commented = new Uint8Array(archive.length + comment.length);
    commented.set(archive);
    commented.set(comment, archive.length);
    new DataView(commented.buffer).setUint16(archive.length - 2, comment.length, true);
    expect(inspectZipForImport(commented).map((entry) => entry.name)).toEqual(["notes/a.md"]);
  });

  it("decodes only planned names with their planned sizes", async () => {
    const archive = hiddenRecordArchive(20, 1000);
    const plan = [{ name: "a.txt", compressedBytes: deflateSync(new Uint8Array(0)).length, expandedBytes: 0 }];
    const entries = await unzipForImport(archive, plan);
    expect(Object.keys(entries)).toEqual(["a.txt"]);
    const resized = await unzipForImport(archive, [{ ...plan[0], expandedBytes: 1 }]);
    expect(Object.keys(resized)).toEqual([]);
  });
});

describe("ZIP import preflight", () => {
  it("accepts bounded ordinary entries before decoding", () => {
    expect(inspectZipForImport(centralDirectory([{ name: "notes/a.md", expanded: 12 }]))).toEqual([
      { name: "notes/a.md", compressedBytes: 1, expandedBytes: 12 },
    ]);
  });

  it("rejects traversal before decompression", () => {
    expect(() => inspectZipForImport(centralDirectory([{ name: "../escape.md" }]))).toThrow("unsafe path");
  });

  it("rejects drive-letter names that would land outside the destination on Windows", () => {
    expect(() => inspectZipForImport(centralDirectory([{ name: "C:/Windows/evil.dll" }]))).toThrow("unsafe path");
    expect(() => inspectZipForImport(centralDirectory([{ name: "C:evil.dll" }]))).toThrow("unsafe path");
  });

  it("rejects a declared expansion bomb before decompression", () => {
    expect(() => inspectZipForImport(centralDirectory([{
      name: "huge.md", expanded: ZIP_IMPORT_LIMITS.maxEntryBytes + 1,
    }]))).toThrow("per-file limit");
  });

  it("rejects symbolic-link entries before decoding", () => {
    expect(() => inspectZipForImport(centralDirectory([{ name: "linked.md", symlink: true }])))
      .toThrow("symbolic link");
  });

  it("decodes a preflighted archive asynchronously", async () => {
    const archive = zipSync({ "notes/a.md": new TextEncoder().encode("safe import") });
    const plan = inspectZipForImport(archive);
    expect(plan).toHaveLength(1);
    await expect(unzipForImport(archive, plan)).resolves.toMatchObject({
      "notes/a.md": new TextEncoder().encode("safe import"),
    });
  });

  it("honors cancellation before a worker-backed decode starts", async () => {
    const controller = new AbortController();
    controller.abort();
    const archive = zipSync({ "notes/a.md": new TextEncoder().encode("safe import") });
    await expect(unzipForImport(archive, inspectZipForImport(archive), controller.signal)).rejects.toMatchObject({ name: "AbortError" });
  });
});

describe("ZIP entry name encoding", () => {
  it("reads a Latin-1 name the way fflate keys the decoded entry when flag bit 11 is clear", async () => {
    // Windows' built-in compressor writes code-page names without the UTF-8 flag.
    const archive = zipSync({ "cafe.md": new TextEncoder().encode("hi") }, { level: 0 });
    const name = new TextEncoder().encode("cafe.md");
    for (let at = 0; at + name.length <= archive.length; at++) {
      if (name.every((byte, k) => archive[at + k] === byte)) archive[at + 3] = 0xe9;
    }
    const view = new DataView(archive.buffer, archive.byteOffset, archive.byteLength);
    const central = archive.findIndex((_, at) => view.getUint32(at, true) === 0x02014b50);
    expect(view.getUint16(central + 8, true) & 0x0800).toBe(0);
    const [entry] = inspectZipForImport(archive);
    expect(entry.name).toBe("café.md");
    const entries = await unzipForImport(archive, [entry]);
    expect(Object.keys(entries)).toEqual([entry.name]);
  });

  it("reads UTF-8 names when flag bit 11 is set", () => {
    const archive = zipSync({ "café.md": new TextEncoder().encode("hi") });
    expect(inspectZipForImport(archive)[0].name).toBe("café.md");
  });
});
