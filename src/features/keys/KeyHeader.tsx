import { Copy } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useEffectiveShortcut } from "../../lib/keymap";
import { ariaShortcut, formatShortcut } from "../../lib/platform";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { KeyInfo } from "../../lib/types";
import { usePaneFocused } from "../workspace/paneContext";
import { keyLabel } from "./keyLabel";
import { keyClipboardText } from "./keyName";
import { useSyncRef } from "../../lib/useSyncRef";

const h = strings.keyTab.header;


/**
 * The reload at the end of a TTL never comes sooner than this after the info it follows. A
 * key still there after such a reload (an application keeps renewing its TTL, or the server
 * reports it with no time left) doubles the wait each time, up to the maximum: the tab asks
 * 1, 2, 4… then 60 seconds apart at most, never in a loop. A Refresh starts over.
 */
export const EXPIRY_RELOAD_MIN_MS = 1000;
export const EXPIRY_RELOAD_MAX_MS = 60_000;

/** The wait before the next end-of-TTL reload, after `reloads` of them in a row found the key still there. */
export function expiryReloadFloor(reloads: number): number {
  return Math.min(EXPIRY_RELOAD_MAX_MS, EXPIRY_RELOAD_MIN_MS * 2 ** Math.min(Math.max(0, reloads), 16));
}

export type Ttl = { t: "none" } | { t: "gone" } | { t: "ms"; ms: number };

/**
 * What a `ttlMs` means. The backend sends null for a key without expiry; the raw PTTL
 * answers are read too: -1 is no expiry, -2 a key that is gone. Anything else that is not
 * a time (another negative, NaN) counts as no expiry rather than as a countdown.
 */
export function ttlOf(ttlMs: number | null | undefined): Ttl {
  if (ttlMs === -2) return { t: "gone" };
  if (ttlMs === null || ttlMs === undefined || !Number.isFinite(ttlMs) || ttlMs < 0) return { t: "none" };
  return { t: "ms", ms: ttlMs };
}

/** "2d 03h 04m 05s" for a number of whole seconds. */
export function formatTtl(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  return h.duration(Math.floor(s / 86400), Math.floor((s % 86400) / 3600), Math.floor((s % 3600) / 60), s % 60);
}

/**
 * The seconds left of a TTL received at `loadedAt` (null without expiry), counted here
 * second by second from the clock, so a late timer never drifts. One timer at a time, gone
 * with the component. `onExpired` runs once when the time is up, and not before `floorMs`
 * after `loadedAt` (see EXPIRY_RELOAD_MIN_MS).
 */
function useTtlCountdown(
  ttlMs: number | null,
  loadedAt: number,
  floorMs: number,
  onExpired: () => void,
): number | null {
  const ttl = ttlOf(ttlMs);
  const deadline = ttl.t === "ms" ? loadedAt + ttl.ms : null;
  const [now, setNow] = useState(() => Date.now());
  const onExpiredRef = useRef(onExpired);
  useSyncRef(onExpiredRef, onExpired);
  useEffect(() => {
    if (deadline === null) return;
    const reloadAt = Math.max(deadline, loadedAt + Math.max(EXPIRY_RELOAD_MIN_MS, floorMs));
    let timer: ReturnType<typeof setTimeout> | undefined;
    const tick = () => {
      const t = Date.now();
      setNow(t);
      if (t >= reloadAt) {
        // The last tick: nothing is scheduled after it.
        onExpiredRef.current();
        return;
      }
      const left = deadline - t;
      // The next change of the seconds shown, or the reload when the time is already up.
      const wait = left > 0 ? left % 1000 || 1000 : reloadAt - t;
      timer = setTimeout(tick, Math.min(wait, reloadAt - t));
    };
    tick();
    return () => clearTimeout(timer);
  }, [deadline, loadedAt, floorMs]);
  return deadline === null ? null : Math.max(0, Math.ceil((deadline - now) / 1000));
}

const btn =
  "shrink-0 rounded-sm border border-border px-2 py-0.5 text-sm hover:bg-surface-2 outline-none focus-visible:focus-ring aria-disabled:opacity-40 aria-disabled:hover:bg-transparent";

interface Props {
  /** The tab's key, escaped: what is shown and copied (the server's echo is not used). */
  name: string;
  info: KeyInfo;
  /** When `info` arrived (`Date.now()`): the TTL counts down from there. */
  loadedAt: number;
  /** A reload is in flight: Refresh is off, with the reason. */
  refreshing: boolean;
  onRefresh: () => void;
  onDelete: () => void;
  /** The TTL ran out: the key is probably gone, the tab asks the server (its header only). */
  onExpired: () => void;
  /** The least wait before `onExpired` after `loadedAt` (`expiryReloadFloor`); default one second. */
  expiryFloorMs?: number;
}

