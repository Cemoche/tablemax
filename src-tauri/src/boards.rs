//! Metrics boards (spec `2026-12-08-tablemax-metrics-boards-design.md` §6): the wire
//! types of a board and its widgets, the shared limits, the validation of a whole board
//! and its storage in `app.db` (table `boards`, one JSON document per board).
//!
//! The numbers live in `src/lib/board-limits.json`, which `src/features/boards/limits.ts`
//! reads too; a test checks the constants below against it.
//!
//! A board belongs to one saved connection and goes with it (`ConnectionStore::delete`):
//! its queries may hold values, like the history (they are stored in clear, like SQL tab
//! text and saved queries). Every widget query must classify as one read statement in the
//! connection's dialect (`safety::classify`) before it is stored, when it is loaded (what
//! is on disk is not trusted) and each time it runs (`board_query`). Saves are optimistic:
//! a save based on an older `updated_at` gets [`BoardSaveOutcome::Changed`] and writes
//! nothing.

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::driver::{Dialect, readonly};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::history::now_ms;
use crate::safety::{self, StatementClass};
use crate::store::ConnectionStore;

/// The `version` of a board this app writes.
pub const BOARD_VERSION: u32 = 1;
/// Refresh rates a widget may use, in seconds (`None` = Off).
pub const REFRESH_CHOICES: [u32; 9] = [1, 2, 5, 10, 30, 60, 300, 900, 1800];
pub const GRID_COLUMNS: u32 = 12;
pub const MIN_W: u32 = 2;
pub const MIN_H: u32 = 2;
pub const MAX_H: u32 = 12;
/// Highest row a widget may start on.
pub const MAX_Y: u32 = 1000;
pub const MAX_WIDGETS: usize = 50;
/// A widget's SQL, in UTF-8 bytes.
pub const MAX_SQL_BYTES: usize = 65_536;
/// Board name and widget title, in characters.
pub const MAX_NAME_CHARS: usize = 120;
pub const MAX_VALUE_COLUMNS: usize = 6;
/// Rows a widget query returns at most; the rest is cut (`truncated`).
pub const MAX_WIDGET_ROWS: usize = 1000;
/// Server-side time limit of a widget query.
pub const WIDGET_TIMEOUT_SECS: u64 = 30;

pub const NO_SQL_BOARDS: &str = "boards need a SQL connection";
pub const NO_SQL_SERVER_BOARDS: &str = "boards are not available for SQL Server yet";
/// A SQL engine whose widget queries cannot run yet (`readonly::guard`): ClickHouse.
pub const NO_BOARDS_ON_ENGINE: &str = "boards are not supported on this connection yet";
pub const NOT_A_READ: &str = "a widget runs one read statement (SELECT, WITH, SHOW, EXPLAIN…)";
pub const BOARD_SESSION_ONLY: &str = "this session only runs widget queries";
pub const NOT_A_BOARD_SESSION: &str = "not a board session";
pub const WIDGET_TIMED_OUT: &str = "the query took longer than the widget time limit";

/// A board as stored (JSON in `app.db`) and sent to the interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Board {
    /// Empty for a board not saved yet.
    pub id: String,
    pub connection_id: String,
    pub name: String,
    pub version: u32,
    pub locked: bool,
    pub widgets: Vec<Widget>,
    /// Milliseconds since the Unix epoch, set by the backend when it saves.
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Widget {
    pub id: String,
    pub title: String,
    pub kind: WidgetKind,
    /// One read statement.
    pub sql: String,
    /// Seconds between refreshes, one of `REFRESH_CHOICES`; `None` = Off.
    pub refresh_secs: Option<u32>,
    pub layout: WidgetLayout,
    #[serde(default)]
    pub options: WidgetOptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WidgetKind {
    Value,
    Table,
    Bar,
    Line,
}

/// Grid cells: `x` and `w` in `GRID_COLUMNS` columns, `y` and `h` in rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetLayout {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Every key is optional when read: a missing one takes its default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WidgetOptions {
    pub label_column: Option<String>,
    pub value_columns: Vec<String>,
    pub x_axis: XAxis,
}

/// What a line chart's x axis shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum XAxis {
    /// A result column.
    #[default]
    Column,
    /// The time each refresh finished (one sample per refresh).
    RefreshTime,
}

/// A line of the board list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardSummary {
    pub id: String,
    pub name: String,
    pub widget_count: u32,
    pub updated_at: i64,
}

/// `Changed`: the board was saved elsewhere since it was read; nothing was written and
/// the value is the saved version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "camelCase")]
pub enum BoardSaveOutcome {
    Saved(Board),
    Changed(Board),
}

/// Widget ids are generated by the interface (UUIDs); anything longer is refused.
const MAX_ID_CHARS: usize = 64;
/// A label or value column name, in characters (`maxColumnChars` of `board-limits.json`).
const MAX_COLUMN_CHARS: usize = 256;

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

fn db_err(e: impl std::fmt::Display) -> AppError {
    AppError::new(ErrorKind::Io, format!("boards: {e}"))
}

