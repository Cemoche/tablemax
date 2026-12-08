// A stand-in for a canvas 2D context that draws nothing and records every call with the
// drawing state it was made in. For the tests of the diagram (drawing, canvas, export): jsdom
// has no canvas.

import type { Ctx2D } from "./draw";

/** The state a call was made in. */
export interface RecordedState {
  fillStyle: string;
  strokeStyle: string;
  lineWidth: number;
  font: string;
  globalAlpha: number;
  textAlign: string;
  textBaseline: string;
  direction: string;
  lineDash: number[];
  /** The current transform as `[a, b, c, d, e, f]` (x' = a·x + c·y + e, y' = b·x + d·y + f). */
  transform: [number, number, number, number, number, number];
}

export interface RecordedCall extends RecordedState {
  op: string;
  args: unknown[];
}

export interface Recording {
  /** Every method call, in order. */
  calls: RecordedCall[];
  /** The calls of one method. */
  ops(op: string): RecordedCall[];
  /** The texts drawn by `fillText`, in order. */
  texts(): string[];
  /** The texts measured by `measureText`, in order. */
  measured(): string[];
  /** A point of a call's coordinate space, in the space of the canvas's backing store. */
  toDevice(call: RecordedCall, x: number, y: number): { x: number; y: number };
  /** Forgets the calls (the drawing state stays). */
  clear(): void;
}

export type RecordingContext = Ctx2D & { recording: Recording };

type Matrix = RecordedState["transform"];

const multiply = (m: Matrix, n: Matrix): Matrix => [
  m[0] * n[0] + m[2] * n[1],
  m[1] * n[0] + m[3] * n[1],
  m[0] * n[2] + m[2] * n[3],
  m[1] * n[2] + m[3] * n[3],
  m[0] * n[4] + m[2] * n[5] + m[4],
  m[1] * n[4] + m[3] * n[5] + m[5],
];

/**
 * A recording context. Text is `charWidth` wide per UTF-16 unit whatever the font, so widths
 * are easy to predict. Methods it does not know are recorded and do nothing; properties it
 * does not know are kept as set.
 */
export function recordingContext(opts: { charWidth?: number } = {}): RecordingContext {
  const charWidth = opts.charWidth ?? 7;
  const calls: RecordedCall[] = [];
  let state: RecordedState & Record<string, unknown> = {
    fillStyle: "#000000",
    strokeStyle: "#000000",
    lineWidth: 1,
    font: "10px sans-serif",
    globalAlpha: 1,
    textAlign: "start",
    textBaseline: "alphabetic",
    direction: "inherit",
    lineDash: [],
    transform: [1, 0, 0, 1, 0, 0],
  };
  const stack: (typeof state)[] = [];
  const snapshot = (): RecordedState => ({
    fillStyle: state.fillStyle,
    strokeStyle: state.strokeStyle,
    lineWidth: state.lineWidth,
    font: state.font,
    globalAlpha: state.globalAlpha,
    textAlign: state.textAlign,
    textBaseline: state.textBaseline,
    direction: state.direction,
    lineDash: [...state.lineDash],
    transform: [...state.transform] as Matrix,
  });
  const record = (op: string, args: unknown[]) => calls.push({ op, args, ...snapshot() });

  const recording: Recording = {
    calls,
    ops: (op) => calls.filter((c) => c.op === op),
    texts: () => calls.filter((c) => c.op === "fillText").map((c) => String(c.args[0])),
    measured: () => calls.filter((c) => c.op === "measureText").map((c) => String(c.args[0])),
    toDevice: (call, x, y) => {
      const m = call.transform;
      return { x: m[0] * x + m[2] * y + m[4], y: m[1] * x + m[3] * y + m[5] };
    },
    clear: () => {
      calls.length = 0;
    },
  };

  const methods: Record<string, (...args: never[]) => unknown> = {
    save: () => {
      stack.push({ ...state, lineDash: [...state.lineDash], transform: [...state.transform] as Matrix });
    },
    restore: () => {
      const previous = stack.pop();
      if (previous) state = previous;
    },
    scale: (x: number, y: number) => {
      state.transform = multiply(state.transform, [x, 0, 0, y, 0, 0]);
    },
    translate: (x: number, y: number) => {
      state.transform = multiply(state.transform, [1, 0, 0, 1, x, y]);
    },
    rotate: (angle: number) => {
      const cos = Math.cos(angle);
      const sin = Math.sin(angle);
      state.transform = multiply(state.transform, [cos, sin, -sin, cos, 0, 0]);
    },
    transform: (a: number, b: number, c: number, d: number, e: number, f: number) => {
      state.transform = multiply(state.transform, [a, b, c, d, e, f]);
    },
    setTransform: (a?: number, b?: number, c?: number, d?: number, e?: number, f?: number) => {
      state.transform = typeof a === "number" ? [a, b ?? 0, c ?? 0, d ?? 1, e ?? 0, f ?? 0] : [1, 0, 0, 1, 0, 0];
    },
    resetTransform: () => {
      state.transform = [1, 0, 0, 1, 0, 0];
    },
    getTransform: () => {
      const [a, b, c, d, e, f] = state.transform;
      return { a, b, c, d, e, f };
    },
    setLineDash: (segments: number[]) => {
      state.lineDash = [...segments];
    },
    getLineDash: () => [...state.lineDash],
    measureText: (text: string) => ({ width: String(text).length * charWidth }),
  };

  const target = { recording } as Record<string | symbol, unknown>;
  return new Proxy(target, {
    get(_, key) {
      if (key === "recording") return recording;
      if (typeof key !== "string") return undefined;
      if (key in state && !(key in methods)) return state[key];
      return (...args: unknown[]) => {
        // Recorded first: a call is seen in the state it was made in.
        record(key, args);
        return (methods[key] as ((...a: unknown[]) => unknown) | undefined)?.(...args);
      };
    },
    set(_, key, value) {
      if (typeof key === "string") state[key] = value;
      return true;
    },
    has(_, key) {
      return key === "recording" || (typeof key === "string" && (key in state || key in methods));
    },
  }) as unknown as RecordingContext;
}
