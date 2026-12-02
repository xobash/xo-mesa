import { MAX_TEXT_CACHE_FILE_LABEL } from "../lib/textCachePlan";

export type TextLoadIssue = "loading" | "size-limit" | "failed";

/** The one notice for a text document that is not shown yet: loading, over the
 *  automatic read limit (with a deliberate load), or unreadable (with Retry). */
export function TextLoadState({ state, onAction, className = "editor-load-state" }: {
  state: TextLoadIssue;
  onAction: () => void;
  className?: string;
}) {
  return (
    <div className={className} role="status">
      <p>{state === "loading" ? "Loading document…" :
        state === "size-limit" ? `This file exceeds the ${MAX_TEXT_CACHE_FILE_LABEL} automatic text limit.` :
        "This document could not be read. Its content is unavailable."}</p>
      {state !== "loading" && <button type="button" className="btn" onClick={onAction}>
        {state === "size-limit" ? "Load file anyway" : "Retry read"}
      </button>}
    </div>
  );
}
