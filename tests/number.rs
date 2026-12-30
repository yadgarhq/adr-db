//! The estate counter (ADR-1636, ADR-1651, AO1): one sequence for every
//! project, seeded at boot, and fail-closed until a seeded pod has counted.

mod support;

use std::sync::Arc;

use support::*;
use tonic::Code;
use yadgar_adr_db::boot::{ProjectArm, Seed, WriteConfig};

fn seeded(seed: Seed) -> WriteConfig {
    WriteConfig {
        seed,
        arm: ProjectArm::On,
    }
}

#[tokio::test]
async fn one_sequence_for_the_estate() {
    let w = World::fresh("adr_db_number_one_sequence").await;
    let (_, n1) = create(&w.db, scope(A, P), valid("one")).await;
    let (_, n2) = create(&w.db, scope(A, P), valid("two")).await;
    let (_, n3) = create(&w.db, scope(A, Q), valid("three")).await;
    assert_eq!((n1, n2, n3), (1, 2, 3));
}

#[tokio::test]
async fn the_seed_is_the_first_number_when_no_counter_row_exists() {
    let w = World::fresh("adr_db_number_seed_first").await;
    let db = w.with(seeded(Seed::At(1614)));
    assert_eq!(create(&db, scope(A, P), valid("first")).await.1, 1614);
    assert_eq!(create(&db, scope(A, Q), valid("second")).await.1, 1615);
}

/// The seed acts only on the INSERT arm: a row above the seed counts on, and
/// so does a row BELOW it (a `GREATEST(next_number, seed)` mutant passes the
/// first case and fails the second).
#[tokio::test]
async fn the_seed_acts_only_when_the_row_is_absent() {
    let w = World::fresh("adr_db_number_seed_insert_only").await;
    let db = w.with(seeded(Seed::At(1614)));
    w.set_counter(1700).await;
    assert_eq!(create(&db, scope(A, P), valid("above")).await.1, 1701);

    let w = World::fresh("adr_db_number_seed_below").await;
    let db = w.with(seeded(Seed::At(1614)));
    w.set_counter(1000).await;
    assert_eq!(create(&db, scope(A, P), valid("below")).await.1, 1001);
}

#[tokio::test]
async fn unseeded_with_no_counter_row_fails_closed_and_writes_nothing() {
    let w = World::fresh("adr_db_number_unseeded_closed").await;
    let db = w.with(seeded(Seed::Unseeded));
    let err = try_create(&db, scope(A, P), valid("early"))
        .await
        .expect_err("no counter row");
    assert_eq!(err.code(), Code::FailedPrecondition, "{err:?}");
    assert!(err.message().contains("numberSeed"), "{err:?}");
    assert_eq!(w.footprint().await, (0, 0, 0, None));
}

#[tokio::test]
async fn unseeded_counts_from_a_row_a_seeded_pod_wrote() {
    let w = World::fresh("adr_db_number_unseeded_counts").await;
    w.set_counter(1650).await;
    let db = w.with(seeded(Seed::Unseeded));
    assert_eq!(create(&db, scope(A, P), valid("after")).await.1, 1651);
}

#[tokio::test]
async fn eight_concurrent_creates_over_four_projects_get_1_to_8_once_each() {
    let w = World::fresh("adr_db_number_racers").await;
    let db = Arc::new(w.with(seeded(Seed::At(1))));
    let mut racers = Vec::new();
    for i in 0..8 {
        let db = db.clone();
        racers.push(tokio::spawn(async move {
            let project = format!("yadgar:project:racer-{}", i % 4);
            try_create(&db, scope(A, &project), valid(&format!("racer {i}"))).await
        }));
    }
    let mut numbers = Vec::new();
    for racer in racers {
        let answer = racer.await.expect("task");
        numbers.push(
            answer
                .expect("every racer succeeds, none UNAVAILABLE")
                .number,
        );
    }
    numbers.sort_unstable();
    assert_eq!(numbers, (1..=8).collect::<Vec<u32>>());
}

/// A trigger fails the row INSERT, after the counter step: the transaction
/// rolls back, and the next create gets the number the failed one would have.
#[tokio::test]
async fn a_rolled_back_create_consumes_no_number() {
    let w = World::fresh("adr_db_number_rollback").await;
    assert_eq!(create(&w.db, scope(A, P), valid("first")).await.1, 1);
    w.exec(
        "CREATE TRIGGER fail_after_allocation BEFORE INSERT ON adr FOR EACH ROW \
         SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'forced failure'",
    )
    .await;
    let err = try_create(&w.db, scope(A, P), valid("doomed"))
        .await
        .expect_err("the trigger fails it");
    assert_eq!(err.code(), Code::Internal, "{err:?}");
    assert_eq!(w.footprint().await, (1, 0, 1, Some(1)));
    w.exec("DROP TRIGGER fail_after_allocation").await;
    assert_eq!(create(&w.db, scope(A, P), valid("second")).await.1, 2);
}
