//! `TransitionAdr` (S5; ADR-1649, ADR-1650, AO5 (a)): PROPOSED to ACCEPTED or
//! REJECTED only. A flip of every supersede target rides the ACCEPTED move in
//! one transaction. The criteria are quoted from § S5 of
//! `plans/the-adr-module.md`.

mod support;

use support::*;
use tonic::Code;

const UNSPEC_AND_UNKNOWN: [i32; 2] = [UNSPECIFIED, 99];

/// Given PROPOSED R, when `TransitionAdr(R, to=ACCEPTED)` runs at R's version,
/// then R reads ACCEPTED, `version` rises by one, and `from` is PROPOSED.
#[tokio::test]
async fn a_proposed_record_transitions_to_accepted() {
    let w = World::fresh("adr_db_transition_accept").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let done = transition(&w.db, scope(A, P), &r, 1, ACCEPTED).await;
    assert_eq!(done.from, PROPOSED);
    assert_eq!(done.meta.expect("meta").version, 2);
    assert!(done.superseded.is_empty());
    let read = get(&w.db, scope(A, P), &r).await;
    assert_eq!(read.status, ACCEPTED);
    assert_eq!(read.meta.expect("meta").version, 2);
}

/// Given PROPOSED R, when it transitions to REJECTED, then R reads REJECTED.
#[tokio::test]
async fn a_proposed_record_transitions_to_rejected() {
    let w = World::fresh("adr_db_transition_reject").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let done = transition(&w.db, scope(A, P), &r, 1, REJECTED).await;
    assert_eq!(done.from, PROPOSED);
    assert_eq!(get(&w.db, scope(A, P), &r).await.status, REJECTED);
}

/// Given ACCEPTED, REJECTED or SUPERSEDED R, when it transitions to any other
/// status, then the call fails `FAILED_PRECONDITION` and R is unchanged.
#[tokio::test]
async fn a_record_that_left_proposed_moves_nowhere() {
    let w = World::fresh("adr_db_transition_illegal").await;
    let (accepted, _) = create(&w.db, scope(A, P), valid("accepted")).await;
    let (rejected, _) = create(&w.db, scope(A, P), with_status("rejected", PROPOSED)).await;
    transition(&w.db, scope(A, P), &rejected, 1, REJECTED).await;
    let (superseded, _) = create(&w.db, scope(A, P), valid("old")).await;
    create(
        &w.db,
        scope(A, P),
        superseding("newer", ACCEPTED, &[&superseded]),
    )
    .await;
    // PROPOSED to SUPERSEDED is not a move either: a record reaches SUPERSEDED
    // only through a superseding record.
    let (proposed, _) = create(&w.db, scope(A, P), with_status("proposed", PROPOSED)).await;

    let all = [PROPOSED, ACCEPTED, SUPERSEDED, REJECTED];
    for (id, from, version) in [
        (&accepted, ACCEPTED, 1),
        (&rejected, REJECTED, 2),
        (&superseded, SUPERSEDED, 2),
    ] {
        for to in all.into_iter().filter(|to| *to != from) {
            let err = try_transition(&w.db, scope(A, P), id, version, to)
                .await
                .expect_err("illegal");
            assert_eq!(err.code(), Code::FailedPrecondition, "{from} to {to}");
            assert_eq!(w.status_version(id).await, (from as i8, version));
        }
    }
    let err = try_transition(&w.db, scope(A, P), &proposed, 1, SUPERSEDED)
        .await
        .expect_err("PROPOSED to SUPERSEDED");
    assert_eq!(err.code(), Code::FailedPrecondition);
    assert_eq!(w.status_version(&proposed).await, (PROPOSED as i8, 1));
}

/// `to` names one of the four statuses: UNSPECIFIED and a number outside the
/// enum are `INVALID_ARGUMENT`, before any store read.
#[tokio::test]
async fn a_target_status_that_is_not_a_status_is_invalid() {
    let w = World::fresh("adr_db_transition_to_invalid").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    for to in UNSPEC_AND_UNKNOWN {
        let err = try_transition(&w.db, scope(A, P), &r, 1, to)
            .await
            .expect_err("invalid");
        assert_eq!(err.code(), Code::InvalidArgument, "{to}");
    }
    assert_eq!(w.status_version(&r).await, (PROPOSED as i8, 1));
}

