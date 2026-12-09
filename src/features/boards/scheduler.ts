// The refresh scheduler of a metrics board (spec M6): pure, no timer and no clock of its
// own. The caller asks `next(now)`, runs that one job, and reports how it ended; `now` is
// always given, in milliseconds.
import { REFRESH_CHOICES } from "./limits";

/** One widget to refresh. */
export interface Job {
  id: string;
  /** Delay between the end of a run and the next one; null = Off (once, then on demand). */
  intervalMs: number | null;
  /**
   * What the job runs (the widget's query). A job that comes back with another key is a
   * new job: due at once, no failure count, no longer stopped.
   */
  key?: string;
}

/** How a run ended: `retry` = it failed and may work later, `stop` = it never will as it is. */
export type JobResult = "ok" | "retry" | "stop";

/** The shortest delay ever scheduled: the fastest refresh rate offered. */
export const MIN_INTERVAL_MS = Math.min(...REFRESH_CHOICES) * 1000;
/** First delay after a failure; doubled by each failure in a row. */
export const BACKOFF_BASE_MS = 5_000;
export const BACKOFF_MAX_MS = 300_000;
/**
 * At the end of a pause, the late jobs that already have a result start this far apart, one
 * after the other: coming back to a board of fifty widgets is not fifty queries in a row.
 */
export const RESUME_STAGGER_MS = 100;

/** The delay after the `failures`-th failure in a row: 5 s, 10 s, 20 s… 5 min at most. */
export function backoffMs(failures: number): number {
  const n = Math.max(1, Math.floor(failures));
  // 2^6 × 5 s already passes the cap: no need to compute huge powers.
  return n > 7 ? BACKOFF_MAX_MS : Math.min(BACKOFF_BASE_MS * 2 ** (n - 1), BACKOFF_MAX_MS);
}

/**
 * The delay of a saved `refreshSecs`, which is not trusted (a board is a row of `app.db`):
 * the offered rate at or above it, so a widget never runs faster than asked nor faster than
 * the fastest rate; the slowest rate above that; Off (null) for null and for anything that
 * is not a positive number.
 */
export function refreshIntervalMs(refreshSecs: unknown): number | null {
  if (typeof refreshSecs !== "number" || !Number.isFinite(refreshSecs) || refreshSecs <= 0) return null;
  const choices = [...REFRESH_CHOICES].sort((a, b) => a - b);
  const choice = choices.find((c) => c >= refreshSecs) ?? choices[choices.length - 1];
  return choice * 1000;
}

/** A job's interval as scheduled: Off unless a positive number, never under the minimum. */
function safeInterval(intervalMs: number | null): number | null {
  if (typeof intervalMs !== "number" || !Number.isFinite(intervalMs) || intervalMs <= 0) return null;
  return Math.max(intervalMs, MIN_INTERVAL_MS);
}

interface Entry {
  intervalMs: number | null;
  key: string | undefined;
  /** When the job may run next; null = not scheduled (Off after its run, stopped). */
  dueAt: number | null;
  /** When its last run ended; null = it never ran. */
  lastEnd: number | null;
  /** Failures in a row. */
  failures: number;
  stopped: boolean;
  /** Order of the pending `requestNow`, null = none. */
  requested: number | null;
  /** Order of arrival: breaks ties between jobs due at the same time. */
  order: number;
}

/**
 * Decides which widget of a board runs next. One job in flight at most, whatever is asked;
 * the next run of a job is counted from the END of its last one (a slow query spaces the
 * runs, it never stacks them, and a delay is never caught up by a burst); among the jobs
 * due, the most overdue goes first.
 */
export class Scheduler {
  private readonly jobs = new Map<string, Entry>();
  /** The job being run. It keeps the slot until `finished` or `abandon`, even once removed. */
  private inFlight: string | null = null;
  /** The in-flight run belongs to a job since removed or replaced: its result does not count. */
  private inFlightStale = false;
  private paused = false;
  private requests = 0;
  private arrivals = 0;

  /**
   * The jobs of the board now. A new job is due at once; a job left out is forgotten; a
   * changed interval is counted again from the end of the last run.
   */
  setJobs(jobs: readonly Job[], now: number): void {
    const seen = new Set<string>();
    for (const job of jobs) {
      if (seen.has(job.id)) continue; // a repeated id: the first one wins
      seen.add(job.id);
      const intervalMs = safeInterval(job.intervalMs);
      const entry = this.jobs.get(job.id);
      if (!entry || entry.key !== job.key) {
        if (entry && this.inFlight === job.id) this.inFlightStale = true;
        this.jobs.set(job.id, {
          intervalMs,
          key: job.key,
          dueAt: now,
          lastEnd: null,
          failures: 0,
          stopped: false,
          requested: null,
          order: entry ? entry.order : this.arrivals++,
        });
      } else if (entry.intervalMs !== intervalMs) {
        entry.intervalMs = intervalMs;
        // In flight: `finished` schedules it with the new interval. Never run: still due.
        if (this.inFlight !== job.id && entry.lastEnd !== null && !entry.stopped) {
          entry.dueAt = this.dueAfter(entry, entry.lastEnd);
        }
      }
    }
    for (const id of [...this.jobs.keys()]) {
      if (seen.has(id)) continue;
      this.jobs.delete(id);
      if (this.inFlight === id) this.inFlightStale = true;
    }
  }

