//! PostgreSQL roles, attributes, memberships and privileges, read from the catalogs that
//! hide passwords (`pg_roles`, never `pg_authid`). Filled by the user management étape 1
//! plan, Task 2.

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
