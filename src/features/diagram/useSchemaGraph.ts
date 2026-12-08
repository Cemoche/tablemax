import { useCallback, useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AppError, SchemaGraph } from "../../lib/types";

const S = strings.diagram.tab;

/** The table cap of a graph (mirror of `MAX_GRAPH_TABLES` in `driver/graph.rs`). */
export const MAX_GRAPH_TABLES = 2000;
/**
 * What the tab keeps of a graph besides its tables. The backend caps the tables only, and the
 * names come from the database: a graph past these is refused whole, never cut (a cut graph
 * would draw relationships to columns it dropped). Column, key column and relationship
 * column names all count as names.
 */
export const MAX_GRAPH_NAMES = 200_000;
export const MAX_GRAPH_LINKS = 50_000;
/** Notes kept (one per table that could not be read, at most). */
export const MAX_GRAPH_NOTES = MAX_GRAPH_TABLES;
/** Characters kept of a backend message (an error, a note): it may quote a name of any length. */
export const MAX_MESSAGE_CHARS = 2000;

/** `message` cut to `MAX_MESSAGE_CHARS` characters, an ellipsis after a cut. */
export function boundedMessage(message: string): string {
  if (message.length <= MAX_MESSAGE_CHARS) return message;
  // By code point, from a slice that surely holds enough of them (a surrogate pair is two units).
  return Array.from(message.slice(0, MAX_MESSAGE_CHARS * 2)).slice(0, MAX_MESSAGE_CHARS).join("") + S.ellipsis;
}

const refused = (message: string): { error: AppError } => ({ error: { kind: "invalid", message } });

/**
 * The graph as the tab keeps it, or why it keeps none: more tables than the cap, or more
 * names or relationships than a diagram can hold. Counting stops at the first limit passed,
 * so a huge answer is never walked to its end.
 */
export function boundedGraph(graph: SchemaGraph): { graph: SchemaGraph } | { error: AppError } {
  if (graph.tables.length > MAX_GRAPH_TABLES) return refused(S.tooManyTables(graph.tables.length, MAX_GRAPH_TABLES));
  if (graph.links.length > MAX_GRAPH_LINKS) return refused(S.tooLarge);
  let names = 0;
  for (const t of graph.tables) {
    names += t.columns.length + t.primaryKey.length + t.uniqueKeys.length;
    if (names > MAX_GRAPH_NAMES) return refused(S.tooLarge);
    for (const key of t.uniqueKeys) {
      names += key.length;
      if (names > MAX_GRAPH_NAMES) return refused(S.tooLarge);
    }
  }
  for (const l of graph.links) {
    names += l.columns.length + l.refColumns.length;
    if (names > MAX_GRAPH_NAMES) return refused(S.tooLarge);
  }
  const cut = graph.notes.length > MAX_GRAPH_NOTES || graph.notes.some((n) => n.message.length > MAX_MESSAGE_CHARS);
  if (!cut) return { graph };
  const notes = graph.notes.slice(0, MAX_GRAPH_NOTES).map((n) => ({ ...n, message: boundedMessage(n.message) }));
  return { graph: { ...graph, notes } };
}

export interface SchemaGraphRead {
  /** The last graph read (kept while it is read again, and after a reread that failed). */
  graph: SchemaGraph | null;
  loading: boolean;
  /** Why the last read failed (its message cut to `MAX_MESSAGE_CHARS`). */
  error: AppError | null;
  /** The last read was cancelled. */
  cancelled: boolean;
  /** Stops the read in flight: `sql_cancel`, then its session closes. */
  cancel: () => void;
  /** Reads again; nothing while a read is in flight. */
  retry: () => void;
}

interface State {
  /** The workspace and schema the rest belongs to. */
  key: string;
  graph: SchemaGraph | null;
  loading: boolean;
  error: AppError | null;
  cancelled: boolean;
}

/** One read: its request id, and its session while this read is the one that must close it. */
interface Read {
  id: number;
  sessionId: string | null;
}

const quiet = () => {};

/** Closes a session whose read is over; a session already gone (a disconnect) is not an error. */
function closeSession(sessionId: string): void {
  void ipc.sqlSessionClose(sessionId)?.catch(quiet);
}

