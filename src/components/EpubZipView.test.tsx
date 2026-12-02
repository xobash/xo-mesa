// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { FileChangedError } from "../lib/byteSource";
import type { VaultFile } from "../types";

/**
 * A BOOK OR ARCHIVE REPLACED ON DISK REOPENS. Stat refreshes update the
 * catalog entry in place, so the views follow its modification time and size,
 * and a read that saw the file change offers Reload.
 */

const io = vi.hoisted(() => ({
  stamp: "v1",
  openEpub: vi.fn(),
  listZipArchive: vi.fn(),
}));
vi.mock("../lib/vaultByteRead", () => ({
  readVaultRange: async () => ({ bytes: new Uint8Array(), size: 10, stamp: io.stamp }),
}));
vi.mock("../lib/epub", () => ({
  openEpub: io.openEpub,
  epubChapterMarkup: async () => "<p>chapter</p>",
}));
vi.mock("../lib/zipView", () => ({
  listZipArchive: io.listZipArchive,
  readZipEntry: async () => new Uint8Array(),
}));
vi.mock("../lib/odfEncryption", () => ({ odfEncryptionReason: async () => null }));
import { EpubView } from "./EpubView";
import { ZipView } from "./ZipView";

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
let host: HTMLDivElement;
let root: Root;
const book = (title: string) => ({ title, creator: "", spine: [{ path: "a.xhtml" }], toc: [] });
const listing = (name: string) => ({
  entries: [{ index: 0, name, size: 1, compressedSize: 1, directory: false, encrypted: false, unsafe: null, modified: null }],
  declaredEntries: 1, totalSize: 1, truncated: false,
});
const vaultFile = (ext: string): VaultFile => ({ path: `/v/Thing.${ext}`, relPath: `Thing.${ext}`, name: "Thing", ext, mtime: 1, size: 10, isMarkdown: false } as VaultFile);
const reload = () => [...host.querySelectorAll("button")].find((b) => b.textContent === "Reload");

beforeEach(() => {
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.clearAllMocks();
});

it("reopens a book when its catalog entry reports a new modification time", async () => {
  io.openEpub.mockResolvedValueOnce(book("First")).mockResolvedValueOnce(book("Second"));
  const file = vaultFile("epub");
  await act(async () => root.render(<EpubView file={file} />));
  await vi.waitFor(() => expect(host.textContent).toContain("First"));
  // The watcher mutates the same object, then the parent re-renders.
  file.mtime = 2;
  file.size = 11;
  await act(async () => root.render(<EpubView file={file} />));
  await vi.waitFor(() => expect(host.textContent).toContain("Second"));
  expect(io.openEpub).toHaveBeenCalledTimes(2);
});

it("offers Reload when a book read sees the file change", async () => {
  io.openEpub.mockRejectedValueOnce(new FileChangedError()).mockResolvedValueOnce(book("Fresh"));
  await act(async () => root.render(<EpubView file={vaultFile("epub")} />));
  await vi.waitFor(() => expect(reload()).toBeDefined());
  await act(async () => reload()!.click());
  await vi.waitFor(() => expect(host.textContent).toContain("Fresh"));
});

it("reopens an archive when its catalog entry reports a new modification time", async () => {
  io.listZipArchive.mockResolvedValueOnce(listing("old.txt")).mockResolvedValueOnce(listing("new.txt"));
  const file = vaultFile("zip");
  await act(async () => root.render(<ZipView file={file} />));
  await vi.waitFor(() => expect(host.textContent).toContain("old.txt"));
  file.mtime = 2;
  await act(async () => root.render(<ZipView file={file} />));
  await vi.waitFor(() => expect(host.textContent).toContain("new.txt"));
  expect(io.listZipArchive).toHaveBeenCalledTimes(2);
});

it("offers Reload when an archive read sees the file change", async () => {
  io.listZipArchive.mockRejectedValueOnce(new FileChangedError()).mockResolvedValueOnce(listing("fresh.txt"));
  await act(async () => root.render(<ZipView file={vaultFile("zip")} />));
  await vi.waitFor(() => expect(reload()).toBeDefined());
  await act(async () => reload()!.click());
  await vi.waitFor(() => expect(host.textContent).toContain("fresh.txt"));
});
