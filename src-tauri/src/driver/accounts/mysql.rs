//! MySQL and MariaDB accounts, roles and privileges, read from `mysql.user` by named
//! columns and from `information_schema` (never a password hash). Filled by the user
//! management étape 1 plan, Task 3.

use super::{AccountDetail, AccountList, AccountRef};
use crate::driver::Session;
use crate::error::{AppError, AppResult, ErrorKind};

/// Every statement this file runs (checked by `accounts::tests`).
pub const ALL_SQL: &[&str] = &[];

pub async fn list(_s: &dyn Session) -> AppResult<AccountList> {
    Err(AppError::new(ErrorKind::Invalid, "not available yet"))
}

pub async fn detail(_s: &dyn Session, _a: &AccountRef) -> AppResult<AccountDetail> {
    Err(AppError::new(ErrorKind::Invalid, "not available yet"))
}
