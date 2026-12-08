// Scales of the SVG charts: pure functions from data values to pixels, with their ticks.
import { strings } from "../../../lib/strings";

export interface LinearScale {
  map(v: number): number;
  /** Round values (1, 2 or 5 times a power of ten apart) from the first to the last pixel. */
  ticks: number[];
}

export interface TimeTick {
  at: number;
  label: string;
}

export interface TimeScale {
  map(ms: number): number;
  ticks: TimeTick[];
}

export interface BandScale {
  /** Left edge of the band of the first category with that label. */
  map(label: string): number;
  /** Left edge of the i-th band (repeated labels). */
  at(index: number): number;
  bandwidth: number;
  /** Distance between two bands' left edges. */
  step: number;
}

const SECOND = 1000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
const WEEK = 7 * DAY;
/** 1970-01-01 was a Thursday: the first Monday is four days later. */
const FIRST_MONDAY = 4 * DAY;

const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));

/** About one tick per `spacing` pixels, 2 to 10 of them. */
const tickCount = (range: [number, number], spacing: number) =>
  clamp(Math.round(Math.abs(range[1] - range[0]) / spacing), 2, 10);

/**
 * Largest magnitude a value axis spans: room for the round bounds and steps around it
 * without overflow. Beyond it (up to Number.MAX_VALUE) a value is drawn at the edge.
 */
const VALUE_LIMIT = 1e300;
/** Smallest raw step: 10^-300, so that 10^-e stays finite. */
const MIN_STEP = 1e-300;
const MAX_LINEAR_TICKS = 100;
const boundValue = (v: number) => Math.min(VALUE_LIMIT, Math.max(-VALUE_LIMIT, v));

/**
 * Linear scale with "nice" ticks: the domain grows to the round values around it, so the
 * outer ticks are the ends of the range. `includeZero` (bars) puts 0 on the axis; a domain
 * of one value is widened around it. Any finite input gives finite ticks and positions:
 * magnitudes beyond 1e300 are drawn at the edge, a span under 1e-300 is drawn around 0.
 */
export function linearScale(
  domain: [number, number],
  range: [number, number],
  opts: { includeZero?: boolean; spacing?: number } = {},
): LinearScale {
  let [lo, hi] =
    Number.isFinite(domain[0]) && Number.isFinite(domain[1]) ? [boundValue(domain[0]), boundValue(domain[1])] : [0, 0];
  if (lo > hi) [lo, hi] = [hi, lo];
  if (opts.includeZero) {
    lo = Math.min(lo, 0);
    hi = Math.max(hi, 0);
  }
  // One value (with includeZero, only 0 itself): a span around it.
  if (lo === hi) [lo, hi] = lo === 0 ? (opts.includeZero ? [0, 1] : [-1, 1]) : [lo - Math.abs(lo) / 10, hi + Math.abs(lo) / 10];
  const count = tickCount(range, opts.spacing ?? 40);
  // Subnormal spans (5e-324…): no power of ten that small, draw them around 0.
  if (!((hi - lo) / count >= MIN_STEP)) [lo, hi] = [lo < 0 || !opts.includeZero ? -1 : 0, hi > 0 || !opts.includeZero ? 1 : 0];
  const raw = (hi - lo) / count;
  // 1, 2 or 5 × 10^e, the closest to the raw step (geometric midpoints).
  let e = Math.floor(Math.log10(raw));
  const err = raw / 10 ** e;
  let m = err >= Math.sqrt(50) ? 10 : err >= Math.sqrt(10) ? 5 : err >= Math.SQRT2 ? 2 : 1;
  if (m === 10) [m, e] = [1, e + 1];
  // k × m × 10^e, computed so that 3 × 0.05 is 0.15 and not 0.15000000000000002.
  const value = (k: number) => (e >= 0 ? k * m * 10 ** e : (k * m) / 10 ** -e);
  const step = value(1);
  const k0 = Math.floor(lo / step + 1e-9);
  const k1 = Math.ceil(hi / step - 1e-9);
  let ticks: number[] = [];
  if (k1 - k0 <= MAX_LINEAR_TICKS) for (let k = k0; k <= k1; k++) ticks.push(value(k) || 0);
  // Safety net (precision lost at extreme magnitudes): the domain's ends as the only ticks.
  if (ticks.length < 2 || ticks.some((t, i) => !Number.isFinite(t) || (i > 0 && t <= ticks[i - 1]))) ticks = [lo, hi];
  const [d0, d1] = [ticks[0], ticks[ticks.length - 1]];
  const [r0, r1] = range;
  return { map: (v) => r0 + ((boundValue(v) - d0) / (d1 - d0)) * (r1 - r0), ticks };
}