/// Given ACCEPTED R, when it transitions to ACCEPTED at its version, then it
/// succeeds, and `version` is unchanged.
#[tokio::test]
async fn a_transition_to_the_status_it_already_has_changes_nothing() {
    let w = World::fresh("adr_db_transition_noop").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (r, _) = create(&w.db, scope(A, P), valid("r")).await;
    let before = get(&w.db, scope(A, P), &r).await;
    let done = transition(&w.db, scope(A, P), &r, 1, ACCEPTED).await;
    assert_eq!(done.from, ACCEPTED);
    assert_eq!(done.meta.expect("meta").version, 1);
    assert!(done.superseded.is_empty());
    assert_eq!(get(&w.db, scope(A, P), &r).await, before);
    assert_eq!(w.status_version(&t).await, (ACCEPTED as i8, 1));
}

/// The state-setter also holds for the other end states, and a stale version
/// still fails.
#[tokio::test]
async fn a_no_op_needs_the_right_version_and_a_rejected_record_stays_rejected() {
    let w = World::fresh("adr_db_transition_noop_rejected").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    transition(&w.db, scope(A, P), &r, 1, REJECTED).await;
    let done = transition(&w.db, scope(A, P), &r, 2, REJECTED).await;
    assert_eq!((done.from, done.meta.expect("meta").version), (REJECTED, 2));
    let err = try_transition(&w.db, scope(A, P), &r, 1, REJECTED)
        .await
        .expect_err("stale");
    assert_eq!(err.code(), Code::FailedPrecondition);
}

/// Given PROPOSED S superseding ACCEPTED T, when S transitions to ACCEPTED,
/// then T reads SUPERSEDED, and the response's `superseded` is `[T.id]`.
#[tokio::test]
async fn accepting_a_record_flips_the_targets_it_supersedes() {
    let w = World::fresh("adr_db_transition_flip").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (s, _) = create(&w.db, scope(A, P), superseding("s", PROPOSED, &[&t])).await;
    assert_eq!(w.status_version(&t).await, (ACCEPTED as i8, 1));
    let done = transition(&w.db, scope(A, P), &s, 1, ACCEPTED).await;
    assert_eq!(done.superseded, vec![t.clone()]);
    let target = get(&w.db, scope(A, P), &t).await;
    assert_eq!(target.status, SUPERSEDED);
    assert_eq!(target.meta.expect("meta").version, 2);
    assert_eq!(target.superseded_by, vec![s.clone()]);
    assert_eq!(w.status_version(&s).await, (ACCEPTED as i8, 2));
}

/// Several targets: every one flips, and `superseded` lists them in id order.
#[tokio::test]
async fn every_target_flips_and_the_answer_lists_them_in_id_order() {
    let w = World::fresh("adr_db_transition_flip_three").await;
    let mut targets = Vec::new();
    for title in ["t1", "t2", "t3"] {
        targets.push(create(&w.db, scope(A, P), valid(title)).await.0);
    }
    let reversed: Vec<&str> = targets.iter().rev().map(String::as_str).collect();
    let (s, _) = create(&w.db, scope(A, P), superseding("s", PROPOSED, &reversed)).await;
    let done = transition(&w.db, scope(A, P), &s, 1, ACCEPTED).await;
    let mut sorted = targets.clone();
    sorted.sort();
    assert_eq!(done.superseded, sorted);
    for t in &targets {
        assert_eq!(w.status_version(t).await, (SUPERSEDED as i8, 2));
    }
}

/// Given PROPOSED S superseding T, and T superseded by another record first,
/// when S transitions to ACCEPTED, then the call fails `FAILED_PRECONDITION`,
/// S stays PROPOSED and T is unchanged.
#[tokio::test]
async fn a_target_that_another_record_superseded_first_fails_the_whole_move() {
    let w = World::fresh("adr_db_transition_target_gone").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (other, _) = create(&w.db, scope(A, P), valid("other")).await;
    let (s, _) = create(
        &w.db,
        scope(A, P),
        superseding("s", PROPOSED, &[&other, &t]),
    )
    .await;
    create(&w.db, scope(A, P), superseding("first", ACCEPTED, &[&t])).await;
    let before = w.footprint().await;
    let err = try_transition(&w.db, scope(A, P), &s, 1, ACCEPTED)
        .await
        .expect_err("T is no longer ACCEPTED");
    assert_eq!(err.code(), Code::FailedPrecondition);
    assert_eq!(w.status_version(&s).await, (PROPOSED as i8, 1));
    assert_eq!(w.status_version(&t).await, (SUPERSEDED as i8, 2));
    assert_eq!(w.status_version(&other).await, (ACCEPTED as i8, 1));
    assert_eq!(w.footprint().await, before);
}

