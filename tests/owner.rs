//! Who may write (ADR-1650, ADR-1672, AO14): the owner alone, in the project
//! of `Scope.project_id`. PROJECT is a read arm only, and the read set never
//! widens a write. A refused write answers with the text of a version
//! mismatch, so it reveals nothing. The criteria are quoted from § S5 of
//! `plans/the-adr-module.md`.

mod support;

use support::*;
use tonic::Code;
use yadgar_adr_db::pb::yadgar::common::v1::Visibility;

const PROJECT: i32 = Visibility::Project as i32;
const PRIVATE: i32 = Visibility::Private as i32;

/// Given user A's PROPOSED R in `p`, PROJECT and readable by B (enforcing),
/// when member B runs `TransitionAdr` to ACCEPTED or `UpdateAdr` on `title`
/// at R's version with `Scope.project_id = "p"`, then each call fails
/// `FAILED_PRECONDITION` with the same text as a version mismatch, and R is
/// unchanged (ADR-1650: "Writes stay with the owner"; PROJECT is a read arm
/// only).
#[tokio::test]
async fn a_member_who_reads_a_project_record_cannot_write_it() {
    let w = World::fresh("adr_db_owner_member").await;
    let (r, _) = create(&w.db, scope(A, P), proposed_as("r", PROJECT, &[])).await;
    get(&w.db, scope(B, P), &r).await; // B reads it: the PROJECT arm is on.
    let before = get(&w.db, scope(A, P), &r).await;

    let mismatch = try_transition(&w.db, scope(A, P), &r, 9, ACCEPTED)
        .await
        .expect_err("stale");
    assert_eq!(mismatch.code(), Code::FailedPrecondition);

    let transition = try_transition(&w.db, scope(B, P), &r, 1, ACCEPTED)
        .await
        .expect_err("B is not the owner");
    let update = try_update(&w.db, scope(B, P), &r, 1, patch("hijacked"), &["title"])
        .await
        .expect_err("B is not the owner");
    let delete = try_delete(&w.db, scope(B, P), &r, 1)
        .await
        .expect_err("B is not the owner");
    for err in [&transition, &update, &delete] {
        assert_eq!(err.code(), Code::FailedPrecondition, "{err:?}");
        assert_eq!(err.message(), mismatch.message(), "{err:?}");
    }
    assert_eq!(get(&w.db, scope(A, P), &r).await, before);
    assert!(!w.deleted_and_number(&r).await.0);
}

/// A member gets the same text for a record it cannot read at all (PRIVATE),
/// for an unknown id, and for a record that is not PROPOSED: no write tells a
/// non-owner what the record is.
#[tokio::test]
async fn a_non_owner_learns_nothing_from_a_refused_write() {
    let w = World::fresh("adr_db_owner_one_text").await;
    let (private, _) = create(&w.db, scope(A, P), proposed_as("private", PRIVATE, &[])).await;
    let (accepted, _) = create(&w.db, scope(A, P), with_visibility("accepted", PROJECT)).await;
    let unknown = "yadgar:adr:00000000-0000-7000-8000-000000000000";
    let mismatch = try_transition(&w.db, scope(B, P), unknown, 1, ACCEPTED)
        .await
        .expect_err("unknown");
    for id in [&private, &accepted, &unknown.to_string()] {
        let errs = [
            try_transition(&w.db, scope(B, P), id, 1, REJECTED)
                .await
                .expect_err("transition"),
            try_update(&w.db, scope(B, P), id, 1, patch("x"), &["title"])
                .await
                .expect_err("update"),
            try_delete(&w.db, scope(B, P), id, 1)
                .await
                .expect_err("delete"),
        ];
        for err in errs {
            assert_eq!(err.code(), Code::FailedPrecondition, "{id}");
            assert_eq!(err.message(), mismatch.message(), "{id}");
        }
    }
    assert_eq!(w.status_version(&private).await, (PROPOSED as i8, 1));
    assert_eq!(w.status_version(&accepted).await, (ACCEPTED as i8, 1));
}

/// Given user A's PROPOSED R in `p`, when A runs any write on R with
/// `Scope.project_id = "q"`, then the call fails `FAILED_PRECONDITION` and R is
/// unchanged (another project).
#[tokio::test]
async fn the_owner_cannot_write_from_another_project() {
    let w = World::fresh("adr_db_owner_other_project").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let before = get(&w.db, scope(A, P), &r).await;
    let mismatch = try_transition(&w.db, scope(A, P), &r, 9, ACCEPTED)
        .await
        .expect_err("stale");
    let errs = [
        try_transition(&w.db, scope(A, Q), &r, 1, ACCEPTED)
            .await
            .expect_err("transition"),
        try_update(&w.db, scope(A, Q), &r, 1, patch("x"), &["title"])
            .await
            .expect_err("update"),
        try_delete(&w.db, scope(A, Q), &r, 1)
            .await
            .expect_err("delete"),
    ];
    for err in errs {
        assert_eq!(err.code(), Code::FailedPrecondition, "{err:?}");
        assert_eq!(err.message(), mismatch.message());
    }
    assert_eq!(get(&w.db, scope(A, P), &r).await, before);
}

/// The read set never widens a write: A's `Scope.project_ids` names `p` and
/// `q`, `Scope.project_id` is `q`, and a write on A's record in `p` still
/// fails.
#[tokio::test]
async fn the_read_set_does_not_widen_a_write() {
    let w = World::fresh("adr_db_owner_read_set").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let wide = |project: &str| {
        let mut s = scope(A, project);
        s.project_ids = vec![P.into(), Q.into()];
        s
    };
    get(&w.db, wide(P), &r).await;
    let err = try_transition(&w.db, wide(Q), &r, 1, ACCEPTED)
        .await
        .expect_err("project_id is q");
    assert_eq!(err.code(), Code::FailedPrecondition);
    assert_eq!(w.status_version(&r).await, (PROPOSED as i8, 1));
    try_transition(&w.db, wide(P), &r, 1, ACCEPTED)
        .await
        .expect("project_id is p");
}

/// A scope with no user is refused before any store read, whatever the write.
#[tokio::test]
async fn a_write_needs_a_scope_with_a_user() {
    let w = World::fresh("adr_db_owner_no_scope").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let nobody = scope("", P);
    for err in [
        try_transition(&w.db, nobody.clone(), &r, 1, ACCEPTED)
            .await
            .expect_err("no user"),
        try_update(&w.db, nobody.clone(), &r, 1, patch("x"), &["title"])
            .await
            .expect_err("no user"),
        try_delete(&w.db, nobody, &r, 1).await.expect_err("no user"),
    ] {
        assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
    }
}