/** Tick steps of a time axis up to a week, in ms (months and years follow). */
const TIME_STEPS = [
  SECOND,
  2 * SECOND,
  5 * SECOND,
  10 * SECOND,
  15 * SECOND,
  30 * SECOND,
  MINUTE,
  2 * MINUTE,
  5 * MINUTE,
  10 * MINUTE,
  15 * MINUTE,
  30 * MINUTE,
  HOUR,
  2 * HOUR,
  3 * HOUR,
  6 * HOUR,
  12 * HOUR,
  DAY,
  2 * DAY,
  WEEK,
];
const MONTH_STEPS = [1, 2, 3, 6];
/** Average month and year, only to choose a step. */
const MONTH = 30.44 * DAY;
const YEAR = 365.25 * DAY;
const MAX_TICKS = 50;
/** The range of a JavaScript Date (±100,000,000 days): a time beyond it is drawn at the edge. */
const TIME_LIMIT = 8.64e15;
const boundTime = (ms: number) => Math.min(TIME_LIMIT, Math.max(-TIME_LIMIT, ms));
/** 1 <month> <year> 00:00 UTC; unlike Date.UTC, years 0 to 99 stay themselves. */
function utcMonth(year: number, month: number): number {
  const d = new Date(0);
  d.setUTCFullYear(year, month, 1);
  return d.getTime();
}

const pad2 = (n: number) => String(n).padStart(2, "0");
const month = (d: Date) => strings.charts.months[d.getUTCMonth()];
const dayLabel = (d: Date) => strings.charts.dayLabel(month(d), d.getUTCDate());

/**
 * Time scale over ms (wall-clock read as UTC, see `ChartPoint`): ticks on round times, from a
 * second to a year apart, labelled in UTC so that a time without a zone is never shifted.
 * The domain is not widened to the ticks (they fall inside it), except a single time, shown
 * in the middle of one minute.
 */
export function timeScale(domain: [number, number], range: [number, number], opts: { spacing?: number } = {}): TimeScale {
  let [lo, hi] = Number.isFinite(domain[0]) && Number.isFinite(domain[1]) ? domain.map(boundTime) : [0, 0];
  if (lo > hi) [lo, hi] = [hi, lo];
  if (lo === hi) [lo, hi] = [boundTime(lo - 30 * SECOND), boundTime(hi + 30 * SECOND)];
  const count = tickCount(range, opts.spacing ?? 90);
  const span = hi - lo;
  const ticks: TimeTick[] = [];
  const fixed = TIME_STEPS.find((s) => span / s <= count);
  if (fixed !== undefined) {
    const origin = fixed === WEEK ? FIRST_MONDAY : 0;
    for (let at = Math.ceil((lo - origin) / fixed) * fixed + origin; at <= hi && ticks.length < MAX_TICKS; at += fixed) {
      const d = new Date(at);
      let label: string;
      if (fixed >= DAY) label = dayLabel(d);
      else if (at % DAY === 0) label = dayLabel(d); // midnight on an hourly axis: the new day
      else if (fixed >= MINUTE) label = `${pad2(d.getUTCHours())}:${pad2(d.getUTCMinutes())}`;
      else label = `${pad2(d.getUTCHours())}:${pad2(d.getUTCMinutes())}:${pad2(d.getUTCSeconds())}`;
      ticks.push({ at, label });
    }
  } else {
    const months = MONTH_STEPS.find((n) => span / (n * MONTH) <= count);
    const start = new Date(lo);
    if (months !== undefined) {
      // Months whose index is a multiple of the step: Jan, Mar, May… for two.
      let y = start.getUTCFullYear();
      let mo = Math.ceil(start.getUTCMonth() / months) * months;
      if (utcMonth(y, mo) < lo) mo += months;
      for (let at = utcMonth(y, mo); at <= hi && ticks.length < MAX_TICKS; at = utcMonth(y, mo)) {
        const d = new Date(at);
        ticks.push({ at, label: strings.charts.monthLabel(month(d), d.getUTCFullYear()) });
        mo += months;
        if (mo >= 12) [y, mo] = [y + Math.floor(mo / 12), mo % 12];
      }
    } else {
      const years = linearScale([lo / YEAR, hi / YEAR], [0, count * 40]).ticks;
      const n = Math.max(1, Math.round(years[1] - years[0]));
      for (let y = Math.ceil(start.getUTCFullYear() / n) * n; ticks.length < MAX_TICKS; y += n) {
        const at = utcMonth(y, 0);
        if (at < lo) continue;
        if (!(at <= hi)) break; // also past the Date range (NaN)
        ticks.push({ at, label: String(y) });
      }
    }
  }
  const [r0, r1] = range;
  return { map: (ms) => r0 + ((boundTime(ms) - lo) / (hi - lo)) * (r1 - r0), ticks };
}

