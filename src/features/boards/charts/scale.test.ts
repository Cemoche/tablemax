import { afterEach, expect, test } from "vitest";
import { strings } from "../../../lib/strings";
import { bandScale, formatTick, formatTime, linearScale, timeScale, wallClock } from "./scale";

const SECOND = 1000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/** The step of evenly spaced ticks, checked to be even. */
function evenStep(ticks: number[]): number {
  const step = ticks[1] - ticks[0];
  for (let i = 1; i < ticks.length; i++) expect(ticks[i] - ticks[i - 1]).toBeCloseTo(step, 9);
  return step;
}

test("nice_ticks_cover_the_domain", () => {
  for (const [lo, hi] of [
    [3, 97],
    [-12.5, 40.2],
    [0.013, 0.087],
    [1200, 98500],
    [-5, -1],
  ]) {
    const s = linearScale([lo, hi], [200, 0]);
    expect(s.ticks.length, `${lo}..${hi}`).toBeGreaterThanOrEqual(2);
    expect(s.ticks.length, `${lo}..${hi}`).toBeLessThanOrEqual(11);
    expect(s.ticks[0]).toBeLessThanOrEqual(lo);
    expect(s.ticks[s.ticks.length - 1]).toBeGreaterThanOrEqual(hi);
    // 1-2-5 steps: 1, 2 or 5 times a power of ten.
    const step = evenStep(s.ticks);
    const mantissa = step / 10 ** Math.floor(Math.log10(step) + 1e-9);
    expect([1, 2, 5].some((m) => Math.abs(mantissa - m) < 1e-6), `step ${step}`).toBe(true);
    // The outer ticks are the ends of the range; the domain sits inside.
    expect(s.map(s.ticks[0])).toBeCloseTo(200);
    expect(s.map(s.ticks[s.ticks.length - 1])).toBeCloseTo(0);
    expect(s.map(lo)).toBeLessThanOrEqual(200);
    expect(s.map(hi)).toBeGreaterThanOrEqual(0);
  }
  // Round values, without float noise (0.1 + 0.2), so their labels stay short.
  expect(linearScale([0, 0.3], [200, 0]).ticks).toEqual([0, 0.05, 0.1, 0.15, 0.2, 0.25, 0.3]);
  // More room, more ticks.
  expect(linearScale([0, 100], [400, 0]).ticks.length).toBeGreaterThan(linearScale([0, 100], [80, 0]).ticks.length);
});

test("zero_is_included_for_bars", () => {
  const up = linearScale([5, 20], [200, 0], { includeZero: true });
  expect(up.ticks[0]).toBe(0);
  expect(up.map(0)).toBeCloseTo(200);
  const down = linearScale([-20, -5], [200, 0], { includeZero: true });
  expect(down.ticks[down.ticks.length - 1]).toBe(0);
  expect(down.map(0)).toBeCloseTo(0);
  // Without the option the axis hugs the data.
  expect(linearScale([5, 20], [200, 0]).ticks[0]).toBeGreaterThan(0);
});

test("single_value_domain_is_widened", () => {
  for (const [v, includeZero] of [
    [7, false],
    [-3, false],
    [0, false],
    [0, true],
    [42, true],
  ] as const) {
    const s = linearScale([v, v], [200, 0], { includeZero });
    expect(s.ticks.length, `${v}`).toBeGreaterThanOrEqual(2);
    expect(s.ticks[0]).toBeLessThanOrEqual(v);
    expect(s.ticks[s.ticks.length - 1]).toBeGreaterThanOrEqual(v);
    expect(Number.isFinite(s.map(v))).toBe(true);
    expect(s.map(v)).toBeGreaterThanOrEqual(0);
    expect(s.map(v)).toBeLessThanOrEqual(200);
  }
  // A lone value sits inside the axis, not on its edge.
  const lone = linearScale([7, 7], [200, 0]);
  expect(lone.map(7)).toBeGreaterThan(0);
  expect(lone.map(7)).toBeLessThan(200);
  // Nothing to scale (no finite value): still a usable axis.
  const empty = linearScale([Number.NaN, Number.NaN], [200, 0]);
  expect(empty.ticks.length).toBeGreaterThanOrEqual(2);
  expect(Number.isFinite(empty.map(empty.ticks[0]))).toBe(true);
  // One time: a short span around it.
  const at = Date.UTC(2026, 11, 8, 14, 0, 0);
  const t = timeScale([at, at], [0, 600]);
  expect(t.map(at)).toBeGreaterThan(0);
  expect(t.map(at)).toBeLessThan(600);
  expect(t.ticks.length).toBeGreaterThanOrEqual(1);
});

