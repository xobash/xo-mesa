// @vitest-environment jsdom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { insertColumn, scanDelimited, setCell } from "../lib/delimitedTable";
import { pushTableUndo, TableEditor } from "./TableEditor";

/**
 * CSV/TSV TABLE EDITS CHANGE ONLY WHAT THE USER CHANGED.
 *
 * The grid edits cells, rows and columns. Rows nobody touched keep their exact
 * bytes; an edit that leaves a value unchanged writes nothing.
 */

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

/** Feeds each change back as the new text, as the store does. */
function Harness({ initial, readOnlyReason, delimiter, onChange }: { initial: string; readOnlyReason: string | null; delimiter: string; onChange: (text: string) => void }) {
  const [text, setText] = useState(initial);
  return <TableEditor text={text} delimiter={delimiter} readOnlyReason={readOnlyReason} onChange={(next) => { onChange(next); setText(next); }} />;
}

function mount(text: string, readOnlyReason: string | null = null, delimiter = ",") {
  const onChange = vi.fn();
  act(() => root.render(<Harness initial={text} delimiter={delimiter} readOnlyReason={readOnlyReason} onChange={onChange} />));
  return onChange;
}

const cells = () => [...host.querySelectorAll<HTMLElement>('[role="gridcell"]')];
const cell = (text: string) => cells().find((el) => el.textContent === text)!;
const button = (label: string) => [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.trim() === label)!;
const grid = () => host.querySelector<HTMLElement>('[role="grid"]')!;
const key = (target: Element, k: string, init: KeyboardEventInit = {}) =>
  act(() => { target.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true, ...init })); });