/** Bands for categories, side by side with a gap of a fifth of a band between them. */
export function bandScale(labels: string[], range: [number, number]): BandScale {
  const [r0, r1] = range;
  const step = labels.length ? (r1 - r0) / labels.length : 0;
  const at = (i: number) => r0 + i * step + step * 0.1;
  return { map: (label) => at(Math.max(0, labels.indexOf(label))), at, bandwidth: step * 0.8, step };
}

/** A number's digits with thousands commas: "1234567.5" → "1,234,567.5" (exponents left as is). */
export function groupDigits(digits: string): string {
  if (/e/i.test(digits)) return digits;
  const [, sign, int, frac] = /^(-?)(\d*)(\.\d+)?$/.exec(digits) ?? [];
  if (int === undefined) return digits;
  return `${sign}${int.replace(/\B(?=(\d{3})+(?!\d))/g, ",")}${frac ?? ""}`;
}

/** A value-axis label: short ("1,500", "25K", "1.5M", "0.25", "1e-7"). */
export function formatTick(v: number): string {
  if (!Number.isFinite(v)) return "";
  if (v === 0) return "0";
  const abs = Math.abs(v);
  // Beyond trillions, or under 1e-4: scientific notation.
  if (abs >= 1e15 || abs < 1e-4) return Number(v.toPrecision(3)).toExponential();
  if (abs >= 1e4) {
    const units = strings.charts.compactUnits;
    const i = Math.min(units.length, Math.floor(Math.log10(abs) / 3));
    return `${groupDigits(String(Number((v / 1000 ** i).toPrecision(6))))}${units[i - 1]}`;
  }
  return groupDigits(String(Number(v.toPrecision(12))));
}

/** A time in full, for the data table: "2026-12-08 14:00:00" (".250" when it has ms), in UTC. */
export function formatTime(ms: number): string {
  if (!(Math.abs(ms) <= TIME_LIMIT)) return String(ms);
  const d = new Date(ms);
  const date = `${d.getUTCFullYear()}-${pad2(d.getUTCMonth() + 1)}-${pad2(d.getUTCDate())}`;
  const time = `${pad2(d.getUTCHours())}:${pad2(d.getUTCMinutes())}:${pad2(d.getUTCSeconds())}`;
  const millis = d.getUTCMilliseconds();
  return `${date} ${time}${millis ? `.${String(millis).padStart(3, "0")}` : ""}`;
}

/** A real instant (Date.now()) as the machine's wall-clock time read as UTC, for `time` charts. */
export function wallClock(instant: number): number {
  return instant - new Date(instant).getTimezoneOffset() * MINUTE;
}