/** Gives up `read`: cancels what runs on its session, then closes it. A read still opening has none yet. */
function abandon(read: Read): void {
  const sessionId = read.sessionId;
  if (sessionId === null) return;
  // From here this path closes the session, once: the read's own end leaves it alone.
  read.sessionId = null;
  const close = () => closeSession(sessionId);
  const cancelling = ipc.sqlCancel(sessionId);
  if (cancelling) cancelling.then(close, close);
  else close();
}

/**
 * The ER graph of `schema`, read on a dedicated SQL session opened for the read and closed
 * after it, whatever happened (never the browse connection). One read at a time: `retry` and
 * a new `reloadKey` do nothing while one is in flight. `cancel`, another workspace or schema
 * and the unmount give the read up (`sql_cancel`, then the session closes; a session that
 * opens after that is closed at once), and its late answer is dropped by its request id.
 * The caller mounts it only for a connected workspace that draws diagrams.
 */
export function useSchemaGraph(workspaceId: string, schema: string, reloadKey: number): SchemaGraphRead {
  const key = `${workspaceId}\0${schema}`;
  const [state, setState] = useState<State>({ key, graph: null, loading: true, error: null, cancelled: false });
  /** The read in flight (null: none). */
  const running = useRef<Read | null>(null);
  const lastId = useRef(0);

  const start = useCallback(() => {
    if (running.current) return;
    const read: Read = { id: ++lastId.current, sessionId: null };
    running.current = read;
    setState((s) => ({ key, graph: s.key === key ? s.graph : null, loading: true, error: null, cancelled: false }));
    /** Ends the read with its outcome, unless it was given up meanwhile. */
    const settle = (patch: Pick<State, "error" | "cancelled"> & { graph?: SchemaGraph }) => {
      if (running.current?.id !== read.id) return;
      running.current = null;
      setState((s) => ({
        key,
        graph: patch.graph ?? (s.key === key ? s.graph : null),
        loading: false,
        error: patch.error,
        cancelled: patch.cancelled,
      }));
    };
    const fail = (e: unknown) => {
      const error = toAppError(e);
      // Cancelled from elsewhere (the backend, a closing workspace): not an error to show.
      if (error.kind === "cancelled") settle({ error: null, cancelled: true });
      else settle({ error: { ...error, message: boundedMessage(error.message) }, cancelled: false });
    };
    void (async () => {
      let sessionId: string;
      try {
        sessionId = await ipc.sqlSessionOpen(workspaceId);
      } catch (e) {
        fail(e);
        return;
      }
      if (running.current?.id !== read.id) {
        // Given up while it opened: nothing ran on it, it only has to close.
        closeSession(sessionId);
        return;
      }
      read.sessionId = sessionId;
      let answer: { graph: SchemaGraph } | { thrown: unknown };
      try {
        answer = { graph: await ipc.schemaGraph(sessionId, schema) };
      } catch (e) {
        answer = { thrown: e };
      }
      // A cancel took the session over (and closes it after its sql_cancel); else it closes here.
      if (read.sessionId !== null) {
        read.sessionId = null;
        closeSession(sessionId);
      }
      if ("thrown" in answer) {
        fail(answer.thrown);
        return;
      }
      const kept = boundedGraph(answer.graph);
      if ("error" in kept) settle({ error: kept.error, cancelled: false });
      else settle({ graph: kept.graph, error: null, cancelled: false });
    })();
  }, [workspaceId, schema, key]);

  const cancel = useCallback(() => {
    const read = running.current;
    if (!read) return;
    running.current = null;
    abandon(read);
    setState((s) => ({ ...s, loading: false, cancelled: true }));
  }, []);

  // The first read, and a new one for another workspace or schema; leaving gives the read up.
  useEffect(() => {
    start();
    return () => {
      const read = running.current;
      running.current = null;
      if (read) abandon(read);
    };
  }, [start]);

  // A reload request (the counter changed since the mount) reads again.
  const seenReload = useRef(reloadKey);
  useEffect(() => {
    if (seenReload.current === reloadKey) return;
    seenReload.current = reloadKey;
    start();
  }, [reloadKey, start]);

  // What is shown belongs to this workspace and schema: until the effect above starts their
  // read, another key's graph is not theirs.
  const shown: State = state.key === key ? state : { key, graph: null, loading: true, error: null, cancelled: false };
  return {
    graph: shown.graph,
    loading: shown.loading,
    error: shown.error,
    cancelled: shown.cancelled,
    cancel,
    retry: start,
  };
}
