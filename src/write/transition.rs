//! `TransitionAdr`: PROPOSED to ACCEPTED or REJECTED, owner only (ADR-1649,
//! ADR-1650, AO5 (a)).
//!
//! **THE TABLE.** PROPOSED to ACCEPTED and PROPOSED to REJECTED. Nothing else:
//! SUPERSEDED is reached only through a superseding record. A transition to
//! the status the record already has, at the right version, is a state-setter:
//! it succeeds and changes nothing, `version` included.
//!
//! **ACCEPTING FLIPS THE TARGETS.** Every record the accepted one supersedes
//! must still be the caller's live ACCEPTED record of the same visibility; each
//! flips to SUPERSEDED in the same transaction. One target that no longer
//! passes fails the whole call and nothing changes. `fields_sha256` is not
//! touched: a transition rewrites no text (AO8).
//!
//! **ONE TRANSACTION, IN THIS ORDER.** The claim; the non-locking read of the
//! record and its edges; ONE `SELECT ... ORDER BY id FOR UPDATE` of the record
//! and every target (`supersede::lock_set`); a re-check on the locked rows; the
//! guarded flips; the record's own row; the claim's answer; commit. Error 1213
//! or 1020 runs it again, at most three times (`txn::Retry`).

use prost::Message as _;
use tonic::Status;
use yadgar_dial::Deadline;
use yadgar_store::idem::{self, Claim};

use super::own::{self, ACCEPTED, ILLEGAL_MOVE, PROPOSED, REJECTED};
use super::supersede;
use super::validate::idem_key;
use crate::pb::yadgar::adr::v1::{AdrStatus, TransitionAdrRequest, TransitionAdrResponse};
use crate::pb::yadgar::common::v1::{Scope, Visibility};
use crate::service::AdrDb;
use crate::sql::scope_of;
use crate::txn::{self, Fail, Held, Retry};

/// The rpc name a transition's claim records (D9).
pub const TRANSITION_ADR: &str = "TransitionAdr";

/// A transition as the transaction needs it, checked.
struct Call<'a> {
    scope: &'a Scope,
    key: &'a str,
    id: &'a str,
    expect_version: u64,
    to: i8,
    /// D9's payload: the request without `idempotency` and `scope`.
    payload: Vec<u8>,
}

fn check(req: &TransitionAdrRequest) -> Result<Call<'_>, Status> {
    let scope = scope_of(&req.scope)?;
    let key = idem_key(&req.idempotency)?;
    if req.id.trim().is_empty() {
        return Err(Status::invalid_argument("id is required"));
    }
    let to = match AdrStatus::try_from(req.to) {
        Ok(AdrStatus::Unspecified) | Err(_) => {
            return Err(Status::invalid_argument(format!(
                "to {} is not a status: PROPOSED, ACCEPTED, SUPERSEDED or REJECTED",
                req.to
            )))
        }
        Ok(status) => status as i8,
    };
    let payload = TransitionAdrRequest {
        id: req.id.clone(),
        expect_version: req.expect_version,
        to: req.to,
        ..Default::default()
    }
    .encode_to_vec();
    Ok(Call {
        scope,
        key,
        id: &req.id,
        expect_version: req.expect_version,
        to,
        payload,
    })
}

impl AdrDb {
    pub(crate) async fn transition(
        &self,
        req: TransitionAdrRequest,
        deadline: Deadline,
    ) -> Result<TransitionAdrResponse, Status> {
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
async fn once(held: &mut Held, call: &Call<'_>) -> Result<TransitionAdrResponse, Fail> {
    let scope = call.scope;
    let table = own::claim_table()?;
    let claim = Claim {
        project_id: &scope.project_id,
        user_id: &scope.user_id,
        key: call.key,
        rpc: TRANSITION_ADR,
        caller: None,
    };
    let mut tx = held.begin().await?;

    // 1. The claim.
    if let Some(stored) = own::claim(&mut tx, &table, &claim, &call.payload).await? {
        tx.rollback().await?;
        return own::replayed(&stored);
    }

    // 2. The non-locking read: the record under the write predicate, and the
    //    edges it will flip when this call accepts it.
    let seen = own::read_mine(&mut tx, scope, call.id, call.expect_version).await?;
    let accepting = seen.status == PROPOSED && call.to == ACCEPTED;
    let targets = if accepting {
        own::edges(&mut tx, call.id).await?
    } else {
        Vec::new()
    };

    // 3. Every row this call changes, locked in ascending id, then re-checked.
    let visibility =
        Visibility::try_from(i32::from(seen.visibility)).unwrap_or(Visibility::Unspecified);
    let locked = supersede::lock_set(&mut tx, scope, visibility, Some(call.id), &targets).await?;
    let record = own::locked(locked, call.expect_version)?;

    // 4. The move.
    let from = record.status;
    let mut superseded = Vec::new();
    if call.to != from {
        if from != PROPOSED || !matches!(call.to, ACCEPTED | REJECTED) {
            return Err(Status::failed_precondition(ILLEGAL_MOVE).into());
        }
        if call.to == ACCEPTED {
            supersede::flip(&mut tx, scope, &targets).await?;
            superseded = targets;
            superseded.sort_unstable();
        }
        let moved = sqlx::query(
            "UPDATE adr SET status = ?, version = version + 1, updated_by = ? \
             WHERE id = ? AND version = ?",
        )
        .bind(call.to)
        .bind(&scope.user_id)
        .bind(call.id)
        .bind(call.expect_version)
        .execute(&mut *tx)
        .await?;
        if moved.rows_affected() != 1 {
            return Err(own::refused());
        }
    }

    // 5. The answer, recorded on the claim, then commit.
    let response = TransitionAdrResponse {
        meta: Some(own::meta_of(&mut tx, call.id).await?),
        from: i32::from(from),
        superseded,
    };
    idem::record(&mut tx, &table, &claim, &response.encode_to_vec()).await?;
    tx.commit().await?;
    Ok(response)
}
