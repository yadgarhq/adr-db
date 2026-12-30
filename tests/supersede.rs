//! Atomic supersede (ADR-1636, AO3 (a)): edges, flips, the new row and the
//! counter step commit together or not at all, and a target must be the
//! caller's own live ACCEPTED record in the same project.

mod support;

use std::sync::Arc;

use support::*;
use tonic::Code;
use yadgar_adr_db::pb::yadgar::adr::v1::Adr;
use yadgar_adr_db::pb::yadgar::common::v1::{Meta, Visibility};

const PRIVATE: i32 = Visibility::Private as i32;
const PROJECT: i32 = Visibility::Project as i32;

#[tokio::test]
async fn an_accepted_create_supersedes_its_target_in_the_same_transaction() {
    let w = World::fresh("adr_db_supersede_accepted").await;
    let (t, _) = create(&w.db, scope(A, P), valid("target")).await;
    assert_eq!(w.status_version(&t).await, (ACCEPTED as i8, 1));
    let r = try_create(
        &w.db,
        scope(A, P),
        superseding("successor", ACCEPTED, &[&t]),
    )
    .await
    .expect("create");
    let s = r.meta.expect("meta").id;
    assert_eq!(r.number, 2);
    assert_eq!(w.status_version(&t).await, (SUPERSEDED as i8, 2));
    let target = get(&w.db, scope(A, P), &t).await;
    assert_eq!(target.status, SUPERSEDED);
    assert_eq!(target.superseded_by, vec![s.clone()]);
    assert_eq!(get(&w.db, scope(A, P), &s).await.supersedes, vec![t]);
}

#[tokio::test]
async fn a_proposed_create_leaves_its_target_accepted() {
    let w = World::fresh("adr_db_supersede_proposed").await;
    let (t, _) = create(&w.db, scope(A, P), valid("target")).await;
    create(&w.db, scope(A, P), superseding("draft", PROPOSED, &[&t])).await;
    assert_eq!(w.status_version(&t).await, (ACCEPTED as i8, 1));
    assert!(get(&w.db, scope(A, P), &t).await.superseded_by.is_empty());
}

/// SUPERSEDED, PROPOSED, deleted, in another project, or unknown: one text,
/// no row, no edge, and the counter unmoved.
#[tokio::test]
async fn a_target_that_is_not_a_live_accepted_record_here_is_refused() {
    let w = World::fresh("adr_db_supersede_refused").await;
    let (old, _) = create(&w.db, scope(A, P), valid("old")).await;
    create(&w.db, scope(A, P), superseding("newer", ACCEPTED, &[&old])).await;
    let (proposed, _) = create(&w.db, scope(A, P), with_status("proposed", PROPOSED)).await;
    let (deleted, _) = create(&w.db, scope(A, P), valid("deleted")).await;
    sqlx::query("UPDATE adr SET deleted_at = CURRENT_TIMESTAMP WHERE id = ?")
        .bind(&deleted)
        .execute(&w.pool)
        .await
        .expect("delete");
    let (foreign, _) = create(&w.db, scope(A, Q), valid("foreign")).await;
    let unknown = "yadgar:adr:00000000-0000-7000-8000-000000000000".to_string();

    let before = w.footprint().await;
    let mut texts = Vec::new();
    for target in [&old, &proposed, &deleted, &foreign, &unknown] {
        let err = try_create(&w.db, scope(A, P), superseding("s", ACCEPTED, &[target]))
            .await
            .expect_err("refused");
        assert_eq!(err.code(), Code::FailedPrecondition, "{target}: {err:?}");
        texts.push(err.message().to_string());
    }
    assert!(texts.iter().all(|t| *t == texts[0]), "{texts:?}");
    assert_eq!(w.footprint().await, before);
}

/// Deterministic: a side transaction holds the counter row `FOR UPDATE`, both
/// racers start and block on it, and only then is it released. Neither racer
/// can have read the target before the other committed.
#[tokio::test]
async fn two_racing_creates_on_one_target_one_wins() {
    let w = World::fresh("adr_db_supersede_race").await;
    let (t, _) = create(&w.db, scope(A, P), valid("target")).await;
    let mut gate = w.pool.begin().await.expect("side transaction");
    sqlx::query("SELECT next_number FROM adr_counter WHERE id = 1 FOR UPDATE")
        .fetch_one(&mut *gate)
        .await
        .expect("hold the counter row");
    let db = Arc::new(w.with(ENFORCING_SEED_1));
    let racers: Vec<_> = (0..2)
        .map(|i| {
            let (db, t) = (db.clone(), t.clone());
            tokio::spawn(async move {
                try_create(
                    &db,
                    scope(A, P),
                    superseding(&format!("s{i}"), ACCEPTED, &[&t]),
                )
                .await
            })
        })
        .collect();
    w.wait_for_counter_waits(2).await;
    gate.rollback().await.expect("release the counter row");
    let mut codes = Vec::new();
    for racer in racers {
        codes.push(match racer.await.expect("task") {
            Ok(_) => Code::Ok,
            Err(e) => e.code(),
        });
    }
    codes.sort_by_key(|c| *c as i32);
    assert_eq!(codes, vec![Code::Ok, Code::FailedPrecondition]);
    assert_eq!(w.count("adr_supersedes").await, 1);
}