  /** The job to run now, or null: paused, one already in flight, or nothing due. */
  next(now: number): string | null {
    if (this.paused || this.inFlight !== null) return null;
    let best: { id: string; entry: Entry } | null = null;
    for (const [id, entry] of this.jobs) {
      if (!this.isDue(entry, now)) continue;
      if (best === null || this.before(entry, best.entry)) best = { id, entry };
    }
    return best?.id ?? null;
  }

  /** The caller sent the job `next` gave: nothing else runs until it reports the end. */
  started(id: string): void {
    if (this.inFlight !== null || !this.jobs.has(id)) return;
    this.inFlight = id;
    this.inFlightStale = false;
    const entry = this.jobs.get(id);
    if (entry) entry.requested = null;
  }

  /** The run of `id` ended at `now`. */
  finished(id: string, result: JobResult, now: number): void {
    if (this.inFlight !== id) return;
    const stale = this.inFlightStale;
    this.inFlight = null;
    this.inFlightStale = false;
    const entry = this.jobs.get(id);
    // Removed, or replaced by another query meanwhile: the new job stays due as it is.
    if (!entry || stale) return;
    entry.lastEnd = now;
    if (result === "ok") {
      entry.failures = 0;
      entry.dueAt = this.dueAfter(entry, now);
    } else if (result === "retry") {
      entry.failures += 1;
      entry.dueAt = this.dueAfter(entry, now);
    } else {
      entry.stopped = true;
      entry.dueAt = null;
    }
  }

  /**
   * The run of `id` ended without a result that counts (the caller cancelled it or no
   * longer wants it): the slot is free and the job is as due as it was before the run.
   */
  abandon(id: string): void {
    if (this.inFlight !== id) return;
    this.inFlight = null;
    this.inFlightStale = false;
  }

  /**
   * Runs one job (or all) as soon as possible, once: asking again while the run waits adds
   * nothing, and a job already in flight is not run a second time. It also revives a
   * stopped job. Still nothing runs while paused or while another job is in flight.
   */
  requestNow(id?: string): void {
    for (const [jobId, entry] of this.jobs) {
      if (id !== undefined && jobId !== id) continue;
      if (this.inFlight === jobId && !this.inFlightStale) continue;
      entry.stopped = false;
      if (entry.requested === null) entry.requested = this.requests++;
    }
  }

  pause(): void {
    this.paused = true;
  }

  /**
   * Overdue jobs run once each after a pause, whatever its length, and not in a burst: those
   * that already ran are spread `RESUME_STAGGER_MS` apart, the most overdue first. A job
   * that never ran (nothing to show yet) and a job asked for by hand are not delayed.
   */
  resume(now: number): void {
    if (!this.paused) return;
    this.paused = false;
    const late = [...this.jobs]
      .filter(([id, e]) => id !== this.inFlight && e.requested === null && !e.stopped && e.lastEnd !== null)
      .map(([, e]) => e)
      .filter((e) => e.dueAt !== null && e.dueAt <= now)
      .sort((a, b) => (this.before(a, b) ? -1 : 1));
    late.forEach((entry, i) => {
      entry.dueAt = now + i * RESUME_STAGGER_MS;
    });
  }

  /** How long until `next` has something, or null: paused, in flight, or nothing scheduled. */
  msUntilNext(now: number): number | null {
    if (this.paused || this.inFlight !== null) return null;
    let soonest: number | null = null;
    for (const entry of this.jobs.values()) {
      const at = entry.requested !== null ? now : entry.stopped ? null : entry.dueAt;
      if (at !== null && (soonest === null || at < soonest)) soonest = at;
    }
    return soonest === null ? null : Math.max(0, soonest - now);
  }

  /** The job in flight, if any. */
  running(): string | null {
    return this.inFlight;
  }

  /** Failures in a row of a job (0 for an unknown one). */
  failures(id: string): number {
    return this.jobs.get(id)?.failures ?? 0;
  }

  private isDue(entry: Entry, now: number): boolean {
    if (entry.requested !== null) return true;
    return !entry.stopped && entry.dueAt !== null && entry.dueAt <= now;
  }

  /** Asked-for jobs first, in the order asked; then the most overdue; then the oldest. */
  private before(a: Entry, b: Entry): boolean {
    if (a.requested !== null || b.requested !== null) {
      if (a.requested === null) return false;
      if (b.requested === null) return true;
      return a.requested < b.requested;
    }
    const dueA = a.dueAt ?? Infinity;
    const dueB = b.dueAt ?? Infinity;
    return dueA !== dueB ? dueA < dueB : a.order < b.order;
  }

  /**
   * When a job runs again after a run that ended at `end`: one interval later, and after a
   * failure never sooner than the backoff. An Off job is not scheduled again, failed or not:
   * it runs on demand only.
   */
  private dueAfter(entry: Entry, end: number): number | null {
    if (entry.intervalMs === null) return null;
    const wait = entry.failures > 0 ? Math.max(entry.intervalMs, backoffMs(entry.failures)) : entry.intervalMs;
    return end + wait;
  }
}
