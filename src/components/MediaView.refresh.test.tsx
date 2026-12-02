// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { VaultFile } from "../types";

/** A watcher stat refresh mutates the catalog entry in place and replaces the
 *  `files` array; the main-pane viewer must re-render with the new version. */

vi.mock("./FileKindView", () => ({
  FileKindView: ({ file }: { file: VaultFile }) => <div data-testid="viewer">{`${file.mtime}:${file.size}`}</div>,
}));
import { useAppStore } from "../store";
import { MediaView } from "./MediaView";

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
let host: HTMLDivElement;
let root: Root;
const initial = useAppStore.getState();

beforeEach(() => {
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  useAppStore.setState(initial, true);
});

it("re-renders the viewer when a stat refresh changes the file in place", () => {
  const file = { path: "/v/clip.mp4", relPath: "clip.mp4", name: "clip", ext: "mp4", mtime: 1, size: 10, isMarkdown: false } as VaultFile;
  act(() => useAppStore.setState({ files: [file] }));
  act(() => root.render(<MediaView rel="clip.mp4" />));
  expect(host.textContent).toBe("1:10");
  act(() => {
    file.mtime = 2;
    file.size = 20;
    useAppStore.setState({ files: [...useAppStore.getState().files] });
  });
  expect(host.textContent).toBe("2:20");
});
