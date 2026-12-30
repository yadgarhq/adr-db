//! Who reads a record (ADR-1650, ADR-1672, AO2, AO13): the owner reads every
//! visibility; a member reads a PROJECT record of `Scope.project_id` when the
//! PROJECT arm is on; everything else reads as an unknown id.

mod support;

use support::*;
use tonic::Code;
use yadgar_adr_db::boot::{ProjectArm, Seed, WriteConfig};
use yadgar_adr_db::pb::yadgar::common::v1::Visibility;

const UNKNOWN: &str = "yadgar:adr:00000000-0000-7000-8000-000000000000";
const PRIVATE: i32 = Visibility::Private as i32;
const PROJECT: i32 = Visibility::Project as i32;

#[tokio::test]
async fn a_member_reads_a_project_record() {
    let w = World::fresh("adr_db_membership_project").await;
    let (id, _) = create(&w.db, scope(A, P), with_visibility("shared", PROJECT)).await;
    let read = get(&w.db, scope(B, P), &id).await;
    assert_eq!(read.meta.expect("meta").owner_user_id, A);
}

#[tokio::test]
async fn a_member_does_not_read_a_private_record_and_its_owner_does() {
    let w = World::fresh("adr_db_membership_private").await;
    let (id, n) = create(&w.db, scope(A, P), with_visibility("mine", PRIVATE)).await;
    let unknown = try_get(&w.db, scope(B, P), by_id(UNKNOWN))
        .await
        .expect_err("unknown");
    for key in [by_id(&id), by_number(n)] {
        let err = try_get(&w.db, scope(B, P), key.clone())
            .await
            .expect_err("B");
        assert_eq!(err.code(), Code::NotFound, "{key:?}");
        assert_eq!(err.message(), unknown.message(), "{key:?}");
        try_get(&w.db, scope(A, P), key).await.expect("A");
    }
}

#[tokio::test]
async fn with_either_key_counting_a_project_record_is_owner_only() {
    let w = World::fresh("adr_db_membership_counting").await;
    let (id, _) = create(&w.db, scope(A, P), with_visibility("shared", PROJECT)).await;
    let counting = w.with(WriteConfig {
        seed: Seed::At(1),
        arm: ProjectArm::Off,
    });
    let err = try_get(&counting, scope(B, P), by_id(&id))
        .await
        .expect_err("arm off");
    assert_eq!(err.code(), Code::NotFound);
    get(&counting, scope(A, P), &id).await;
}

/// A value adr-db never writes reads as PRIVATE, even enforcing.
#[tokio::test]
async fn a_stored_team_or_org_value_is_owner_only() {
    let w = World::fresh("adr_db_membership_team_org").await;
    for stored in [2, 3] {
        let (id, _) = create(&w.db, scope(A, P), valid(&format!("v{stored}"))).await;
        sqlx::query("UPDATE adr SET visibility = ? WHERE id = ?")
            .bind(stored)
            .bind(&id)
            .execute(&w.pool)
            .await
            .expect("test write");
        get(&w.db, scope(A, P), &id).await;
        let err = try_get(&w.db, scope(B, P), by_id(&id))
            .await
            .expect_err("B");
        assert_eq!(err.code(), Code::NotFound, "{stored}");
    }
}

/// The PROJECT arm is pinned to `Scope.project_id`, not to the read set.
#[tokio::test]
async fn a_project_record_in_another_member_of_the_read_set_is_owner_only() {
    let w = World::fresh("adr_db_membership_read_set").await;
    let (id, _) = create(&w.db, scope(A, Q), with_visibility("q's", PROJECT)).await;
    let read_set = |user: &str| {
        let mut s = scope(user, P);
        s.project_ids = vec![P.into(), Q.into()];
        s
    };
    let err = try_get(&w.db, read_set(B), by_id(&id))
        .await
        .expect_err("B");
    assert_eq!(err.code(), Code::NotFound);
    get(&w.db, read_set(A), &id).await;
}
