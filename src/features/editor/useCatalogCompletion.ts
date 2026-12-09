import type { CompletionSource } from "@codemirror/autocomplete";
import { useEffect, useMemo } from "react";
import { useCatalog } from "../../stores/catalog";
import { type Workspace, sqlDialect } from "../../stores/workspaces";
import { buildCompletionSource } from "./completion";

/**
 * The SQL editor's completion for a workspace: the catalog of its current schema (loaded
 * once per schema by the store, on its connection and current database), the other schemas
 * already in the store offered as `schema.table`, and a schema typed as `schema.` loaded on
 * demand. One source for every editor of the workspace (the query tab, the widget editor).
 */
export function useCatalogCompletion(
  workspace: Pick<Workspace, "id" | "dialect" | "status" | "currentSchema" | "database" | "schemas">,
): CompletionSource {
  const { id: wsId, status, currentSchema: schema, database, schemas } = workspace;
  const dialect = sqlDialect(workspace);
  useEffect(() => {
    if (status === "connected") void useCatalog.getState().ensureCatalog(wsId, schema);
  }, [wsId, schema, status, database]);
  const wsCatalogs = useCatalog((s) => s.catalogs[wsId]);
  return useMemo(() => {
    const key = schema ?? "";
    const others = Object.entries(wsCatalogs ?? {})
      .filter(([k]) => k !== key)
      .map(([, e]) => e.catalog);
    return buildCompletionSource(wsCatalogs?.[key]?.catalog ?? null, dialect, {
      otherCatalogs: others,
      schemas,
      loadSchema: (s) =>
        status === "connected" ? useCatalog.getState().ensureCatalog(wsId, s) : Promise.resolve(null),
    });
  }, [wsCatalogs, schema, schemas, dialect, status, wsId]);
}
