//! `DeleteAdr`: a soft delete of a PROPOSED record, owner only, at its version
//! (ADR-1649, ADR-1650).
//!
//! The row stays with `deleted_at` set, so its `number` is never handed out
//! again (ADR-1636) and every read treats it as unknown. Its edges stay in
//! `adr_supersedes` and stop counting: `superseded_by` is derived from live
//! superseders only, and a PROPOSED record never flipped a target. No gateway
//! tool reaches this RPC (AO6).
//!
//! ONE TRANSACTION: the claim; the non-locking read; `SELECT ... FOR UPDATE`
//! of the record (`supersede::lock_set` with no targets); a re-check on the
//! locked row; the soft delete; commit. Error 1213 or 1020 runs it again, at
//! most three times.

use prost::Message as _;
use tonic::Status;
use yadgar_dial::Deadline;
use yadgar_store::idem::{self, Claim};

use super::own::{self, PROPOSED};
use super::supersede;
use super::validate::idem_key;
use crate::pb::yadgar::adr::v1::{DeleteAdrRequest, DeleteAdrResponse};
use crate::pb::yadgar::common::v1::{Scope, Visibility};
use crate::service::AdrDb;
use crate::sql::scope_of;
use crate::txn::{self, Fail, Held, Retry};

/// The rpc name a delete's claim records (D9).
pub const DELETE_ADR: &str = "DeleteAdr";

/// A delete as the transaction needs it, checked.
struct Call<'a> {
    scope: &'a Scope,
    key: &'a str,
    id: &'a str,
    expect_version: u64,
    /// D9's payload: the request without `idempotency` and `scope`.
    payload: Vec<u8>,
}

fn check(req: &DeleteAdrRequest) -> Result<Call<'_>, Status> {
    let scope = scope_of(&req.scope)?;
    let key = idem_key(&req.idempotency)?;
    if req.id.trim().is_empty() {
        return Err(Status::invalid_argument("id is required"));
    }
    let payload = DeleteAdrRequest {
        id: req.id.clone(),
        expect_version: req.expect_version,
        ..Default::default()
    }
    .encode_to_vec();
    Ok(Call {
        scope,
        key,
        id: &req.id,
        expect_version: req.expect_version,
        payload,
    })
}

impl AdrDb {
    pub(crate) async fn delete(
        &self,
        req: DeleteAdrRequest,
        deadline: Deadline,
    ) -> Result<DeleteAdrResponse, Status> {
        let call = check(&req)?;
        let mut held = txn::acquire(&self.pool, deadline).await?;
        let mut retry = Retry::new(deadline);
        loop {
            match once(&mut held, &call).await {
                Ok(response) => return Ok(response),
                Err(Fail::Answer(status)) => return Err(status),
                Err(Fail::Deadlock(e)) => retry.again(&e)?,
            }
        }
    }
}

/// One attempt, in one transaction.
async fn once(held: &mut Held, call: &Call<'_>) -> Result<DeleteAdrResponse, Fail> {
    let scope = call.scope;
    let table = own::claim_table()?;
    let claim = Claim {
        project_id: &scope.project_id,
        user_id: &scope.user_id,
        key: call.key,
        rpc: DELETE_ADR,
        caller: None,
    };
    let mut tx = held.begin().await?;

    // 1. The claim.
    if let Some(stored) = own::claim(&mut tx, &table, &claim, &call.payload).await? {
        tx.rollback().await?;
        return own::replayed(&stored);
    }

    // 2. The non-locking read, then the lock and the re-check.
    let seen = own::read_mine(&mut tx, scope, call.id, call.expect_version).await?;
    if seen.status != PROPOSED {
        return Err(own::not_proposed());
    }
    let visibility =
        Visibility::try_from(i32::from(seen.visibility)).unwrap_or(Visibility::Unspecified);
    let locked = supersede::lock_set(&mut tx, scope, visibility, Some(call.id), &[]).await?;
    let record = own::locked(locked, call.expect_version)?;
    if record.status != PROPOSED {
        return Err(own::not_proposed());
    }

    // 3. The soft delete. The number stays on the row.
    let deleted = sqlx::query(
        "UPDATE adr SET deleted_at = CURRENT_TIMESTAMP, version = version + 1, updated_by = ? \
         WHERE id = ? AND version = ?",
    )
    .bind(&scope.user_id)
    .bind(call.id)
    .bind(call.expect_version)
    .execute(&mut *tx)
    .await?;
    if deleted.rows_affected() != 1 {
        return Err(own::refused());
    }

    // 4. The answer, recorded on the claim, then commit.
    let response = DeleteAdrResponse {};
    idem::record(&mut tx, &table, &claim, &response.encode_to_vec()).await?;
    tx.commit().await?;
    Ok(response)
}