#[tokio::test]
async fn three_targets_all_flip() {
    let w = World::fresh("adr_db_supersede_three").await;
    let mut targets = Vec::new();
    for title in ["t1", "t2", "t3"] {
        targets.push(create(&w.db, scope(A, P), valid(title)).await.0);
    }
    let refs: Vec<&str> = targets.iter().map(String::as_str).collect();
    let (s, _) = create(&w.db, scope(A, P), superseding("s", ACCEPTED, &refs)).await;
    for t in &targets {
        let read = get(&w.db, scope(A, P), t).await;
        assert_eq!(read.status, SUPERSEDED, "{t}");
        assert_eq!(read.superseded_by, vec![s.clone()], "{t}");
    }
}

#[tokio::test]
async fn legacy_supersedes_is_stored_verbatim_and_changes_nothing_else() {
    let w = World::fresh("adr_db_supersede_legacy").await;
    let (other, _) = create(&w.db, scope(A, P), valid("other")).await;
    let legacy = "urn:yadgar:ledger:yadgarhq/docs:803".to_string();
    let adr = Adr {
        legacy_supersedes: vec![legacy.clone()],
        ..valid("successor")
    };
    let (s, _) = create(&w.db, scope(A, P), adr).await;
    assert_eq!(
        get(&w.db, scope(A, P), &s).await.legacy_supersedes,
        vec![legacy]
    );
    assert_eq!(w.status_version(&other).await, (ACCEPTED as i8, 1));
    assert_eq!(w.count("adr_supersedes").await, 0);
}

/// Owner-only targets (AO3 (a)): member B cannot supersede A's record, and
/// gets the text an unknown target gets.
#[tokio::test]
async fn a_member_cannot_supersede_another_members_record() {
    let w = World::fresh("adr_db_supersede_member").await;
    let (t, _) = create(&w.db, scope(A, P), valid("a's")).await;
    let unknown = "yadgar:adr:00000000-0000-7000-8000-000000000000";
    let theirs = try_create(&w.db, scope(B, P), superseding("b's", ACCEPTED, &[&t]))
        .await
        .expect_err("not B's");
    let missing = try_create(&w.db, scope(B, P), superseding("b's", ACCEPTED, &[unknown]))
        .await
        .expect_err("unknown");
    assert_eq!(theirs.code(), Code::FailedPrecondition);
    assert_eq!(theirs.message(), missing.message());
    assert_eq!(w.status_version(&t).await, (ACCEPTED as i8, 1));
}

/// `superseded_by` lists a superseder that is itself SUPERSEDED: T is
/// superseded by S, then S by U, and T still names S.
#[tokio::test]
async fn a_superseder_that_is_itself_superseded_stays_listed() {
    let w = World::fresh("adr_db_supersede_chain").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (s, _) = create(&w.db, scope(A, P), superseding("s", ACCEPTED, &[&t])).await;
    let (u, _) = create(&w.db, scope(A, P), superseding("u", ACCEPTED, &[&s])).await;
    assert_eq!(w.status_version(&s).await.0, SUPERSEDED as i8);
    assert_eq!(
        get(&w.db, scope(A, P), &t).await.superseded_by,
        vec![s.clone()]
    );
    assert_eq!(get(&w.db, scope(A, P), &s).await.superseded_by, vec![u]);
}

/// [`superseding`] with a requested visibility.
fn superseding_as(title: &str, visibility: i32, targets: &[&str]) -> Adr {
    Adr {
        meta: Some(Meta {
            visibility,
            ..Default::default()
        }),
        ..superseding(title, ACCEPTED, targets)
    }
}

/// ADR-1884: a supersede edge joins two records of one visibility. A mixed
/// edge is INVALID_ARGUMENT, before any write, and the text does not name
/// the target's visibility. The same-visibility edge still commits.
#[tokio::test]
async fn a_supersede_across_visibilities_is_refused_and_writes_nothing() {
    let w = World::fresh("adr_db_supersede_visibility").await;
    let (private, _) = create(&w.db, scope(A, P), with_visibility("private", PRIVATE)).await;
    let (project, _) = create(&w.db, scope(A, P), with_visibility("project", PROJECT)).await;

    let before = w.footprint().await;
    for (visibility, target) in [(PRIVATE, &project), (PROJECT, &private)] {
        let err = try_create(
            &w.db,
            scope(A, P),
            superseding_as("s", visibility, &[target]),
        )
        .await
        .expect_err("mixed visibility");
        assert_eq!(err.code(), Code::InvalidArgument, "{target}: {err:?}");
        let text = err.message().to_ascii_uppercase();
        assert!(
            !text.contains("PRIVATE") && !text.contains("PROJECT"),
            "the refusal names no visibility: {err:?}"
        );
        assert_eq!(w.footprint().await, before, "{target}: nothing written");
        assert_eq!(w.status_version(target).await, (ACCEPTED as i8, 1));
    }

    for (visibility, target) in [(PRIVATE, &private), (PROJECT, &project)] {
        let (s, _) = create(
            &w.db,
            scope(A, P),
            superseding_as("s", visibility, &[target]),
        )
        .await;
        assert_eq!(get(&w.db, scope(A, P), target).await.superseded_by, vec![s]);
    }
}
