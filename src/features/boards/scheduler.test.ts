import { expect, test } from "vitest";
import { REFRESH_CHOICES } from "./limits";
import { BACKOFF_MAX_MS, MIN_INTERVAL_MS, RESUME_STAGGER_MS, Scheduler, backoffMs, refreshIntervalMs } from "./scheduler";

const SEC = 1000;

/** Runs the job `next` gives at `start` and ends it at `end`. */
function run(s: Scheduler, start: number, end: number, result: "ok" | "retry" | "stop" = "ok"): string | null {
  const id = s.next(start);
  if (id === null) return null;
  s.started(id);
  s.finished(id, result, end);
  return id;
}

test("never_two_in_flight", () => {
  const s = new Scheduler();
  s.setJobs(
    [
      { id: "a", intervalMs: SEC },
      { id: "b", intervalMs: SEC },
    ],
    0,
  );
  expect(s.next(0)).toBe("a");
  s.started("a");
  // Whatever is due, asked for or added: nothing else while one is in flight.
  expect(s.next(0)).toBeNull();
  expect(s.next(3600 * SEC)).toBeNull();
  expect(s.msUntilNext(3600 * SEC)).toBeNull();
  s.requestNow();
  s.setJobs(
    [
      { id: "a", intervalMs: SEC },
      { id: "b", intervalMs: SEC },
      { id: "c", intervalMs: SEC },
    ],
    10,
  );
  expect(s.next(10)).toBeNull();
  // Starting another one is ignored too.
  s.started("b");
  expect(s.running()).toBe("a");
  s.finished("a", "ok", 500);
  expect(s.next(500)).toBe("b");
});

test("a job removed or replaced while in flight keeps the slot until its run ends", () => {
  const s = new Scheduler();
  s.setJobs([{ id: "a", intervalMs: SEC, key: "select 1" }], 0);
  s.started(s.next(0)!);
  s.setJobs([{ id: "b", intervalMs: SEC }], 100);
  expect(s.next(100)).toBeNull();
  s.finished("a", "ok", 200);
  expect(s.next(200)).toBe("b");
  s.started("b");
  // The same id with another query: the run in flight is the old query's.
  s.setJobs([{ id: "b", intervalMs: SEC, key: "select 2" }], 300);
  expect(s.next(300)).toBeNull();
  s.finished("b", "stop", 400);
  // Its result does not count for the new query, which is due at once.
  expect(s.next(400)).toBe("b");
});

test("fixed_delay_after_finish_no_catch_up", () => {
  const s = new Scheduler();
  s.setJobs([{ id: "slow", intervalMs: SEC }], 0);
  const starts: number[] = [];
  let now = 0;
  // A 10 s query on a 1 s rate, polled every 100 ms for 60 s.
  let endsAt: number | null = null;
  for (; now <= 60 * SEC; now += 100) {
    if (endsAt !== null && now >= endsAt) {
      s.finished("slow", "ok", now);
      endsAt = null;
    }
    const id = s.next(now);
    if (id !== null) {
      s.started(id);
      starts.push(now);
      endsAt = now + 10 * SEC;
    }
  }
  // One round every 11 s (10 s of query + 1 s of rest), never a burst.
  expect(starts).toEqual([0, 11, 22, 33, 44, 55].map((t) => t * SEC));
});

test("most_overdue_first", () => {
  const s = new Scheduler();
  s.setJobs(
    [
      { id: "a", intervalMs: 10 * SEC },
      { id: "b", intervalMs: 2 * SEC },
      { id: "c", intervalMs: 5 * SEC },
    ],
    0,
  );
  // All due at 0: the order they came in.
  expect(run(s, 0, 0)).toBe("a");
  expect(run(s, 0, 0)).toBe("b");
  expect(run(s, 0, 0)).toBe("c");
  expect(s.next(0)).toBeNull();
  expect(s.msUntilNext(0)).toBe(2 * SEC);
  // At 20 s all are late: b since 2 s, c since 5 s, a since 10 s.
  expect(run(s, 20 * SEC, 20 * SEC)).toBe("b");
  expect(run(s, 20 * SEC, 20 * SEC)).toBe("c");
  expect(run(s, 20 * SEC, 20 * SEC)).toBe("a");
  expect(s.next(20 * SEC)).toBeNull();
});