/// The problem with a board name or widget title, if any.
fn name_problem(name: &str, what: &str) -> Option<String> {
    if name.trim().is_empty() {
        Some(format!("the {what} is empty"))
    } else if name.chars().count() > MAX_NAME_CHARS {
        Some(format!(
            "the {what} is longer than {MAX_NAME_CHARS} characters"
        ))
    } else if name.chars().any(char::is_control) {
        Some(format!("the {what} holds a control character"))
    } else {
        None
    }
}

/// How messages name the widget at `index`: its title in quotes, or its position
/// (from 1) when the title itself is the problem.
fn widget_label(index: usize, w: &Widget) -> String {
    match name_problem(&w.title, "title") {
        None => format!("widget \"{}\"", w.title.trim()),
        Some(_) => format!("widget {}", index + 1),
    }
}

/// The problem with one widget on its own (not against the others), if any.
fn widget_problem(w: &Widget, dialect: Dialect) -> Option<String> {
    if w.id.is_empty() {
        return Some("the id is empty".into());
    }
    if w.id.chars().count() > MAX_ID_CHARS {
        return Some(format!("the id is longer than {MAX_ID_CHARS} characters"));
    }
    if let Some(p) = name_problem(&w.title, "title") {
        return Some(p);
    }
    if let Some(p) = widget_sql_problem(dialect, &w.sql) {
        return Some(p);
    }
    if let Some(secs) = w.refresh_secs
        && !REFRESH_CHOICES.contains(&secs)
    {
        return Some(format!("refresh every {secs} s is not one of the choices"));
    }
    let l = w.layout;
    if !(MIN_W..=GRID_COLUMNS).contains(&l.w) {
        return Some(format!(
            "width {} is outside {MIN_W} to {GRID_COLUMNS} columns",
            l.w
        ));
    }
    if !(MIN_H..=MAX_H).contains(&l.h) {
        return Some(format!("height {} is outside {MIN_H} to {MAX_H} rows", l.h));
    }
    if l.x.saturating_add(l.w) > GRID_COLUMNS {
        return Some(format!("it goes past column {GRID_COLUMNS}"));
    }
    if l.y > MAX_Y {
        return Some(format!("row {} is past the last row ({MAX_Y})", l.y));
    }
    let o = &w.options;
    if o.value_columns.len() > MAX_VALUE_COLUMNS {
        return Some(format!("more than {MAX_VALUE_COLUMNS} value columns"));
    }
    if o.label_column
        .iter()
        .chain(&o.value_columns)
        .any(|c| c.chars().count() > MAX_COLUMN_CHARS)
    {
        return Some(format!(
            "a column name is longer than {MAX_COLUMN_CHARS} characters"
        ));
    }
    if o.x_axis == XAxis::RefreshTime && w.kind != WidgetKind::Line {
        return Some("\"Time of refresh\" is only for line charts".into());
    }
    None
}

/// The problem with a widget query in `dialect`, if any. The one check of a widget's SQL,
/// shared by a save ([`validate`], each widget; also every board loaded) and by every run
/// (`board_query`, whatever text the interface sends: a saved widget's or the editor's
/// preview), so a text is never accepted by one and refused by the other:
/// - not empty, at most [`MAX_SQL_BYTES`];
/// - one read statement for `safety::classify`: no write, lock, `SET` or second statement,
///   and no call of a built-in function with side effects (`safety/side_effects.rs`:
///   `pg_terminate_backend`, `pg_advisory_lock`, `nextval`, `GET_LOCK`, `pg_reload_conf`…,
///   the locks and server actions a read-only transaction does not stop);
/// - the read-only layer's own statement check (`readonly::run` repeats it before sending):
///   the first word on its engine's allow-list, and on MySQL / MariaDB no executable
///   comment or optimizer hint (`/*!`, `/*+ SET_VAR(max_execution_time = 0) */`) and no
///   `INTO OUTFILE`.
pub fn widget_sql_problem(dialect: Dialect, sql: &str) -> Option<String> {
    if sql.trim().is_empty() {
        return Some("the query is empty".into());
    }
    if sql.len() > MAX_SQL_BYTES {
        return Some(format!("the query is longer than {MAX_SQL_BYTES} bytes"));
    }
    if safety::classify(dialect, sql) != StatementClass::Read {
        return Some(NOT_A_READ.into());
    }
    readonly::check_statement(dialect, sql).err().map(|e| e.message)
}

/// [`widget_sql_problem`] as an error: `Invalid` with the problem.
pub fn check_widget_sql(dialect: Dialect, sql: &str) -> AppResult<()> {
    widget_sql_problem(dialect, sql).map_or(Ok(()), |p| Err(invalid(p)))
}

/// The id a refusal about `w` carries (`AppError::widget_id`), unless the id itself is
/// what is wrong with it.
fn refused_widget(error: AppError, w: &Widget) -> AppError {
    if w.id.is_empty() || w.id.chars().count() > MAX_ID_CHARS {
        error
    } else {
        error.with_widget(w.id.clone())
    }
}