/**
 * The header of a key tab: name (copy), type, live TTL, size, encoding, memory, Refresh
 * and Delete…. A region named "Key details"; every server text is a text node shown by its
 * label (`keyLabel`: invisible and reordering characters as bytes, a long one cut): a key
 * may be megabytes long. Copy takes the whole name (`keyClipboardText`).
 */
export function KeyHeader({
  name,
  info,
  loadedAt,
  refreshing,
  onRefresh,
  onDelete,
  onExpired,
  expiryFloorMs = EXPIRY_RELOAD_MIN_MS,
}: Props) {
  const seconds = useTtlCountdown(info.ttlMs, loadedAt, expiryFloorMs, onExpired);
  // tab.reload (the toolbar's) reloads the active tab of the focused pane: in the other pane
  // of a split the key is not this button's, so it is not shown there.
  const paneFocused = usePaneFocused();
  const reloadSpec = useEffectiveShortcut("tab.reload");
  const reloadShortcut = paneFocused ? reloadSpec : "";
  const [copy, setCopy] = useState<"idle" | "copied" | "escaped" | "failed">("idle");
  const copyName = async () => {
    // The name itself when its bytes are text; else its escaped form, and a line that says so
    // (as the key tree's Copy Key Name).
    const { text, exact } = keyClipboardText(name);
    try {
      await navigator.clipboard.writeText(text);
      setCopy(exact ? "copied" : "escaped");
    } catch {
      setCopy("failed");
    }
  };
  // The note belongs to the key it was copied from.
  useEffect(() => setCopy("idle"), [name]);

  const shown = keyLabel(name);
  const facts: { label: string; value: string }[] = [
    { label: h.type, value: keyLabel(info.kind) },
    { label: h.ttl, value: seconds === null ? h.noExpiry : seconds === 0 ? h.expired : formatTtl(seconds) },
  ];
  if (info.length !== null) {
    facts.push({ label: h.size, value: info.kind === "string" ? strings.keyTab.bytes(info.length) : h.elements(info.length) });
  }
  if (info.encoding !== null) facts.push({ label: h.encoding, value: keyLabel(info.encoding) });
  if (info.memoryBytes !== null) facts.push({ label: h.memory, value: strings.keyTab.bytes(info.memoryBytes) });

  return (
    <div role="region" aria-label={h.label} className="flex shrink-0 flex-col gap-1 border-b border-sep bg-content px-3 py-2">
      <div className="flex min-w-0 items-center gap-2">
        <h2 className="min-w-0 truncate font-mono font-semibold" {...tipIfCut(shown)}>
          {shown}
        </h2>
        <button
          type="button"
          aria-label={h.copyName}
          {...tip(h.copyName)}
          onClick={() => void copyName()}
          className="shrink-0 rounded-sm p-1 text-icon outline-none hover:bg-surface-2 focus-visible:focus-ring"
        >
          <Copy size={14} aria-hidden />
        </button>
        <span role="status" className="min-w-0 flex-1 truncate text-sm text-text-2">
          {copy === "copied"
            ? h.copied
            : copy === "escaped"
              ? strings.keySidebar.copiedEscaped
              : copy === "failed"
                ? h.copyFailed
                : ""}
        </span>
        <button
          type="button"
          // Where the tab puts the focus back when a reload replaced the control that had it.
          data-key-refresh=""
          {...tip(
            refreshing ? strings.keyTab.refreshing : strings.keyTab.refresh,
            reloadShortcut ? formatShortcut(reloadShortcut) : null,
          )}
          aria-keyshortcuts={reloadShortcut ? ariaShortcut(reloadShortcut) : undefined}
          {...softDisabled(refreshing, onRefresh)}
          className={btn}
        >
          {strings.keyTab.refresh}
        </button>
        <button type="button" {...tip(h.deleteHint)} onClick={onDelete} className={`${btn} text-danger-text`}>
          {h.delete}
        </button>
      </div>
      <dl className="flex flex-wrap gap-x-4 gap-y-0.5 text-sm">
        {facts.map((f) => (
          <div key={f.label} className="flex min-w-0 gap-1">
            <dt className="shrink-0 text-text-2">{f.label}</dt>
            <dd className="min-w-0 truncate font-mono">{f.value}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}
