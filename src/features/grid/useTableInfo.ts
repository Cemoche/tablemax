import { useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import type { AppError, ObjectRef, TableInfo } from "../../lib/types";
import { useTableRevision } from "../../stores/pendingChanges";

/**
 * The table's metadata (cached by the backend), which decides what the grid may edit. Read
 * from the database instead, never from that cache, once the table's structure may have
 * changed in this session (`useTableRevision`: a structure commit applied, partly applied or
 * of unknown outcome, in any tab or pane; a renamed table counts under its new name too).
 * On such a re-read of the table shown, the metadata on screen stays until the new arrives.
 */
export function useTableInfo(workspaceId: string, object: ObjectRef) {
  const [state, setState] = useState<{ info: TableInfo | null; error: AppError | null }>({
    info: null,
    error: null,
  });
  const revision = useTableRevision(workspaceId, object);
  /** The table and revision of the last load. */
  const loaded = useRef<{ key: string; revision: number } | null>(null);
  useEffect(() => {
    let live = true;
    const key = JSON.stringify([workspaceId, object.schema, object.name]);
    const same = loaded.current?.key === key;
    // A revision this hook has not read yet: from the database (0: nothing changed, the cache does).
    const fresh = revision !== (same ? loaded.current?.revision : 0);
    loaded.current = { key, revision };
    if (!same) setState({ info: null, error: null });
    ipc.tableInfo(workspaceId, object, fresh).then(
      (info) => live && setState({ info, error: null }),
      (e) => live && setState({ info: null, error: toAppError(e) }),
    );
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [workspaceId, object.schema, object.name, revision]);
  return state;
}
