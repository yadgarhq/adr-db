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

use std::collections::HashMap;

use sqlx::mysql::MySqlRow;
use sqlx::{MySql, Row as _, Transaction};
use tonic::Status;
use yadgar_dial::Deadline;

use crate::pb::yadgar::adr::v1::get_adr_request::Key;
use crate::pb::yadgar::adr::v1::{
    Adr, AdrListView, AdrStatus, AdrSummary, GetAdrRequest, GetAdrResponse, ListAdrsRequest,
    ListAdrsResponse,
};
use crate::pb::yadgar::common::v1::Meta;
use crate::service::AdrDb;
use crate::sql::status::internal;
use crate::sql::{scope_of, Reach};
use crate::txn;

/// The page size a caller who sets none gets, and the most any caller gets.
pub const DEFAULT_PAGE: i32 = 50; // ADR-0569-EXCEPTION(CB): the contract's page bounds (D56), not knobs.
pub const MAX_PAGE: i32 = 500; // ADR-0569-EXCEPTION(CB): the contract's page bounds (D56), not knobs.

/// A FULL page stops before it passes this many encoded bytes: the gRPC
/// message limit of 4 MiB (D56). One record is at most 1 MiB (ADR-1636), so a
/// non-empty page always holds at least one.
pub const MAX_PAGE_BYTES: usize = 4 * 1024 * 1024; // ADR-0569-EXCEPTION(CB): the gRPC message limit, not a knob.

/// What a page costs beyond its records: the token field, and each record's
/// field tag and length prefix (at most 1 + 5 bytes).
const TOKEN_ALLOWANCE: usize = 128;
const FRAME_ALLOWANCE: usize = 6;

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

/// The columns a SUMMARY row selects: no prose.
const SUMMARY_COLUMNS: &str = "id, version, number, title, status, \
     CAST(decided_on AS CHAR) AS decided_on_text, subsystem, legacy_supersedes";

/// `(key, value)` pairs from a query that selects two columns, grouped by key
/// in the order the query returned them.
pub(crate) async fn grouped<T>(
    tx: &mut Transaction<'_, MySql>,
    sql: String,
    ids: &[String],
) -> Result<HashMap<String, Vec<T>>, Status>
where
    T: for<'r> sqlx::Decode<'r, MySql> + sqlx::Type<MySql>,
{
    let mut out: HashMap<String, Vec<T>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let holes = vec!["?"; ids.len()].join(", ");
    // AUDIT: `sql` is one of this module's fixed statements with `{holes}` for
    // its one placeholder list; every id is bound.
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.replace("{holes}", &holes)));
    for id in ids {
        query = query.bind(id);
    }
    for row in query.fetch_all(&mut **tx).await.map_err(internal)? {
        let key: String = row.try_get(0).map_err(internal)?;
        let value: T = row.try_get(1).map_err(internal)?;
        out.entry(key).or_default().push(value);
    }
    Ok(out)
}

/// The live ACCEPTED or SUPERSEDED superseders, as [`edges`] reads them.
fn superseders(column: &str) -> String {
    let (accepted, superseded) = (AdrStatus::Accepted as i8, AdrStatus::Superseded as i8);
    format!(
        "SELECT e.target_id, s.{column} FROM adr_supersedes e JOIN adr s ON s.id = e.adr_id \
         WHERE e.target_id IN ({{holes}}) AND s.deleted_at IS NULL \
         AND s.status IN ({accepted}, {superseded}) ORDER BY e.target_id, e.adr_id"
    )
}

fn status_filter(req: &ListAdrsRequest) -> Result<Vec<i8>, Status> {
    let named = |s: i32| {
        AdrStatus::try_from(s)
            .ok()
            .filter(|s| *s != AdrStatus::Unspecified)
            .map(|s| s as i8)
            .ok_or_else(|| Status::invalid_argument(format!("{s} is not an AdrStatus")))
    };
    if req.status.is_some() && !req.statuses.is_empty() {
        return Err(Status::invalid_argument(
            "ListAdrs takes status or statuses, not both",
        ));
    }
    match req.status {
        Some(one) => Ok(vec![named(one)?]),
        None => req.statuses.iter().map(|s| named(*s)).collect(),
    }
}

fn page_size(requested: i32) -> usize {
    match requested {
        n if n <= 0 => DEFAULT_PAGE as usize,
        n if n > MAX_PAGE => MAX_PAGE as usize,
        n => n as usize,
    }
}

