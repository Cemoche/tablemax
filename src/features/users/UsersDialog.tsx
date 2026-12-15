import { type KeyboardEvent, useEffect, useId, useMemo, useRef, useState } from "react";
import { strings } from "../../lib/strings";
import { tipIfCut } from "../../lib/tooltip";
import type { AccountRef, AccountSummary } from "../../lib/types";
import { isTopModal, useModalFocus } from "../../lib/useModalFocus";
import type { Workspace } from "../../stores/workspaces";
import {
  DETAIL_TABS,
  type DetailTab,
  MAX_ACCOUNTS,
  MAX_ATTRIBUTES,
  MAX_SHOWN_ACCOUNTS,
  accountSaid,
  attributeRows,
  filterAccounts,
  kindLabel,
  limitationNote,
  limitationsOf,
  sameAccount,
  serverFlavor,
  shownHost,
  shownMessage,
  shownName,
  typeAheadIndex,
  typeAheadText,
  unknownLimitations,
} from "./accountRows";
import { PrivilegesPanel } from "./PrivilegesPanel";
import { RolesPanel } from "./RolesPanel";
import { useAccounts } from "./useAccounts";

const S = strings.users;

/** Keys typed in the list within this delay make one type-ahead text. */
const TYPE_AHEAD_MS = 700;

const focusRing = "outline-none focus-visible:focus-ring";
const focusRingInset = "outline-none focus-visible:focus-ring-inset";
const field = `h-7 rounded-md border border-pill-border bg-search px-2 text-text placeholder:text-text-2 ${focusRingInset}`;
const button = `h-7 shrink-0 rounded-md border border-pill-border bg-btn px-3 text-text hover:bg-seg-sel ${focusRing}`;
const smallButton = `h-6 shrink-0 rounded-md border border-pill-border bg-btn px-2 text-sm text-text hover:bg-seg-sel ${focusRing}`;
const check = `h-3.5 w-3.5 accent-accent-control ${focusRing}`;
const note = "text-sm text-text-2";
/** A tab: the selected one is bold and underlined (a shape, not a colour alone); the others --text-2 on --content. */
const tabBase = `-mb-px flex h-8 shrink-0 items-center border-b-2 px-3 ${focusRingInset}`;
const tabSelected = "border-current font-semibold text-text";
const tabIdle = "border-transparent text-text-2 hover:bg-row-b";
/** A mark that is words in a box, never a colour alone; it takes the colour of its row's text. */
const badge = "shrink-0 rounded-sm border border-current px-1 text-xs";

interface Props {
  /**
   * The workspace (a connection, whatever its panes show) whose server is read. Its dialect
   * and server version say which server family it is, for what the Privileges tab says its
   * reader leaves out.
   */
  workspace: Pick<Workspace, "id" | "name"> & Partial<Pick<Workspace, "dialect" | "serverVersion">>;
  onClose: () => void;
}

/**
 * Users and Privileges: the accounts and roles of the workspace's server on the left (a
 * filter, "Show system accounts", a listbox), the selected account on the right: its
 * identity, then three tabs, General (attributes), Privileges (`PrivilegesPanel`) and Roles
 * (`RolesPanel`). The tabs are a tab list (← / → / Home / End, choosing as they go); the tab
 * chosen and the Privileges filters stay while the dialog is open. Each tab shows the
 * detail's pending state or error (with Retry) and the limitations that concern it; one this
 * version does not know is said above the tabs. Read only: nothing here writes, and the only
 * fields are the filters.
 *
 * Everything shown is the server's data, drawn as text nodes of bounded length with
 * invisible and reordering characters written out (`accountRows`). An identity is drawn
 * from its two parts, name then host, as the backend gave them, and only those two strings
 * are ever copied or sent back.
 *
 * The list: ↑ / ↓ / Home / End move and select (the detail follows, the last selection
 * wins), typing goes to the next account that starts with the text, Enter or Space selects
 * the focused row. `MAX_SHOWN_ACCOUNTS` rows are drawn at a time, with a note; the filter,
 * the keys and type-ahead work on every filtered account and bring the row they reach into
 * the rows drawn.
 *
 * Modal: Tab stays inside, Escape and Close close it, the focus goes back to what had it.
 * Closing abandons the reads in flight (`useAccounts`).
 */
