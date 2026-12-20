//! Experimental features, switched on by the `TABLEMAX_EXPERIMENTAL` environment variable
//! (a comma-separated list such as `redis,sqlserver`). Until Redis or SQL Server leaves this
//! state it exists for the user only when the variable names it. MongoDB left it with the
//! first public beta (#76) and ClickHouse with its step 1 (#367): they are in every build, and
//! the variable naming `mongodb` or `clickhouse` changes nothing.

use serde::Serialize;

use crate::error::{AppError, AppResult, ErrorKind};

pub const ENV_VAR: &str = "TABLEMAX_EXPERIMENTAL";

/// Whether `feature` is named in `value`, a comma-separated list (spaces are ignored).
pub fn experimental_in(value: Option<&str>, feature: &str) -> bool {
    value.is_some_and(|v| v.split(',').any(|f| f.trim() == feature))
}

/// Whether `feature` is switched on by `TABLEMAX_EXPERIMENTAL`.
pub fn experimental(feature: &str) -> bool {
    experimental_in(std::env::var(ENV_VAR).ok().as_deref(), feature)
}

/// Refuses a SQL Server connection while the feature is off (`enabled` is
/// `experimental("sqlserver")`).
pub fn ensure_sqlserver_enabled(enabled: bool) -> AppResult<()> {
    if enabled {
        Ok(())
    } else {
        Err(AppError::new(
            ErrorKind::Invalid,
            format!(
                "SQL Server support is experimental and switched off; set {ENV_VAR}=sqlserver to use it"
            ),
        ))
    }
}

/// Refuses a Redis connection while the feature is off (`enabled` is
/// `experimental("redis")`).
pub fn ensure_redis_enabled(enabled: bool) -> AppResult<()> {
    if enabled {
        Ok(())
    } else {
        Err(AppError::new(
            ErrorKind::Invalid,
            format!(
                "Redis support is experimental and switched off; set {ENV_VAR}=redis to use it"
            ),
        ))
    }
}

/// What the interface may offer, from the experimental flags. `Default`: every
/// experimental feature off.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppFlags {
    pub sqlserver: bool,
    pub redis: bool,
}

pub fn app_flags() -> AppFlags {
    AppFlags {
        sqlserver: experimental("sqlserver"),
        redis: experimental("redis"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    #[test]
    fn experimental_flag_parsing() {
        assert!(experimental_in(Some("mongodb"), "mongodb"));
        assert!(experimental_in(Some(" sql , mongodb "), "mongodb"));
        assert!(!experimental_in(Some(""), "mongodb"));
        assert!(!experimental_in(None, "mongodb"));
        assert!(!experimental_in(Some("mongodb2,xmongodb"), "mongodb"));
    }

    #[test]
    fn experimental_flag_sqlserver() {
        assert!(experimental_in(Some("mongodb,sqlserver"), "sqlserver"));
        assert!(experimental_in(Some(" sqlserver "), "sqlserver"));
        assert!(experimental_in(Some("sqlserver"), "sqlserver"));
        assert!(!experimental_in(Some("mongodb"), "sqlserver"));
        assert!(!experimental_in(Some(""), "sqlserver"));
        assert!(!experimental_in(None, "sqlserver"));
        // The name is exact: not a prefix, not another spelling.
        assert!(!experimental_in(
            Some("sqlserver2,mssql,sqlServer,sql server"),
            "sqlserver"
        ));
    }

    #[test]
    fn ensure_sqlserver_enabled_refuses_when_off() {
        assert!(ensure_sqlserver_enabled(true).is_ok());
        let err = ensure_sqlserver_enabled(false).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(
            err.message,
            "SQL Server support is experimental and switched off; \
             set TABLEMAX_EXPERIMENTAL=sqlserver to use it"
        );
    }

    #[test]
    fn app_flags_report_sqlserver() {
        let flags = app_flags();
        assert_eq!(flags.sqlserver, experimental("sqlserver"));
        let wire = serde_json::to_value(flags).unwrap();
        assert_eq!(wire["sqlserver"], flags.sqlserver);
    }

    /// MongoDB is no longer experimental (#76): the frontend gets no `mongodb` flag, so
    /// nothing can hide it, whatever the environment says.
    #[test]
    fn mongodb_is_not_a_flag() {
        let wire = serde_json::to_value(app_flags()).unwrap();
        assert!(wire.get("mongodb").is_none(), "{wire}");
        let wire = serde_json::to_value(AppFlags::default()).unwrap();
        assert!(wire.get("mongodb").is_none(), "{wire}");
    }

    #[test]
    fn redis_flag_parsing_and_refusal() {
        assert!(experimental_in(Some("mongodb,redis"), "redis"));
        assert!(experimental_in(Some(" redis "), "redis"));
        assert!(!experimental_in(Some("mongodb"), "redis"));
        assert!(!experimental_in(Some("redis7,valkey"), "redis"));
        assert!(ensure_redis_enabled(true).is_ok());
        let err = ensure_redis_enabled(false).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(
            err.message.contains("Redis support is experimental"),
            "{}",
            err.message
        );
        assert!(
            err.message.contains("TABLEMAX_EXPERIMENTAL=redis"),
            "{}",
            err.message
        );
        let wire = serde_json::to_value(AppFlags {
            redis: true,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "sqlserver": false, "redis": true
            })
        );
    }

    /// ClickHouse is no longer experimental (#367): the frontend gets no `clickhouse` flag, so
    /// nothing can hide it, whatever the environment says (`TABLEMAX_EXPERIMENTAL=clickhouse`
    /// is read like any unknown name: it changes nothing).
    #[test]
    fn clickhouse_is_not_a_flag() {
        let wire = serde_json::to_value(app_flags()).unwrap();
        assert!(wire.get("clickhouse").is_none(), "{wire}");
        let wire = serde_json::to_value(AppFlags::default()).unwrap();
        assert!(wire.get("clickhouse").is_none(), "{wire}");
    }

    /// The flags as the frontend reads them (`AppFlags` in `src/lib/types.ts`): from the
    /// environment, and every experimental feature off by default.
    #[test]
    fn app_flags_wire() {
        let flags = app_flags();
        assert_eq!(flags.sqlserver, experimental("sqlserver"));
        assert_eq!(flags.redis, experimental("redis"));
        let off = serde_json::to_value(AppFlags::default()).unwrap();
        let off = off.as_object().unwrap();
        assert!(off.contains_key("sqlserver") && off.contains_key("redis"));
        assert!(off.values().all(|v| *v == serde_json::Value::Bool(false)));
        let on = AppFlags {
            redis: true,
            ..Default::default()
        };
        assert_eq!(serde_json::to_value(on).unwrap()["redis"], true);
    }
}
