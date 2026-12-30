//! The idempotency claim (D9, `yadgar-store`'s unit, ADR-1620) and the
//! 255-byte key bound (the claim column's width; the memory plan's B2).

mod support;

use support::*;
use tonic::Code;

#[tokio::test]
async fn a_replay_returns_the_first_answer_and_a_changed_request_is_refused() {
    let w = World::fresh("adr_db_idem_replay").await;
    let first = try_create_keyed(&w.db, scope(A, P), valid("t"), "k1")
        .await
        .expect("first");
    let again = try_create_keyed(&w.db, scope(A, P), valid("t"), "k1")
        .await
        .expect("replay");
    assert_eq!(first, again);
    assert_eq!(w.count("adr").await, 1);
    let err = try_create_keyed(&w.db, scope(A, P), valid("other title"), "k1")
        .await
        .expect_err("same key, other payload");
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
    assert_eq!(w.count("adr").await, 1);
}

/// BYTES, not characters: 85 three-byte characters are 255 bytes, and one
/// more ASCII byte is 256.
#[tokio::test]
async fn a_key_of_256_bytes_is_refused_and_255_is_taken() {
    let w = World::fresh("adr_db_idem_key_bound").await;
    let at_bound = "€".repeat(85);
    assert_eq!(at_bound.len(), 255);
    let over = format!("{at_bound}x");
    let err = try_create_keyed(&w.db, scope(A, P), valid("t"), &over)
        .await
        .expect_err("256 bytes");
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
    assert_eq!(w.footprint().await, (0, 0, 0, None));
    try_create_keyed(&w.db, scope(A, P), valid("t"), &at_bound)
        .await
        .expect("255 bytes");
    assert_eq!((w.count("adr").await, w.count("adr_write").await), (1, 1));
}
