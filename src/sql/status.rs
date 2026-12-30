//! The engine error map (ADR-1616), as task-db's `src/sql/status.rs`.
//!
//! Error 1213 (deadlock) is retried by the caller of [`deadlocked`], at most
//! `DEADLOCK_RETRIES` times, then `UNAVAILABLE`. Error 1205 (lock wait
//! timeout) is `UNAVAILABLE` at once. A pool timeout is `UNAVAILABLE` too.
//! Every other engine error is an opaque `INTERNAL`: an engine message carries
//! table and column names. The classification is `yadgar-store`'s shared
//! `sqlstate::classify`, which holds both MariaDB numbers.

use tonic::Status;
use yadgar_store::sqlstate::{classify, Contention};

/// An engine error is never returned verbatim. Logged here, generic on the
/// wire.
pub fn internal(e: sqlx::Error) -> Status {
    if matches!(e, sqlx::Error::PoolTimedOut) {
        tracing::warn!(error = %e, "adr-db pool exhausted; the caller may retry");
        return Status::unavailable("no connection was free in time — retry");
    }
    if classify(&e).is_some() {
        tracing::warn!(error = %e, "adr-db lock contention; the caller may retry");
        return Status::unavailable("the store is contended — retry");
    }
    tracing::error!(error = %e, "adr-db engine error");
    Status::internal("storage error")
}

/// Whether `e` is a deadlock the engine broke by rolling back (MariaDB 1213).
pub fn deadlocked(e: &sqlx::Error) -> bool {
    classify(e) == Some(Contention::Deadlock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pool_timeout_is_unavailable() {
        assert_eq!(
            internal(sqlx::Error::PoolTimedOut).code(),
            tonic::Code::Unavailable
        );
    }

    #[test]
    fn any_other_error_is_an_opaque_internal() {
        let e = sqlx::Error::RowNotFound;
        assert!(!deadlocked(&e));
        let status = internal(e);
        assert_eq!(status.code(), tonic::Code::Internal);
        assert_eq!(status.message(), "storage error");
    }
}
