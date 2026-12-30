//! `CreateAdr`: one record, its number, its edges and its target flips, in one
//! transaction (D5, ADR-1636).
//!
//! **THE ROW.** id `yadgar:adr:<uuidv7>` (D42), version 1, the owner and
//! project from `Scope`, the visibility the caller set or the class default
//! (ADR-1672, ADR-1818), the number from the estate counter (ADR-1636), and
//! `fields_sha256` (AO8). Every check that needs no store runs before any
//! connection (`validate`).
//!
//! **ONE TRANSACTION AT REPEATABLE READ, IN THIS ORDER** (the plan's "Lock
//! order"):
//! 1. The idempotency claim (`yadgar-store`'s unit, ADR-1620). A committed key
//!    replays its first answer and re-runs nothing (D9).
//! 2. The counter row (`supersede::allocate`), the first lock any create
//!    takes. NO PLAIN READ COMES BEFORE IT: under MariaDB 11.8's
//!    `innodb_snapshot_isolation` a read view opened before the counter wait
//!    would turn the two-creators race into error 1020, not the
//!    `FAILED_PRECONDITION` the plan states.
//! 3. The targets, read without a lock, then locked in id order and
//!    re-checked, their visibility included (`supersede::lock_targets`,
//!    ADR-1884).
//! 4. For an ACCEPTED record, the guarded flips (`supersede::flip`).
//! 5. The row, then the edges.
//! 6. The claim's answer, then commit.
//!
//! A refusal returns before `record`, so its claim, counter step and every
//! write roll back with it: a refused or rolled-back create consumes no number
//! and leaves its key fresh. A deadlock (1213) runs the whole transaction
//! again, at most three times, then answers `UNAVAILABLE` (ADR-1616). So does
//! error 1020 (`txn::Fail`).
//!
//! The other three writes sit beside it: `transition`, `update` and `delete`
//! (stage S5), with what they share in `own` (the claim, the write predicate
//! and the one refusal text). Each locks every row it changes in ONE statement
//! in ascending `id` (`supersede::lock_set`).

use prost::Message as _;
use tonic::Status;
use yadgar_dial::Deadline;
use yadgar_store::idem::{self, Claim, ClaimTable, Claimed};

use crate::boot::Seed;
use crate::pb::yadgar::adr::v1::{AdrStatus, CreateAdrRequest, CreateAdrResponse};
use crate::read::{columns, row_to_meta};
use crate::service::AdrDb;
use crate::txn::{self, Fail, Held, Retry};

mod delete;
mod own;
mod supersede;
mod transition;
mod update;
mod validate;

pub use delete::DELETE_ADR;
pub use own::{ILLEGAL_MOVE, NOT_PROPOSED, WRITE_REFUSED};
pub use supersede::{TARGET_REFUSED, VISIBILITY_REFUSED};
pub use transition::TRANSITION_ADR;
pub use update::{MASKABLE, UPDATE_ADR};
pub use validate::{MAX_KEY_BYTES, MAX_SUPERSEDES, MAX_TEXT_BYTES};

use validate::Create;

/// The claim table (`schema.rs`, migration 4).
pub const CLAIM_TABLE: &str = "adr_write";

/// The rpc name a create's claim records (D9).
pub const CREATE_ADR: &str = "CreateAdr";

impl AdrDb {
    pub(crate) async fn create(
        &self,
        req: CreateAdrRequest,
        deadline: Deadline,
    ) -> Result<CreateAdrResponse, Status> {
        let call = validate::check(&req)?;
        let mut held = txn::acquire(&self.pool, deadline).await?;
        let mut retry = Retry::new(deadline);
        loop {
            match once(&mut held, &call, self.config.seed).await {
                Ok(response) => return Ok(response),
                Err(Fail::Answer(status)) => return Err(status),
                Err(Fail::Deadlock(e)) => retry.again(&e)?,
            }
        }
    }
}

/// One attempt, in one transaction.
async fn once(held: &mut Held, call: &Create<'_>, seed: Seed) -> Result<CreateAdrResponse, Fail> {
    let (scope, adr) = (call.scope, call.adr);
    let table = ClaimTable::new(CLAIM_TABLE)?;
    let claim = Claim {
        project_id: &scope.project_id,
        user_id: &scope.user_id,
        key: call.key,
        rpc: CREATE_ADR,
        caller: None,
    };
    let mut tx = held.begin().await?;

    // 1. The claim.
    match idem::claim(&mut tx, &table, &claim, &call.payload).await? {
        Claimed::Fresh => {}
        Claimed::Replay(stored) => {
            tx.rollback().await?;
            return CreateAdrResponse::decode(stored.as_slice()).map_err(|e| {
                tracing::error!(error = %e, "adr-db stored a create answer it cannot decode");
                Fail::Answer(Status::internal("storage error"))
            });
        }
        Claimed::Differs => return Err(Status::invalid_argument(idem::DIFFERENT_REQUEST).into()),
        Claimed::DifferentOperation => {
            return Err(Status::invalid_argument(idem::DIFFERENT_OPERATION).into())
        }
    }

    // 2. The number.
    let number = supersede::allocate(&mut tx, seed).await?;

    // 3 and 4. The targets, and their flips when this record is ACCEPTED.
    supersede::lock_targets(&mut tx, scope, call.visibility, &adr.supersedes).await?;
    if adr.status == AdrStatus::Accepted as i32 {
        supersede::flip(&mut tx, scope, &adr.supersedes).await?;
    }

    // 5. The row, then the edges.
    let id = format!("yadgar:adr:{}", uuid::Uuid::now_v7());
    insert(&mut tx, call, &id, number).await?;
    supersede::edges(&mut tx, &id, &adr.supersedes).await?;

    // 6. The answer, recorded on the claim, then commit.
    // AUDIT: `columns` is this crate's fixed column list; the id is bound.
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM adr WHERE id = ?",
        columns()
    )))
    .bind(&id)
    .fetch_one(&mut *tx)
    .await?;
    let response = CreateAdrResponse {
        meta: Some(row_to_meta(&row)?),
        number,
    };
    idem::record(&mut tx, &table, &claim, &response.encode_to_vec()).await?;
    tx.commit().await?;
    Ok(response)
}

async fn insert(
    tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    call: &Create<'_>,
    id: &str,
    number: u32,
) -> Result<(), Fail> {
    let (scope, adr) = (call.scope, call.adr);
    sqlx::query(
        "INSERT INTO adr (id, version, project_id, owner_user_id, team_id, visibility,
                          created_by, updated_by, number, title, status, decided_on,
                          decision, context, rationale, consequences, revisit_trigger,
                          alternatives_rejected, subsystem, legacy_supersedes, fields_sha256)
         VALUES (?, 1, ?, ?, '', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(&scope.project_id)
    .bind(&scope.user_id)
    .bind(call.visibility as i8)
    .bind(&scope.user_id)
    .bind(&scope.user_id)
    .bind(number)
    .bind(&adr.title)
    .bind(adr.status as i8)
    .bind(&adr.decided_on)
    .bind(&adr.decision)
    .bind(&adr.context)
    .bind(&adr.rationale)
    .bind(&adr.consequences)
    .bind(&adr.revisit_trigger)
    .bind(&call.alternatives_json)
    .bind(&call.subsystem)
    .bind(&call.legacy_json)
    .bind(&call.sha[..])
    .execute(&mut **tx)
    .await?;
    Ok(())
}
