import { VaultImage } from "./VaultImage";
import { lazy, memo, Suspense, useEffect, useMemo, useRef, useState } from "react";
import { useAppStore } from "../store";
import { MarkdownView } from "./MarkdownView";
import { fileKind, IN_TAURI, isOpenableTextFile, urlForPath } from "../lib/vault";
import { readVaultBytes } from "../lib/vaultByteRead";
import { readSavedStylesheet } from "../lib/vaultStylesheet";
import { rtfToText } from "../lib/rtf";
import { statusLine } from "../lib/faces";
import { compareNames } from "../lib/sort";
import type { ActivityOp } from "../lib/activity";
import type { PreviewTarget, VaultFile } from "../types";

const LazyPdfThumb = lazy(() =>
  import("./PdfThumb").then((module) => ({ default: module.PdfThumb }))
);

/** Strip a leading YAML frontmatter block and cap length for a quick peek.
 *  Activity cards use a larger cap so the highlighted change stays reachable. */
function stripPreviewFrontmatter(src: string): string {
  if (!src.startsWith("---\n") && !src.startsWith("\ufeff---\n")) return src;
  return src.replace(/^﻿?---\n[\s\S]*?\n---\n?/, "");
}

function excerpt(src: string, cap = 1200): string {
  const body = stripPreviewFrontmatter(src);
  return body.length > cap ? body.slice(0, cap) : body;
}

function excerptAround(src: string, needle?: string, cap = 4000): string {
  const body = stripPreviewFrontmatter(src);
  const line =
    needle?.split("\n").find((l) => l.trim().length > 2)?.trim() ??
    needle?.trim() ??
    "";
  if (line.length < 3) return excerpt(body, cap);
  const idx = body.toLowerCase().indexOf(line.toLowerCase().slice(0, 80));
  if (idx < 0) return excerpt(body, cap);
  const start = Math.max(0, idx - Math.floor(cap * 0.35));
  const end = Math.min(body.length, start + cap);
  return (start > 0 ? "...\n" : "") + body.slice(start, end);
}

interface ListItem {
  key: string;
  name: string;
  /** Small right-aligned label (extension or "folder"). */
  tag?: string;
  isFolder?: boolean;
}

const MAX_ITEMS = 14;
/** Saved-HTML hover limit, in characters and in bytes on disk: a larger page is
 *  refused before any read (a UTF-8 file never has more characters than bytes). */
const HTML_PREVIEW_MAX_CHARS = 4 * 1024 * 1024;
const HTML_PREVIEW_TOO_LARGE =
  "<!doctype html><p>Preview unavailable: this saved page is too large.</p>";

/**
 * The single floating preview card used everywhere — graph nodes, sidebar
 * files, sidebar folders, and tag chips. A `note` target renders a rendered
 * markdown excerpt; `folder` and `tag` targets render a list of the items
 * inside. Pointer-events are disabled so it only ever peeks, never steals focus.
 */
