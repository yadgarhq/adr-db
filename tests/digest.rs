//! `fields_sha256` (AO8, "The digest"): written in the create transaction,
//! returned by `GetAdr`, and equal to the plan's vectors.

mod support;

use support::*;
use yadgar_adr_db::pb::yadgar::adr::v1::Adr;

fn record(title: &str) -> Adr {
    Adr {
        legacy_supersedes: vec!["urn:yadgar:ledger:yadgarhq/docs:803".into()],
        ..valid(title)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[tokio::test]
async fn the_stored_and_returned_digest_is_the_plans_vector() {
    let w = World::fresh("adr_db_digest_vectors").await;
    for (title, want) in [
        (
            "t",
            "82d117fe36a1df53f0fc070c875bc0f0e02ffe26580210181acd89e6beb6b944",
        ),
        (
            "t2",
            "f492b5f59d36a04dbee41eb7f5534dde534bf20e03ebda167535eeb37b9d9adc",
        ),
    ] {
        let (id, _) = create(&w.db, scope(A, P), record(title)).await;
        assert_eq!(hex(&get(&w.db, scope(A, P), &id).await.fields_sha256), want);
        let stored: Vec<u8> = sqlx::query_scalar("SELECT fields_sha256 FROM adr WHERE id = ?")
            .bind(&id)
            .fetch_one(&w.pool)
            .await
            .expect("column");
        assert_eq!(hex(&stored), want);
    }
}

#[tokio::test]
async fn a_rolled_back_create_leaves_no_row_and_no_digest() {
    let w = World::fresh("adr_db_digest_rollback").await;
    w.exec(
        "CREATE TRIGGER fail_edges BEFORE INSERT ON adr_supersedes FOR EACH ROW \
         SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'forced failure'",
    )
    .await;
    let (t, _) = create(&w.db, scope(A, P), record("t")).await;
    try_create(&w.db, scope(A, P), superseding("s", ACCEPTED, &[&t]))
        .await
        .expect_err("the trigger fails it");
    let digests: i64 = sqlx::query_scalar("SELECT COUNT(fields_sha256) FROM adr")
        .fetch_one(&w.pool)
        .await
        .expect("count");
    assert_eq!((w.count("adr").await, digests), (1, 1));
}
