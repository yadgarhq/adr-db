//! What `TransitionAdr`, `UpdateAdr` and `DeleteAdr` share: the claim, the
//! write predicate, and the one refusal text.
//!
//! **THE WRITE PREDICATE (ADR-1650, AO14).** `project_id = Scope.project_id`
//! AND `owner_user_id = Scope.user_id` AND not deleted. The read set
//! (`Scope.project_ids`) and the PROJECT arm never widen it: PROJECT is a read
//! arm only, so a member who can read a record still cannot change it.
//!
//! **ONE TEXT.** A write that finds no row under the predicate, or a row at
//! another version, answers `FAILED_PRECONDITION` with [`WRITE_REFUSED`]. That
//! covers an unknown id, a deleted record, another project, another owner and
//! a stale `expect_version`, so the answer never tells a caller who cannot
//! change a record whether it exists. The status of the record is told only
//! after the predicate holds, so only its owner learns it.

use prost::Message;
use sqlx::{MySql, Transaction};
use tonic::Status;
use yadgar_store::idem::{self, Claim, ClaimTable, Claimed};

use crate::pb::yadgar::adr::v1::AdrStatus;
use crate::pb::yadgar::common::v1::{Meta, Scope};
use crate::read::{columns, grouped, row_to_meta};
use crate::txn::Fail;

pub const PROPOSED: i8 = AdrStatus::Proposed as i8;
pub const ACCEPTED: i8 = AdrStatus::Accepted as i8;
pub const REJECTED: i8 = AdrStatus::Rejected as i8;

/// The one text for a write that finds no record of the caller's at the
/// version it names.
pub const WRITE_REFUSED: &str =
    "no such adr in this scope at that version, or it is not yours to change";

/// A record that is not PROPOSED answers an edit or a delete with this text
/// (ADR-1649). The caller owns the record by then.
pub const NOT_PROPOSED: &str =
    "only a PROPOSED adr can be edited or deleted: an accepted record changes only by a status \
     transition (ADR-1649)";

/// A move the transition table does not have (AO5 (a)).
pub const ILLEGAL_MOVE: &str =
    "an adr moves only from PROPOSED to ACCEPTED or to REJECTED: SUPERSEDED is reached only \
     through a superseding record, and no record leaves ACCEPTED or REJECTED (ADR-1649, AO5)";

pub fn refused() -> Fail {
    Status::failed_precondition(WRITE_REFUSED).into()
}

pub fn not_proposed() -> Fail {
    Status::failed_precondition(NOT_PROPOSED).into()
}

pub fn claim_table() -> Result<ClaimTable, Fail> {
    Ok(ClaimTable::new(super::CLAIM_TABLE)?)
}

/// Take the idempotency claim, the first read in the transaction (the store's
/// contract: a read first turns a concurrent first call into error 1020).
/// `Some` is the stored answer of a committed first call: the caller rolls
/// back and returns it (D9).
pub async fn claim(
    tx: &mut Transaction<'_, MySql>,
    table: &ClaimTable,
    claim: &Claim<'_>,
    payload: &[u8],
) -> Result<Option<Vec<u8>>, Fail> {
    match idem::claim(tx, table, claim, payload).await? {
        Claimed::Fresh => Ok(None),
        Claimed::Replay(stored) => Ok(Some(stored)),
        Claimed::Differs => Err(Status::invalid_argument(idem::DIFFERENT_REQUEST).into()),
        Claimed::DifferentOperation => {
            Err(Status::invalid_argument(idem::DIFFERENT_OPERATION).into())
        }
    }
}

/// A stored answer, decoded.
pub fn replayed<M: Message + Default>(stored: &[u8]) -> Result<M, Fail> {
    M::decode(stored).map_err(|e| {
        tracing::error!(error = %e, "adr-db stored a write answer it cannot decode");
        Fail::Answer(Status::internal("storage error"))
    })
}

/// A record as the NON-LOCKING read sees it.
pub struct Seen {
    pub status: i8,
    pub visibility: i8,
}

/// The non-locking read of the record a write names, under the write
/// predicate and at `expect_version`. A row it does not return fails the call
/// with [`WRITE_REFUSED`] and takes no lock: a `FOR UPDATE` that matches
/// nothing leaves a gap lock (the plan's "Lock order").
pub async fn read_mine(
    tx: &mut Transaction<'_, MySql>,
    scope: &Scope,
    id: &str,
    expect_version: u64,
) -> Result<Seen, Fail> {
    let row: Option<(u64, i8, i8)> = sqlx::query_as(
        "SELECT version, status, visibility FROM adr \
         WHERE id = ? AND project_id = ? AND owner_user_id = ? AND deleted_at IS NULL",
    )
    .bind(id)
    .bind(&scope.project_id)
    .bind(&scope.user_id)
    .fetch_optional(&mut **tx)
    .await?;
    match row {
        Some((version, status, visibility)) if version == expect_version => {
            Ok(Seen { status, visibility })
        }
        _ => Err(refused()),
    }
}

/// The locked state of the record, which must still pass the write predicate
/// at `expect_version`.
pub fn locked(
    own: Option<super::supersede::Own>,
    expect_version: u64,
) -> Result<super::supersede::Own, Fail> {
    own.filter(|o| o.mine && o.version == expect_version)
        .ok_or_else(refused)
}

/// The ids a record supersedes, ascending.
pub async fn edges(tx: &mut Transaction<'_, MySql>, id: &str) -> Result<Vec<String>, Fail> {
    let mut by_record = grouped::<String>(
        tx,
        "SELECT adr_id, target_id FROM adr_supersedes WHERE adr_id IN ({holes}) \
         ORDER BY adr_id, target_id"
            .into(),
        &[id.to_string()],
    )
    .await?;
    Ok(by_record.remove(id).unwrap_or_default())
}

/// The `Meta` of one row, read in the writing transaction.
pub async fn meta_of(tx: &mut Transaction<'_, MySql>, id: &str) -> Result<Meta, Fail> {
    // AUDIT: `columns` is this crate's fixed column list; the id is bound.
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM adr WHERE id = ?",
        columns()
    )))
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row_to_meta(&row)?)
}
