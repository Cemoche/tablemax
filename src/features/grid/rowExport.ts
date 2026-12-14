/**
 * Whether the filter bar shows its **Export** button (export of the filtered rows). Off until
 * that export exists: a default build shows no action that does nothing (release audit of
 * v0.2.0-beta.1). The import-export plan turns it on, in the task that gives `FilterBar` its
 * `onExport` (docs/superpowers/plans/2026-12-08-tablemax-import-export-01.md, Task 9
 * "Export depuis l'onglet de table", after Task 8's export window): set it to `true` there,
 * with the test that pins it (`FilterBar.test.tsx`, `export_hidden_until_it_ships`).
 */
export const ROW_EXPORT_SHIPPED: boolean = false;
