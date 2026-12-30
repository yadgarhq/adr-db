//! The lock order and the retries of the three S5 writes and of a create that
//! meets them (the plan's "Failure semantics"; ADR-1616, ADR-1884).
//!
//! Inside the transaction, after the claim: a non-locking read of every named
//! row, then `SELECT ... FOR UPDATE` of every row the call changes in one
//! statement in ascending `id`, the record itself included, then the flips and
//! the edges. A deadlock (1213) and, under snapshot isolation, a changed row
//! (1020, `ER_CHECKREAD`) run the whole transaction again, at most three
//! times, then answer `UNAVAILABLE`.

mod support;

use std::sync::Arc;

use support::*;
use tonic::{Code, Status};

fn code<T>(r: &Result<T, Status>) -> Code {
    r.as_ref().map_or_else(Status::code, |_| Code::Ok)
}

/// Given ACCEPTED T and, 50 times, a concurrent pair of a `CreateAdr`
/// superseding `[T]` and a `TransitionAdr` that flips T (via another PROPOSED
/// record superseding T; fresh T each round), then every call ends in success
/// or `FAILED_PRECONDITION`, exactly one call per round flips T, and none ends
/// `INTERNAL` or `UNAVAILABLE`: MariaDB 1020 under snapshot isolation is
/// retried like 1213 (ADR-1884).
#[tokio::test]
async fn a_create_and_a_transition_race_for_one_target_fifty_times() {
    let w = World::fresh("adr_db_lock_order_one_target").await;
    let db = Arc::new(w.with(ENFORCING_SEED_1));
    for round in 0..50 {
        let (t, _) = create(&db, scope(A, P), valid(&format!("t{round}"))).await;
        let (s, _) = create(&db, scope(A, P), superseding("s", PROPOSED, &[&t])).await;
        let creator = {
            let (db, t) = (db.clone(), t.clone());
            tokio::spawn(async move {
                try_create(&db, scope(A, P), superseding("c", ACCEPTED, &[&t])).await
            })
        };
        let mover = {
            let db = db.clone();
            tokio::spawn(async move { try_transition(&db, scope(A, P), &s, 1, ACCEPTED).await })
        };
        let codes = [
            code(&creator.await.expect("task")),
            code(&mover.await.expect("task")),
        ];
        for c in codes {
            assert!(
                matches!(c, Code::Ok | Code::FailedPrecondition),
                "round {round}: {codes:?}"
            );
        }
        assert_eq!(
            codes.iter().filter(|c| **c == Code::Ok).count(),
            1,
            "round {round}: exactly one call flips T: {codes:?}"
        );
        assert_eq!(
            w.status_version(&t).await,
            (SUPERSEDED as i8, 2),
            "round {round}"
        );
    }
}

/// Given ACCEPTED A and B and, 50 times, a concurrent pair of a create
/// superseding `[A, B]` and a transition to ACCEPTED of a PROPOSED record
/// superseding `[B, A]` (fresh A and B each round), then every call ends in
/// success or `FAILED_PRECONDITION`, exactly one call per round flips A and B,
/// and none ends `UNAVAILABLE` or `INTERNAL`.
#[tokio::test]
async fn a_create_and_a_transition_race_for_two_targets_in_opposite_order_fifty_times() {
    let w = World::fresh("adr_db_lock_order_two_targets").await;
    let db = Arc::new(w.with(ENFORCING_SEED_1));
    for round in 0..50 {
        let (a, _) = create(&db, scope(A, P), valid(&format!("a{round}"))).await;
        let (b, _) = create(&db, scope(A, P), valid(&format!("b{round}"))).await;
        let (s, _) = create(&db, scope(A, P), superseding("s", PROPOSED, &[&b, &a])).await;
        let creator = {
            let (db, a, b) = (db.clone(), a.clone(), b.clone());
            tokio::spawn(async move {
                try_create(&db, scope(A, P), superseding("c", ACCEPTED, &[&a, &b])).await
            })
        };
        let mover = {
            let db = db.clone();
            tokio::spawn(async move { try_transition(&db, scope(A, P), &s, 1, ACCEPTED).await })
        };
        let codes = [
            code(&creator.await.expect("task")),
            code(&mover.await.expect("task")),
        ];
        for c in codes {
            assert!(
                matches!(c, Code::Ok | Code::FailedPrecondition),
                "round {round}: {codes:?}"
            );
        }
        assert_eq!(
            codes.iter().filter(|c| **c == Code::Ok).count(),
            1,
            "round {round}: exactly one call flips A and B: {codes:?}"
        );
        for id in [&a, &b] {
            assert_eq!(
                w.status_version(id).await,
                (SUPERSEDED as i8, 2),
                "round {round}"
            );
        }
    }
}