test("manual_refresh_runs_once_even_when_clicked_twice", () => {
  const s = new Scheduler();
  s.setJobs(
    [
      { id: "a", intervalMs: 60 * SEC },
      { id: "b", intervalMs: 60 * SEC },
    ],
    0,
  );
  run(s, 0, 0);
  run(s, 0, 0);
  expect(s.next(SEC)).toBeNull();
  s.requestNow("b");
  s.requestNow("b");
  s.requestNow("b");
  expect(s.msUntilNext(SEC)).toBe(0);
  expect(run(s, SEC, SEC)).toBe("b");
  expect(s.next(SEC)).toBeNull();
  // "Refresh All" twice: each job once, in order; then back to the rate.
  s.requestNow();
  s.requestNow();
  expect(run(s, 2 * SEC, 2 * SEC)).toBe("a");
  expect(run(s, 2 * SEC, 2 * SEC)).toBe("b");
  expect(s.next(2 * SEC)).toBeNull();
  expect(s.msUntilNext(2 * SEC)).toBe(60 * SEC);
});

test("a refresh asked while that job is in flight adds no second run", () => {
  const s = new Scheduler();
  s.setJobs([{ id: "a", intervalMs: 60 * SEC }], 0);
  s.started(s.next(0)!);
  s.requestNow("a");
  s.requestNow();
  s.finished("a", "ok", SEC);
  expect(s.next(SEC)).toBeNull();
  expect(s.msUntilNext(SEC)).toBe(60 * SEC);
});

test("backoff_grows_and_resets", () => {
  expect([1, 2, 3, 4, 5, 6, 7, 8, 50, 5000].map(backoffMs)).toEqual(
    [5, 10, 20, 40, 80, 160, 300, 300, 300, 300].map((t) => t * SEC),
  );
  expect(backoffMs(0)).toBe(5 * SEC);
  expect(BACKOFF_MAX_MS).toBe(300 * SEC);

  const s = new Scheduler();
  s.setJobs([{ id: "a", intervalMs: SEC }], 0);
  let now = 0;
  const waits: number[] = [];
  for (let i = 0; i < 9; i++) {
    run(s, now, now, "retry");
    const wait = s.msUntilNext(now)!;
    waits.push(wait);
    // Not a millisecond sooner.
    expect(s.next(now + wait - 1)).toBeNull();
    now += wait;
  }
  expect(waits).toEqual([5, 10, 20, 40, 80, 160, 300, 300, 300].map((t) => t * SEC));
  expect(s.failures("a")).toBe(9);
  // A success puts the rate back, and the next failure starts at 5 s again.
  run(s, now, now, "ok");
  expect(s.failures("a")).toBe(0);
  expect(s.msUntilNext(now)).toBe(SEC);
  now += SEC;
  run(s, now, now, "retry");
  expect(s.msUntilNext(now)).toBe(5 * SEC);
});

test("a failed job never retries sooner than its own rate", () => {
  const s = new Scheduler();
  s.setJobs([{ id: "a", intervalMs: 30 * SEC }], 0);
  run(s, 0, 0, "retry");
  expect(s.msUntilNext(0)).toBe(30 * SEC);
  run(s, 30 * SEC, 30 * SEC, "retry");
  expect(s.msUntilNext(30 * SEC)).toBe(30 * SEC);
  // From the fourth failure on the backoff (40 s) is the longer one.
  run(s, 60 * SEC, 60 * SEC, "retry");
  run(s, 90 * SEC, 90 * SEC, "retry");
  expect(s.msUntilNext(90 * SEC)).toBe(40 * SEC);
});