test("time_ticks_pick_a_readable_step", () => {
  const t0 = Date.UTC(2026, 11, 8, 14, 0, 0);
  const check = (span: number, allowed: number[], label: RegExp) => {
    const s = timeScale([t0, t0 + span], [0, 600]);
    expect(s.ticks.length, `${span}`).toBeGreaterThanOrEqual(3);
    expect(s.ticks.length, `${span}`).toBeLessThanOrEqual(10);
    const at = s.ticks.map((t) => t.at);
    const step = evenStep(at);
    expect(allowed, `${span}: step ${step}`).toContain(step);
    for (const t of s.ticks) {
      expect(t.at).toBeGreaterThanOrEqual(t0);
      expect(t.at).toBeLessThanOrEqual(t0 + span);
      expect(t.at % step, "ticks fall on round times").toBe(0);
      expect(s.map(t.at)).toBeGreaterThanOrEqual(0);
      expect(s.map(t.at)).toBeLessThanOrEqual(600);
    }
    return s.ticks.map((t) => t.label).filter((l) => !label.test(l));
  };
  // 60 s: seconds on the labels.
  expect(check(60 * SECOND, [5, 10, 15, 30].map((n) => n * SECOND), /^\d\d:\d\d:\d\d$/)).toEqual([]);
  expect(timeScale([t0, t0 + 60 * SECOND], [0, 600]).ticks[0].label).toBe("14:00:00");
  // 2 h: hours and minutes.
  expect(check(2 * HOUR, [10, 15, 30, 60].map((n) => n * MINUTE), /^\d\d:\d\d$/)).toEqual([]);
  expect(timeScale([t0, t0 + 2 * HOUR], [0, 600]).ticks.map((t) => t.label)).toContain("15:00");
  // 10 days: day and month, ticks at midnight.
  const months = strings.charts.months;
  expect(check(10 * DAY, [1, 2, 7].map((n) => n * DAY), /^[A-Z][a-z]{2} \d{1,2}$/)).toEqual([]);
  const days = timeScale([t0, t0 + 10 * DAY], [0, 600]).ticks;
  expect(days[0].label).toMatch(new RegExp(`^${months[11]} (9|10)$`));
  // Months, then years, for long spans.
  const year = timeScale([t0, t0 + 400 * DAY], [0, 600]).ticks;
  for (const t of year) expect(new Date(t.at).getUTCDate()).toBe(1);
  expect(year.map((t) => t.label)).toContain(strings.charts.monthLabel(months[0], 2027));
  const decade = timeScale([t0, t0 + 3650 * DAY], [0, 600]).ticks;
  expect(decade.map((t) => t.label)).toContain("2030");
  // A day change inside an hourly axis shows the date, not 00:00.
  const night = timeScale([Date.UTC(2026, 11, 8, 20), Date.UTC(2026, 11, 9, 4)], [0, 600]).ticks;
  expect(night.map((t) => t.label)).toContain(strings.charts.dayLabel(months[11], 9));
  expect(night.map((t) => t.label)).not.toContain("00:00");
});

const savedTz = process.env.TZ;
const onWindows = process.platform === "win32";
afterEach(() => {
  // Assigning undefined would store the string "undefined".
  if (savedTz === undefined) delete process.env.TZ;
  else process.env.TZ = savedTz;
});

test("naive_times_are_not_shifted", () => {
  // A `timestamp` value 2026-12-08 14:00 reaches the chart as that wall-clock time read as
  // UTC: its labels say 14:00 whatever the machine's zone.
  const written = Date.UTC(2026, 11, 8, 14, 0, 0);
  for (const zone of ["America/Los_Angeles", "Asia/Tokyo", "UTC"]) {
    process.env.TZ = zone;
    // The zone really changes (Node applies TZ at run time on Linux and macOS; Windows keeps
    // the runner's zone, where the labels below still hold).
    if (zone !== "UTC" && !onWindows) expect(new Date(written).getHours(), `${zone} applies`).not.toBe(14);
    const labels = timeScale([written, written + 2 * HOUR], [0, 600]).ticks.map((t) => t.label);
    expect(labels[0], zone).toBe("14:00");
    expect(formatTime(written), zone).toBe("2026-12-08 14:00:00");
    expect(formatTime(written + 250), zone).toBe("2026-12-08 14:00:00.250");
  }
  // A real instant (a "Time of refresh" sample) goes through wallClock first: its labels then
  // show the machine's local time, as the user reads a clock.
  process.env.TZ = "Asia/Tokyo";
  const instant = Date.UTC(2026, 11, 8, 5, 0, 0); // 14:00 in Tokyo
  const label = timeScale([wallClock(instant), wallClock(instant + 2 * HOUR)], [0, 600]).ticks[0].label;
  expect(label).toBe(`${String(new Date(instant).getHours()).padStart(2, "0")}:00`);
  if (!onWindows) expect(label).toBe("14:00");
});