/// A side transaction flips T and holds the row. The call has read T as
/// ACCEPTED, so its `FOR UPDATE` waits. When the side transaction commits, the
/// engine raises 1020 for the call's stale read. The call runs again, reads T
/// as SUPERSEDED and ends `FAILED_PRECONDITION`, never `INTERNAL` (the
/// adr-db#16 review, yaadgaar #745).
async fn lose_to_a_committed_flip(
    w: &World,
    t: &str,
    call: impl std::future::Future<Output = Result<(), Status>> + Send + 'static,
) -> Status {
    let mut side = w.pool.begin().await.expect("side transaction");
    sqlx::query("UPDATE adr SET status = 3, version = version + 1 WHERE id = ?")
        .bind(t)
        .execute(&mut *side)
        .await
        .expect("flip T and hold it");
    let racer = tokio::spawn(call);
    w.wait_for_row_lock_waits(1).await;
    side.commit().await.expect("commit the flip");
    racer
        .await
        .expect("task")
        .expect_err("T is SUPERSEDED when the call reads it again")
}

#[tokio::test]
async fn a_create_that_loses_to_a_flip_after_its_read_ends_failed_precondition() {
    let w = World::fresh("adr_db_lock_order_create_loses").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let db = Arc::new(w.with(ENFORCING_SEED_1));
    let target = t.clone();
    let err = lose_to_a_committed_flip(&w, &t, async move {
        try_create(&db, scope(A, P), superseding("c", ACCEPTED, &[&target]))
            .await
            .map(|_| ())
    })
    .await;
    assert_eq!(err.code(), Code::FailedPrecondition, "{err:?}");
    assert_eq!(w.status_version(&t).await, (SUPERSEDED as i8, 2));
    assert_eq!(w.count("adr_supersedes").await, 0);
    assert_eq!(
        w.counter().await,
        Some(1),
        "the lost create keeps no number"
    );
}

#[tokio::test]
async fn a_transition_that_loses_to_a_flip_after_its_read_ends_failed_precondition() {
    let w = World::fresh("adr_db_lock_order_transition_loses").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (s, _) = create(&w.db, scope(A, P), superseding("s", PROPOSED, &[&t])).await;
    let db = Arc::new(w.with(ENFORCING_SEED_1));
    let id = s.clone();
    let err = lose_to_a_committed_flip(&w, &t, async move {
        try_transition(&db, scope(A, P), &id, 1, ACCEPTED)
            .await
            .map(|_| ())
    })
    .await;
    assert_eq!(err.code(), Code::FailedPrecondition, "{err:?}");
    assert_eq!(w.status_version(&s).await, (PROPOSED as i8, 1));
    assert_eq!(w.status_version(&t).await, (SUPERSEDED as i8, 2));
}

/// The same race for an update that points R at a target a side transaction
/// flips.
#[tokio::test]
async fn an_update_that_loses_to_a_flip_after_its_read_ends_failed_precondition() {
    let w = World::fresh("adr_db_lock_order_update_loses").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let db = Arc::new(w.with(ENFORCING_SEED_1));
    let (id, target) = (r.clone(), t.clone());
    let err = lose_to_a_committed_flip(&w, &t, async move {
        let sent = yadgar_adr_db::pb::yadgar::adr::v1::Adr {
            supersedes: vec![target],
            ..Default::default()
        };
        try_update(&db, scope(A, P), &id, 1, sent, &["supersedes"])
            .await
            .map(|_| ())
    })
    .await;
    assert_eq!(err.code(), Code::FailedPrecondition, "{err:?}");
    assert!(w.edges_of(&r).await.is_empty());
    assert_eq!(w.status_version(&r).await, (PROPOSED as i8, 1));
}

