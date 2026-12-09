import { useCallback, useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import { strings } from "../../lib/strings";
import type { CollectionInfo, DbStats } from "../../lib/types";
import { TOOLTIP_DELAY_MS } from "../chrome/TooltipLayer";
import { formatSize } from "../transfer/format";
import { visibleName } from "./fieldNames";

const T = strings.collectionStructure.tip;
const nf = new Intl.NumberFormat("en-US");

/** How long statistics read for a tooltip are shown again without a new read. */
export const STATS_TIP_TTL_MS = 30_000;
/** Most tooltips remembered (the oldest go first). */
export const STATS_TIP_MAX_ENTRIES = 200;

const count = (n: number | null) => (n === null ? strings.collectionStructure.unknown : nf.format(n));
const size = (n: number | null) => (n === null ? strings.collectionStructure.unknown : formatSize(n));

/** What a tooltip read gives: its lines, and whether they may be kept (see `useStatsTip`). */
export interface TipAnswer {
  text: string;
  keep: boolean;
}

/**
 * The tooltip of a collection or view: its statistics, or why there are none. Kept only
 * when nothing is missing but by refusal (a refusal is the account's, it stays; a failure,
 * a deadline, may not).
 */
export function collectionTip(info: CollectionInfo): TipAnswer {
  return { text: collectionTipText(info), keep: info.unavailable.every((u) => u.refused) };
}

/** The tooltip lines of a collection or view: its statistics, or why there are none. */
export function collectionTipText(info: CollectionInfo): string {
  if (info.kind === "view") return info.viewOn === null ? "" : T.view(visibleName(info.viewOn));
  const s = info.stats;
  if (!s) {
    const why = info.unavailable.find((u) => u.part === "stats");
    if (why?.refused) return T.refused;
    return T.failed(visibleName(why?.message ?? strings.collectionStructure.unknown));
  }
  const lines = [
    T.documents(count(s.count), size(s.size)),
    T.storage(size(s.avgObjSize), size(s.storageSize)),
    T.indexes(count(s.nindexes), size(s.totalIndexSize)),
  ];
  if (s.capped) lines.push(T.capped);
  return lines.join("\n");
}

/** The tooltip of a database: its statistics, or that the account may not read them. */
export function databaseTip(stats: DbStats | null): TipAnswer {
  return { text: databaseTipText(stats), keep: true };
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

/** The lines of a tooltip with a name above its statistics; nothing more when they are empty. */
export function tipLabel(name: string, text: string | null): string {
  const shown = visibleName(name);
  if (text === null) return `${shown}\n${T.loading}`;
  return text === "" ? shown : `${shown}\n${text}`;
}

/**
 * Statistics for a tooltip, read only when the pointer rests on its row: `enter` when the
 * pointer comes in (once per entry, not per move), `leave` when it goes. The read starts
 * after the tooltip's own delay, so passing over rows reads nothing; one read at a time;
 * leaving stops it on the server (`cancel`) and drops its answer. A complete answer is kept
 * {@link STATS_TIP_TTL_MS} (the next hover shows it at once, without a read); an error, or
 * an answer that says a part failed, is shown, not kept. A read cancelled by something else
 * (the collection's tab: close, Stop, a new query) is asked again once, then the tooltip
 * shows no statistics. `text(key)`: what the tooltip of `key` says now, `null` before an
 * answer ("" for none).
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
    (key: string, read: () => Promise<TipAnswer>, cancel: () => void) => {
      if (current.current === key) return;
      stop();
      current.current = key;
      const known = remembered(key);
      if (known !== null) {
        setShown({ key, text: known });
        return;
      }
      setShown(null);
      const start = (retries: number) => {
        const r: Read = { key, cancel, done: false };
        reading.current = r;
        read().then(
          (answer) => {
            r.done = true;
            if (answer.keep) remember(key, answer.text);
            if (current.current === key) setShown({ key, text: answer.text });
          },
          (e: unknown) => {
            r.done = true;
            // Left meanwhile (this read was stopped on purpose), or another read since.
            if (current.current !== key || reading.current !== r) return;
            const err = toAppError(e);
            if (err.kind !== "cancelled") setShown({ key, text: T.failed(visibleName(err.message)) });
            else if (retries > 0) start(retries - 1);
            else setShown({ key, text: "" });
          },
        );
      };
      timer.current = setTimeout(() => {
        timer.current = null;
        start(1);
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