test("bands_split_the_range_in_order", () => {
  const s = bandScale(["a", "b", "c"], [10, 310]);
  expect(s.bandwidth).toBeGreaterThan(0);
  expect(s.map("a")).toBeGreaterThanOrEqual(10);
  expect(s.map("b")).toBeGreaterThan(s.map("a") + s.bandwidth);
  expect(s.map("c") + s.bandwidth).toBeLessThanOrEqual(310);
  // Index access, for repeated labels.
  expect(s.at(1)).toBe(s.map("b"));
  expect(bandScale([], [0, 100]).bandwidth).toBe(0);
});

test("tick_labels_are_short", () => {
  expect(formatTick(0)).toBe("0");
  expect(formatTick(-0)).toBe("0");
  expect(formatTick(1500)).toBe("1,500");
  expect(formatTick(-2000)).toBe("-2,000");
  expect(formatTick(25000)).toBe("25K");
  expect(formatTick(12500)).toBe("12.5K");
  expect(formatTick(1_500_000)).toBe("1.5M");
  expect(formatTick(1_000_500)).toBe("1.0005M");
  expect(formatTick(3e9)).toBe("3B");
  expect(formatTick(0.25)).toBe("0.25");
  expect(formatTick(0.1 + 0.2)).toBe("0.3");
  expect(formatTick(1e-7)).toBe("1e-7");
});

test("extreme_values_stay_finite: huge and tiny finite domains give finite ticks, positions and labels", () => {
  const ok = (v: number) => Number.isFinite(v);
  for (const domain of [
    [-1e308, 1e308],
    [Number.MAX_VALUE, Number.MAX_VALUE],
    [-Number.MAX_VALUE, Number.MAX_VALUE],
    [5e-324, 5e-324],
    [5e-324, 1e-310],
    [-1e-310, 5e-324],
    [1, 1e300],
  ] as [number, number][]) {
    for (const includeZero of [false, true]) {
      const s = linearScale(domain, [200, 0], { includeZero });
      const name = `${domain} ${includeZero}`;
      expect(s.ticks.length, name).toBeGreaterThanOrEqual(2);
      expect(s.ticks.every(ok), name).toBe(true);
      for (const v of [...s.ticks, ...domain, 0]) {
        expect(ok(s.map(v)), `${name} map(${v})`).toBe(true);
      }
      for (const label of s.ticks.map(formatTick)) expect(label, name).not.toMatch(/NaN|Infinity|e[+-]\d+[KMBT]/);
      // Ticks stay distinct and ordered.
      for (let i = 1; i < s.ticks.length; i++) expect(s.ticks[i], name).toBeGreaterThan(s.ticks[i - 1]);
    }
  }
  expect(formatTick(1e300)).toBe("1e+300");
  expect(formatTick(-2.5e20)).toBe("-2.5e+20");
  for (const domain of [
    [-Number.MAX_VALUE, Number.MAX_VALUE],
    [0, 8.64e15 + 1],
    [-8.64e15 - 1, 0],
  ] as [number, number][]) {
    const t = timeScale(domain, [0, 600]);
    expect(t.ticks.length, String(domain)).toBeGreaterThanOrEqual(1);
    for (const tick of t.ticks) {
      expect(ok(t.map(tick.at)), String(domain)).toBe(true);
      expect(tick.label, String(domain)).not.toMatch(/NaN|Infinity/);
    }
    for (const v of domain) expect(ok(t.map(v)), `${domain} map(${v})`).toBe(true);
  }
  expect(formatTime(Number.MAX_VALUE)).not.toMatch(/NaN|Infinity/);
});