/// The hook: a trigger raises the engine error `errno` while a MyISAM
/// countdown (which no rollback undoes) is above zero.
async fn force_error_on_update(w: &World, errno: u32, sqlstate: &str, times: u32) {
    w.exec("CREATE TABLE adr_db_hook (n INT NOT NULL) ENGINE=MyISAM")
        .await;
    sqlx::query("INSERT INTO adr_db_hook (n) VALUES (?)")
        .bind(times)
        .execute(&w.pool)
        .await
        .expect("countdown");
    w.exec(&format!(
        "CREATE TRIGGER forced_error BEFORE UPDATE ON adr FOR EACH ROW \
         BEGIN \
           UPDATE adr_db_hook SET n = n - 1 WHERE n > 0; \
           IF ROW_COUNT() > 0 THEN \
             SIGNAL SQLSTATE '{sqlstate}' SET MYSQL_ERRNO = {errno}, MESSAGE_TEXT = 'forced'; \
           END IF; \
         END"
    ))
    .await;
}

/// Error 1020 is retried like 1213: three of them, then the fourth attempt
/// commits once; four, and the call answers `UNAVAILABLE` with nothing left.
#[tokio::test]
async fn error_1020_is_retried_three_times_for_each_write() {
    let w = World::fresh("adr_db_lock_order_1020_three").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (s, _) = create(&w.db, scope(A, P), superseding("s", PROPOSED, &[&t])).await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let (d, _) = create(&w.db, scope(A, P), with_status("d", PROPOSED)).await;
    force_error_on_update(&w, 1020, "HY000", 3).await;
    transition(&w.db, scope(A, P), &s, 1, ACCEPTED).await;
    assert_eq!(w.status_version(&s).await, (ACCEPTED as i8, 2));
    assert_eq!(w.status_version(&t).await, (SUPERSEDED as i8, 2));
    w.exec("UPDATE adr_db_hook SET n = 3").await;
    try_update(&w.db, scope(A, P), &r, 1, patch("again"), &["title"])
        .await
        .expect("the fourth attempt");
    assert_eq!(w.status_version(&r).await, (PROPOSED as i8, 2));
    w.exec("UPDATE adr_db_hook SET n = 3").await;
    try_delete(&w.db, scope(A, P), &d, 1).await.expect("delete");
    assert!(w.deleted_and_number(&d).await.0);
}

#[tokio::test]
async fn four_1020_errors_answer_unavailable_and_leave_nothing() {
    let w = World::fresh("adr_db_lock_order_1020_four").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (s, _) = create(&w.db, scope(A, P), superseding("s", PROPOSED, &[&t])).await;
    let before = w.footprint().await;
    force_error_on_update(&w, 1020, "HY000", 4).await;
    let err = try_transition(&w.db, scope(A, P), &s, 1, ACCEPTED)
        .await
        .expect_err("four conflicts");
    assert_eq!(err.code(), Code::Unavailable, "{err:?}");
    assert_eq!(w.footprint().await, before);
    assert_eq!(w.status_version(&s).await, (PROPOSED as i8, 1));
    assert_eq!(w.status_version(&t).await, (ACCEPTED as i8, 1));
}

/// Error 1213 on a transition, the same budget (ADR-1616).
#[tokio::test]
async fn error_1213_is_retried_three_times_on_a_transition_and_four_is_unavailable() {
    let w = World::fresh("adr_db_lock_order_1213").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (s, _) = create(&w.db, scope(A, P), superseding("s", PROPOSED, &[&t])).await;
    force_error_on_update(&w, 1213, "40001", 3).await;
    transition(&w.db, scope(A, P), &s, 1, ACCEPTED).await;
    assert_eq!(w.status_version(&t).await, (SUPERSEDED as i8, 2));
    let (u, _) = create(&w.db, scope(A, P), superseding("u", PROPOSED, &[&s])).await;
    w.exec("UPDATE adr_db_hook SET n = 4").await;
    let err = try_transition(&w.db, scope(A, P), &u, 1, ACCEPTED)
        .await
        .expect_err("four deadlocks");
    assert_eq!(err.code(), Code::Unavailable, "{err:?}");
    assert_eq!(w.status_version(&u).await, (PROPOSED as i8, 1));
    assert_eq!(w.status_version(&s).await, (ACCEPTED as i8, 2));
}

