import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { layoutGraph, type LayoutInput, type LayoutResult } from "./layout";
import type { LayoutRequest, LayoutResponse } from "./layout.worker";
import { LAYOUT_TIMEOUT_MS, runLayout } from "./runLayout";

const input: LayoutInput = {
  nodes: [
    { id: "orders", w: 200, h: 88 },
    { id: "customers", w: 180, h: 68 },
    { id: "notes", w: 160, h: 48 },
  ],
  edges: [{ from: "orders", to: "customers" }],
};

const canned: LayoutResult = {
  positions: { orders: { x: 1, y: 2 }, customers: { x: 3, y: 4 }, notes: { x: 5, y: 6 } },
  stats: { components: 1, layers: 2, dummies: 0 },
};

/** Stand-in for the browser Worker: records what runLayout does with it. */
class FakeWorker {
  static instances: FakeWorker[] = [];
  url: URL | string;
  options: WorkerOptions | undefined;
  posted: LayoutRequest[] = [];
  onmessage: ((event: MessageEvent<LayoutResponse>) => void) | null = null;
  onerror: ((event: ErrorEvent) => void) | null = null;
  onmessageerror: ((event: MessageEvent) => void) | null = null;
  terminate = vi.fn();
  /** Set by a test: what `postMessage` throws (an input that cannot be cloned, a dead worker). */
  throwOnPost: unknown = null;

  constructor(url: URL | string, options?: WorkerOptions) {
    this.url = url;
    this.options = options;
    FakeWorker.instances.push(this);
  }

  postMessage(message: LayoutRequest): void {
    if (this.throwOnPost !== null) throw this.throwOnPost;
    this.posted.push(message);
  }

  reply(data: LayoutResponse): void {
    this.onmessage?.({ data } as MessageEvent<LayoutResponse>);
  }
}