fn overlap(a: WidgetLayout, b: WidgetLayout) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// Checks a whole board before it is stored: its version and name, the number of
/// widgets, then each widget (id, title, one read statement in `dialect`, refresh
/// choice, cells inside the grid, options), then that no two widgets share an id or
/// overlap. `Invalid` names the widget at fault (`widget "Sales": …`) and carries its id
/// ([`AppError::widget_id`]; for two widgets that overlap, the later one's).
pub fn validate(board: &Board, dialect: Dialect) -> AppResult<()> {
    match dialect {
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite => {}
        // Widget queries have no SQL Server path (`driver::readonly`), and a T-SQL read may
        // be several statements (`safety::classify`): no board is stored for one.
        Dialect::SqlServer => return Err(invalid(NO_SQL_SERVER_BOARDS)),
        // No board at all, empty or not, as before ClickHouse had a dialect: its widgets
        // cannot run (`readonly::guard`).
        Dialect::ClickHouse => return Err(invalid(NO_BOARDS_ON_ENGINE)),
    }
    if board.version != BOARD_VERSION {
        return Err(invalid(format!(
            "board version {} is not supported",
            board.version
        )));
    }
    if let Some(p) = name_problem(&board.name, "board name") {
        return Err(invalid(p));
    }
    if board.widgets.len() > MAX_WIDGETS {
        return Err(invalid(format!(
            "a board holds at most {MAX_WIDGETS} widgets"
        )));
    }
    for (i, w) in board.widgets.iter().enumerate() {
        if let Some(p) = widget_problem(w, dialect) {
            return Err(refused_widget(
                invalid(format!("{}: {p}", widget_label(i, w))),
                w,
            ));
        }
        if board.widgets[..i].iter().any(|o| o.id == w.id) {
            return Err(refused_widget(
                invalid(format!(
                    "{}: another widget has the same id",
                    widget_label(i, w)
                )),
                w,
            ));
        }
    }
    // Every title is valid by now.
    for (i, a) in board.widgets.iter().enumerate() {
        if let Some(b) = board.widgets[i + 1..]
            .iter()
            .find(|b| overlap(a.layout, b.layout))
        {
            return Err(refused_widget(
                invalid(format!(
                    "widgets \"{}\" and \"{}\" overlap",
                    a.title.trim(),
                    b.title.trim()
                )),
                b,
            ));
        }
    }
    Ok(())
}

/// A board's stored JSON, in bytes. Far above what a valid board takes (50 widgets of at
/// most 64 KiB of SQL each), so only a pathological save is refused, and a row over it on
/// disk is never loaded.
pub const MAX_BOARD_JSON_BYTES: usize = 8 * 1024 * 1024;

/// What is on disk is not trusted: a stored board that is oversized, unreadable or no
/// longer valid is reported as `Invalid` and never reaches the interface.
fn stored_invalid(why: impl std::fmt::Display) -> AppError {
    invalid(format!("the saved board is invalid: {why}"))
}

/// The boards of a connection, sorted by name without regard to case. The JSON is not
/// loaded: SQLite counts the widgets (0 for an oversized or unreadable row, which is
/// still listed so that it can be deleted).
pub fn list(store: &ConnectionStore, connection_id: &str) -> AppResult<Vec<BoardSummary>> {
    let mut out = store.with_conn(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT id, substr(CAST(name AS TEXT), 1, ?2),
                     CASE WHEN length(CAST(json AS BLOB)) <= ?3 AND json_valid(json)
                          THEN coalesce(json_array_length(json, '$.widgets'), 0) ELSE 0 END,
                     CAST(updated_at AS INTEGER)
                 FROM boards WHERE connection_id = ?1 AND typeof(id) = 'text'",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(
                params![
                    connection_id,
                    MAX_NAME_CHARS as i64,
                    MAX_BOARD_JSON_BYTES as i64
                ],
                |r| {
                    Ok(BoardSummary {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        widget_count: u32::try_from(r.get::<_, i64>(2)?).unwrap_or(u32::MAX),
                        updated_at: r.get(3)?,
                    })
                },
            )
            .map_err(db_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db_err)
    })?;
    out.sort_by_cached_key(|s| (s.name.to_lowercase(), s.name.clone(), s.id.clone()));
    Ok(out)
}

