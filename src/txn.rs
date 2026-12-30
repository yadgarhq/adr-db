//! The pool acquire, the `BEGIN` after it, and the deadlock retry, shared by
//! every RPC. block-db's `src/txn.rs` (itself tag-db's), with the error map in
//! [`crate::sql::status`].
//!
//! **THE ACQUIRE TAKES THE CALLER'S DEADLINE (ADR-1019).**
//! `database.acquireTimeoutSeconds` is a CEILING: [`acquire`] waits
//! `min(ceiling, remaining - DEADLINE_MARGIN)`. A caller with 300 ms left gets
//! `DEADLINE_EXCEEDED` from this module, recorded on its own telemetry,
//! instead of being dropped by tonic with nothing said.
//!
//! **A `BEGIN` DROPPED ON THE WIRE CLOSES ITS CONNECTION.** sqlx 0.9 counts a
//! transaction only after `BEGIN`'s answer is read, so a handler future
//! dropped while `BEGIN` is pending would return a connection the engine holds
//! inside a transaction. [`Held`] closes such a connection instead.
//!
//! **ADR-1616.** Error 1213 runs the whole transaction again, at most
//! `DEADLOCK_RETRIES` (3) times, then answers `UNAVAILABLE`. Error 1020 (a
//! locking read of a row that changed after the snapshot, ADR-1884) takes the
//! same path: a create that loses a race to a transition reads the target
//! again and answers `FAILED_PRECONDITION`, never `INTERNAL`.

use std::time::Duration;

use sqlx::pool::PoolConnection;
use sqlx::{MySql, MySqlConnection, MySqlPool, Transaction};
use tonic::Status;
use yadgar_dial::{Deadline, DEADLINE_MARGIN};
use yadgar_store::idem::IdemError;
use yadgar_store::sqlstate::DEADLOCK_RETRIES;

use crate::sql::status::{deadlocked, internal, snapshot_conflict};

/// One connection out of `pool`, waited for no longer than the caller can
/// still use it. When the caller's deadline does not bind, the acquire is
/// sqlx's own, and a pool that stays full answers `UNAVAILABLE`.
pub async fn acquire(pool: &MySqlPool, deadline: Deadline) -> Result<Held, Status> {
    let ceiling = pool.options().get_acquire_timeout();
    let bound = deadline.bound(ceiling);
    let conn = if bound >= ceiling {
        pool.acquire().await.map_err(internal)?
    } else if bound.is_zero() {
        return Err(spent(bound));
    } else {
        match tokio::time::timeout(bound, pool.acquire()).await {
            Ok(conn) => conn.map_err(internal)?,
            Err(_) => return Err(spent(bound)),
        }
    };
    Ok(Held { conn, armed: false })
}

fn spent(waited: Duration) -> Status {
    tracing::warn!(
        waited_ms = waited.as_millis() as u64,
        "adr-db pool acquire outlived the caller's deadline"
    );
    Status::deadline_exceeded("the caller's deadline passed before a connection was free")
}

/// A pooled connection that is closed, not returned, if a `BEGIN` it started
/// never answered.
pub struct Held {
    conn: PoolConnection<MySql>,
    armed: bool,
}

impl Held {
    /// `BEGIN` at the engine's REPEATABLE READ. Armed for exactly the span in
    /// which a drop would leave the engine inside a transaction sqlx does not
    /// know about; left armed on an error.
    pub async fn begin(&mut self) -> Result<Transaction<'_, MySql>, sqlx::Error> {
        self.armed = true;
        let tx = sqlx::Acquire::begin(&mut self.conn).await?;
        self.armed = false;
        Ok(tx)
    }

    /// The connection, for a single statement outside any transaction.
    pub fn conn(&mut self) -> &mut MySqlConnection {
        &mut self.conn
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if self.armed {
            tracing::warn!("adr-db closed a connection whose BEGIN never answered");
            self.conn.close_on_drop();
        }
    }
}

/// Why one attempt at a write transaction failed.
pub enum Fail {
    /// Error 1213, or error 1020 under snapshot isolation: the engine rolled
    /// the transaction back, or refused its stale read; it may run again on a
    /// fresh snapshot. Both share one budget (ADR-1616, ADR-1884).
    Deadlock(sqlx::Error),
    /// The call's answer.
    Answer(Status),
}

impl From<sqlx::Error> for Fail {
    fn from(e: sqlx::Error) -> Self {
        if deadlocked(&e) || snapshot_conflict(&e) {
            Fail::Deadlock(e)
        } else {
            Fail::Answer(internal(e))
        }
    }
}

impl From<Status> for Fail {
    fn from(s: Status) -> Self {
        Fail::Answer(s)
    }
}

impl From<IdemError> for Fail {
    fn from(e: IdemError) -> Self {
        match e {
            IdemError::Database(e) => e.into(),
            IdemError::InvalidTable(t) => {
                tracing::error!(table = %t, "adr-db claim table name refused");
                Fail::Answer(Status::internal("storage error"))
            }
        }
    }
}

/// The retry budget of one call.
#[derive(Debug)]
pub struct Retry {
    deadline: Deadline,
    retries: u32,
}

impl Retry {
    pub fn new(deadline: Deadline) -> Self {
        Self {
            deadline,
            retries: 0,
        }
    }

    /// The retries taken so far.
    pub fn taken(&self) -> u32 {
        self.retries
    }

    /// The attempt just failed with the deadlock `e`. `Ok` means run the
    /// transaction again; `Err` is the call's answer, `UNAVAILABLE`. No retry
    /// once the caller's remaining time is at or below [`DEADLINE_MARGIN`].
    pub fn again(&mut self, e: &sqlx::Error) -> Result<(), Status> {
        let short = self
            .deadline
            .remaining()
            .is_some_and(|left| left <= DEADLINE_MARGIN);
        if self.retries >= DEADLOCK_RETRIES || short {
            tracing::warn!(error = %e, retries = self.retries, short, "adr-db write deadlocked; giving up");
            return Err(Status::unavailable(
                "the write could not be serialised under contention — retry",
            ));
        }
        self.retries += 1;
        tracing::info!(
            retries = self.retries,
            "adr-db write deadlocked; running it again"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deadlock() -> sqlx::Error {
        sqlx::Error::Protocol("a stand-in for error 1213".into())
    }

    #[test]
    fn three_retries_then_unavailable() {
        let mut retry = Retry::new(Deadline::none());
        for n in 1..=DEADLOCK_RETRIES {
            retry.again(&deadlock()).expect("a retry is left");
            assert_eq!(retry.taken(), n);
        }
        let err = retry.again(&deadlock()).expect_err("the budget is spent");
        assert_eq!(err.code(), tonic::Code::Unavailable);
        assert_eq!(retry.taken(), 3);
    }

    #[test]
    fn under_the_margin_it_gives_up_at_once() {
        let mut retry = Retry::new(Deadline::after(DEADLINE_MARGIN / 2));
        let err = retry.again(&deadlock()).expect_err("no time left");
        assert_eq!(err.code(), tonic::Code::Unavailable);
        assert_eq!(retry.taken(), 0);
    }
}
