//! `GetAdr`, and the one place a row becomes an `Adr`.
//!
//! By `id` inside the read predicate (`crate::sql::Reach`), or by `number` in
//! the exact project of `Scope.project_id`: a number is unique across the
//! estate (ADR-1636), but a lookup by number answers only inside the caller's
//! project. `superseded_by` is derived in the same read transaction from the
//! edges whose superseding record is live and ACCEPTED or SUPERSEDED (Q6 (a),
//! ADR-1636), never stored.
//!
//! A row out of reach, deleted or absent is `NOT_FOUND` with ONE text
//! ([`NOT_FOUND`]): the answer never tells them apart (the error table).

use sqlx::mysql::MySqlRow;
use sqlx::{MySql, Row as _, Transaction};
use tonic::Status;
use yadgar_dial::Deadline;

use crate::pb::yadgar::adr::v1::get_adr_request::Key;
use crate::pb::yadgar::adr::v1::{Adr, AdrStatus, GetAdrRequest, GetAdrResponse};
use crate::pb::yadgar::common::v1::Meta;
use crate::service::AdrDb;
use crate::sql::status::internal;
use crate::sql::{scope_of, Reach};
use crate::txn;

/// The one text for an unknown, unseen or deleted record.
pub const NOT_FOUND: &str = "no such adr in this scope";

/// The columns every read selects. Named once, so the reads cannot drift.
pub fn columns() -> &'static str {
    "id, version, project_id, owner_user_id, team_id, visibility, created_by, updated_by, \
     CAST(UNIX_TIMESTAMP(created_at) AS SIGNED) AS created_unix, \
     CAST(UNIX_TIMESTAMP(updated_at) AS SIGNED) AS updated_unix, \
     number, title, status, CAST(decided_on AS CHAR) AS decided_on_text, decision, context, \
     rationale, consequences, revisit_trigger, alternatives_rejected, subsystem, \
     legacy_supersedes, fields_sha256"
}

fn timestamp(row: &MySqlRow, column: &str) -> Result<Option<prost_types::Timestamp>, Status> {
    let seconds: Option<i64> = row.try_get(column).map_err(internal)?;
    Ok(seconds.map(|seconds| prost_types::Timestamp { seconds, nanos: 0 }))
}

/// The `Meta` envelope of one row.
pub fn row_to_meta(row: &MySqlRow) -> Result<Meta, Status> {
    Ok(Meta {
        id: row.try_get("id").map_err(internal)?,
        version: row.try_get("version").map_err(internal)?,
        project_id: row.try_get("project_id").map_err(internal)?,
        owner_user_id: row.try_get("owner_user_id").map_err(internal)?,
        team_id: row.try_get("team_id").map_err(internal)?,
        visibility: row.try_get::<i8, _>("visibility").map_err(internal)? as i32,
        created_by: row.try_get("created_by").map_err(internal)?,
        updated_by: row.try_get("updated_by").map_err(internal)?,
        created_at: timestamp(row, "created_unix")?,
        updated_at: timestamp(row, "updated_unix")?,
        ..Default::default()
    })
}

fn strings(row: &MySqlRow, column: &str) -> Result<Vec<String>, Status> {
    let text: String = row.try_get(column).map_err(internal)?;
    serde_json::from_str(&text).map_err(|e| {
        tracing::error!(error = %e, column, "adr-db stored a list it cannot decode");
        Status::internal("storage error")
    })
}

/// One row, without its edges.
pub fn row_to_adr(row: &MySqlRow) -> Result<Adr, Status> {
    let sha: Option<Vec<u8>> = row.try_get("fields_sha256").map_err(internal)?;
    Ok(Adr {
        meta: Some(row_to_meta(row)?),
        number: row.try_get("number").map_err(internal)?,
        title: row.try_get("title").map_err(internal)?,
        status: row.try_get::<i8, _>("status").map_err(internal)? as i32,
        decided_on: row.try_get("decided_on_text").map_err(internal)?,
        decision: row.try_get("decision").map_err(internal)?,
        context: row.try_get("context").map_err(internal)?,
        rationale: row.try_get("rationale").map_err(internal)?,
        consequences: row.try_get("consequences").map_err(internal)?,
        revisit_trigger: row.try_get("revisit_trigger").map_err(internal)?,
        alternatives_rejected: strings(row, "alternatives_rejected")?,
        subsystem: row.try_get("subsystem").map_err(internal)?,
        legacy_supersedes: strings(row, "legacy_supersedes")?,
        fields_sha256: sha.unwrap_or_default(),
        ..Default::default()
    })
}

/// `supersedes` (the record's own edges) and `superseded_by` (the live
/// ACCEPTED or SUPERSEDED records whose edges point at it), both by id.
async fn edges(tx: &mut Transaction<'_, MySql>, adr: &mut Adr, id: &str) -> Result<(), Status> {
    adr.supersedes = sqlx::query_scalar(
        "SELECT target_id FROM adr_supersedes WHERE adr_id = ? ORDER BY target_id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(internal)?;
    let (accepted, superseded) = (AdrStatus::Accepted as i8, AdrStatus::Superseded as i8);
    // AUDIT: only the two status numbers are interpolated.
    adr.superseded_by = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT e.adr_id FROM adr_supersedes e JOIN adr s ON s.id = e.adr_id \
         WHERE e.target_id = ? AND s.deleted_at IS NULL AND s.status IN ({accepted}, {superseded}) \
         ORDER BY e.adr_id"
    )))
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(internal)?;
    Ok(())
}

impl AdrDb {
    pub(crate) async fn get(
        &self,
        req: GetAdrRequest,
        deadline: Deadline,
    ) -> Result<GetAdrResponse, Status> {
        let scope = scope_of(&req.scope)?;
        let reach = Reach::read(scope, self.config.arm)?;
        let key = req
            .key
            .ok_or_else(|| Status::invalid_argument("GetAdr needs an id or a number"))?;
        let (predicate, binds) = reach.predicate("");
        let by = match key {
            Key::Id(_) => "id = ?",
            Key::Number(_) => "number = ? AND project_id = ?",
        };
        // AUDIT: `columns` and `predicate` hold only this crate's column list
        // and placeholders; every value is bound.
        let sql = format!("SELECT {} FROM adr WHERE {by} AND {predicate}", columns());
        let mut held = txn::acquire(&self.pool, deadline).await?;
        let mut tx = held.begin().await.map_err(internal)?;
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        query = match &key {
            Key::Id(id) => query.bind(id),
            Key::Number(n) => query.bind(n).bind(&scope.project_id),
        };
        for value in binds {
            query = query.bind(value);
        }
        let row = query
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal)?
            .ok_or_else(|| Status::not_found(NOT_FOUND))?;
        let mut adr = row_to_adr(&row)?;
        let id = adr.meta.as_ref().map(|m| m.id.clone()).unwrap_or_default();
        edges(&mut tx, &mut adr, &id).await?;
        tx.commit().await.map_err(internal)?;
        Ok(GetAdrResponse { adr: Some(adr) })
    }
}
