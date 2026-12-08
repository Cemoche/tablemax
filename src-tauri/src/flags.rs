//! Experimental features, switched on by the `TABLEMAX_EXPERIMENTAL` environment variable
//! (a comma-separated list such as `mongodb,redis`). Until MongoDB, Redis or ClickHouse
//! leaves this state it exists for the user only when the variable names it.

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

/// Refuses a MongoDB connection while the feature is off (`enabled` is
/// `experimental("mongodb")`).
pub fn ensure_mongodb_enabled(enabled: bool) -> AppResult<()> {
    if enabled {
        Ok(())
    } else {
        Err(AppError::new(
            ErrorKind::Invalid,
            format!("MongoDB support is experimental and switched off; set {ENV_VAR}=mongodb to use it"),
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

/// Refuses a ClickHouse connection while the feature is off (`enabled` is
/// `experimental("clickhouse")`).
pub fn ensure_clickhouse_enabled(enabled: bool) -> AppResult<()> {
    if enabled {
        Ok(())
    } else {
        Err(AppError::new(
            ErrorKind::Invalid,
            format!(
                "ClickHouse support is experimental and switched off; set {ENV_VAR}=clickhouse to use it"
            ),
        ))
    }
}

/// What the interface may offer, from the experimental flags.
#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AppFlags {
    pub mongodb: bool,
    pub redis: bool,
    pub clickhouse: bool,
}

pub fn app_flags() -> AppFlags {
    AppFlags {
        mongodb: experimental("mongodb"),
        redis: experimental("redis"),
        clickhouse: experimental("clickhouse"),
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
    fn ensure_mongodb_enabled_refuses_when_off() {
        assert!(ensure_mongodb_enabled(true).is_ok());
        let err = ensure_mongodb_enabled(false).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(err.message.contains("MongoDB support is experimental"));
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
            mongodb: false,
            redis: true,
            clickhouse: false,
        })
        .unwrap();
        assert_eq!(
            wire,
            serde_json::json!({"mongodb": false, "redis": true, "clickhouse": false})
        );
    }

    #[test]
    fn clickhouse_flag() {
        assert!(experimental_in(Some("mongodb,clickhouse"), "clickhouse"));
        assert!(experimental_in(Some(" clickhouse "), "clickhouse"));
        assert!(!experimental_in(Some("mongodb"), "clickhouse"));
        assert!(!experimental_in(None, "clickhouse"));
        // The name is exact: not a prefix, not another spelling.
        assert!(!experimental_in(
            Some("clickhouse2,clickHouse,click-house,ch"),
            "clickhouse"
        ));
        assert!(ensure_clickhouse_enabled(true).is_ok());
        let err = ensure_clickhouse_enabled(false).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(
            err.message,
            "ClickHouse support is experimental and switched off; \
             set TABLEMAX_EXPERIMENTAL=clickhouse to use it"
        );
    }

    /// The flags as the frontend reads them (`AppFlags` in `src/lib/types.ts`).
    #[test]
    fn app_flags_wire() {
        let flags = app_flags();
        assert_eq!(flags.mongodb, experimental("mongodb"));
        assert_eq!(flags.clickhouse, experimental("clickhouse"));
        let wire = serde_json::to_value(flags).unwrap();
        assert_eq!(wire["mongodb"], flags.mongodb);
        assert_eq!(wire["clickhouse"], flags.clickhouse);
    }
}