const NO_FILES: VaultFile[] = [];
function PreviewCardImpl({
  target,
  x,
  y,
  fixed,
  status,
  visible = true,
}: {
  target: PreviewTarget;
  x: number;
  y: number;
  /** position: fixed (global layer) vs absolute (inside the graph wrap). */
  fixed?: boolean;
  /** Controls the smooth show/hide timing for activity cards. */
  visible?: boolean;
  /** When shown as a live activity card: the op, optional status text, and the
   *  changed chunk to highlight in the body. */
  status?: {
    op: ActivityOp;
    label?: string;
    detail?: string;
    added?: number;
    removed?: number;
    filesChanged?: number;
    seed?: string;
  };
}) {
  const ensurePeek = useAppStore((s) => s.ensurePeek);
  const vaultRoot = useAppStore(s => s.vaultPath);
  const ensureContent = useAppStore((s) => s.ensureContent);
  const notes = useAppStore((s) => s.notes);
  const needsFiles = target.kind === "folder";
  const files = useAppStore((s) => (needsFiles ? s.files : NO_FILES));
  const [loadedContent, setLoadedContent] = useState<{
    rel: string;
    text: string;
    tooLarge?: boolean;
  } | null>(null);
  const [shown, setShown] = useState(false);

  useEffect(() => {
    const id = requestAnimationFrame(() => setShown(visible));
    return () => cancelAnimationFrame(id);
  }, [visible]);

  const noteId = target.kind === "note" ? target.id : null;
  // Reactive: when an editor/agent changes the cached content, the card updates
  // live without a re-fetch.
  const liveContent = useAppStore((s) =>
    noteId ? s.contentCache[noteId] : undefined
  );
  const noteFile = useAppStore((s) =>
    noteId ? s.fileFor(noteId) : undefined
  );
  // Graph nodes are always markdown; sidebar files can be anything. Only read
  // content for textual files — reading a binary (image/pdf) as text is garbage.
  const isRtf = noteFile?.ext === "rtf";
  const isTextual = noteFile ? isOpenableTextFile(noteFile) : true;
  const isHtml = noteFile ? fileKind(noteFile.ext) === "html" : false;
  const knownSize = noteFile?.size;
  const htmlPath = isHtml ? noteFile?.path : undefined;

  // For live activity cards, throttle the content shown so a fast typer (or an
  // agent streaming edits) doesn't re-render the markdown on every keystroke —
  // that was the source of the graph lag. Hover previews update immediately.
  const rawContent =
    liveContent ?? (loadedContent?.rel === noteId ? loadedContent.text : "");
  const [htmlPreview, setHtmlPreview] = useState<{
    rel: string;
    html: string;
  } | null>(null);
  const [shownContent, setShownContent] = useState(rawContent);
  const lastShownAt = useRef(0);
  useEffect(() => {
    if (!status) {
      setShownContent(rawContent);
      return;
    }
    const now = performance.now();
    const wait = 300 - (now - lastShownAt.current);
    if (wait <= 0) {
      lastShownAt.current = now;
      setShownContent(rawContent);
      return;
    }
    const id = setTimeout(() => {
      lastShownAt.current = performance.now();
      setShownContent(rawContent);
    }, wait);
    return () => clearTimeout(id);
  }, [rawContent, status]);

  useEffect(() => {
    if (!noteId || !isTextual) return;
    let alive = true;
    setLoadedContent(null);
    // Ordinary note/RTF/code cards only render a short excerpt, so they retain
    // the byte-capped peek path. Saved HTML is different: srcDoc must never be
    // built from a truncated document, so the whole page is read, but only
    // within HTML_PREVIEW_MAX_CHARS bytes: a known larger size is refused
    // unread, and an unknown size reads through the bounded byte read.
    let load: Promise<{ text: string; tooLarge?: boolean }>;
    if (htmlPath && knownSize !== undefined && knownSize > HTML_PREVIEW_MAX_CHARS) {
      load = Promise.resolve({ text: "", tooLarge: true });
    } else if (htmlPath && knownSize === undefined && IN_TAURI) {
      load = readVaultBytes(htmlPath, HTML_PREVIEW_MAX_CHARS + 1, false).then((bytes) =>
        bytes.length > HTML_PREVIEW_MAX_CHARS ? { text: "", tooLarge: true } : { text: new TextDecoder().decode(bytes) });
    } else {
      load = (htmlPath ? ensureContent(noteId) : ensurePeek(noteId)).then((text) => ({ text }));
    }
    // A failed read leaves the card without an excerpt; it must not reject unhandled.
    load.then(
      (result) => {
        if (alive) setLoadedContent({ rel: noteId, ...result });
      },
      () => undefined
    );
    return () => {
      alive = false;
    };
  }, [noteId, isTextual, htmlPath, knownSize, ensureContent, ensurePeek]);
  const htmlTooLarge = loadedContent?.rel === noteId && loadedContent.tooLarge === true;

  useEffect(() => {
    if (!noteFile || fileKind(noteFile.ext) !== "html") {
      setHtmlPreview(null);
      return;
    }
    let alive = true;
    const rel = noteFile.relPath;
    if (htmlTooLarge || rawContent.length > HTML_PREVIEW_MAX_CHARS) {
      setHtmlPreview({ rel, html: HTML_PREVIEW_TOO_LARGE });
      return;
    }
    setHtmlPreview(null);
    // The saved-HTML sanitizer stays out of startup until a preview needs it.
    void import("../lib/html").then(async ({ MAX_SAVED_HTML_ASSET_CHARS, hydrateSavedHtml, rewriteSavedHtml, stripSavedHtmlPreviewCode, savedHtmlFrameDocument }) => {
      if (!alive) return;
      const stripped = stripSavedHtmlPreviewCode(rawContent);
      if (rawContent.length <= 256 * 1024) {
        const fallback = rewriteSavedHtml(stripped, noteFile.path, urlForPath);
        setHtmlPreview({ rel, html: savedHtmlFrameDocument(fallback) });
      }
      if (!rawContent) return;
      const html = await hydrateSavedHtml(
        stripped,
        noteFile.path,
        urlForPath,
        (path) => readSavedStylesheet(path, MAX_SAVED_HTML_ASSET_CHARS),
        { vaultRoot: vaultRoot ?? undefined, scripts: false, previewCodeStripped: true }
      );
      if (alive) setHtmlPreview({ rel, html: savedHtmlFrameDocument(html) });
    }).catch(() => { if (alive) setHtmlPreview({ rel, html: "Safe HTML preview is unavailable." }); });
    return () => {
      alive = false;
    };
  }, [noteFile, rawContent, vaultRoot, htmlTooLarge]);

  // Folder contents: the immediate children (sub-folders first, then files).
  const folderItems = useMemo<ListItem[]>(() => {
    if (target.kind !== "folder") return [];
    const prefix = target.path ? target.path + "/" : "";
    const folders = new Set<string>();
    const fileItems: ListItem[] = [];
    for (const f of files) {
      if (prefix && !f.relPath.startsWith(prefix)) continue;
      const rest = f.relPath.slice(prefix.length);
      const slash = rest.indexOf("/");
      if (slash === -1) {
        fileItems.push({
          key: f.relPath,
          name: f.name,
          tag: f.isMarkdown ? undefined : f.ext,
        });
      } else {
        folders.add(rest.slice(0, slash));
      }
    }
    const folderList: ListItem[] = [...folders]
      .sort(compareNames)
      .map((name) => ({ key: "dir:" + name, name, isFolder: true, tag: "folder" }));
    fileItems.sort((a, b) => compareNames(a.name, b.name));
    return [...folderList, ...fileItems];
  }, [target, files]);

  // Tag contents: every note carrying the tag.
  const tagItems = useMemo<ListItem[]>(() => {
    if (target.kind !== "tag") return [];
    return Object.values(notes)
      .filter((n) => n.tags.includes(target.tag))
      .sort((a, b) => compareNames(a.title, b.title))
      .map((n) => ({ key: n.relPath, name: n.title }));
  }, [target, notes]);

  let title: string;
  let sub: string | null = null;
  let body: React.ReactNode;

  if (target.kind === "note") {
    title = notes[target.id]?.title ?? noteFile?.name ?? target.id;
    const kind = noteFile ? fileKind(noteFile.ext) : "text";
    if (noteFile && kind === "image") {
      body = (
        <div className="preview-media">
          <VaultImage className="preview-img" src={urlForPath(noteFile.path)} alt={title} />
        </div>
      );
    } else if (noteFile && kind === "pdf") {
      sub = "PDF";
      body = (
        <div className="preview-media">
          <Suspense fallback={<div className="preview-media-other">Loading PDF…</div>}>
            <LazyPdfThumb path={noteFile.path} />
          </Suspense>
        </div>
      );
    } else if (noteFile && kind === "video") {
      sub = noteFile.ext.toUpperCase();
      body = (
        <div className="preview-media">
          <video
            className="preview-img"
            src={urlForPath(noteFile.path)}
            muted
            preload="metadata"
          />
        </div>
      );
    } else if (noteFile && kind === "html") {
      sub = "HTML";
      // Fully sandboxed: a hover peek renders markup only — no scripts,
      // popups, forms, or same-origin access can run from a preview.
      body = <iframe className="preview-html-frame" srcDoc={htmlPreview?.rel === noteFile.relPath ? htmlPreview.html : ""}
        sandbox="" referrerPolicy="no-referrer" title={title} />;
    } else if (noteFile && !isTextual) {
      sub = noteFile.ext.toUpperCase();
      body = (
        <div className="preview-media-other">
          Click to open this .{noteFile.ext} file in Mesa.
        </div>
      );
    } else if (isRtf) {
      sub = "RTF";
      body = <pre className="preview-rtf">{excerpt(rtfToText(rawContent), 1400)}</pre>;
    } else {
      const source = status
        ? excerptAround(shownContent, status.detail, 4000)
        : excerpt(rawContent, 1200);
      body = (
        <MarkdownView
          source={source}
          highlight={status?.detail}
        />
      );
    }
  } else {
    const items = target.kind === "folder" ? folderItems : tagItems;
    title = target.kind === "folder" ? target.title || "Vault" : "#" + target.tag;
    sub = `${items.length} item${items.length === 1 ? "" : "s"}`;
    body =
      items.length === 0 ? (
        <div className="preview-empty-list">Nothing here yet.</div>
      ) : (
        <ul className="preview-list">
          {items.slice(0, MAX_ITEMS).map((it) => (
            <li key={it.key} className={"preview-row" + (it.isFolder ? " folder" : "")}>
              <span className="preview-row-icon">{it.isFolder ? "▸" : "•"}</span>
              <span className="preview-row-name">{it.name}</span>
              {it.tag && <span className="preview-row-tag">{it.tag}</span>}
            </li>
          ))}
          {items.length > MAX_ITEMS && (
            <li className="preview-row more">+{items.length - MAX_ITEMS} more</li>
          )}
        </ul>
      );
  }

  const footer = status
    ? statusLine(
        status.op,
        status.seed ?? (target.kind === "note" ? target.id : title),
        status.label
      )
    : null;

  return (
    <div
      className={"hover-card" + (fixed ? " fixed" : "") + (status ? " activity" : "")}
      data-native-webview-occluder=""
      style={{ left: x, top: y, opacity: shown ? 1 : 0, transform: shown ? "translateY(0)" : "translateY(5px)" }}
    >
      <div className="hover-card-title">
        <span className="hover-card-name">{title}</span>
        {sub && <span className="hover-card-sub">{sub}</span>}
      </div>
      <div className={"hover-card-body" + (noteFile && fileKind(noteFile.ext) === "pdf" ? " pdf-preview-body" : "")}>{body}</div>
      {status && (
        <div className="hover-card-delta">
          <span>{status.filesChanged ?? 1} file changed</span>
          <span className="delta-add">+{status.added ?? 0}</span>
          <span className="delta-remove">-{status.removed ?? 0}</span>
        </div>
      )}
      {footer && <div className="hover-card-foot">{footer}</div>}
    </div>
  );
}


function sameTarget(a: PreviewTarget, b: PreviewTarget): boolean {
  if (a.kind !== b.kind) return false;
  if (a.kind === "note") return a.id === (b as typeof a).id;
  if (a.kind === "folder")
    return a.path === (b as typeof a).path && a.title === (b as typeof a).title;
  return a.tag === (b as { kind: "tag"; tag: string }).tag;
}

export const PreviewCard = memo(PreviewCardImpl, (a, b) => {
  return (
    a.x === b.x &&
    a.y === b.y &&
    a.fixed === b.fixed &&
    a.visible === b.visible &&
    sameTarget(a.target, b.target) &&
    a.status?.op === b.status?.op &&
    a.status?.label === b.status?.label &&
    a.status?.detail === b.status?.detail &&
    a.status?.added === b.status?.added &&
    a.status?.removed === b.status?.removed &&
    a.status?.filesChanged === b.status?.filesChanged &&
    a.status?.seed === b.status?.seed
  );
});