function typeInto(textarea: HTMLTextAreaElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
  act(() => {
    setter.call(textarea, value);
    textarea.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

it("edits one cell and keeps every other row's bytes", () => {
  const source = '"id" ,name\r\n1,"Ann"\r\n2,Bob\n';
  const onChange = mount(source);
  act(() => cell("Bob").dispatchEvent(new MouseEvent("dblclick", { bubbles: true })));
  const input = host.querySelector<HTMLTextAreaElement>("textarea")!;
  typeInto(input, 'Bob, "Jr"');
  key(input, "Enter");
  expect(onChange).toHaveBeenCalledTimes(1);
  expect(onChange).toHaveBeenLastCalledWith('"id" ,name\r\n1,"Ann"\r\n2,"Bob, ""Jr"""\n');
});

it("writes nothing when a cell is opened and committed unchanged, or cancelled", () => {
  const onChange = mount("a,b\n1,2\n");
  act(() => cell("2").click());
  key(grid(), "Enter");
  key(host.querySelector("textarea")!, "Enter");
  act(() => cell("1").click());
  key(grid(), "F2");
  const input = host.querySelector<HTMLTextAreaElement>("textarea")!;
  typeInto(input, "changed");
  key(input, "Escape");
  expect(onChange).not.toHaveBeenCalled();
  expect(cell("1")).toBeDefined();
});

it("adds and deletes rows and columns, and undoes the last change", () => {
  const onChange = mount("a,b\n1,2");
  act(() => cell("a").click());
  act(() => button("Add row").click());
  expect(onChange).toHaveBeenLastCalledWith("a,b\n,\n1,2");
  act(() => button("Undo").click());
  expect(onChange).toHaveBeenLastCalledWith("a,b\n1,2");
  act(() => cell("b").click());
  act(() => button("Delete column").click());
  expect(onChange).toHaveBeenLastCalledWith("a\n1");
  act(() => cell("1").click());
  act(() => button("Delete row").click());
  expect(onChange).toHaveBeenLastCalledWith("a");
});

it("shows why a table is read-only and refuses edits", () => {
  const onChange = mount("a,b\n", "this file is not valid UTF-8, so saving could corrupt it.");
  expect(host.textContent).toContain("Read-only: this file is not valid UTF-8");
  expect(button("Add row").disabled).toBe(true);
  act(() => cell("a").dispatchEvent(new MouseEvent("dblclick", { bubbles: true })));
  expect(host.querySelector("textarea")).toBeNull();
  key(grid(), "Delete");
  expect(onChange).not.toHaveBeenCalled();
});

it("renders only the visible rows of a large file", () => {
  mount("x\ty\n".repeat(100_000), null, "\t");
  expect(host.textContent).toContain("100000 rows × 2 columns");
  expect(host.querySelectorAll('[role="row"]').length).toBeLessThan(120);
});

it("puts the caret after the value when a cell edit starts", () => {
  mount("a,b\n1,25\n");
  act(() => cell("25").click());
  key(grid(), "Enter");
  const input = host.querySelector<HTMLTextAreaElement>("textarea")!;
  // WebKit focuses a new textarea with the caret at the start; typing then
  // prepended ("5" + "7" → "75" in the native app).
  input.setSelectionRange(0, 0);
  act(() => { input.dispatchEvent(new FocusEvent("focus")); input.dispatchEvent(new FocusEvent("focusin", { bubbles: true })); });
  expect([input.selectionStart, input.selectionEnd]).toEqual([2, 2]);
});

it("keeps undo history inside its memory limit, newest steps first, and never drops the newest", () => {
  const source = Array.from({ length: 2000 }, (_, i) => `a${i},b${i}`).join("\n") + "\n";
  let table = scanDelimited(source, ",");
  let steps: ReturnType<typeof pushTableUndo> = [];
  // Each column insert decodes all 2,000 rows, so each earlier table holds its own copy of them.
  for (let i = 0; i < 6; i++) {
    const next = insertColumn(table, 0);
    steps = pushTableUndo(steps, table, next, 400_000);
    table = next;
  }
  expect(steps.length).toBeGreaterThan(0);
  expect(steps.length).toBeLessThan(6);
  expect(steps.reduce((sum, step) => sum + step.bytes, 0)).toBeLessThanOrEqual(400_000);
  expect(steps[steps.length - 1].table.columns).toBe(table.columns - 1);

  // One step larger than the whole limit is still kept: Undo always has the last change.
  const one = pushTableUndo([], table, insertColumn(table, 0), 1);
  expect(one).toHaveLength(1);

  // Small edits stay under the limit and keep the 50-step depth.
  let small = scanDelimited("a,b\n1,2\n", ",");
  let many: ReturnType<typeof pushTableUndo> = [];
  for (let i = 0; i < 60; i++) { const next = setCell(small, 1, 0, `v${i}`); many = pushTableUndo(many, small, next); small = next; }
  expect(many).toHaveLength(50);
});

/** Lays out the grid's scroll box as a browser would: a 600 px viewport at `scrollTop`. */
async function scrollGrid(scrollTop: number) {
  const el = grid();
  Object.defineProperty(el, "clientHeight", { configurable: true, value: 600 });
  Object.defineProperty(el, "scrollTop", { configurable: true, writable: true, value: scrollTop });
  await act(async () => {
    el.dispatchEvent(new Event("scroll"));
    await new Promise<void>((done) => requestAnimationFrame(() => done()));
  });
}
const spacer = () => host.querySelector<HTMLElement>(".table-editor-spacer")!;
const rowTop = (row: Element) => parseFloat((row as HTMLElement).style.top);

it("reaches the last of two million rows with a spacer under the browser height limit", async () => {
  mount("v\n" + "1\n".repeat(1_999_999) + "last");
  const height = parseFloat(spacer().style.height);
  expect(height).toBeLessThanOrEqual(16_000_000);
  await scrollGrid(height - (600 - 26));
  const rows = [...spacer().querySelectorAll('[role="row"]')];
  expect(rows.length).toBeLessThan(120);
  expect(cells().some((el) => el.textContent === "last")).toBe(true);
  // The window stays inside the spacer, so it cannot grow the scroll range.
  const lastRow = rows[rows.length - 1];
  expect(rowTop(lastRow) + 26).toBeLessThanOrEqual(height);
});

it("keeps exact pixel rows and keyboard reveal for an ordinary table", async () => {
  mount("v\n" + Array.from({ length: 200 }, (_, i) => `r${i}`).join("\n"));
  // The header line is grid row 0; r0 is row 1.
  expect(spacer().style.height).toBe(`${201 * 26}px`);
  await scrollGrid(50 * 26);
  const first = spacer().querySelector('[role="row"]')!;
  expect(first.getAttribute("aria-rowindex")).toBe(String(50 - 12 + 2));
  expect(rowTop(first)).toBe((50 - 12) * 26);
  act(() => cell("r60").click());
  for (let i = 0; i < 30; i++) key(grid(), "ArrowDown");
  // r90 (grid row 91) ends exactly at the bottom of the body viewport.
  expect(grid().scrollTop).toBe(92 * 26 - (600 - 26));
});

it("reveals a keyboard-selected row in a capped two-million-row grid", async () => {
  mount("v\n" + "1\n".repeat(1_999_999) + "last");
  await scrollGrid(0);
  act(() => cells()[0].click());
  for (let i = 0; i < 40; i++) key(grid(), "ArrowDown");
  await scrollGrid(grid().scrollTop);
  const selected = host.querySelector('[role="gridcell"][aria-selected="true"]');
  expect(selected).not.toBeNull();
  const row = selected!.closest('[role="row"]')!;
  expect(row.getAttribute("aria-rowindex")).toBe(String(40 + 2));
  const top = rowTop(row) - grid().scrollTop;
  expect(top).toBeGreaterThanOrEqual(0);
  expect(top + 26).toBeLessThanOrEqual(600 - 26);
});