test("stop_outcome_never_reschedules", () => {
  const s = new Scheduler();
  s.setJobs(
    [
      { id: "bad", intervalMs: SEC, key: "delete from t" },
      { id: "good", intervalMs: SEC, key: "select 1" },
    ],
    0,
  );
  run(s, 0, 0, "stop");
  run(s, 0, 0, "ok");
  // The other job keeps its rate; the stopped one never comes back.
  for (let now = SEC; now <= 600 * SEC; now += SEC) expect(run(s, now, now)).toBe("good");
  // The same list again changes nothing, nor does another interval.
  s.setJobs(
    [
      { id: "bad", intervalMs: 2 * SEC, key: "delete from t" },
      { id: "good", intervalMs: SEC, key: "select 1" },
    ],
    601 * SEC,
  );
  expect(run(s, 601 * SEC, 601 * SEC)).toBe("good");
  expect(s.next(601 * SEC)).toBeNull();
  // Another query does.
  s.setJobs(
    [
      { id: "bad", intervalMs: SEC, key: "select 2" },
      { id: "good", intervalMs: SEC, key: "select 1" },
    ],
    601 * SEC,
  );
  expect(run(s, 601 * SEC, 601 * SEC, "stop")).toBe("bad");
  expect(s.next(601 * SEC)).toBeNull();
  // And so does asking for it.
  s.requestNow("bad");
  expect(run(s, 601 * SEC, 601 * SEC, "ok")).toBe("bad");
  expect(s.msUntilNext(601 * SEC)).toBe(SEC);
});

test("off_widgets_run_once_then_only_on_demand", () => {
  const s = new Scheduler();
  s.setJobs([{ id: "off", intervalMs: null }], 0);
  expect(run(s, 0, 100)).toBe("off");
  expect(s.msUntilNext(100)).toBeNull();
  expect(s.next(24 * 3600 * SEC)).toBeNull();
  s.requestNow("off");
  expect(run(s, 200, 300)).toBe("off");
  expect(s.next(24 * 3600 * SEC)).toBeNull();
  // A failed Off job is not retried on its own either.
  s.requestNow("off");
  expect(run(s, 400, 500, "retry")).toBe("off");
  expect(s.msUntilNext(500)).toBeNull();
  expect(s.next(24 * 3600 * SEC)).toBeNull();
});

test("pause_and_resume_run_overdue_once", () => {
  const s = new Scheduler();
  s.setJobs(
    [
      { id: "a", intervalMs: SEC },
      { id: "b", intervalMs: 5 * SEC },
      { id: "off", intervalMs: null },
    ],
    0,
  );
  run(s, 0, 0);
  run(s, 0, 0);
  run(s, 0, 0);
  s.pause();
  expect(s.next(3600 * SEC)).toBeNull();
  expect(s.msUntilNext(3600 * SEC)).toBeNull();
  s.requestNow("a");
  expect(s.next(3600 * SEC)).toBeNull();
  // An hour later: each late job once (the asked one first), not 3600 rounds.
  const t = 3600 * SEC;
  s.resume(t);
  expect(run(s, t, t)).toBe("a");
  expect(run(s, t, t)).toBe("b");
  expect(s.next(t)).toBeNull();
  expect(s.msUntilNext(t)).toBe(SEC);
});

test("a changed interval is counted from the end of the last run", () => {
  const s = new Scheduler();
  s.setJobs([{ id: "a", intervalMs: 60 * SEC }], 0);
  run(s, 0, 10 * SEC);
  expect(s.msUntilNext(10 * SEC)).toBe(60 * SEC);
  s.setJobs([{ id: "a", intervalMs: 30 * SEC }], 20 * SEC);
  expect(s.msUntilNext(20 * SEC)).toBe(20 * SEC);
  // To Off: no longer scheduled. Back to a rate: late since the last run, so due.
  s.setJobs([{ id: "a", intervalMs: null }], 20 * SEC);
  expect(s.msUntilNext(20 * SEC)).toBeNull();
  s.setJobs([{ id: "a", intervalMs: 5 * SEC }], 20 * SEC);
  expect(s.next(20 * SEC)).toBe("a");
});

test("an abandoned run frees the slot and leaves the job as due as before", () => {
  const s = new Scheduler();
  s.setJobs([{ id: "a", intervalMs: SEC }], 0);
  s.started(s.next(0)!);
  s.abandon("a");
  expect(s.running()).toBeNull();
  expect(s.failures("a")).toBe(0);
  expect(s.next(0)).toBe("a");
});

test("a job never runs faster than the fastest rate offered", () => {
  expect(MIN_INTERVAL_MS).toBe(Math.min(...REFRESH_CHOICES) * SEC);
  const s = new Scheduler();
  s.setJobs(
    [
      { id: "fast", intervalMs: 1 },
      { id: "zero", intervalMs: 0 },
      { id: "negative", intervalMs: -5 },
      { id: "nan", intervalMs: Number.NaN },
      { id: "infinite", intervalMs: Number.POSITIVE_INFINITY },
    ],
    0,
  );
  for (let i = 0; i < 5; i++) run(s, 0, 0);
  // 1 ms becomes the minimum; what is not a positive number is Off.
  expect(s.msUntilNext(0)).toBe(MIN_INTERVAL_MS);
  expect(run(s, MIN_INTERVAL_MS, MIN_INTERVAL_MS)).toBe("fast");
  expect(s.next(MIN_INTERVAL_MS)).toBeNull();
});

