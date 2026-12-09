import { layoutGraph, type LayoutInput, type LayoutOptions, type LayoutResult } from "./layout";
import type { LayoutRequest, LayoutResponse } from "./layout.worker";

let lastRequest = 0;

/** The message of a worker answer that could not be read (not shown as is: a developer's hint). */
const LAYOUT_UNREADABLE = "The layout worker sent an answer that could not be read.";

/**
 * How long a worker may take before it is given up (the plan gives no value). Generous: the
 * layout of the caps (2,000 tables, 50,000 links) takes seconds; a worker that hangs or died
 * without an error event must not leave "Laying out…" forever.
 */
export const LAYOUT_TIMEOUT_MS = 120_000;

function aborted(): DOMException {
  return new DOMException("The layout was aborted.", "AbortError");
}

/**
 * Lays the diagram out in a Web Worker so the UI never waits for it (spec §5.3).
 *
 * One worker per call, terminated when the answer arrives or when `signal` aborts (the promise
 * then rejects with an `AbortError`). The worker is a bundled module file served from the app's
 * own origin, so the CSP stays as it is. Without `Worker` (jsdom), or when it cannot be built,
 * the layout runs on the main thread in a later task (`setTimeout(0)`). A worker that fails
 * (its script, a request it cannot be sent, an answer that cannot be read) rejects the
 * promise and is terminated: the caller says so and offers to try again. So does a worker that
 * has not answered after `LAYOUT_TIMEOUT_MS`.
 */
export function runLayout(
  input: LayoutInput,
  signal: AbortSignal,
  opts?: Partial<LayoutOptions>,
): Promise<LayoutResult> {
  if (signal.aborted) return Promise.reject(aborted());

  let worker: Worker | null = null;
  if (typeof Worker !== "undefined") {
    try {
      // Written exactly like this: Vite detects the pattern and emits the worker as its own file.
      worker = new Worker(new URL("./layout.worker.ts", import.meta.url), { type: "module" });
    } catch {
      worker = null;
    }
  }
  if (!worker) return onMainThread(input, signal, opts);

  const running = worker;
  const id = ++lastRequest;
  return new Promise<LayoutResult>((resolve, reject) => {
    const finish = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", onAbort);
      running.onmessage = null;
      running.onerror = null;
      running.onmessageerror = null;
      running.terminate();
    };
    const onAbort = () => {
      finish();
      reject(aborted());
    };
    running.onmessage = (event: MessageEvent<LayoutResponse>) => {
      const data = event.data;
      if (data.id !== id) return;
      finish();
      if ("error" in data) reject(new Error(data.error));
      else resolve(data.result);
    };
    running.onerror = (event: ErrorEvent) => {
      finish();
      reject(new Error(event.message));
    };
    // An answer that cannot be deserialized: no other answer will come.
    running.onmessageerror = () => {
      finish();
      reject(new Error(LAYOUT_UNREADABLE));
    };
    signal.addEventListener("abort", onAbort, { once: true });
    // No answer in time: given up like the other ends (terminated, rejected, Retry shown).
    const timer = setTimeout(() => {
      finish();
      reject(new DOMException("The layout took too long.", "TimeoutError"));
    }, LAYOUT_TIMEOUT_MS);
    const request: LayoutRequest = { id, input, opts };
    try {
      running.postMessage(request);
    } catch (e) {
      // A request that cannot be cloned (DataCloneError) or a worker that is gone (#446): no
      // answer will come. The worker and the abort listener go; the caller shows the error.
      finish();
      reject(e instanceof Error || e instanceof DOMException ? e : new Error(String(e)));
    }
  });
}

function onMainThread(
  input: LayoutInput,
  signal: AbortSignal,
  opts?: Partial<LayoutOptions>,
): Promise<LayoutResult> {
  return new Promise<LayoutResult>((resolve, reject) => {
    const onAbort = () => {
      clearTimeout(timer);
      reject(aborted());
    };
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      try {
        resolve(layoutGraph(input, opts));
      } catch (e) {
        reject(e);
      }
    }, 0);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}
