//! `DeleteAdr` (S5; ADR-1649, ADR-1650): soft, owner only, PROPOSED only, at
//! the right version. A deleted record keeps its number. The criteria are
//! quoted from § S5 of `plans/the-adr-module.md`.

mod support;

use support::*;
use tonic::Code;

const UNKNOWN: &str = "yadgar:adr:00000000-0000-7000-8000-000000000000";

/// Given PROPOSED R owned by A, when A deletes it at its version, then
/// `GetAdr` fails `NOT_FOUND` as for an unknown id, and A's next create does
/// not reuse R's number; when B deletes it, the call fails
/// `FAILED_PRECONDITION`.
#[tokio::test]
async fn an_owner_deletes_a_proposed_record_and_its_number_stays_taken() {
    let w = World::fresh("adr_db_delete_owner").await;
    let (r, n) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let (theirs, _) = create(&w.db, scope(A, P), with_status("theirs", PROPOSED)).await;

    let err = try_delete(&w.db, scope(B, P), &theirs, 1)
        .await
        .expect_err("B is not the owner");
    assert_eq!(err.code(), Code::FailedPrecondition);
    assert_eq!(w.status_version(&theirs).await, (PROPOSED as i8, 1));
    assert!(!w.deleted_and_number(&theirs).await.0);

    try_delete(&w.db, scope(A, P), &r, 1).await.expect("delete");
    let unknown = try_get(&w.db, scope(A, P), by_id(UNKNOWN))
        .await
        .expect_err("unknown");
    for key in [by_id(&r), by_number(n)] {
        let err = try_get(&w.db, scope(A, P), key.clone())
            .await
            .expect_err("deleted");
        assert_eq!(err.code(), Code::NotFound, "{key:?}");
        assert_eq!(err.message(), unknown.message(), "{key:?}");
    }
    assert_eq!(
        w.deleted_and_number(&r).await,
        (true, n),
        "soft: the row stays"
    );
    let (_, next) = create(&w.db, scope(A, P), valid("next")).await;
    assert!(next > n, "{next} must not reuse {n}");
    assert_ne!(
        next, n,
        "a deleted record keeps its number, so no create can take it"
    );
}

/// Given R ACCEPTED, REJECTED or SUPERSEDED, when its owner deletes it, then
/// the call fails `FAILED_PRECONDITION` and R is unchanged (ADR-1649).
#[tokio::test]
async fn only_a_proposed_record_can_be_deleted() {
    let w = World::fresh("adr_db_delete_not_proposed").await;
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
    for (id, status, version) in [
        (&accepted, ACCEPTED, 1),
        (&rejected, REJECTED, 2),
        (&superseded, SUPERSEDED, 2),
    ] {
        let before = get(&w.db, scope(A, P), id).await;
        let err = try_delete(&w.db, scope(A, P), id, version)
            .await
            .expect_err("not PROPOSED");
        assert_eq!(err.code(), Code::FailedPrecondition, "{status}");
        assert_eq!(get(&w.db, scope(A, P), id).await, before);
        assert!(!w.deleted_and_number(id).await.0);
    }
}

/// A stale version, a record deleted already and an unknown id all fail with
/// the one write-miss text, and the row stays.
#[tokio::test]
async fn a_stale_version_or_a_second_delete_fails() {
    let w = World::fresh("adr_db_delete_stale").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let stale = try_delete(&w.db, scope(A, P), &r, 2)
        .await
        .expect_err("stale");
    let zero = try_delete(&w.db, scope(A, P), &r, 0)
        .await
        .expect_err("zero");
    assert_eq!(
        (stale.code(), zero.code()),
        (Code::FailedPrecondition, Code::FailedPrecondition)
    );
    assert!(!w.deleted_and_number(&r).await.0);
    try_delete(&w.db, scope(A, P), &r, 1).await.expect("delete");
    let again = try_delete(&w.db, scope(A, P), &r, 1)
        .await
        .expect_err("already deleted");
    let unknown = try_delete(&w.db, scope(A, P), UNKNOWN, 1)
        .await
        .expect_err("unknown");
    assert_eq!(again.code(), Code::FailedPrecondition);
    assert_eq!(again.message(), stale.message());
    assert_eq!(unknown.message(), stale.message());
}

/// A deleted record cannot be changed, and it supersedes nothing: the edges
/// of a PROPOSED record never counted, and a deleted one is gone from reads.
#[tokio::test]
async fn a_deleted_record_takes_no_further_write_and_leaves_its_target_alone() {
    let w = World::fresh("adr_db_delete_then_write").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (r, _) = create(&w.db, scope(A, P), superseding("r", PROPOSED, &[&t])).await;
    try_delete(&w.db, scope(A, P), &r, 1).await.expect("delete");
    assert_eq!(w.status_version(&t).await, (ACCEPTED as i8, 1));
    assert!(get(&w.db, scope(A, P), &t).await.superseded_by.is_empty());
    let (_, version) = w.status_version(&r).await;
    let transition = try_transition(&w.db, scope(A, P), &r, version, ACCEPTED)
        .await
        .expect_err("deleted");
    let update = try_update(&w.db, scope(A, P), &r, version, patch("x"), &["title"])
        .await
        .expect_err("deleted");
    assert_eq!(transition.code(), Code::FailedPrecondition);
    assert_eq!(update.code(), Code::FailedPrecondition);
    assert_eq!(
        w.status_version(&t).await,
        (ACCEPTED as i8, 1),
        "T never flips"
    );
}

/// D9: a replay returns the first answer; the same key with another record is
/// `INVALID_ARGUMENT`.
#[tokio::test]
async fn a_retry_with_the_same_key_replays_the_first_answer() {
    use tonic::Request;
    use yadgar_adr_db::pb::yadgar::adr::v1::adr_db_service_server::AdrDbService as _;
    use yadgar_adr_db::pb::yadgar::adr::v1::DeleteAdrRequest;
    use yadgar_adr_db::pb::yadgar::common::v1::Idempotency;
    let w = World::fresh("adr_db_delete_replay").await;
    let (r, _) = create(&w.db, scope(A, P), with_status("r", PROPOSED)).await;
    let (other, _) = create(&w.db, scope(A, P), with_status("other", PROPOSED)).await;
    let send = |id: &str| DeleteAdrRequest {
        idempotency: Some(Idempotency {
            key: "k-del".into(),
        }),
        scope: Some(scope(A, P)),
        id: id.into(),
        expect_version: 1,
    };
    w.db.delete_adr(Request::new(send(&r)))
        .await
        .expect("first");
    w.db.delete_adr(Request::new(send(&r)))
        .await
        .expect("replay");
    let err =
        w.db.delete_adr(Request::new(send(&other)))
            .await
            .expect_err("another request");
    assert_eq!(err.code(), Code::InvalidArgument);
    assert!(!w.deleted_and_number(&other).await.0);
}
