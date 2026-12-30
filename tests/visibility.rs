//! The stored visibility (ADR-1672, ADR-1818, AO15): the class default when
//! unset, the caller's PRIVATE or PROJECT when set, and nothing else.

mod support;

use support::*;
use tonic::Code;
use yadgar_adr_db::pb::yadgar::common::v1::{ScopeProjectClass, Visibility};

const PRIVATE: i8 = Visibility::Private as i8;
const PROJECT: i8 = Visibility::Project as i8;
const ORG: i32 = ScopeProjectClass::Org as i32;
const OWNED: i32 = ScopeProjectClass::Owned as i32;

#[tokio::test]
async fn unset_in_a_class_org_project_stores_project() {
    let w = World::fresh("adr_db_visibility_org_default").await;
    let (id, _) = create(&w.db, scope_class(A, P, ORG), valid("t")).await;
    assert_eq!(w.visibility(&id).await, PROJECT);
}

/// An unknown class fails closed, and so does an org class with no project.
/// No code reads a `project_id` prefix: the project here is a bare URN.
#[tokio::test]
async fn unset_anywhere_else_stores_private_and_never_zero() {
    let w = World::fresh("adr_db_visibility_private_default").await;
    let cases = [
        scope_class(A, P, OWNED),
        scope_class(A, P, ScopeProjectClass::Unspecified as i32),
        scope_class(A, P, 7),
        scope_class(A, "", ORG),
    ];
    for s in cases {
        let (id, _) = create(&w.db, s.clone(), valid("t")).await;
        assert_eq!(w.visibility(&id).await, PRIVATE, "{s:?}");
    }
    let zeros: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM adr WHERE visibility = 0")
        .fetch_one(&w.pool)
        .await
        .expect("count");
    assert_eq!(zeros, 0);
}

#[tokio::test]
async fn the_writer_sets_private_or_project() {
    let w = World::fresh("adr_db_visibility_explicit").await;
    let (id, _) = create(
        &w.db,
        scope_class(A, P, ORG),
        with_visibility("t", PRIVATE as i32),
    )
    .await;
    assert_eq!(w.visibility(&id).await, PRIVATE);
    let (id, _) = create(
        &w.db,
        scope_class(A, P, OWNED),
        with_visibility("t", PROJECT as i32),
    )
    .await;
    assert_eq!(w.visibility(&id).await, PROJECT);
}

#[tokio::test]
async fn project_with_no_project_or_a_number_outside_the_enum_is_refused() {
    let w = World::fresh("adr_db_visibility_refused").await;
    for (s, v) in [
        (scope_class(A, "", ORG), PROJECT as i32),
        (scope_class(A, P, ORG), 9),
    ] {
        let err = try_create(&w.db, s, with_visibility("t", v))
            .await
            .expect_err("refused");
        assert_eq!(err.code(), Code::InvalidArgument, "{v}: {err:?}");
    }
    assert_eq!(w.footprint().await, (0, 0, 0, None));
}
