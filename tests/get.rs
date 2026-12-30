//! `GetAdr` by id and by number, inside the project axis (ADR-1650,
//! ADR-1785): a record out of reach reads exactly as an unknown one.

mod support;

use support::*;
use tonic::Code;

const UNKNOWN: &str = "yadgar:adr:00000000-0000-7000-8000-000000000000";

#[tokio::test]
async fn a_number_answers_only_inside_the_callers_project() {
    let w = World::fresh("adr_db_get_number").await;
    let (id, n) = create(&w.db, scope(A, P), valid("n")).await;
    let read = try_get(&w.db, scope(A, P), by_number(n))
        .await
        .expect("in p");
    assert_eq!(read.meta.expect("meta").id, id);
    let elsewhere = try_get(&w.db, scope(A, Q), by_number(n))
        .await
        .expect_err("in q");
    let unknown = try_get(&w.db, scope(A, P), by_id(UNKNOWN))
        .await
        .expect_err("unknown");
    assert_eq!(elsewhere.code(), Code::NotFound);
    assert_eq!(elsewhere.message(), unknown.message());
}

#[tokio::test]
async fn an_id_in_another_project_reads_as_unknown() {
    let w = World::fresh("adr_db_get_other_project").await;
    let (id, _) = create(&w.db, scope(A, P), valid("p's")).await;
    let unknown = try_get(&w.db, scope(A, Q), by_id(UNKNOWN))
        .await
        .expect_err("unknown");
    for user in [A, B] {
        let err = try_get(&w.db, scope(user, Q), by_id(&id))
            .await
            .expect_err("in q");
        assert_eq!(err.code(), Code::NotFound, "{user}");
        assert_eq!(err.message(), unknown.message(), "{user}");
    }
}

#[tokio::test]
async fn the_read_set_checks_refuse_a_set_without_the_project_or_over_1024() {
    let w = World::fresh("adr_db_get_read_set").await;
    let mut s = scope(A, P);
    s.project_ids = vec![Q.into()];
    let err = try_get(&w.db, s, by_id(UNKNOWN)).await.expect_err("no p");
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
    let mut s = scope(A, P);
    s.project_ids = (0..1025).map(|i| format!("yadgar:project:{i}")).collect();
    s.project_ids[0] = P.into();
    let err = try_get(&w.db, s, by_id(UNKNOWN)).await.expect_err("1025");
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
}

#[tokio::test]
async fn a_get_returns_every_field_as_created() {
    let w = World::fresh("adr_db_get_fields").await;
    let adr = yadgar_adr_db::pb::yadgar::adr::v1::Adr {
        subsystem: " Adr-DB ".into(),
        ..valid("fields")
    };
    let (id, n) = create(&w.db, scope(A, P), adr).await;
    let read = get(&w.db, scope(A, P), &id).await;
    let meta = read.meta.clone().expect("meta");
    assert_eq!(
        (
            meta.version,
            meta.project_id.as_str(),
            meta.owner_user_id.as_str()
        ),
        (1, P, A)
    );
    assert_eq!((meta.created_by.as_str(), meta.updated_by.as_str()), (A, A));
    assert!(meta.created_at.is_some() && meta.updated_at.is_some());
    assert_eq!(read.number, n);
    assert_eq!(read.subsystem, "adr-db");
    assert_eq!(read.decided_on, "2026-12-30");
    assert_eq!(read.alternatives_rejected, vec!["a1", "a2"]);
    assert_eq!(
        (
            read.title.as_str(),
            read.context.as_str(),
            read.decision.as_str()
        ),
        ("fields", "c", "d")
    );
    assert_eq!(
        (
            read.rationale.as_str(),
            read.consequences.as_str(),
            read.revisit_trigger.as_str()
        ),
        ("r", "q", "v")
    );
    assert_eq!(read.fields_sha256.len(), 32);
}

/// A number answers in `Scope.project_id` alone, never in another member of
/// the read set, even for the owner, who reads the same record by id.
#[tokio::test]
async fn a_number_is_pinned_to_the_resolved_project_not_the_read_set() {
    let w = World::fresh("adr_db_get_number_read_set").await;
    let (id, n) = create(&w.db, scope(A, Q), valid("q's")).await;
    let mut s = scope(A, P);
    s.project_ids = vec![P.into(), Q.into()];
    let err = try_get(&w.db, s.clone(), by_number(n))
        .await
        .expect_err("not in p");
    assert_eq!(err.code(), Code::NotFound);
    get(&w.db, s, &id).await;
}
