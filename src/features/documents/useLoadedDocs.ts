import { useCallback, useMemo, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import type { DocumentPage, ObjectRef } from "../../lib/types";
import { useSyncRef } from "../../lib/useSyncRef";

/** A document left out of the page (`ejson: null`) and asked for by the JSON or tree view. */
export type LoadedDoc = { s: "loading" } | { s: "ready"; text: string } | { s: "failed"; message: string };

/** One document of the page as the JSON and tree views read it. */
export interface DocEntry {
  /** `_id` in canonical Extended JSON ("" when the result has none). */
  id: string;
  /** BSON size in bytes. */
  size: number;
  /** Relaxed Extended JSON: the page's own, or the loaded one; null while not loaded. */
  text: string | null;
  /** A deferred document's load (undefined: not asked for). */
  load: LoadedDoc | undefined;
}

const NONE: Record<string, LoadedDoc> = {};

/**
 * The deferred documents of `page` the views loaded (`documentGet`, relaxed JSON), by `_id`.
 * Forgotten with the page: an answer for a page no longer shown is dropped.
 */
export function useLoadedDocs(workspaceId: string, object: ObjectRef, page: DocumentPage | null) {
  const [state, setState] = useState<{ page: DocumentPage | null; map: Record<string, LoadedDoc> }>({ page, map: {} });
  const map = state.page === page ? state.map : NONE;
  const pageRef = useRef(page);
  useSyncRef(pageRef, page);
  const load = useCallback(
    (id: string) => {
      if (id === "") return;
      const asked = pageRef.current;
      const put = (doc: LoadedDoc) =>
        setState((s) =>
          pageRef.current !== asked ? s : { page: asked, map: { ...(s.page === asked ? s.map : {}), [id]: doc } },
        );
      put({ s: "loading" });
      Promise.resolve(ipc.documentGet(workspaceId, object, id, "relaxedJson")).then(
        (text) => put({ s: "ready", text }),
        (e) => put({ s: "failed", message: toAppError(e).message }),
      );
    },
    [workspaceId, object],
  );
  const docs: DocEntry[] = useMemo(
    () =>
      page
        ? page.docs.map((d, i) => {
            const id = page.ids[i] ?? "";
            const l = id === "" ? undefined : map[id];
            return { id, size: d.size, text: d.ejson ?? (l?.s === "ready" ? l.text : null), load: l };
          })
        : [],
    [page, map],
  );
  return { docs, load };
}
