import { layoutGraph, type LayoutInput, type LayoutOptions, type LayoutResult } from "./layout";
import type { LayoutRequest, LayoutResponse } from "./layout.worker";

let lastRequest = 0;

function aborted(): DOMException {
  return new DOMException("The layout was aborted.", "AbortError");
}

/**
 * Lays the diagram out in a Web Worker so the UI never waits for it (spec §5.3).
 *
 * One worker per call, terminated when the answer arrives or when `signal` aborts (the promise
 * then rejects with an `AbortError`). The worker is a bundled module file served from the app's
 * own origin, so the CSP stays as it is. Without `Worker` (jsdom), or when it cannot be built,
 * the layout runs on the main thread in a later task (`setTimeout(0)`).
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
      signal.removeEventListener("abort", onAbort);
      running.onmessage = null;
      running.onerror = null;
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
    signal.addEventListener("abort", onAbort, { once: true });
    const request: LayoutRequest = { id, input, opts };
    running.postMessage(request);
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
