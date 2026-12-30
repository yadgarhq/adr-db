//! `UpdateAdr`: a PROPOSED record's text, by field mask, owner only
//! (ADR-1649, ADR-1650).
//!
//! **THE MASK.** It may name `title`, `decided_on`, `context`, `decision`,
//! `rationale`, `alternatives_rejected`, `consequences`, `revisit_trigger`,
//! `subsystem`, `supersedes` and `legacy_supersedes`. `status`, `number`,
//! `meta` and every `meta.*` path (visibility is fixed at create, AO15),
//! `superseded_by`, `fields_sha256` and an unknown path are `INVALID_ARGUMENT`,
//! as is an empty mask. A named field is checked as on create, and the record
//! as it stands after the update is checked against the 1 MiB bound.
//!
//! **THE EDGES.** A mask naming `supersedes` replaces the record's edges. Each
//! new target is checked as on create (the caller's own live ACCEPTED record
//! of this project, `FAILED_PRECONDITION`; the same visibility as the record,
//! `INVALID_ARGUMENT`, ADR-1884) and locked in ascending id with the record. No
//! target flips: a PROPOSED record's edges wait for its transition. A refusal
//! rolls the whole transaction back, so the old edges stay.
//!
//! **THE DIGEST.** Every update rewrites `fields_sha256` from the record as it
//! stands after the update, in the same transaction (AO8). When the mask leaves
//! out `supersedes`, the stored edges are digested.
//!
//! **ONE TRANSACTION, IN THIS ORDER.** The claim; the non-locking read; ONE
//! `SELECT ... ORDER BY id FOR UPDATE` of the record and the new targets; a
//! re-check on the locked rows; the row, the edges and the digest; commit.

use prost::Message as _;
use tonic::Status;
use yadgar_dial::Deadline;
use yadgar_store::idem::{self, Claim};

use super::own::{self, PROPOSED};
use super::supersede;
use super::validate::{self, idem_key, json};
use crate::digest::{fields_sha256, Fields};
use crate::pb::yadgar::adr::v1::{Adr, UpdateAdrRequest, UpdateAdrResponse};
use crate::pb::yadgar::common::v1::{Scope, Visibility};
use crate::read::{columns, row_to_adr};
use crate::service::AdrDb;
use crate::sql::scope_of;
use crate::txn::{self, Fail, Held, Retry};

/// The rpc name an update's claim records (D9).
pub const UPDATE_ADR: &str = "UpdateAdr";

/// The paths a mask may name.
pub const MASKABLE: [&str; 11] = [
    "title",
    "decided_on",
    "context",
    "decision",
    "rationale",
    "alternatives_rejected",
    "consequences",
    "revisit_trigger",
    "subsystem",
    "supersedes",
    "legacy_supersedes",
];

/// An update as the transaction needs it, checked.
struct Call<'a> {
    scope: &'a Scope,
    key: &'a str,
    id: &'a str,
    expect_version: u64,
    adr: &'a Adr,
    paths: Vec<&'a str>,
    /// The stored form of `subsystem` when the mask names it.
    subsystem: String,
    /// D9's payload: the request without `idempotency` and `scope`.
    payload: Vec<u8>,
}

impl Call<'_> {
    fn names(&self, path: &str) -> bool {
        self.paths.contains(&path)
    }
}

fn check(req: &UpdateAdrRequest) -> Result<Call<'_>, Status> {
    let scope = scope_of(&req.scope)?;
    let key = idem_key(&req.idempotency)?;
    if req.id.trim().is_empty() {
        return Err(Status::invalid_argument("id is required"));
    }
    let adr = req
        .adr
        .as_ref()
        .ok_or_else(|| Status::invalid_argument("adr is required"))?;
    let mut paths: Vec<&str> = req
        .update_mask
        .as_ref()
        .map(|m| m.paths.iter().map(String::as_str).collect())
        .unwrap_or_default();
    if paths.is_empty() {
        return Err(Status::invalid_argument(
            "update_mask is required and names at least one field",
        ));
    }
    if let Some(path) = paths.iter().find(|p| !MASKABLE.contains(p)) {
        return Err(Status::invalid_argument(format!(
            "update_mask names {:?}, which UpdateAdr cannot change: the module assigns \
             number, status, meta (visibility is fixed at create), superseded_by and \
             fields_sha256, and every other path is unknown",
            validate::echo(path)
        )));
    }
    paths.sort_unstable();
    paths.dedup();
    let subsystem = validate::text(adr, Some(&paths))?;
    let payload = UpdateAdrRequest {
        id: req.id.clone(),
        expect_version: req.expect_version,
        adr: req.adr.clone(),
        update_mask: req.update_mask.clone(),
        ..Default::default()
    }
    .encode_to_vec();
    Ok(Call {
        scope,
        key,
        id: &req.id,
        expect_version: req.expect_version,
        adr,
        paths,
        subsystem,
        payload,
    })
}