/// Reads a stored board, not validated yet (see [`checked`]); its columns (id, connection,
/// name, time) win over the JSON. A row over [`MAX_BOARD_JSON_BYTES`] is not loaded.
fn read(conn: &Connection, board_id: &str) -> AppResult<Option<Board>> {
    let row: Option<(String, String, Option<String>, i64)> = conn
        .query_row(
            "SELECT connection_id, name,
                 CASE WHEN length(CAST(json AS BLOB)) <= ?2 THEN json END,
                 CAST(updated_at AS INTEGER)
             FROM boards WHERE id = ?1",
            params![board_id, MAX_BOARD_JSON_BYTES as i64],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(db_err)?;
    let Some((connection_id, name, json, updated_at)) = row else {
        return Ok(None);
    };
    let Some(json) = json else {
        return Err(stored_invalid(format!(
            "it is larger than {} MiB",
            MAX_BOARD_JSON_BYTES / (1024 * 1024)
        )));
    };
    let mut board: Board = serde_json::from_str(&json).map_err(stored_invalid)?;
    board.id = board_id.to_string();
    board.connection_id = connection_id;
    board.name = name;
    board.updated_at = updated_at;
    Ok(Some(board))
}

/// `board` as loaded, once it passes the same validation as a save in `dialect`.
fn checked(board: Board, dialect: Dialect) -> AppResult<Board> {
    validate(&board, dialect).map_err(|e| AppError {
        widget_id: e.widget_id,
        ..stored_invalid(e.message)
    })?;
    Ok(board)
}

fn board_not_found(id: &str) -> AppError {
    AppError::new(ErrorKind::NotFound, format!("board {id} not found"))
}

/// A stored board, validated in the dialect of its connection (gone → `NotFound`,
/// MongoDB → `Invalid`) like a save: an invalid one is `Invalid` and is never run.
pub fn get(store: &ConnectionStore, board_id: &str) -> AppResult<Board> {
    let board =
        store.with_conn(|conn| read(conn, board_id)?.ok_or_else(|| board_not_found(board_id)))?;
    let dialect = store
        .get(&board.connection_id)?
        .kind
        .dialect()
        .ok_or_else(|| invalid(NO_SQL_BOARDS))?;
    checked(board, dialect)
}

/// Validates `board` in `dialect` (the name is trimmed first), then, in one write
/// transaction taken up front (`BEGIN IMMEDIATE`: a save from another process waits, then
/// sees the new `updated_at`):
/// - an empty `id` creates the board with a new id; an id that is not stored is
///   `NotFound` (deleted elsewhere: never brought back), one stored for another
///   connection is `Invalid`;
/// - a stored version with another `updated_at` is returned as `Changed` (validated like
///   [`get`]), and nothing is written;
/// - a name used by another board of the connection is `Invalid`;
/// - a board whose JSON is over [`MAX_BOARD_JSON_BYTES`] is `Invalid`;
/// - otherwise the board is written with a new `updated_at` (now, and always later than
///   the stored one) and returned as `Saved`.
pub fn save(
    store: &ConnectionStore,
    mut board: Board,
    dialect: Dialect,
) -> AppResult<BoardSaveOutcome> {
    board.name = board.name.trim().to_string();
    validate(&board, dialect)?;
    store.with_conn(|conn| {
        let tx =
            Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(db_err)?;
        let connection_exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM connections WHERE id = ?1)",
                params![board.connection_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if !connection_exists {
            return Err(AppError::new(
                ErrorKind::NotFound,
                format!("connection {} not found", board.connection_id),
            ));
        }
        let mut updated_at = now_ms();
        if board.id.is_empty() {
            board.id = uuid::Uuid::new_v4().to_string();
        } else {
            let stored: Option<(String, i64)> = tx
                .query_row(
                    "SELECT connection_id, updated_at FROM boards WHERE id = ?1",
                    params![board.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(db_err)?;
            let Some((stored_connection, stored_at)) = stored else {
                return Err(board_not_found(&board.id));
            };
            if stored_connection != board.connection_id {
                return Err(invalid("the board belongs to another connection"));
            }
            if stored_at != board.updated_at {
                let stored = read(&tx, &board.id)?.ok_or_else(|| board_not_found(&board.id))?;
                return Ok(BoardSaveOutcome::Changed(checked(stored, dialect)?));
            }
            updated_at = updated_at.max(stored_at.saturating_add(1));
        }
        let taken: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM boards
                     WHERE connection_id = ?1 AND name = ?2 AND id <> ?3)",
                params![board.connection_id, board.name, board.id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if taken {
            return Err(invalid(format!(
                "a board named \"{}\" already exists",
                board.name
            )));
        }
        board.updated_at = updated_at;
        let json = serde_json::to_string(&board).map_err(db_err)?;
        if json.len() > MAX_BOARD_JSON_BYTES {
            return Err(invalid(format!(
                "the board is larger than {} MiB",
                MAX_BOARD_JSON_BYTES / (1024 * 1024)
            )));
        }
        tx.execute(
            "INSERT INTO boards(id, connection_id, name, json, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, json = excluded.json,
                 updated_at = excluded.updated_at",
            params![
                board.id,
                board.connection_id,
                board.name,
                json,
                board.updated_at
            ],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(BoardSaveOutcome::Saved(board))
    })
}

/// Deletes a board; one that is not there is fine.
pub fn delete(store: &ConnectionStore, board_id: &str) -> AppResult<()> {
    store.with_conn(|conn| {
        conn.execute("DELETE FROM boards WHERE id = ?1", params![board_id])
            .map_err(db_err)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_board() -> Board {
        Board {
            id: "7f0c".into(),
            connection_id: "c41a".into(),
            name: "Magento".into(),
            version: BOARD_VERSION,
            locked: false,
            widgets: vec![
                Widget {
                    id: "a1".into(),
                    title: "Pending orders".into(),
                    kind: WidgetKind::Value,
                    sql: "SELECT count(*) FROM sales_order WHERE state = 'pending'".into(),
                    refresh_secs: Some(60),
                    layout: WidgetLayout {
                        x: 0,
                        y: 0,
                        w: 3,
                        h: 2,
                    },
                    options: WidgetOptions::default(),
                },
                Widget {
                    id: "b2".into(),
                    title: "Connections".into(),
                    kind: WidgetKind::Line,
                    sql: "SHOW GLOBAL STATUS LIKE 'Threads_connected'".into(),
                    refresh_secs: None,
                    layout: WidgetLayout {
                        x: 3,
                        y: 0,
                        w: 6,
                        h: 4,
                    },
                    options: WidgetOptions {
                        label_column: None,
                        value_columns: vec!["Value".into()],
                        x_axis: XAxis::RefreshTime,
                    },
                },
            ],
            updated_at: 1_765_190_000_000,
        }
    }

    // src/lib/types.shape.test.ts ("Metrics boards") parses this same JSON.
    #[test]
    fn board_wire_shape() {
        let board = sample_board();
        let wire = serde_json::to_value(&board).unwrap();
        let expected = json!({
            "id": "7f0c", "connectionId": "c41a", "name": "Magento", "version": 1,
            "locked": false, "updatedAt": 1_765_190_000_000_i64,
            "widgets": [
                {"id": "a1", "title": "Pending orders", "kind": "value",
                 "sql": "SELECT count(*) FROM sales_order WHERE state = 'pending'",
                 "refreshSecs": 60, "layout": {"x": 0, "y": 0, "w": 3, "h": 2},
                 "options": {"labelColumn": null, "valueColumns": [], "xAxis": "column"}},
                {"id": "b2", "title": "Connections", "kind": "line",
                 "sql": "SHOW GLOBAL STATUS LIKE 'Threads_connected'",
                 "refreshSecs": null, "layout": {"x": 3, "y": 0, "w": 6, "h": 4},
                 "options": {"labelColumn": null, "valueColumns": ["Value"], "xAxis": "refreshTime"}}
            ]
        });
        assert_eq!(wire, expected);
        assert_eq!(serde_json::from_value::<Board>(wire).unwrap(), board);

        let kinds: Vec<WidgetKind> =
            serde_json::from_value(json!(["value", "table", "bar", "line"])).unwrap();
        assert_eq!(
            kinds,
            [
                WidgetKind::Value,
                WidgetKind::Table,
                WidgetKind::Bar,
                WidgetKind::Line
            ]
        );

        // A widget saved without options gets the defaults.
        let bare: Widget = serde_json::from_value(json!({
            "id": "c3", "title": "Rows", "kind": "table", "sql": "SELECT 1",
            "refreshSecs": 5, "layout": {"x": 0, "y": 4, "w": 2, "h": 2}
        }))
        .unwrap();
        assert_eq!(
            bare.options,
            WidgetOptions {
                label_column: None,
                value_columns: vec![],
                x_axis: XAxis::Column,
            }
        );

        let changed = serde_json::to_value(BoardSaveOutcome::Changed(board.clone())).unwrap();
        assert_eq!(changed, json!({"t": "changed", "v": expected}));
        let saved = serde_json::to_value(BoardSaveOutcome::Saved(board.clone())).unwrap();
        assert_eq!(saved["t"], "saved");
        assert_eq!(
            serde_json::from_value::<BoardSaveOutcome>(changed).unwrap(),
            BoardSaveOutcome::Changed(board)
        );

        let summary = BoardSummary {
            id: "7f0c".into(),
            name: "Magento".into(),
            widget_count: 2,
            updated_at: 1_765_190_000_000,
        };
        assert_eq!(
            serde_json::to_value(summary).unwrap(),
            json!({"id": "7f0c", "name": "Magento", "widgetCount": 2, "updatedAt": 1_765_190_000_000_i64})
        );
    }

    // Same check as `settings.rs` against `keymap-actions.json`: the numbers live in one
    // file that `src/features/boards/limits.ts` reads too.
    #[test]
    fn limits_match_the_shared_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../src/lib/board-limits.json")).unwrap();
        let mut fixture = fixture.as_object().unwrap().clone();
        // Interface-only caps (chart drawing).
        for ui_only in ["maxBars", "maxSamples", "maxSampleColumns"] {
            assert!(fixture.remove(ui_only).is_some(), "{ui_only}");
        }
        let ours = json!({
            "boardVersion": BOARD_VERSION,
            "refreshChoices": REFRESH_CHOICES,
            "gridColumns": GRID_COLUMNS,
            "minW": MIN_W,
            "minH": MIN_H,
            "maxH": MAX_H,
            "maxY": MAX_Y,
            "maxWidgets": MAX_WIDGETS,
            "maxSqlBytes": MAX_SQL_BYTES,
            "maxNameChars": MAX_NAME_CHARS,
            "maxValueColumns": MAX_VALUE_COLUMNS,
            "maxColumnChars": MAX_COLUMN_CHARS,
            "maxWidgetRows": MAX_WIDGET_ROWS,
            "widgetTimeoutSecs": WIDGET_TIMEOUT_SECS,
        });
        assert_eq!(serde_json::Value::Object(fixture), ours);
    }

    // Task 1 review: a stored widget whose `options` object lacks a key still loads.
    #[test]
    fn widget_options_missing_keys_take_defaults() {
        let w: Widget = serde_json::from_value(json!({
            "id": "c3", "title": "Rows", "kind": "bar", "sql": "SELECT 1",
            "refreshSecs": null, "layout": {"x": 0, "y": 0, "w": 2, "h": 2},
            "options": {"valueColumns": ["n"]}
        }))
        .unwrap();
        assert_eq!(w.options.value_columns, ["n"]);
        assert_eq!(w.options.label_column, None);
        assert_eq!(w.options.x_axis, XAxis::Column);
        let empty: WidgetOptions = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty, WidgetOptions::default());
    }

    fn widget(id: &str, title: &str, x: u32, y: u32, w: u32, h: u32) -> Widget {
        Widget {
            id: id.into(),
            title: title.into(),
            kind: WidgetKind::Table,
            sql: "SELECT 1".into(),
            refresh_secs: None,
            layout: WidgetLayout { x, y, w, h },
            options: WidgetOptions::default(),
        }
    }

    fn board(widgets: Vec<Widget>) -> Board {
        Board {
            id: String::new(),
            connection_id: "c41a".into(),
            name: "Board 1".into(),
            version: BOARD_VERSION,
            locked: false,
            widgets,
            updated_at: 0,
        }
    }

    /// A board of one widget "W" (2×2 at the origin) changed by `f`.
    fn one(f: impl FnOnce(&mut Widget)) -> Board {
        let mut w = widget("w1", "W", 0, 0, 2, 2);
        f(&mut w);
        board(vec![w])
    }

    /// `n` non-overlapping 2×2 widgets, six per row.
    fn tiled(n: usize) -> Vec<Widget> {
        (0..n)
            .map(|i| {
                let (x, y) = ((i % 6) as u32 * 2, (i / 6) as u32 * 2);
                widget(&format!("w{i}"), &format!("W{i}"), x, y, 2, 2)
            })
            .collect()
    }

    fn refusal(board: &Board, dialect: Dialect) -> String {
        let e = validate(board, dialect).expect_err("must be refused");
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        e.message
    }

    #[test]
    fn clickhouse_boards_are_refused() {
        // Empty or not, valid elsewhere or not: no board on ClickHouse yet.
        for b in [board(vec![]), sample_board()] {
            validate(&b, Dialect::MySql).unwrap();
            assert_eq!(refusal(&b, Dialect::ClickHouse), NO_BOARDS_ON_ENGINE);
        }
    }

    #[test]
    fn validate_accepts_a_full_board() {
        validate(&sample_board(), Dialect::MySql).unwrap();

        // Every bound reached but none crossed.
        let mut widgets = tiled(MAX_WIDGETS);
        let kinds = [
            WidgetKind::Value,
            WidgetKind::Table,
            WidgetKind::Bar,
            WidgetKind::Line,
        ];
        let refresh: Vec<Option<u32>> = std::iter::once(None)
            .chain(REFRESH_CHOICES.iter().copied().map(Some))
            .collect();
        for (i, w) in widgets.iter_mut().enumerate() {
            w.kind = kinds[i % kinds.len()];
            w.refresh_secs = refresh[i % refresh.len()];
        }
        widgets[0].title = "é".repeat(MAX_NAME_CHARS);
        widgets[1].sql = format!("SELECT 1{}", " ".repeat(MAX_SQL_BYTES - 8));
        assert_eq!(widgets[1].sql.len(), MAX_SQL_BYTES);
        widgets[2].options = WidgetOptions {
            label_column: Some("l".repeat(256)),
            value_columns: (0..MAX_VALUE_COLUMNS).map(|i| format!("v{i}")).collect(),
            x_axis: XAxis::Column,
        };
        widgets[3].kind = WidgetKind::Line;
        widgets[3].options.x_axis = XAxis::RefreshTime;
        widgets[4].options.value_columns = vec!["v".repeat(256)];
        // A full-width, full-height widget on the last row, below the others.
        widgets[5].layout = WidgetLayout {
            x: 0,
            y: MAX_Y,
            w: GRID_COLUMNS,
            h: MAX_H,
        };
        let mut full = board(widgets);
        full.name = "é".repeat(MAX_NAME_CHARS);
        full.locked = true;
        for dialect in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            validate(&full, dialect).unwrap();
        }
        // An empty board is fine too.
        validate(&board(vec![]), Dialect::Sqlite).unwrap();
    }

    #[test]
    fn validate_refuses_writes_and_multi_statements() {
        for sql in [
            "UPDATE t SET a = 1",
            "SELECT 1; DELETE FROM t",
            "SELECT * FROM t FOR UPDATE",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "SET x = 1",
        ] {
            for dialect in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
                let b = board(vec![
                    widget("a", "Fine", 0, 0, 2, 2),
                    Widget {
                        sql: sql.into(),
                        ..widget("b", "Sales", 2, 0, 2, 2)
                    },
                ]);
                assert_eq!(
                    refusal(&b, dialect),
                    format!("widget \"Sales\": {NOT_A_READ}"),
                    "{dialect:?} {sql}"
                );
            }
        }
    }

    /// No widget query runs on SQL Server yet (`driver::readonly`), and a T-SQL read may
    /// be several statements: no board is accepted, whatever it holds.
    #[test]
    fn validate_refuses_sql_server() {
        for b in [
            board(vec![]),
            sample_board(),
            one(|w| w.sql = "SELECT 1".into()),
            one(|w| w.sql = "select 1 select 2".into()),
        ] {
            assert_eq!(refusal(&b, Dialect::SqlServer), NO_SQL_SERVER_BOARDS);
        }
    }

    #[test]
    fn validate_accepts_reads_of_every_dialect() {
        let read = |sql: &str, dialect| {
            validate(&one(|w| w.sql = sql.into()), dialect)
                .unwrap_or_else(|e| panic!("{dialect:?} {sql}: {}", e.message))
        };
        read("SHOW GLOBAL STATUS LIKE 'Threads%'", Dialect::MySql);
        // Not on SQLite: `readonly::run` does not send `EXPLAIN` there (see below).
        for dialect in [Dialect::Postgres, Dialect::MySql] {
            read("EXPLAIN SELECT 1", dialect);
        }
        for dialect in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            read("WITH a AS (SELECT 1) SELECT * FROM a", dialect);
            read("SELECT count(*) FROM t WHERE state = 'pending'", dialect);
        }
        // Known limit (spec M4, PR #423): reading server files is a read, with the rights
        // to do it; a board runs what its author could run in the SQL editor.
        read("SELECT pg_read_file('postgresql.conf')", Dialect::Postgres);
    }

    /// What a read-only transaction does not stop (#422's review, issue #253; the known
    /// limits of `readonly::run`, PR #423) is refused on save, with the same list as safe
    /// mode (`safety/side_effects.rs`), and so is what the read-only layer refuses before
    /// sending: a text saved is a text that runs.
    #[test]
    fn validate_refuses_side_effects_and_what_run_would_refuse() {
        use crate::driver::readonly::NO_EXECUTABLE_COMMENTS;
        let pg = Dialect::Postgres;
        let my = Dialect::MySql;
        for (dialect, sql, why) in [
            // The three cases of #422's review.
            (pg, "SELECT pg_terminate_backend(pid) FROM pg_stat_activity", NOT_A_READ),
            (my, "SELECT GET_LOCK('board', 10)", NOT_A_READ),
            (pg, "SELECT nextval('orders_id_seq')", NOT_A_READ),
            // Locks that outlive ROLLBACK, actions outside the transaction.
            (pg, "SELECT pg_advisory_lock(42)", NOT_A_READ),
            (pg, "SELECT pg_try_advisory_lock_shared(42)", NOT_A_READ),
            (my, "SELECT RELEASE_ALL_LOCKS()", NOT_A_READ),
            (pg, "SELECT pg_logical_emit_message(false, 'p', 'x')", NOT_A_READ),
            (pg, "SELECT pg_reload_conf()", NOT_A_READ),
            (pg, "SELECT pg_stat_reset()", NOT_A_READ),
            (pg, "SELECT pg_cancel_backend(1)", NOT_A_READ),
            (pg, "SELECT set_config('statement_timeout', '0', false)", NOT_A_READ),
            // Lifting the server time limit, and code a server may run or skip.
            (
                my,
                "SELECT /*+ SET_VAR(max_execution_time = 0) */ count(*) FROM t",
                NO_EXECUTABLE_COMMENTS,
            ),
            (my, "SELECT /*+ MAX_EXECUTION_TIME(0) */ 1", NO_EXECUTABLE_COMMENTS),
            (my, "SELECT 1 /*!50000 , 2 */", NO_EXECUTABLE_COMMENTS),
            (my, "SELECT * FROM t INTO OUTFILE '/tmp/x'", NOT_A_READ),
            // SQLite: only SELECT, WITH and VALUES are sent.
            (Dialect::Sqlite, "EXPLAIN SELECT 1", NOT_A_READ),
            (Dialect::Sqlite, "PRAGMA table_info(t)", NOT_A_READ),
        ] {
            let b = board(vec![
                widget("a", "Fine", 0, 0, 2, 2),
                Widget {
                    sql: sql.into(),
                    ..widget("b", "Sales", 2, 0, 2, 2)
                },
            ]);
            assert_eq!(
                refusal(&b, dialect),
                format!("widget \"Sales\": {why}"),
                "{dialect:?} {sql}"
            );
            assert_eq!(check_widget_sql(dialect, sql).unwrap_err().message, why);
        }
        // No read-only path on SQL Server yet: no widget query passes.
        assert_eq!(
            check_widget_sql(Dialect::SqlServer, "SELECT 1").unwrap_err().message,
            NOT_A_READ
        );
    }

    /// A save refusal says which widget it is about (`widgetId`), unless its id is the
    /// problem; a refusal of the board itself names none.
    #[test]
    fn refusals_carry_the_widget_id() {
        let id_of = |b: &Board| {
            validate(b, Dialect::Postgres)
                .unwrap_err()
                .widget_id()
                .map(str::to_string)
        };
        let nextval = board(vec![
            widget("a", "Fine", 0, 0, 2, 2),
            Widget {
                sql: "SELECT nextval('s')".into(),
                ..widget("b", "Sales", 2, 0, 2, 2)
            },
        ]);
        assert_eq!(id_of(&nextval).as_deref(), Some("b"));
        assert_eq!(id_of(&one(|w| w.layout.w = 13)).as_deref(), Some("w1"));
        assert_eq!(id_of(&one(|w| w.title = String::new())).as_deref(), Some("w1"));
        let overlap = board(vec![
            widget("a", "A", 0, 0, 4, 4),
            widget("b", "B", 3, 3, 2, 2),
        ]);
        assert_eq!(id_of(&overlap).as_deref(), Some("b"));
        let twins = board(vec![
            widget("x", "A", 0, 0, 2, 2),
            widget("x", "B", 2, 0, 2, 2),
        ]);
        assert_eq!(id_of(&twins).as_deref(), Some("x"));
        assert_eq!(id_of(&one(|w| w.id = String::new())), None);
        assert_eq!(id_of(&one(|w| w.id = "i".repeat(65))), None);
        let unnamed = Board {
            name: String::new(),
            ..board(vec![])
        };
        assert_eq!(id_of(&unnamed), None);
        // The shared check knows no widget.
        assert_eq!(
            check_widget_sql(Dialect::Postgres, "SELECT nextval('s')")
                .unwrap_err()
                .widget_id(),
            None
        );
    }

    #[test]
    fn validate_bounds() {
        let refused = |b: Board, expected: &str| {
            assert_eq!(refusal(&b, Dialect::Postgres), expected);
        };
        // Board.
        refused(
            Board {
                version: 2,
                ..board(vec![])
            },
            "board version 2 is not supported",
        );
        refused(
            Board {
                name: " \t ".into(),
                ..board(vec![])
            },
            "the board name is empty",
        );
        refused(
            Board {
                name: "é".repeat(MAX_NAME_CHARS + 1),
                ..board(vec![])
            },
            "the board name is longer than 120 characters",
        );
        for name in ["a\nb", "a\u{7}b", "a\u{85}b"] {
            refused(
                Board {
                    name: name.into(),
                    ..board(vec![])
                },
                "the board name holds a control character",
            );
        }
        refused(
            board(tiled(MAX_WIDGETS + 1)),
            "a board holds at most 50 widgets",
        );
        // Ids.
        refused(
            one(|w| w.id = String::new()),
            "widget \"W\": the id is empty",
        );
        refused(
            one(|w| w.id = "i".repeat(65)),
            "widget \"W\": the id is longer than 64 characters",
        );
        refused(
            board(vec![
                widget("x", "A", 0, 0, 2, 2),
                widget("x", "B", 2, 0, 2, 2),
            ]),
            "widget \"B\": another widget has the same id",
        );
        // Titles (a widget without a usable title is named by its position).
        refused(
            one(|w| w.title = "  ".into()),
            "widget 1: the title is empty",
        );
        refused(
            board(vec![
                widget("a", "A", 0, 0, 2, 2),
                widget("b", &"t".repeat(121), 2, 0, 2, 2),
            ]),
            "widget 2: the title is longer than 120 characters",
        );
        refused(
            one(|w| w.title = "a\tb".into()),
            "widget 1: the title holds a control character",
        );
        // Query.
        refused(
            one(|w| w.sql = " \n ".into()),
            "widget \"W\": the query is empty",
        );
        refused(
            one(|w| w.sql = format!("SELECT 1{}", " ".repeat(MAX_SQL_BYTES - 7))),
            "widget \"W\": the query is longer than 65536 bytes",
        );
        // Refresh.
        for secs in [0, 3, 3600] {
            refused(
                one(|w| w.refresh_secs = Some(secs)),
                &format!("widget \"W\": refresh every {secs} s is not one of the choices"),
            );
        }
        // Layout.
        for w in [1, 13] {
            refused(
                one(|l| l.layout.w = w),
                &format!("widget \"W\": width {w} is outside 2 to 12 columns"),
            );
        }
        for h in [1, 13] {
            refused(
                one(|l| l.layout.h = h),
                &format!("widget \"W\": height {h} is outside 2 to 12 rows"),
            );
        }
        for x in [11, u32::MAX] {
            refused(
                one(|l| l.layout.x = x),
                "widget \"W\": it goes past column 12",
            );
        }
        refused(
            one(|l| l.layout.y = MAX_Y + 1),
            "widget \"W\": row 1001 is past the last row (1000)",
        );
        refused(
            board(vec![
                widget("a", "A", 0, 0, 4, 4),
                widget("b", "B", 3, 3, 2, 2),
            ]),
            "widgets \"A\" and \"B\" overlap",
        );
        // Touching edges do not overlap.
        validate(
            &board(vec![
                widget("a", "A", 0, 0, 4, 4),
                widget("b", "B", 4, 0, 2, 2),
                widget("c", "C", 0, 4, 2, 2),
            ]),
            Dialect::Postgres,
        )
        .unwrap();
        // Options.
        refused(
            one(|w| w.options.value_columns = (0..7).map(|i| format!("v{i}")).collect()),
            "widget \"W\": more than 6 value columns",
        );
        refused(
            one(|w| w.options.label_column = Some("l".repeat(257))),
            "widget \"W\": a column name is longer than 256 characters",
        );
        refused(
            one(|w| w.options.value_columns = vec!["v".repeat(257)]),
            "widget \"W\": a column name is longer than 256 characters",
        );
        for kind in [WidgetKind::Value, WidgetKind::Table, WidgetKind::Bar] {
            refused(
                one(|w| {
                    w.kind = kind;
                    w.options.x_axis = XAxis::RefreshTime;
                }),
                "widget \"W\": \"Time of refresh\" is only for line charts",
            );
        }
    }
}