afterEach(() => {
  FakeWorker.instances = [];
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("runLayout", () => {
  it("falls_back_to_the_main_thread_without_worker", async () => {
    vi.stubGlobal("Worker", undefined);
    await expect(runLayout(input, new AbortController().signal)).resolves.toEqual(
      layoutGraph(input),
    );
    await expect(
      runLayout(input, new AbortController().signal, { layerGap: 10 }),
    ).resolves.toEqual(layoutGraph(input, { layerGap: 10 }));

    // A Worker that cannot be built (no module worker support) falls back too.
    vi.stubGlobal(
      "Worker",
      class {
        constructor() {
          throw new Error("module workers unsupported");
        }
      },
    );
    await expect(runLayout(input, new AbortController().signal)).resolves.toEqual(
      layoutGraph(input),
    );
  });

  it("main_thread_fallback_runs_later_and_can_be_aborted", async () => {
    vi.stubGlobal("Worker", undefined);
    vi.useFakeTimers();
    const controller = new AbortController();
    let settled = false;
    const pending = runLayout(input, controller.signal).finally(() => {
      settled = true;
    });
    // Nothing is computed during the call itself.
    await Promise.resolve();
    expect(settled).toBe(false);
    controller.abort();
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
    vi.runAllTimers();
  });

  it("posts_to_a_worker_and_resolves", async () => {
    vi.stubGlobal("Worker", FakeWorker);
    const pending = runLayout(input, new AbortController().signal, { sweeps: 2 });
    expect(FakeWorker.instances).toHaveLength(1);
    const worker = FakeWorker.instances[0];
    // Vite's worker plugin rewrites the URL (it adds `?worker_file…`): proof it saw the worker.
    expect(String(worker.url)).toMatch(/\/layout\.worker\.ts(\?|$)/);
    expect(worker.options).toEqual({ type: "module" });
    expect(worker.posted).toHaveLength(1);
    const request = worker.posted[0];
    expect(request.input).toEqual(input);
    expect(request.opts).toEqual({ sweeps: 2 });

    // An answer to another request is not this one's.
    worker.reply({ id: request.id + 1, result: { ...canned, positions: {} } });
    worker.reply({ id: request.id, result: canned });
    await expect(pending).resolves.toEqual(canned);
    expect(worker.terminate).toHaveBeenCalledTimes(1);

    // One worker per call.
    const second = runLayout(input, new AbortController().signal);
    expect(FakeWorker.instances).toHaveLength(2);
    FakeWorker.instances[1].reply({ id: FakeWorker.instances[1].posted[0].id, result: canned });
    await second;
  });

  it("worker_errors_reject_and_terminate_the_worker", async () => {
    vi.stubGlobal("Worker", FakeWorker);
    const failed = runLayout(input, new AbortController().signal);
    const worker = FakeWorker.instances[0];
    worker.reply({ id: worker.posted[0].id, error: "boom" });
    await expect(failed).rejects.toThrow("boom");
    expect(worker.terminate).toHaveBeenCalledTimes(1);

    const crashed = runLayout(input, new AbortController().signal);
    const other = FakeWorker.instances[1];
    other.onerror?.({ message: "script error" } as ErrorEvent);
    await expect(crashed).rejects.toThrow("script error");
    expect(other.terminate).toHaveBeenCalledTimes(1);
  });

  it("post_message_failure_rejects_terminates_and_lets_go_of_the_signal", async () => {
    // #446: a request that cannot be cloned (DataCloneError) or a worker that is gone. The
    // promise rejects (the tab shows an error with Retry), the worker is terminated, and the
    // abort listener is removed.
    class ThrowingWorker extends FakeWorker {
      constructor(url: URL | string, options?: WorkerOptions) {
        super(url, options);
        this.throwOnPost = new DOMException("could not be cloned", "DataCloneError");
      }
    }
    vi.stubGlobal("Worker", ThrowingWorker);
    const controller = new AbortController();
    const removed = vi.spyOn(controller.signal, "removeEventListener");
    await expect(runLayout(input, controller.signal)).rejects.toMatchObject({ name: "DataCloneError" });
    const worker = FakeWorker.instances[0];
    expect(worker.terminate).toHaveBeenCalledTimes(1);
    expect(removed).toHaveBeenCalledWith("abort", expect.any(Function));
    expect(worker.onmessage).toBeNull();
    expect(worker.onerror).toBeNull();
    // Aborting afterwards changes nothing.
    controller.abort();
    expect(worker.terminate).toHaveBeenCalledTimes(1);

    // Something thrown that is not an Error still rejects with one.
    class OddWorker extends FakeWorker {
      constructor(url: URL | string, options?: WorkerOptions) {
        super(url, options);
        this.throwOnPost = "gone";
      }
    }
    vi.stubGlobal("Worker", OddWorker);
    await expect(runLayout(input, new AbortController().signal)).rejects.toThrow("gone");
    expect(FakeWorker.instances[1].terminate).toHaveBeenCalledTimes(1);
  });

  it("an_answer_that_cannot_be_read_rejects_and_terminates", async () => {
    vi.stubGlobal("Worker", FakeWorker);
    const pending = runLayout(input, new AbortController().signal);
    const worker = FakeWorker.instances[0];
    worker.onmessageerror?.({} as MessageEvent);
    await expect(pending).rejects.toThrow();
    expect(worker.terminate).toHaveBeenCalledTimes(1);
    expect(worker.onmessageerror).toBeNull();
  });

  it("a_worker_that_never_answers_is_given_up_after_the_time_bound", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    vi.stubGlobal("Worker", FakeWorker);
    const controller = new AbortController();
    const pending = runLayout(input, controller.signal);
    let failure: unknown = null;
    pending.catch((e) => {
      failure = e;
    });
    const worker = FakeWorker.instances[0];
    vi.advanceTimersByTime(LAYOUT_TIMEOUT_MS - 1);
    await Promise.resolve();
    expect(failure).toBeNull();
    expect(worker.terminate).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1);
    await expect(pending).rejects.toMatchObject({ name: "TimeoutError" });
    expect(worker.terminate).toHaveBeenCalledTimes(1);
    expect(worker.onmessage).toBeNull();
    // Not an abort (the tab shows an error with Retry), and nothing more happens after it.
    expect(failure).not.toMatchObject({ name: "AbortError" });
    controller.abort();
    worker.reply({ id: worker.posted[0].id, result: canned });
    expect(worker.terminate).toHaveBeenCalledTimes(1);

    // An answer in time clears the timer.
    const answered = runLayout(input, new AbortController().signal);
    const second = FakeWorker.instances[1];
    second.reply({ id: second.posted[0].id, result: canned });
    await expect(answered).resolves.toEqual(canned);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("abort_rejects_and_terminates_the_worker", async () => {
    vi.stubGlobal("Worker", FakeWorker);
    const controller = new AbortController();
    const pending = runLayout(input, controller.signal);
    const worker = FakeWorker.instances[0];
    controller.abort();
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
    expect(worker.terminate).toHaveBeenCalledTimes(1);
    // A late answer changes nothing.
    worker.reply({ id: worker.posted[0].id, result: canned });
    expect(worker.terminate).toHaveBeenCalledTimes(1);

    // An already aborted signal starts no worker at all.
    await expect(runLayout(input, controller.signal)).rejects.toMatchObject({
      name: "AbortError",
    });
    expect(FakeWorker.instances).toHaveLength(1);
  });

  it("worker_is_a_bundled_module_file", () => {
    const source = readFileSync("src/features/diagram/runLayout.ts", "utf8");
    // Written exactly like this so Vite detects the worker and emits it as its own file.
    expect(source).toMatch(
      /new Worker\(new URL\("\.\/layout\.worker\.ts", import\.meta\.url\), \{ type: "module" \}\)/,
    );
    expect(source).not.toContain("?worker");
    expect(source).not.toContain("blob:");
  });
});

describe("layout.worker", () => {
  it("answers_with_the_layout_or_the_error", async () => {
    const posted: LayoutResponse[] = [];
    const scope: {
      onmessage: ((event: MessageEvent<LayoutRequest>) => void) | null;
      postMessage: (message: LayoutResponse) => void;
    } = { onmessage: null, postMessage: (message) => posted.push(message) };
    vi.stubGlobal("self", scope);
    vi.resetModules();
    await import("./layout.worker");
    expect(scope.onmessage).toBeTypeOf("function");

    scope.onmessage!({ data: { id: 7, input, opts: { nodeGap: 8 } } } as MessageEvent<LayoutRequest>);
    expect(posted[0]).toEqual({ id: 7, result: layoutGraph(input, { nodeGap: 8 }) });

    const broken = { nodes: null, edges: [] } as unknown as LayoutInput;
    scope.onmessage!({ data: { id: 8, input: broken } } as MessageEvent<LayoutRequest>);
    expect(posted[1]).toMatchObject({ id: 8, error: expect.any(String) });
  });
});