impl AdrDb {
    pub(crate) async fn update(
        &self,
        req: UpdateAdrRequest,
        deadline: Deadline,
    ) -> Result<UpdateAdrResponse, Status> {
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

/// The stored record with the masked fields of the request laid over it.
fn merged(mut stored: Adr, call: &Call<'_>, edges: Vec<String>) -> Adr {
    let sent = call.adr;
    if call.names("title") {
        stored.title = sent.title.clone();
    }
    if call.names("decided_on") {
        stored.decided_on = sent.decided_on.clone();
    }
    if call.names("context") {
        stored.context = sent.context.clone();
    }
    if call.names("decision") {
        stored.decision = sent.decision.clone();
    }
    if call.names("rationale") {
        stored.rationale = sent.rationale.clone();
    }
    if call.names("alternatives_rejected") {
        stored.alternatives_rejected = sent.alternatives_rejected.clone();
    }
    if call.names("consequences") {
        stored.consequences = sent.consequences.clone();
    }
    if call.names("revisit_trigger") {
        stored.revisit_trigger = sent.revisit_trigger.clone();
    }
    if call.names("subsystem") {
        stored.subsystem = call.subsystem.clone();
    }
    if call.names("legacy_supersedes") {
        stored.legacy_supersedes = sent.legacy_supersedes.clone();
    }
    stored.supersedes = edges;
    stored
}

/// One attempt, in one transaction.
async fn once(held: &mut Held, call: &Call<'_>) -> Result<UpdateAdrResponse, Fail> {
    let scope = call.scope;
    let table = own::claim_table()?;
    let claim = Claim {
        project_id: &scope.project_id,
        user_id: &scope.user_id,
        key: call.key,
        rpc: UPDATE_ADR,
        caller: None,
    };
    let mut tx = held.begin().await?;

    // 1. The claim.
    if let Some(stored) = own::claim(&mut tx, &table, &claim, &call.payload).await? {
        tx.rollback().await?;
        return own::replayed(&stored);
    }

    // 2. The non-locking read: the record under the write predicate. Only a
    //    PROPOSED record is edited, and only its owner learns that it is not.
    let seen = own::read_mine(&mut tx, scope, call.id, call.expect_version).await?;
    if seen.status != PROPOSED {
        return Err(own::not_proposed());
    }

    // 3. The record and the new targets, locked in ascending id, re-checked.
    let replaces = call.names("supersedes");
    let new_edges: &[String] = if replaces { &call.adr.supersedes } else { &[] };
    let visibility =
        Visibility::try_from(i32::from(seen.visibility)).unwrap_or(Visibility::Unspecified);
    let locked = supersede::lock_set(&mut tx, scope, visibility, Some(call.id), new_edges).await?;
    let record = own::locked(locked, call.expect_version)?;
    if record.status != PROPOSED {
        return Err(own::not_proposed());
    }

    // 4. The record as it stands after the update. The row is read with a
    //    locking read: the latest committed text, never an older snapshot's.
    // AUDIT: `columns` is this crate's fixed column list; the id is bound.
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM adr WHERE id = ? FOR UPDATE",
        columns()
    )))
    .bind(call.id)
    .fetch_one(&mut *tx)
    .await?;
    let edges = if replaces {
        call.adr.supersedes.clone()
    } else {
        own::edges(&mut tx, call.id).await?
    };
    let after = merged(row_to_adr(&row)?, call, edges);
    validate::bound(&after, &after.subsystem)?;
    let sha = fields_sha256(&Fields {
        title: &after.title,
        decided_on: &after.decided_on,
        context: &after.context,
        decision: &after.decision,
        rationale: &after.rationale,
        alternatives_rejected: &after.alternatives_rejected,
        consequences: &after.consequences,
        revisit_trigger: &after.revisit_trigger,
        subsystem: &after.subsystem,
        supersedes: &after.supersedes,
        legacy_supersedes: &after.legacy_supersedes,
    });

    // 5. The row, with its digest, then the edges.
    let written = sqlx::query(
        "UPDATE adr SET title = ?, decided_on = ?, context = ?, decision = ?, rationale = ?, \
         alternatives_rejected = ?, consequences = ?, revisit_trigger = ?, subsystem = ?, \
         legacy_supersedes = ?, fields_sha256 = ?, version = version + 1, updated_by = ? \
         WHERE id = ? AND version = ?",
    )
    .bind(&after.title)
    .bind(&after.decided_on)
    .bind(&after.context)
    .bind(&after.decision)
    .bind(&after.rationale)
    .bind(json(&after.alternatives_rejected)?)
    .bind(&after.consequences)
    .bind(&after.revisit_trigger)
    .bind(&after.subsystem)
    .bind(json(&after.legacy_supersedes)?)
    .bind(&sha[..])
    .bind(&scope.user_id)
    .bind(call.id)
    .bind(call.expect_version)
    .execute(&mut *tx)
    .await?;
    if written.rows_affected() != 1 {
        return Err(own::refused());
    }
    if replaces {
        sqlx::query("DELETE FROM adr_supersedes WHERE adr_id = ?")
            .bind(call.id)
            .execute(&mut *tx)
            .await?;
        supersede::edges(&mut tx, call.id, &call.adr.supersedes).await?;
    }

    // 6. The answer, recorded on the claim, then commit.
    let response = UpdateAdrResponse {
        meta: Some(own::meta_of(&mut tx, call.id).await?),
    };
    idem::record(&mut tx, &table, &claim, &response.encode_to_vec()).await?;
    tx.commit().await?;
    Ok(response)
}
