// Metrics boards: the shared numbers. `src/lib/board-limits.json` is their only source;
// `src-tauri/src/boards.rs` checks its constants against the same file.
import limits from "../../lib/board-limits.json";

/** The `version` of a board written by this app. */
export const BOARD_VERSION: number = limits.boardVersion;
/** Refresh rates offered, in seconds (`null` on a widget = Off). */
export const REFRESH_CHOICES: readonly number[] = limits.refreshChoices;
export const GRID_COLUMNS: number = limits.gridColumns;
export const MIN_W: number = limits.minW;
export const MIN_H: number = limits.minH;
export const MAX_H: number = limits.maxH;
/** Highest row a widget may start on. */
export const MAX_Y: number = limits.maxY;
export const MAX_WIDGETS: number = limits.maxWidgets;
/** A widget's SQL, in UTF-8 bytes. */
export const MAX_SQL_BYTES: number = limits.maxSqlBytes;
/** Board name and widget title, in characters. */
export const MAX_NAME_CHARS: number = limits.maxNameChars;
export const MAX_VALUE_COLUMNS: number = limits.maxValueColumns;
/** A label or value column name, in characters. */
export const MAX_COLUMN_CHARS: number = limits.maxColumnChars;
/** Rows a widget query returns at most (the backend cuts the rest). */
export const MAX_WIDGET_ROWS: number = limits.maxWidgetRows;
/** Bars a bar chart draws at most (interface only). */
export const MAX_BARS: number = limits.maxBars;
/** "Time of refresh" samples kept per widget (interface only). */
export const MAX_SAMPLES: number = limits.maxSamples;
/** Columns a "Time of refresh" sample keeps (interface only). */
export const MAX_SAMPLE_COLUMNS: number = limits.maxSampleColumns;
/** Server-side time limit of a widget query. */
export const WIDGET_TIMEOUT_SECS: number = limits.widgetTimeoutSecs;