impl AdrDb {
    /// `ListAdrs`: the read predicate of [`GetAdr`](Self::get), a status
    /// filter, and keyset paging on `id`.
    ///
    /// One more row than the page is read, to learn whether a next page
    /// exists. A FULL page also stops before it passes [`MAX_PAGE_BYTES`], and
    /// its token is then the last id it holds (D56).
    pub(crate) async fn list(
        &self,
        req: ListAdrsRequest,
        deadline: Deadline,
    ) -> Result<ListAdrsResponse, Status> {
        let scope = scope_of(&req.scope)?;
        let reach = Reach::read(scope, self.config.arm)?;
        let statuses = status_filter(&req)?;
        let summary = match AdrListView::try_from(req.view) {
            Ok(AdrListView::Unspecified) => false,
            Ok(AdrListView::Summary) => true,
            Err(_) => {
                return Err(Status::invalid_argument(format!(
                    "{} is not an AdrListView",
                    req.view
                )))
            }
        };
        let size = page_size(req.page_size);

        let (predicate, binds) = reach.predicate("");
        let mut sql = format!(
            "SELECT {} FROM adr WHERE {predicate}",
            if summary { SUMMARY_COLUMNS } else { columns() }
        );
        if !statuses.is_empty() {
            sql.push_str(&format!(
                " AND status IN ({})",
                vec!["?"; statuses.len()].join(", ")
            ));
        }
        if !req.page_token.is_empty() {
            // Keyset, not OFFSET: the id is a UUIDv7 URN, so a boundary is a
            // value, and a row is neither skipped nor repeated when the set
            // changes between pages.
            sql.push_str(" AND id > ?");
        }
        sql.push_str(" ORDER BY id LIMIT ?");
        // AUDIT: the interpolations are this crate's column lists, the
        // predicate and a count of `?`; every value is bound.
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        for value in binds {
            query = query.bind(value);
        }
        for status in &statuses {
            query = query.bind(*status);
        }
        if !req.page_token.is_empty() {
            query = query.bind(&req.page_token);
        }
        query = query.bind(size as i64 + 1);

        let mut held = txn::acquire(&self.pool, deadline).await?;
        let mut tx = held.begin().await.map_err(internal)?;
        let mut rows = query.fetch_all(&mut *tx).await.map_err(internal)?;
        let more = rows.len() > size;
        rows.truncate(size);
        let ids = rows
            .iter()
            .map(|r| r.try_get("id").map_err(internal))
            .collect::<Result<Vec<String>, _>>()?;

        let mut response = if summary {
            summary_page(&mut tx, &rows, &ids).await?
        } else {
            full_page(&mut tx, &rows, &ids).await?
        };
        tx.commit().await.map_err(internal)?;
        // The token is the last id the page holds; a page cut short by bytes
        // has a next page even when no further row was read.
        let kept = response.adrs.len().max(response.summaries.len());
        if kept > 0 && (more || kept < ids.len()) {
            response.next_page_token = ids[kept - 1].clone();
        }
        Ok(response)
    }
}

/// The SUMMARY rows of one page, with the numbers of both edge directions.
async fn summary_page(
    tx: &mut Transaction<'_, MySql>,
    rows: &[MySqlRow],
    ids: &[String],
) -> Result<ListAdrsResponse, Status> {
    let mut supersedes = grouped::<u32>(
        tx,
        "SELECT e.adr_id, t.number FROM adr_supersedes e JOIN adr t ON t.id = e.target_id \
         WHERE e.adr_id IN ({holes}) ORDER BY e.adr_id, e.target_id"
            .into(),
        ids,
    )
    .await?;
    let mut superseded_by = grouped::<u32>(tx, superseders("number"), ids).await?;
    let mut response = ListAdrsResponse::default();
    for (row, id) in rows.iter().zip(ids) {
        response.summaries.push(AdrSummary {
            id: id.clone(),
            version: row.try_get("version").map_err(internal)?,
            number: row.try_get("number").map_err(internal)?,
            title: row.try_get("title").map_err(internal)?,
            status: row.try_get::<i8, _>("status").map_err(internal)? as i32,
            decided_on: row.try_get("decided_on_text").map_err(internal)?,
            subsystem: row.try_get("subsystem").map_err(internal)?,
            supersedes_numbers: supersedes.remove(id).unwrap_or_default(),
            superseded_by_numbers: superseded_by.remove(id).unwrap_or_default(),
            legacy_supersedes: strings(row, "legacy_supersedes")?,
        });
    }
    Ok(response)
}

/// The FULL records of one page, cut before the page passes [`MAX_PAGE_BYTES`].
async fn full_page(
    tx: &mut Transaction<'_, MySql>,
    rows: &[MySqlRow],
    ids: &[String],
) -> Result<ListAdrsResponse, Status> {
    let mut supersedes = grouped::<String>(
        tx,
        "SELECT adr_id, target_id FROM adr_supersedes WHERE adr_id IN ({holes}) \
         ORDER BY adr_id, target_id"
            .into(),
        ids,
    )
    .await?;
    let mut superseded_by = grouped::<String>(tx, superseders("id"), ids).await?;
    let mut response = ListAdrsResponse::default();
    let mut bytes = TOKEN_ALLOWANCE;
    for (row, id) in rows.iter().zip(ids) {
        let mut adr = row_to_adr(row)?;
        adr.supersedes = supersedes.remove(id).unwrap_or_default();
        adr.superseded_by = superseded_by.remove(id).unwrap_or_default();
        let cost = prost::Message::encoded_len(&adr) + FRAME_ALLOWANCE;
        // A non-empty page always holds one record: it is at most 1 MiB.
        if !response.adrs.is_empty() && bytes + cost > MAX_PAGE_BYTES {
            break;
        }
        bytes += cost;
        response.adrs.push(adr);
    }
    Ok(response)
}