/// Given PROPOSED S superseding T, when S transitions to REJECTED, then T is
/// unchanged and `superseded_by` of T stays empty.
#[tokio::test]
async fn rejecting_a_record_leaves_its_targets_alone() {
    let w = World::fresh("adr_db_transition_reject_target").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (s, _) = create(&w.db, scope(A, P), superseding("s", PROPOSED, &[&t])).await;
    transition(&w.db, scope(A, P), &s, 1, REJECTED).await;
    assert_eq!(w.status_version(&t).await, (ACCEPTED as i8, 1));
    assert!(get(&w.db, scope(A, P), &t).await.superseded_by.is_empty());
}

/// Given any transition with a stale `expect_version`, then it fails
/// `FAILED_PRECONDITION`.
#[tokio::test]
async fn a_stale_expect_version_fails() {
    let w = World::fresh("adr_db_transition_stale").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    for version in [0, 2, 7] {
        for to in [ACCEPTED, REJECTED] {
            let err = try_transition(&w.db, scope(A, P), &r, version, to)
                .await
                .expect_err("stale");
            assert_eq!(err.code(), Code::FailedPrecondition, "{version} {to}");
        }
    }
    assert_eq!(w.status_version(&r).await, (PROPOSED as i8, 1));
}

/// The digest is not touched by a transition (AO8, checked again in
/// `tests/update.rs`), and an unknown id gets the one write-miss text.
#[tokio::test]
async fn an_unknown_id_and_a_stale_version_answer_with_one_text() {
    let w = World::fresh("adr_db_transition_one_text").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let unknown = try_transition(
        &w.db,
        scope(A, P),
        "yadgar:adr:00000000-0000-7000-8000-000000000000",
        1,
        ACCEPTED,
    )
    .await
    .expect_err("unknown");
    let stale = try_transition(&w.db, scope(A, P), &r, 9, ACCEPTED)
        .await
        .expect_err("stale");
    assert_eq!(unknown.code(), Code::FailedPrecondition);
    assert_eq!(unknown.message(), stale.message());
}

/// D9: the same key and request replays the first answer and re-runs nothing;
/// the same key with another request is `INVALID_ARGUMENT`.
#[tokio::test]
async fn a_retry_with_the_same_key_replays_the_first_answer() {
    let w = World::fresh("adr_db_transition_replay").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (s, _) = create(&w.db, scope(A, P), superseding("s", PROPOSED, &[&t])).await;
    let first = try_transition_keyed(&w.db, scope(A, P), &s, 1, ACCEPTED, "k-replay")
        .await
        .expect("first");
    let again = try_transition_keyed(&w.db, scope(A, P), &s, 1, ACCEPTED, "k-replay")
        .await
        .expect("replay");
    assert_eq!(first, again);
    assert_eq!(w.status_version(&s).await, (ACCEPTED as i8, 2));
    assert_eq!(w.status_version(&t).await, (SUPERSEDED as i8, 2));
    let err = try_transition_keyed(&w.db, scope(A, P), &s, 1, REJECTED, "k-replay")
        .await
        .expect_err("another request");
    assert_eq!(err.code(), Code::InvalidArgument);
}

/// A refused transition records no claim: the same key can be used again.
#[tokio::test]
async fn a_refused_transition_leaves_its_key_fresh() {
    let w = World::fresh("adr_db_transition_refused_key").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let claims = w.count("adr_write").await;
    try_transition_keyed(&w.db, scope(A, P), &r, 5, ACCEPTED, "k-fresh")
        .await
        .expect_err("stale");
    assert_eq!(w.count("adr_write").await, claims);
    try_transition_keyed(&w.db, scope(A, P), &r, 1, ACCEPTED, "k-fresh")
        .await
        .expect("the key is still free");
}
