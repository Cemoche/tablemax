//! Metrics boards (spec `2026-12-08-tablemax-metrics-boards-design.md` §6): the wire
//! types of a board and its widgets, and the shared limits. The numbers live in
//! `src/lib/board-limits.json`, which `src/features/boards/limits.ts` reads too; a test
//! checks the constants below against it.

use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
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
                    layout: WidgetLayout { x: 0, y: 0, w: 3, h: 2 },
                    options: WidgetOptions::default(),
                },
                Widget {
                    id: "b2".into(),
                    title: "Connections".into(),
                    kind: WidgetKind::Line,
                    sql: "SHOW GLOBAL STATUS LIKE 'Threads_connected'".into(),
                    refresh_secs: None,
                    layout: WidgetLayout { x: 3, y: 0, w: 6, h: 4 },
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
            "maxWidgetRows": MAX_WIDGET_ROWS,
            "widgetTimeoutSecs": WIDGET_TIMEOUT_SECS,
        });
        assert_eq!(serde_json::Value::Object(fixture), ours);
    }
}