/// Whether `id` is free of every other transaction's lock: a `NOWAIT` locking
/// read on a connection of its own.
async fn is_unlocked(w: &World, id: &str) -> bool {
    let mut probe = w.pool.begin().await.expect("probe transaction");
    let free = sqlx::query("SELECT id FROM adr WHERE id = ? FOR UPDATE NOWAIT")
        .bind(id)
        .fetch_all(&mut *probe)
        .await
        .is_ok();
    probe.rollback().await.expect("rollback the probe");
    free
}

/// The ids sorted ascending, as the lock statement takes them.
fn ascending(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

/// A transition locks the record and its targets in one statement in ascending
/// `id`. A side transaction holds the lowest id, the call waits on it, and
/// the higher ids are still free: a call that locked the record first, or the
/// targets in the request's order, would hold one of them while it waits.
#[tokio::test]
async fn a_transition_locks_its_rows_in_ascending_id_and_holds_none_while_it_waits() {
    let w = World::fresh("adr_db_lock_order_transition").await;
    let (a, _) = create(&w.db, scope(A, P), valid("a")).await;
    let (b, _) = create(&w.db, scope(A, P), valid("b")).await;
    let (s, _) = create(&w.db, scope(A, P), superseding("s", PROPOSED, &[&b, &a])).await;
    let ids = ascending(vec![a.clone(), b.clone(), s.clone()]);
    let mut side = w.pool.begin().await.expect("side transaction");
    sqlx::query("SELECT id FROM adr WHERE id = ? FOR UPDATE")
        .bind(&ids[0])
        .fetch_all(&mut *side)
        .await
        .expect("hold the lowest id");
    let db = Arc::new(w.with(ENFORCING_SEED_1));
    let id = s.clone();
    let call =
        tokio::spawn(async move { try_transition(&db, scope(A, P), &id, 1, ACCEPTED).await });
    w.wait_for_row_lock_waits(1).await;
    for higher in &ids[1..] {
        assert!(
            is_unlocked(&w, higher).await,
            "{higher} is held while the call waits"
        );
    }
    side.rollback().await.expect("release");
    call.await.expect("task").expect("the call completes");
    assert_eq!(w.status_version(&s).await, (ACCEPTED as i8, 2));
}

/// An update locks R and its new targets the same way, a target created after
/// R included: R (the lower id) first, never the target first.
#[tokio::test]
async fn an_update_locks_the_record_before_a_newer_target() {
    let w = World::fresh("adr_db_lock_order_update").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let ids = ascending(vec![r.clone(), t.clone()]);
    assert_eq!(ids[0], r, "R is the lower id");
    let mut side = w.pool.begin().await.expect("side transaction");
    sqlx::query("SELECT id FROM adr WHERE id = ? FOR UPDATE")
        .bind(&r)
        .fetch_all(&mut *side)
        .await
        .expect("hold R");
    let db = Arc::new(w.with(ENFORCING_SEED_1));
    let (id, target) = (r.clone(), t.clone());
    let call = tokio::spawn(async move {
        let sent = yadgar_adr_db::pb::yadgar::adr::v1::Adr {
            supersedes: vec![target],
            ..Default::default()
        };
        try_update(&db, scope(A, P), &id, 1, sent, &["supersedes"]).await
    });
    w.wait_for_row_lock_waits(1).await;
    assert!(
        is_unlocked(&w, &t).await,
        "the target is held while the call waits for R"
    );
    side.rollback().await.expect("release");
    call.await.expect("task").expect("the call completes");
    assert_eq!(w.edges_of(&r).await, vec![t]);
}
