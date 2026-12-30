//! Scopes, records and RPC calls the S3 suites share.

use std::sync::atomic::{AtomicU64, Ordering};

use tonic::{Request, Status};
use yadgar_adr_db::pb::yadgar::adr::v1::adr_db_service_server::AdrDbService as _;
use yadgar_adr_db::pb::yadgar::adr::v1::get_adr_request::Key;
use yadgar_adr_db::pb::yadgar::adr::v1::*;
use yadgar_adr_db::pb::yadgar::common::v1::{Idempotency, Meta, Scope, ScopeProjectClass};
use yadgar_adr_db::service::AdrDb;

use super::World;

/// Two sibling project URNs and two users.
pub const P: &str = "yadgar:project:0192f7a0-0000-7000-8000-00000000000p";
pub const Q: &str = "yadgar:project:0192f7a0-0000-7000-8000-00000000000q";
pub const A: &str = "user-a";
pub const B: &str = "user-b";

pub const PROPOSED: i32 = AdrStatus::Proposed as i32;
pub const ACCEPTED: i32 = AdrStatus::Accepted as i32;
pub const SUPERSEDED: i32 = AdrStatus::Superseded as i32;

/// A class-org scope of `user` in `project`, with an empty read set.
pub fn scope(user: &str, project: &str) -> Scope {
    Scope {
        user_id: user.into(),
        project_id: project.into(),
        project_class: ScopeProjectClass::Org as i32,
        ..Default::default()
    }
}

/// [`scope`] with another class number.
pub fn scope_class(user: &str, project: &str, class: i32) -> Scope {
    Scope {
        project_class: class,
        ..scope(user, project)
    }
}

/// A valid ACCEPTED record: every required field set, visibility unset.
pub fn valid(title: &str) -> Adr {
    Adr {
        title: title.into(),
        status: ACCEPTED,
        decided_on: "2026-12-30".into(),
        context: "c".into(),
        decision: "d".into(),
        rationale: "r".into(),
        alternatives_rejected: vec!["a1".into(), "a2".into()],
        consequences: "q".into(),
        revisit_trigger: "v".into(),
        ..Default::default()
    }
}

/// [`valid`] with a status.
pub fn with_status(title: &str, status: i32) -> Adr {
    Adr {
        status,
        ..valid(title)
    }
}

/// [`valid`] superseding `targets`.
pub fn superseding<S: AsRef<str>>(title: &str, status: i32, targets: &[S]) -> Adr {
    Adr {
        status,
        supersedes: targets.iter().map(|t| t.as_ref().to_string()).collect(),
        ..valid(title)
    }
}

/// [`valid`] with a requested visibility.
pub fn with_visibility(title: &str, visibility: i32) -> Adr {
    Adr {
        meta: Some(Meta {
            visibility,
            ..Default::default()
        }),
        ..valid(title)
    }
}

