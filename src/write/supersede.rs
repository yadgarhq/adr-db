//! The number and the supersede targets, inside the create transaction.
//!
//! **THE COUNTER (ADR-1636, ADR-1651, AO1).** One row for the estate. Seeded:
//! `INSERT ... ON DUPLICATE KEY UPDATE`, so the seed acts only on the INSERT
//! arm. `unseeded`: a plain `UPDATE`; zero rows means no seeded pod has ever
//! counted, and the create fails `FAILED_PRECONDITION` with nothing written.
//! Every create takes the row's exclusive lock and holds it to commit, before
//! any `adr` row lock, so the single row adds no lock cycle.
//!
//! **THE TARGETS (the plan's "Lock order").** First a NON-LOCKING read filtered
//! by project, owner, liveness and ACCEPTED: an id it does not return fails the
//! call with no locking read, because a `FOR UPDATE` that matches nothing
//! leaves a gap lock, and one on another project's row makes a lock wait
//! observable across projects. Then `SELECT ... FOR UPDATE` in ascending id
//! order and a re-check on the locked rows. The flips come before the edges:
//! an edge insert's foreign-key check takes a shared lock on its target.
//! A transition or an update locks its own record in the same statement
//! (`lock_set`), so every row a call changes is locked in ascending id.
//!
//! **ONE VISIBILITY PER EDGE (ADR-1884).** A locked target whose visibility
//! differs from the new record's is `INVALID_ARGUMENT`, and the transaction
//! rolls back with nothing written. Visibility is set at create only (AO15),
//! so no stored edge ever names a record the reader of its other end cannot
//! read. The text names neither visibility.

use sqlx::{MySql, Row as _, Transaction};
use tonic::Status;

use crate::boot::{Seed, SEED_CHART_KEY};
use crate::pb::yadgar::adr::v1::AdrStatus;
use crate::pb::yadgar::common::v1::{Scope, Visibility};
use crate::txn::Fail;

/// One text for a missing, deleted, foreign, not-owned or not-ACCEPTED target.
pub const TARGET_REFUSED: &str =
    "a supersedes target is not a live ACCEPTED record of yours in this project";

/// A target of another visibility (ADR-1884). It names neither visibility.
pub const VISIBILITY_REFUSED: &str =
    "a supersedes target has another visibility than this record: a record may supersede only \
     records of its own visibility (ADR-1884)";

const ACCEPTED: i8 = AdrStatus::Accepted as i8;
const SUPERSEDED: i8 = AdrStatus::Superseded as i8;

/// The next estate number, under the counter row's lock.
pub async fn allocate(tx: &mut Transaction<'_, MySql>, seed: Seed) -> Result<u32, Fail> {
    match seed {
        Seed::At(first) => {
            sqlx::query(
                "INSERT INTO adr_counter (id, next_number) VALUES (1, ?) \
                 ON DUPLICATE KEY UPDATE next_number = next_number + 1",
            )
            .bind(first)
            .execute(&mut **tx)
            .await?;
        }
        Seed::Unseeded => {
            let stepped =
                sqlx::query("UPDATE adr_counter SET next_number = next_number + 1 WHERE id = 1")
                    .execute(&mut **tx)
                    .await?;
            if stepped.rows_affected() == 0 {
                return Err(Status::failed_precondition(format!(
                    "adr-db does not number records yet: {SEED_CHART_KEY} is `unseeded` and no \
                     seeded pod has counted. The cutover sets {SEED_CHART_KEY} (ADR-1651)."
                ))
                .into());
            }
        }
    }
    let number: u32 = sqlx::query_scalar("SELECT next_number FROM adr_counter WHERE id = 1")
        .fetch_one(&mut **tx)
        .await?;
    Ok(number)
}

fn holes(n: usize) -> String {
    vec!["?"; n].join(", ")
}

/// The locked state of the record a write changes, as [`lock_set`] reads it.
pub struct Own {
    /// In `Scope.project_id`, owned by `Scope.user_id`, and not deleted: the
    /// write predicate (ADR-1650). The read set never widens it.
    pub mine: bool,
    pub version: u64,
    pub status: i8,
}

/// Check, then lock, every target. Each must be the caller's own live
/// ACCEPTED record in `Scope.project_id` (AO3 (a)), of `visibility`
/// (ADR-1884).
pub async fn lock_targets(
    tx: &mut Transaction<'_, MySql>,
    scope: &Scope,
    visibility: Visibility,
    targets: &[String],
) -> Result<(), Fail> {
    lock_set(tx, scope, visibility, None, targets)
        .await
        .map(|_| ())
}

