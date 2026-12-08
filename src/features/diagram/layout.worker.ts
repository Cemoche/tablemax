/**
 * Web Worker that lays the diagram out off the UI thread (spec §5.3). `runLayout.ts` starts
 * it as a module worker bundled with the app (same origin: the CSP does not change).
 */
import { layoutGraph, type LayoutInput, type LayoutOptions, type LayoutResult } from "./layout";

export interface LayoutRequest {
  id: number;
  input: LayoutInput;
  opts?: Partial<LayoutOptions>;
}

export type LayoutResponse = { id: number; result: LayoutResult } | { id: number; error: string };

/** The part of the dedicated worker scope used here (the project compiles with the DOM lib). */
interface WorkerScope {
  onmessage: ((event: MessageEvent<LayoutRequest>) => void) | null;
  postMessage(message: LayoutResponse): void;
}

const scope = self as unknown as WorkerScope;

scope.onmessage = (event) => {
  const { id, input, opts } = event.data;
  let response: LayoutResponse;
  try {
    response = { id, result: layoutGraph(input, opts) };
  } catch (e) {
    response = { id, error: e instanceof Error ? e.message : String(e) };
  }
  scope.postMessage(response);
};