export function UsersDialog({ workspace, onClose }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  const titleId = useId();
  const nameId = useId();
  const tabsId = useId();
  const tabId = (t: DetailTab) => `${tabsId}-tab-${t}`;
  const panelId = `${tabsId}-panel`;
  const listRef = useRef<HTMLDivElement>(null);
  const filterRef = useRef<HTMLInputElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  const flavor = serverFlavor(workspace.dialect, workspace.serverVersion);
  /** The tab shown: kept while the dialog is open, whatever account is selected. */
  const [tab, setTab] = useState<DetailTab>("general");
  /** The Privileges tab's filters, kept the same way (one filter followed across accounts). */
  const [privilegeScope, setPrivilegeScope] = useState<string | null>(null);
  const [privilegeText, setPrivilegeText] = useState("");

  const { list, loading, error, selected, detail, detailLoading, detailError, select, reload, retryDetail } =
    useAccounts(workspace.id);

  const [text, setText] = useState("");
  const [showSystem, setShowSystem] = useState(false);
  /** What the last Copy did, said once next to the buttons. */
  const [copied, setCopied] = useState<"done" | "failed" | null>(null);
  const typed = useRef({ text: "", at: 0 });

  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  useEffect(() => {
    // On the document so Escape works wherever the focus is; only for the topmost dialog
    // (the shared rule of `useModalFocus`: the last one that trapped the focus).
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented || e.repeat || !isTopModal(ref.current)) return;
      e.preventDefault();
      onCloseRef.current();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  const accounts = list?.accounts;
  const matching = useMemo(() => filterAccounts(accounts ?? [], text, showSystem), [accounts, text, showSystem]);
  // The rows drawn: a window of `MAX_SHOWN_ACCOUNTS` over the filtered accounts. It starts at
  // the top of each new filtered list and moves when the keys or type-ahead go past it.
  const [drawn, setDrawn] = useState<{ start: number; of: AccountSummary[] }>({ start: 0, of: matching });
  const start = drawn.of === matching ? drawn.start : 0;
  const rows = useMemo(() => matching.slice(start, start + MAX_SHOWN_ACCOUNTS), [matching, start]);
  const selectedInRows = rows.findIndex((a) => sameAccount(a.account, selected));
  /** Indices are positions in `matching` (a row's `data-index`), whatever the window. */
  const selectedIndex = selectedInRows < 0 ? -1 : start + selectedInRows;
  const tabStop = selectedIndex >= 0 ? selectedIndex : start;
  const summary: AccountSummary | null =
    (selected && accounts?.find((a) => sameAccount(a.account, selected))) || null;

  // A Copy result belongs to the account it was about.
  const selectedName = selected?.name;
  const selectedHost = selected?.host;
  useEffect(() => setCopied(null), [selectedName, selectedHost]);

  const optionAt = (index: number) => listRef.current?.querySelector<HTMLElement>(`[data-index="${index}"]`) ?? null;
  /** The row that takes the focus once the window that holds it is drawn. */
  const focusNext = useRef<number | null>(null);
  useEffect(() => {
    const index = focusNext.current;
    if (index === null) return;
    focusNext.current = null;
    optionAt(index)?.focus();
  });

  /** The focus and the selection go to the account at `index` of the filtered list, drawn first if it is not. */
  const moveTo = (index: number) => {
    const account = matching[index];
    if (!account) return;
    select(account.account);
    const option = optionAt(index);
    if (option) {
      option.focus();
      return;
    }
    const last = Math.max(0, matching.length - MAX_SHOWN_ACCOUNTS);
    focusNext.current = index;
    setDrawn({ start: Math.min(last, Math.max(0, index - Math.floor(MAX_SHOWN_ACCOUNTS / 2))), of: matching });
  };

  /**
   * The account the Roles tab picked: once the filters that hid it are cleared and the list
   * is drawn again, its row is drawn, focused and scrolled to (the button pressed goes away
   * with the account it belonged to, so the focus goes to the row of the one picked).
   */
  const reveal = useRef<AccountRef | null>(null);
  useEffect(() => {
    const account = reveal.current;
    if (account === null) return;
    reveal.current = null;
    const index = matching.findIndex((a) => sameAccount(a.account, account));
    if (index < 0) return;
    const option = optionAt(index);
    if (option) {
      option.focus();
      option.scrollIntoView?.({ block: "nearest" });
      return;
    }
    focusNext.current = index;
    const last = Math.max(0, matching.length - MAX_SHOWN_ACCOUNTS);
    setDrawn({ start: Math.min(last, Math.max(0, index - Math.floor(MAX_SHOWN_ACCOUNTS / 2))), of: matching });
  });

  /** Selects an account of the list from the Roles tab, showing system accounts or clearing the filter if they hid it. */
  const pick = (account: AccountRef) => {
    const listed = accounts?.find((a) => sameAccount(a.account, account));
    if (!listed) return;
    const show = showSystem || listed.system;
    if (show !== showSystem) setShowSystem(true);
    if (filterAccounts([listed], text, show).length === 0) setText("");
    reveal.current = account;
    // Selecting it redraws the dialog, and the effect above brings its row into view.
    if (sameAccount(selected, account)) setDrawn((d) => ({ ...d }));
    select(account);
  };

  /** ← / → (Home / End) between the tabs, choosing as they go (the app's tab lists: `ResultsPanel`). */
  const onTabsKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const at = DETAIL_TABS.indexOf(tab);
    const to =
      e.key === "ArrowRight"
        ? (at + 1) % DETAIL_TABS.length
        : e.key === "ArrowLeft"
          ? (at - 1 + DETAIL_TABS.length) % DETAIL_TABS.length
          : e.key === "Home"
            ? 0
            : e.key === "End"
              ? DETAIL_TABS.length - 1
              : null;
    if (to === null) return;
    e.preventDefault();
    setTab(DETAIL_TABS[to]);
    document.getElementById(tabId(DETAIL_TABS[to]))?.focus();
  };

  /** The position of the row that has the focus, or -1. */
  const focusedIndex = () => {
    const el = document.activeElement as HTMLElement | null;
    const index = el && listRef.current?.contains(el) ? Number(el.dataset.index) : Number.NaN;
    return Number.isInteger(index) ? index : -1;
  };

  const onListKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.ctrlKey || e.altKey || e.metaKey || matching.length === 0) return;
    const current = focusedIndex();
    const count = matching.length;
    // The keys and the wrapping of the app's menus and lists (`moveMenuFocus`), by position:
    // the list may be longer than the rows drawn.
    const to =
      e.key === "ArrowDown"
        ? (current + 1) % count
        : e.key === "ArrowUp"
          ? current < 0
            ? count - 1
            : (current - 1 + count) % count
          : e.key === "Home"
            ? 0
            : e.key === "End"
              ? count - 1
              : null;
    if (to !== null) {
      e.preventDefault();
      typed.current.text = "";
      moveTo(to);
      return;
    }
    const now = Date.now();
    const before = now - typed.current.at <= TYPE_AHEAD_MS ? typed.current.text : "";
    // Enter or Space on a row that is not the selection (the list was entered with Tab while
    // the selected account is filtered out) selects it. A space inside a typed text is text.
    if (e.key === "Enter" || (e.key === " " && before === "")) {
      e.preventDefault();
      if (current >= 0) moveTo(current);
      return;
    }
    // Type-ahead: one printable character, looked for in every filtered account.
    if ([...e.key].length !== 1) return;
    e.preventDefault();
    typed.current = { text: before + e.key, at: now };
    const found = typeAheadIndex(
      matching.map((a) => typeAheadText(a.account)),
      current,
      typed.current.text,
    );
    if (found >= 0) moveTo(found);
  };

  /** Copies one part of the selected identity, exactly as the backend gave it: a string, nothing else. */
  const copy = (part: string) => {
    setCopied(null);
    // Inside then(): a missing clipboard API rejects too.
    void Promise.resolve()
      .then(() => navigator.clipboard.writeText(part))
      .then(
        () => setCopied("done"),
        () => setCopied("failed"),
      );
  };

  const total = accounts?.length ?? 0;
  const status = loading ? S.loading : list ? S.count(matching.length, total) : "";
  const emptyText = !list || matching.length > 0 ? null : total === 0 ? S.noAccounts : text.trim() === "" ? S.emptyHidden(total) : S.empty;

  const row = (a: AccountSummary, at: number) => {
    const index = start + at;
    const isSelected = index === selectedIndex;
    const host = shownHost(a.account);
    const kind = kindLabel(a.kind);
    const said = [
      shownName(a.account),
      host === null ? "" : S.hostPart(host),
      kind,
      a.locked ? S.locked : "",
      a.system ? S.system : "",
    ].filter(Boolean);
    return (
      <div
        key={index}
        role="option"
        aria-selected={isSelected}
        aria-label={S.rowLabel(said)}
        data-index={index}
        tabIndex={index === tabStop ? 0 : -1}
        onClick={() => select(a.account)}
        className={`mx-1 flex h-7 shrink-0 cursor-default items-center gap-2 rounded-md px-2 text-text ${focusRingInset} ${
          isSelected ? "bg-sel" : "hover:bg-row-b"
        }`}
      >
        <span className="min-w-0 flex-1 truncate" {...tipIfCut(accountSaid(a.account))}>
          <span className={a.account.name === "" ? "italic" : undefined}>{shownName(a.account)}</span>
          {host !== null && (
            <>
              {/* The two parts of the identity are two elements with a rule between them: where
                  the name ends is drawn, not left to an "@" that either part may contain. */}{" "}
              <span data-host-rule="" className="mx-1 inline-block h-3.5 border-l border-current align-middle" />{" "}
              <span>{S.atHost(host)}</span>
            </>
          )}
        </span>
        {a.locked && <span className={badge}>{S.locked}</span>}
        {a.system && <span className={badge}>{S.system}</span>}
        {/* The secondary text of a selected row is --text: --text-2 is under 4.5:1 on --sel. */}
        <span className={`shrink-0 text-xs ${isSelected ? "text-text" : "text-text-2"}`}>{kind}</span>
      </div>
    );
  };

  const shownKind = summary?.kind ?? detail?.kind;
  const identity = (account: AccountRef) => (
    <dl className="grid shrink-0 grid-cols-[max-content_minmax(0,1fr)_max-content] items-center gap-x-3 gap-y-1 border-b border-sep px-4 py-3">
      <dt className="text-text-2">{S.name}</dt>
      <dd className={`min-w-0 font-medium break-all ${account.name === "" ? "italic" : ""}`}>{shownName(account)}</dd>
      <dd>
        {account.name !== "" && (
          <button type="button" className={smallButton} onClick={() => copy(account.name)}>
            {S.copyName}
          </button>
        )}
      </dd>
      {account.host !== null && (
        <>
          <dt className="text-text-2">{S.host}</dt>
          <dd className="min-w-0 break-all">{shownHost(account)}</dd>
          <dd>
            {account.host !== "" && (
              <button type="button" className={smallButton} onClick={() => copy(account.host ?? "")}>
                {S.copyHost}
              </button>
            )}
          </dd>
        </>
      )}
      <dt className="text-text-2">{S.kindLabel}</dt>
      <dd className="col-span-2 flex min-w-0 flex-wrap items-center gap-2">
        <span>{shownKind === undefined ? S.none : kindLabel(shownKind)}</span>
        {summary?.locked && <span className={badge}>{S.locked}</span>}
        {summary?.system && <span className={badge}>{S.system}</span>}
        <span role="status" className={note}>
          {copied === "done" ? S.copied : copied === "failed" ? S.copyFailed : ""}
        </span>
      </dd>
    </dl>
  );

  const attributes = detail ? attributeRows(detail.attributes) : [];
  // Each limitation is said in the tab it empties or makes incomplete (`limitationsOf`); one
  // this version does not know is said above the tabs, by its key, whatever the tab.
  // `ownAccountOnly` empties the attributes (the account catalog is closed): said when it did.
  const attributesHidden =
    detail !== null && detail.attributes.length === 0 && limitationsOf("general", detail.limitations).length > 0;
  const generalNotes = detail
    ? [
        ...(attributesHidden ? [S.attributesHidden] : []),
        ...(detail.attributesCut ? [S.attributesCut(MAX_ATTRIBUTES)] : []),
      ]
    : [];
  const unknownNotes = detail ? unknownLimitations(detail.limitations).map(limitationNote) : [];

  /** The detail's pending state or error, in whichever tab is shown (one read feeds the three). */
  const detailState = (
    <>
      {detailLoading && <p className={note}>{S.detailLoading}</p>}
      {detailError && (
        <div className="flex flex-col items-start gap-2">
          <p role="alert" className="break-words text-danger-text">
            {detailError.kind === "notFound" ? S.detailNotFound : S.detailFailed(shownMessage(detailError.message))}
          </p>
          <button
            type="button"
            className={button}
            onClick={() => {
              // The button goes away with the error: the focus stays in the tab, not on <body>.
              panelRef.current?.focus();
              retryDetail();
            }}
          >
            {S.retry}
          </button>
        </div>
      )}
    </>
  );

  const general = detail && (
    <>
      {generalNotes.length > 0 && (
        <ul className={`flex flex-col gap-1 ${note}`}>
          {generalNotes.map((line, i) => (
            <li key={i}>{line}</li>
          ))}
        </ul>
      )}
      {attributes.length === 0 ? (
        <p className={note}>{attributesHidden || unknownNotes.length > 0 ? S.noAttributesRead : S.noAttributes}</p>
      ) : (
        <dl aria-labelledby={tabId("general")} className="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-1">
          {attributes.map((a, i) => (
            <div key={i} className="contents">
              <dt className="max-w-64 break-words text-text-2">{a.label}</dt>
              <dd className="min-w-0 break-words">{a.value}</dd>
            </div>
          ))}
        </dl>
      )}
    </>
  );

  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={nameId}
        className="flex h-[80vh] w-[60rem] max-w-[95vw] flex-col overflow-hidden rounded-xl border border-pill-border bg-content text-text shadow-lg"
      >
        <div className="flex h-12 shrink-0 items-center gap-3 border-b border-sep bg-win px-4">
          <h2 id={titleId} className="shrink-0 font-semibold">
            {S.title}
          </h2>
          <span id={nameId} className="min-w-0 flex-1 truncate text-text-2" {...tipIfCut(workspace.name)}>
            {workspace.name}
          </span>
          <button type="button" className={button} onClick={onClose}>
            {S.close}
          </button>
        </div>

        <div className="flex min-h-0 flex-1">
          <section aria-label={S.accounts} className="flex w-80 shrink-0 flex-col border-r border-sep">
            <div className="flex shrink-0 flex-col gap-2 border-b border-sep px-3 py-2">
              <input
                ref={filterRef}
                type="text"
                autoFocus
                spellCheck={false}
                autoComplete="off"
                aria-label={S.filter}
                placeholder={S.filter}
                value={text}
                onChange={(e) => setText(e.target.value)}
                className={field}
              />
              <label className="flex items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={showSystem}
                  onChange={(e) => setShowSystem(e.target.checked)}
                  className={check}
                />
                {S.showSystem}
              </label>
            </div>

            {error && (
              <div className="flex shrink-0 flex-col items-start gap-2 border-b border-sep px-3 py-2">
                <p role="alert" className="break-words text-danger-text">
                  {S.loadFailed(shownMessage(error.message))}
                </p>
                <button
                  type="button"
                  className={button}
                  onClick={() => {
                    // The button goes away with the error: the focus goes to the filter, not to <body>.
                    filterRef.current?.focus();
                    reload();
                  }}
                >
                  {S.retry}
                </button>
              </div>
            )}

            {list && list.limitations.length > 0 && (
              <ul className={`flex shrink-0 flex-col gap-1 border-b border-sep px-3 py-2 ${note}`}>
                {list.limitations.map((l, i) => (
                  <li key={i}>{limitationNote(l)}</li>
                ))}
              </ul>
            )}

            {emptyText && <p className={`shrink-0 px-3 py-2 ${note}`}>{emptyText}</p>}
            <div
              ref={listRef}
              role="listbox"
              aria-label={S.accounts}
              aria-busy={loading}
              onKeyDown={onListKey}
              className="flex min-h-0 flex-1 flex-col gap-0.5 overflow-auto py-1"
            >
              {rows.map(row)}
            </div>

            <div className="flex shrink-0 flex-col gap-1 border-t border-sep px-3 py-2">
              <p role="status" className="min-h-5">
                {status}
              </p>
              {list?.cut && <p className={note}>{S.listCut(MAX_ACCOUNTS)}</p>}
              {matching.length > rows.length && (
                <p className={note}>{S.capped(start + 1, start + rows.length, matching.length)}</p>
              )}
            </div>
          </section>

          <section aria-label={S.detail} className="flex min-w-0 flex-1 flex-col overflow-hidden">
            {selected === null ? (
              <p className={`px-4 py-3 ${note}`}>{list && !loading ? S.noSelection : ""}</p>
            ) : (
              <>
                {identity(selected)}
                {unknownNotes.length > 0 && (
                  <ul className={`flex shrink-0 flex-col gap-1 border-b border-sep px-4 py-2 ${note}`}>
                    {unknownNotes.map((line, i) => (
                      <li key={i}>{line}</li>
                    ))}
                  </ul>
                )}
                <div
                  role="tablist"
                  aria-label={S.tabsLabel}
                  onKeyDown={onTabsKey}
                  className="flex shrink-0 items-end gap-1 border-b border-sep px-3"
                >
                  {DETAIL_TABS.map((t) => (
                    <button
                      key={t}
                      type="button"
                      role="tab"
                      id={tabId(t)}
                      aria-selected={t === tab}
                      aria-controls={panelId}
                      tabIndex={t === tab ? 0 : -1}
                      onClick={() => setTab(t)}
                      className={`${tabBase} ${t === tab ? tabSelected : tabIdle}`}
                    >
                      {S.tabs[t]}
                    </button>
                  ))}
                </div>
                <div
                  ref={panelRef}
                  role="tabpanel"
                  id={panelId}
                  aria-labelledby={tabId(tab)}
                  aria-busy={detailLoading}
                  tabIndex={0}
                  className={`flex min-h-0 flex-1 flex-col gap-2 overflow-auto px-4 py-3 ${focusRingInset}`}
                >
                  {detailState}
                  {tab === "general" && general}
                  {tab === "privileges" && detail && (
                    <PrivilegesPanel
                      detail={detail}
                      flavor={flavor}
                      scope={privilegeScope}
                      onScope={setPrivilegeScope}
                      text={privilegeText}
                      onText={setPrivilegeText}
                    />
                  )}
                  {tab === "roles" && detail && <RolesPanel detail={detail} accounts={accounts ?? []} onPick={pick} />}
                </div>
              </>
            )}
          </section>
        </div>

        <div className="shrink-0 border-t border-sep bg-win px-4 py-2">
          <p className={note}>{S.readOnly}</p>
        </div>
      </div>
    </div>
  );
}
