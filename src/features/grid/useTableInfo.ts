import { useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import type { AppError, ObjectRef, TableInfo } from "../../lib/types";
import { useTableRevision } from "../../stores/pendingChanges";

/**
 * The table's metadata (cached by the backend), which decides what the grid may edit. Read
 * again from the database when the table's structure may have changed (`useTableRevision`: a
 * structure commit applied, partly applied or of unknown outcome, in any tab or pane); the
 * metadata shown stays until the new one arrives.
 */
export function useTableInfo(workspaceId: string, object: ObjectRef) {
  const [state, setState] = useState<{ info: TableInfo | null; error: AppError | null }>({
    info: null,
    error: null,
  });
  const revision = useTableRevision(workspaceId, object);
  /** The table and revision of the last load: the same table at another revision is a re-read. */
  const loaded = useRef<{ key: string; revision: number } | null>(null);
  useEffect(() => {
    let live = true;
    const key = JSON.stringify([workspaceId, object.schema, object.name]);
    const reread = loaded.current?.key === key && loaded.current.revision !== revision;
    loaded.current = { key, revision };
    if (!reread) setState({ info: null, error: null });
    ipc.tableInfo(workspaceId, object, reread).then(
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