test("an untrusted refreshSecs becomes an offered rate, never a faster one", () => {
  for (const c of REFRESH_CHOICES) expect(refreshIntervalMs(c)).toBe(c * SEC);
  expect(refreshIntervalMs(null)).toBeNull();
  expect(refreshIntervalMs(undefined)).toBeNull();
  expect(refreshIntervalMs("5")).toBeNull();
  expect(refreshIntervalMs(0)).toBeNull();
  expect(refreshIntervalMs(-1)).toBeNull();
  expect(refreshIntervalMs(Number.NaN)).toBeNull();
  expect(refreshIntervalMs(Number.POSITIVE_INFINITY)).toBeNull();
  // Between two rates: the slower one. Under the fastest: the fastest. Over the slowest: the slowest.
  expect(refreshIntervalMs(0.001)).toBe(1 * SEC);
  expect(refreshIntervalMs(3)).toBe(5 * SEC);
  expect(refreshIntervalMs(61)).toBe(300 * SEC);
  expect(refreshIntervalMs(1e12)).toBe(1800 * SEC);
});

test("the end of a pause is not a burst: late jobs that already ran start one after the other, the most overdue first", () => {
  const s = new Scheduler();
  s.setJobs(
    [
      { id: "a", intervalMs: 5 * SEC },
      { id: "b", intervalMs: SEC },
      { id: "c", intervalMs: 2 * SEC },
      { id: "off", intervalMs: null },
    ],
    0,
  );
  // The first round is not delayed: there is nothing to show yet.
  for (let i = 0; i < 4; i++) expect(run(s, 0, 0)).not.toBeNull();
  expect(s.next(0)).toBeNull();

  s.pause();
  // A widget added during the pause never ran: it is not delayed either.
  s.setJobs(
    [
      { id: "a", intervalMs: 5 * SEC },
      { id: "b", intervalMs: SEC },
      { id: "c", intervalMs: 2 * SEC },
      { id: "off", intervalMs: null },
      { id: "new", intervalMs: SEC },
    ],
    10 * SEC,
  );
  const t = 3600 * SEC;
  s.resume(t);
  // Asked for again while running: no new spread, the jobs keep their turn.
  s.resume(t);
  expect(run(s, t, t)).toBe("new");
  // b was due first (1 s), then c (2 s), then a (5 s): one every RESUME_STAGGER_MS.
  expect(run(s, t, t)).toBe("b");
  expect(s.next(t)).toBeNull();
  expect(s.msUntilNext(t)).toBe(RESUME_STAGGER_MS);
  expect(s.next(t + RESUME_STAGGER_MS - 1)).toBeNull();
  expect(run(s, t + RESUME_STAGGER_MS, t + RESUME_STAGGER_MS)).toBe("c");
  expect(s.next(t + RESUME_STAGGER_MS)).toBeNull();
  expect(run(s, t + 2 * RESUME_STAGGER_MS, t + 2 * RESUME_STAGGER_MS)).toBe("a");
  // Each once; the Off job not at all; then the rates again.
  expect(s.next(t + 2 * RESUME_STAGGER_MS)).toBeNull();
  expect(s.msUntilNext(t + 2 * RESUME_STAGGER_MS)).toBe(SEC - 2 * RESUME_STAGGER_MS);
});

test("a refresh asked by hand during a pause is not delayed at its end", () => {
  const s = new Scheduler();
  s.setJobs(
    [
      { id: "a", intervalMs: SEC },
      { id: "b", intervalMs: SEC },
    ],
    0,
  );
  run(s, 0, 0);
  run(s, 0, 0);
  s.pause();
  s.requestNow("b");
  s.resume(60 * SEC);
  expect(run(s, 60 * SEC, 60 * SEC)).toBe("b");
  // a is the only late job left: it goes at once too.
  expect(run(s, 60 * SEC, 60 * SEC)).toBe("a");
});
