// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

interface MockFile {
  relPath: string;
  path: string;
  name: string;
  ext: string;
  isMarkdown: boolean;
  size?: number;
}

const mocks = vi.hoisted(() => ({
  ensureContent: vi.fn<(rel: string) => Promise<string>>(),
  state: {
    files: [] as MockFile[],
    contentCache: {} as Record<string, string>,
  },
}));

vi.mock("../store", () => ({
  useAppStore: <T,>(selector: (state: typeof mocks.state & {
    ensureContent: typeof mocks.ensureContent;
    fileFor: (rel: string) => MockFile | undefined;
  }) => T): T =>
    selector({
      ...mocks.state,
      ensureContent: mocks.ensureContent,
      fileFor: (rel: string) => mocks.state.files.find((f) => f.relPath === rel),
    }),
}));

import { CodeView } from "./CodeView";

(
  globalThis as typeof globalThis & {
    IS_REACT_ACT_ENVIRONMENT: boolean;
  }
).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  mocks.ensureContent.mockReset();
  mocks.state.files = [];
  mocks.state.contentCache = {};
  vi.stubGlobal("requestAnimationFrame", (fn: FrameRequestCallback) => {
    fn(0);
    return 1;
  });
  vi.stubGlobal("cancelAnimationFrame", vi.fn());
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

async function mount(rel: string, ext: string, text: string): Promise<void> {
  mocks.state.files = [
    {
      relPath: rel,
      path: `/vault/${rel}`,
      name: rel,
      ext,
      isMarkdown: false,
    },
  ];
  mocks.ensureContent.mockResolvedValue(text);
  await act(async () => {
    root.render(<CodeView rel={rel} />);
    await Promise.resolve();
  });
}

describe("CodeView large-file windowing", () => {
  it("keeps ordinary code on the exact tokenized path", async () => {
    await mount("small.js", "js", "const x = 1;\nreturn x;");
    expect(host.querySelector(".code-pre code")?.textContent).toBe(
      "const x = 1;\nreturn x;"
    );
    expect(host.querySelectorAll(".code-line-row")).toHaveLength(0);
  });

  it("does not mount one highlighted row per source line for large code", async () => {
    const text = Array.from({ length: 6_000 }, (_, i) => `const x${i} = ${i};`).join("\n");
    await mount("large.js", "js", text);
    expect(host.textContent).toContain("Windowed large-file view");
    expect(host.textContent).toContain("6000 lines");
    expect(host.querySelectorAll(".code-line-row").length).toBeLessThan(80);
  });

  it("does not mount one table row per CSV record for large data", async () => {
    const text = [
      "name,value",
      ...Array.from({ length: 6_000 }, (_, i) => `row-${i},${i}`),
    ].join("\n");
    await mount("large.csv", "csv", text);
    expect(host.textContent).toMatch(/6000 rows .* 2 cols/);
    expect(host.querySelectorAll("tbody tr").length).toBeLessThan(80);
  });
});

describe("CodeView load failure and freshness", () => {
  it("shows an error with Retry instead of loading forever when the read rejects", async () => {
    mocks.state.files = [{ relPath: "a.js", path: "/vault/a.js", name: "a.js", ext: "js", isMarkdown: false }];
    mocks.ensureContent.mockRejectedValueOnce(new Error("denied")).mockResolvedValueOnce("const a = 1;");
    await act(async () => {
      root.render(<CodeView rel="a.js" />);
    });
    expect(host.textContent).toContain("could not be read");
    expect(host.textContent).not.toContain("Loading");
    await act(async () => {
      host.querySelector<HTMLButtonElement>("button")!.click();
    });
    expect(host.querySelector(".code-pre code")?.textContent).toBe("const a = 1;");
  });

  it("follows the store's cached text when the file changes on disk", async () => {
    await mount("a.js", "js", "old");
    expect(host.querySelector(".code-pre code")?.textContent).toBe("old");
    mocks.state.contentCache = { "a.js": "new" };
    await act(async () => {
      root.render(<CodeView rel="a.js" />);
    });
    expect(host.querySelector(".code-pre code")?.textContent).toBe("new");
  });
});

describe("CodeView automatic read limit", () => {
  it("does not read a 9 MiB file until the user loads it anyway", async () => {
    mocks.state.files = [{ relPath: "big.log", path: "/vault/big.log", name: "big.log", ext: "log", isMarkdown: false, size: 9 * 1024 * 1024 }];
    mocks.ensureContent.mockResolvedValue("first line\nsecond line");
    await act(async () => {
      root.render(<CodeView rel="big.log" />);
      await Promise.resolve();
    });
    expect(mocks.ensureContent).not.toHaveBeenCalled();
    expect(host.textContent).toContain("This file exceeds the 8 MiB automatic text limit.");
    const load = [...host.querySelectorAll("button")].find((b) => b.textContent === "Load file anyway");
    expect(load).toBeDefined();
    await act(async () => {
      load!.click();
      await Promise.resolve();
    });
    expect(mocks.ensureContent).toHaveBeenCalledWith("big.log");
    expect(host.textContent).toContain("second line");
  });
});

describe("CodeView beyond the browser height limit", () => {
  async function scrollTo(scrollTop: number) {
    const el = host.querySelector<HTMLElement>(".code-virtual-scroll")!;
    Object.defineProperty(el, "clientHeight", { configurable: true, value: 600 });
    Object.defineProperty(el, "scrollTop", { configurable: true, writable: true, value: scrollTop });
    await act(async () => { el.dispatchEvent(new Event("scroll")); });
  }
  const spacerHeight = () => parseFloat(host.querySelector<HTMLElement>(".code-virtual-spacer")!.style.height);

  it("reaches the last of two million lines with a capped spacer", async () => {
    await mount("huge.log", "log", "x\n".repeat(1_999_999) + "the end");
    const height = spacerHeight();
    expect(height).toBeLessThanOrEqual(16_000_000);
    await scrollTo(height - 600);
    const rows = [...host.querySelectorAll<HTMLElement>(".code-line-row")];
    expect(rows.length).toBeLessThan(80);
    const last = rows[rows.length - 1];
    expect(last.textContent).toContain("2000000");
    expect(last.textContent).toContain("the end");
    expect(parseFloat(last.style.top) + 20).toBeLessThanOrEqual(height);
  });

  it("reaches the last record of a two-million-row CSV", async () => {
    await mount("huge.csv", "csv", "name\n" + "x\n".repeat(1_999_998) + "final");
    const height = spacerHeight();
    expect(height).toBeLessThanOrEqual(16_000_000);
    await scrollTo(height - 600);
    const rows = [...host.querySelectorAll("tbody tr")];
    expect(rows[rows.length - 1].textContent).toContain("final");
  });

  it("keeps exact pixel rows below the cap", async () => {
    await mount("mid.log", "log", "y\n".repeat(9_999) + "z");
    expect(spacerHeight()).toBe(10_000 * 20);
    await scrollTo(5_000 * 20);
    const first = host.querySelector<HTMLElement>(".code-line-row")!;
    expect(first.style.top).toBe(`${(5_000 - 12) * 20}px`);
  });
});