/// A key no other call in this process has used.
pub fn fresh_key() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("k-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

pub fn create_req(scope: Scope, adr: Adr, key: &str) -> CreateAdrRequest {
    CreateAdrRequest {
        idempotency: Some(Idempotency { key: key.into() }),
        scope: Some(scope),
        adr: Some(adr),
    }
}

/// One `CreateAdr` with a fresh key.
pub async fn try_create(db: &AdrDb, scope: Scope, adr: Adr) -> Result<CreateAdrResponse, Status> {
    try_create_keyed(db, scope, adr, &fresh_key()).await
}

pub async fn try_create_keyed(
    db: &AdrDb,
    scope: Scope,
    adr: Adr,
    key: &str,
) -> Result<CreateAdrResponse, Status> {
    db.create_adr(Request::new(create_req(scope, adr, key)))
        .await
        .map(|r| r.into_inner())
}

/// One `CreateAdr` that must succeed: `(id, number)`.
pub async fn create(db: &AdrDb, scope: Scope, adr: Adr) -> (String, u32) {
    let r = try_create(db, scope, adr).await.expect("create");
    (r.meta.expect("meta").id, r.number)
}

pub async fn try_get(db: &AdrDb, scope: Scope, key: Key) -> Result<Adr, Status> {
    db.get_adr(Request::new(GetAdrRequest {
        scope: Some(scope),
        key: Some(key),
    }))
    .await
    .map(|r| r.into_inner().adr.expect("adr"))
}

pub async fn get(db: &AdrDb, scope: Scope, id: &str) -> Adr {
    try_get(db, scope, Key::Id(id.into())).await.expect("get")
}

pub fn by_id(id: &str) -> Key {
    Key::Id(id.into())
}

pub fn by_number(n: u32) -> Key {
    Key::Number(n)
}

impl World {
    /// Rows in `table`.
    pub async fn count(&self, table: &str) -> i64 {
        // AUDIT: `table` is a literal at every call site in this test target.
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
            .fetch_one(&self.pool)
            .await
            .expect("count")
    }

    /// The counter row's `next_number`, if the row exists.
    pub async fn counter(&self) -> Option<u32> {
        sqlx::query_scalar("SELECT next_number FROM adr_counter WHERE id = 1")
            .fetch_optional(&self.pool)
            .await
            .expect("counter")
    }

    /// Put the counter row at `n`, as a seeded pod would have left it.
    pub async fn set_counter(&self, n: u32) {
        sqlx::query("INSERT INTO adr_counter (id, next_number) VALUES (1, ?)")
            .bind(n)
            .execute(&self.pool)
            .await
            .expect("counter row");
    }

    /// `(status, version)` of one row, read past every predicate.
    pub async fn status_version(&self, id: &str) -> (i8, u64) {
        sqlx::query_as("SELECT status, version FROM adr WHERE id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .expect("row")
    }

    /// The stored visibility of one row.
    pub async fn visibility(&self, id: &str) -> i8 {
        sqlx::query_scalar("SELECT visibility FROM adr WHERE id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .expect("row")
    }

    /// Run one statement on the pool (a test's own write or hook).
    pub async fn exec(&self, sql: &str) {
        // AUDIT: `sql` is a literal at every call site in this test target.
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
            .execute(&self.pool)
            .await
            .expect("test statement");
    }

    /// Wait until `n` statements on this test's database are executing a write
    /// to the counter row: with the row held `FOR UPDATE`, each one waits.
    pub async fn wait_for_counter_waits(&self, n: i64) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM information_schema.PROCESSLIST \
                 WHERE DB = DATABASE() AND ID <> CONNECTION_ID() \
                 AND COMMAND IN ('Query', 'Execute') AND INFO LIKE '% adr_counter %'",
            )
            .fetch_one(&self.pool)
            .await
            .expect("lock waits");
            if waiting >= n {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{waiting} of {n} counter writes were waiting after 30 s"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// Rows, edges, claims and the counter: what a refused write must leave.
    pub async fn footprint(&self) -> (i64, i64, i64, Option<u32>) {
        (
            self.count("adr").await,
            self.count("adr_supersedes").await,
            self.count("adr_write").await,
            self.counter().await,
        )
    }
}

/// The real binary, booted with the cleartext environment and `overrides`
/// applied: `Some` sets a variable, `None` removes it. The database is created
/// only when `create_db` is true: a refused boot never reaches the engine.
pub async fn boot_with(
    db_name: &str,
    create_db: bool,
    overrides: &[(&str, Option<&str>)],
) -> super::Booted {
    super::assert_test_db_name(db_name);
    if create_db {
        super::fresh_boot_database(db_name).await;
    }
    let dir = std::env::temp_dir().join(format!(
        "yadgar-adr-db-knobs-{db_name}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("the fixture directory must be created");
    let mut env = super::boot_cleartext_env(db_name, &dir.join("db-password"));
    for (key, value) in overrides {
        env.retain(|(k, _)| k != key);
        if let Some(value) = value {
            env.push((key.to_string(), value.to_string()));
        }
    }
    super::Booted::start(&env)
}

/// The `Error: ` line a refused boot prints, after it has exited non-zero.
pub fn refusal(booted: &mut super::Booted) -> String {
    let line = booted.wait_for_line("the refusal", super::BOOT_DEADLINE, |l| {
        l.starts_with("Error: ")
    });
    let status = booted.wait_for_exit("after its refusal", super::MARGIN);
    assert!(
        !status.success(),
        "a refused boot exits non-zero: {status:?}"
    );
    line
}

/// The boot log's write-configuration line, then a clean stop.
pub fn write_configuration_line(booted: &mut super::Booted) -> String {
    let line = booted.wait_for_line("the write configuration line", super::BOOT_DEADLINE, |l| {
        l.contains("adr-db write configuration")
    });
    booted.wait_until_listening();
    booted.terminate();
    booted.wait_for_exit("after SIGTERM", super::MARGIN);
    line
}

/// One `ListAdrs` that may fail.
pub async fn try_list(db: &AdrDb, req: ListAdrsRequest) -> Result<ListAdrsResponse, Status> {
    db.list_adrs(Request::new(req))
        .await
        .map(|r| r.into_inner())
}

/// A list request for `scope` with every filter unset.
pub fn list_req(scope: Scope) -> ListAdrsRequest {
    ListAdrsRequest {
        scope: Some(scope),
        ..Default::default()
    }
}

/// One `ListAdrs` that must succeed.
pub async fn list(db: &AdrDb, req: ListAdrsRequest) -> ListAdrsResponse {
    try_list(db, req).await.expect("list")
}

/// The ids of a FULL page, in the order returned.
pub fn ids(page: &ListAdrsResponse) -> Vec<String> {
    page.adrs
        .iter()
        .map(|a| a.meta.as_ref().expect("meta").id.clone())
        .collect()
}

/// The ids of a SUMMARY page, in the order returned.
pub fn summary_ids(page: &ListAdrsResponse) -> Vec<String> {
    page.summaries.iter().map(|s| s.id.clone()).collect()
}

pub const SUMMARY: i32 = AdrListView::Summary as i32;

// ── The S5 writes ──────────────────────────────────────────────────────────

pub const REJECTED: i32 = AdrStatus::Rejected as i32;
pub const UNSPECIFIED: i32 = AdrStatus::Unspecified as i32;

/// One `TransitionAdr` with a fresh key.
pub async fn try_transition(
    db: &AdrDb,
    scope: Scope,
    id: &str,
    expect_version: u64,
    to: i32,
) -> Result<TransitionAdrResponse, Status> {
    try_transition_keyed(db, scope, id, expect_version, to, &fresh_key()).await
}

pub async fn try_transition_keyed(
    db: &AdrDb,
    scope: Scope,
    id: &str,
    expect_version: u64,
    to: i32,
    key: &str,
) -> Result<TransitionAdrResponse, Status> {
    db.transition_adr(Request::new(TransitionAdrRequest {
        idempotency: Some(Idempotency { key: key.into() }),
        scope: Some(scope),
        id: id.into(),
        expect_version,
        to,
    }))
    .await
    .map(|r| r.into_inner())
}

/// One `TransitionAdr` that must succeed.
pub async fn transition(
    db: &AdrDb,
    scope: Scope,
    id: &str,
    expect_version: u64,
    to: i32,
) -> TransitionAdrResponse {
    try_transition(db, scope, id, expect_version, to)
        .await
        .expect("transition")
}

/// One `UpdateAdr` with a fresh key; `paths` is the mask.
pub async fn try_update(
    db: &AdrDb,
    scope: Scope,
    id: &str,
    expect_version: u64,
    adr: Adr,
    paths: &[&str],
) -> Result<UpdateAdrResponse, Status> {
    try_update_keyed(db, scope, id, expect_version, adr, paths, &fresh_key()).await
}

pub async fn try_update_keyed(
    db: &AdrDb,
    scope: Scope,
    id: &str,
    expect_version: u64,
    adr: Adr,
    paths: &[&str],
    key: &str,
) -> Result<UpdateAdrResponse, Status> {
    db.update_adr(Request::new(UpdateAdrRequest {
        idempotency: Some(Idempotency { key: key.into() }),
        scope: Some(scope),
        id: id.into(),
        expect_version,
        adr: Some(adr),
        update_mask: Some(prost_types::FieldMask {
            paths: paths.iter().map(|p| p.to_string()).collect(),
        }),
    }))
    .await
    .map(|r| r.into_inner())
}

/// One `DeleteAdr` with a fresh key.
pub async fn try_delete(
    db: &AdrDb,
    scope: Scope,
    id: &str,
    expect_version: u64,
) -> Result<DeleteAdrResponse, Status> {
    db.delete_adr(Request::new(DeleteAdrRequest {
        idempotency: Some(Idempotency { key: fresh_key() }),
        scope: Some(scope),
        id: id.into(),
        expect_version,
    }))
    .await
    .map(|r| r.into_inner())
}

/// A PROPOSED record at `visibility` superseding `targets`.
pub fn proposed_as(title: &str, visibility: i32, targets: &[&str]) -> Adr {
    Adr {
        meta: Some(Meta {
            visibility,
            ..Default::default()
        }),
        ..superseding(title, PROPOSED, targets)
    }
}

/// An `Adr` that carries only the fields an update mask names.
pub fn patch(title: &str) -> Adr {
    Adr {
        title: title.into(),
        ..Default::default()
    }
}

impl World {
    /// The ids an edge `id -> target` names, sorted.
    pub async fn edges_of(&self, id: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT target_id FROM adr_supersedes WHERE adr_id = ? ORDER BY target_id",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await
        .expect("edges")
    }

    /// The stored digest of one row, read past every predicate.
    pub async fn stored_sha(&self, id: &str) -> Vec<u8> {
        sqlx::query_scalar("SELECT fields_sha256 FROM adr WHERE id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .expect("sha")
    }

    /// Whether the row is soft-deleted, and its number.
    pub async fn deleted_and_number(&self, id: &str) -> (bool, u32) {
        sqlx::query_as("SELECT deleted_at IS NOT NULL, number FROM adr WHERE id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await
            .expect("row")
    }

    /// Wait until `n` locking reads (`... FOR UPDATE`) of this test's database
    /// have been executing for 300 ms. A locking read that nothing blocks runs
    /// in microseconds, so one still running after 300 ms waits for a row lock
    /// that a side transaction holds. (`INNODB_TRX` does not list every waiter
    /// on MariaDB 11.8, so the process list is the evidence.)
    pub async fn wait_for_row_lock_waits(&self, n: i64) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM information_schema.PROCESSLIST \
                 WHERE DB = DATABASE() AND ID <> CONNECTION_ID() \
                 AND COMMAND IN ('Query', 'Execute') AND INFO LIKE '% FOR UPDATE' \
                 AND TIME_MS >= 300",
            )
            .fetch_one(&self.pool)
            .await
            .expect("row lock waits");
            if waiting >= n {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{waiting} of {n} statements were waiting for a row lock after 30 s"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
}
