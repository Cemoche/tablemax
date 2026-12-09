import { useCallback, useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import { strings } from "../../lib/strings";
import type { CollectionInfo, DbStats } from "../../lib/types";
import { TOOLTIP_DELAY_MS } from "../chrome/TooltipLayer";
import { formatSize } from "../transfer/format";

const T = strings.collectionStructure.tip;
const nf = new Intl.NumberFormat("en-US");

/** How long statistics read for a tooltip are shown again without a new read. */
export const STATS_TIP_TTL_MS = 30_000;
/** Most tooltips remembered (the oldest go first). */
export const STATS_TIP_MAX_ENTRIES = 200;

const count = (n: number | null) => (n === null ? strings.collectionStructure.unknown : nf.format(n));
const size = (n: number | null) => (n === null ? strings.collectionStructure.unknown : formatSize(n));

/** The tooltip lines of a collection or view: its statistics, or why there are none. */
export function collectionTipText(info: CollectionInfo): string {
  if (info.kind === "view") return info.viewOn === null ? "" : T.view(info.viewOn);
  const s = info.stats;
  if (!s) {
    const why = info.unavailable.find((u) => u.part === "stats");
    if (why?.refused) return T.refused;
    return T.failed(why?.message ?? strings.collectionStructure.unknown);
  }
  const lines = [
    T.documents(count(s.count), size(s.size)),
    T.storage(size(s.avgObjSize), size(s.storageSize)),
    T.indexes(count(s.nindexes), size(s.totalIndexSize)),
  ];
  if (s.capped) lines.push(T.capped);
  return lines.join("\n");
}

/** The tooltip lines of a database: its statistics, or that the account may not read them. */
export function databaseTipText(stats: DbStats | null): string {
  if (!stats) return T.refused;
  return [
    T.collections(count(stats.collections), count(stats.indexes)),
    T.dataSize(size(stats.dataSize), size(stats.storageSize)),
  ].join("\n");
}

interface Cached {
  text: string;
  at: number;
}

/** Answers kept for a while, by key: shared by every sidebar (a key names its workspace). */
const cache = new Map<string, Cached>();

function remembered(key: string): string | null {
  const hit = cache.get(key);
  if (!hit) return null;
  if (Date.now() - hit.at > STATS_TIP_TTL_MS) {
    cache.delete(key);
    return null;
  }
  return hit.text;
}

function remember(key: string, text: string) {
  cache.delete(key);
  cache.set(key, { text, at: Date.now() });
  while (cache.size > STATS_TIP_MAX_ENTRIES) {
    const oldest = cache.keys().next().value;
    if (oldest === undefined) break;
    cache.delete(oldest);
  }
}

/** Forgets every remembered answer (tests). */
export function clearStatsTips() {
  cache.clear();
}

/** One read for a tooltip: what it is for, and how to stop it on the server. */
interface Read {
  key: string;
  cancel: () => void;
  done: boolean;
}

/**
 * Statistics for a tooltip, read only when the pointer rests on its row: `enter` when the
 * pointer comes in (once per entry, not per move), `leave` when it goes. The read starts
 * after the tooltip's own delay, so passing over rows reads nothing; one read at a time;
 * leaving stops it on the server (`cancel`) and drops its answer. An answer is kept
 * {@link STATS_TIP_TTL_MS} (the next hover shows it at once, without a read); an error is
 * shown, not kept. `text(key)`: what the tooltip of `key` says now, `null` before any read.
 */
export function useStatsTip() {
  const [shown, setShown] = useState<{ key: string; text: string } | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const current = useRef<string | null>(null);
  const reading = useRef<Read | null>(null);

  const stop = useCallback(() => {
    if (timer.current !== null) clearTimeout(timer.current);
    timer.current = null;
    const r = reading.current;
    reading.current = null;
    if (r && !r.done) r.cancel();
  }, []);

  const enter = useCallback(
    (key: string, read: () => Promise<string>, cancel: () => void) => {
      if (current.current === key) return;
      stop();
      current.current = key;
      const known = remembered(key);
      if (known !== null) {
        setShown({ key, text: known });
        return;
      }
      setShown({ key, text: T.loading });
      timer.current = setTimeout(() => {
        timer.current = null;
        const r: Read = { key, cancel, done: false };
        reading.current = r;
        read().then(
          (text) => {
            r.done = true;
            remember(key, text);
            if (current.current === key) setShown({ key, text });
          },
          (e: unknown) => {
            r.done = true;
            const err = toAppError(e);
            if (current.current !== key || err.kind === "cancelled") return;
            setShown({ key, text: T.failed(err.message) });
          },
        );
      }, TOOLTIP_DELAY_MS);
    },
    [stop],
  );

  const leave = useCallback(
    (key: string) => {
      if (current.current !== key) return;
      current.current = null;
      stop();
      setShown(null);
    },
    [stop],
  );

  useEffect(() => stop, [stop]);

  const text = useCallback(
    (key: string): string | null => (shown?.key === key ? shown.text : remembered(key)),
    [shown],
  );
  return { text, enter, leave };
}