/// [`lock_targets`], and the record the call itself changes (`own`), in ONE
/// `SELECT ... ORDER BY id FOR UPDATE`: every row a write changes is locked in
/// ascending `id`, the record included (the plan's "Lock order"). Two
/// statements (the targets, then the record) would take a target above the
/// record first when `UpdateAdr` points a record at a newer target, and
/// deadlock against a concurrent write of that record.
///
/// Returns the locked state of `own`, or `None` when `own` is `None` or the
/// row is gone.
pub async fn lock_set(
    tx: &mut Transaction<'_, MySql>,
    scope: &Scope,
    visibility: Visibility,
    own: Option<&str>,
    targets: &[String],
) -> Result<Option<Own>, Fail> {
    if targets.is_empty() && own.is_none() {
        return Ok(None);
    }
    if !targets.is_empty() {
        // AUDIT: only placeholders and the status number are interpolated.
        let mut seen = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM adr WHERE id IN ({}) AND project_id = ? AND owner_user_id = ? \
             AND deleted_at IS NULL AND status = {ACCEPTED}",
            holes(targets.len())
        )));
        for t in targets {
            seen = seen.bind(t);
        }
        let seen = seen
            .bind(&scope.project_id)
            .bind(&scope.user_id)
            .fetch_one(&mut **tx)
            .await?;
        if seen != targets.len() as i64 {
            return Err(Status::failed_precondition(TARGET_REFUSED).into());
        }
    }
    let wanted = targets.len() + usize::from(own.is_some());
    // AUDIT: only placeholders are interpolated.
    let mut locked = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id, project_id, owner_user_id, status, visibility, version, \
         deleted_at IS NULL AS live FROM adr WHERE id IN ({}) ORDER BY id FOR UPDATE",
        holes(wanted)
    )));
    for t in targets {
        locked = locked.bind(t);
    }
    if let Some(own) = own {
        locked = locked.bind(own);
    }
    let rows = locked.fetch_all(&mut **tx).await?;
    let mut ok = rows.len() == wanted;
    let mut same_visibility = true;
    let mut found = None;
    for row in &rows {
        let id: String = row.try_get("id")?;
        let project: String = row.try_get("project_id")?;
        let owner: String = row.try_get("owner_user_id")?;
        let status: i8 = row.try_get("status")?;
        let live: bool = row.try_get("live")?;
        if own == Some(id.as_str()) {
            found = Some(Own {
                mine: project == scope.project_id && owner == scope.user_id && live,
                version: row.try_get("version")?,
                status,
            });
            continue;
        }
        let stored: i8 = row.try_get("visibility")?;
        ok &= project == scope.project_id && owner == scope.user_id && status == ACCEPTED && live;
        same_visibility &= stored == visibility as i8;
    }
    if !ok {
        return Err(Status::failed_precondition(TARGET_REFUSED).into());
    }
    if !same_visibility {
        return Err(Status::invalid_argument(VISIBILITY_REFUSED).into());
    }
    Ok(found)
}

/// Flip each target to SUPERSEDED, guarded on ACCEPTED: zero rows fails.
pub async fn flip(
    tx: &mut Transaction<'_, MySql>,
    scope: &Scope,
    targets: &[String],
) -> Result<(), Fail> {
    let mut sorted: Vec<&String> = targets.iter().collect();
    sorted.sort_unstable();
    for target in sorted {
        // AUDIT: only the two status numbers are interpolated.
        let flipped = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE adr SET status = {SUPERSEDED}, version = version + 1, updated_by = ? \
             WHERE id = ? AND status = {ACCEPTED}"
        )))
        .bind(&scope.user_id)
        .bind(target)
        .execute(&mut **tx)
        .await?;
        if flipped.rows_affected() == 0 {
            return Err(Status::failed_precondition(TARGET_REFUSED).into());
        }
    }
    Ok(())
}

/// The edges `id -> target`, after the record row exists.
pub async fn edges(
    tx: &mut Transaction<'_, MySql>,
    id: &str,
    targets: &[String],
) -> Result<(), Fail> {
    for target in targets {
        sqlx::query("INSERT INTO adr_supersedes (adr_id, target_id) VALUES (?, ?)")
            .bind(id)
            .bind(target)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
