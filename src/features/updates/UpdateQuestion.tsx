import { useEffect, useId, useRef } from "react";
import { strings } from "../../lib/strings";
import { isTopModal, useModalFocus } from "../../lib/useModalFocus";
import { useUpdates } from "../../stores/updates";

const U = strings.updates;
const button =
  "h-7 shrink-0 rounded-md border border-pill-border bg-btn px-3 text-text hover:bg-seg-sel outline-none focus-visible:focus-ring";
const primary = "h-7 shrink-0 rounded-md bg-accent-strong px-3 text-accent-contrast outline-none focus-visible:focus-ring";

/**
 * "Check for updates automatically?", asked once per session from the second launch while
 * the policy is "ask" (`update_status().askNow`). It says what a check sends. Escape closes
 * it without an answer: nothing is checked, and the next launch asks again.
 */
export function UpdateQuestion() {
  const open = useUpdates((s) => s.question);
  useEffect(() => {
    void useUpdates
      .getState()
      .loadStatus()
      .catch(() => {});
  }, []);
  return open ? <Question /> : null;
}

function Question() {
  const ref = useRef<HTMLDivElement>(null);
  const titleId = useId();
  const bodyId = useId();
  useModalFocus(ref);
  useEffect(() => {
    // Capture: a dialog under it (Settings) never takes the same Escape.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || !isTopModal(ref.current)) return;
      e.preventDefault();
      e.stopPropagation();
      if (!e.repeat) useUpdates.getState().dismissQuestion();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);
  const answer = (policy: "auto" | "off") => void useUpdates.getState().answerQuestion(policy).catch(() => {});
  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={bodyId}
        className="flex w-[26rem] max-w-[90vw] flex-col gap-3 rounded-xl border border-pill-border bg-content p-5 text-text shadow-lg"
      >
        <h2 id={titleId} className="font-semibold">
          {U.questionTitle}
        </h2>
        <div id={bodyId} className="flex flex-col gap-2">
          <p>{U.questionBody}</p>
          <p className="text-sm text-text-2">{U.questionHint}</p>
        </div>
        <div className="flex flex-wrap justify-end gap-2">
          <button type="button" className={button} onClick={() => answer("off")}>
            {U.dontCheck}
          </button>
          <button type="button" autoFocus className={primary} onClick={() => answer("auto")}>
            {U.checkAutomatically}
          </button>
        </div>
      </div>
    </div>
  );
}
