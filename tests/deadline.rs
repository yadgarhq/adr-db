//! The pool acquire is bounded by the caller's `grpc-timeout` (ADR-1019), as
//! task-db's and block-db's `tests/deadline.rs`.

mod support;

use std::time::{Duration, Instant};

use support::*;
use tonic::{Code, Request, Status};
use yadgar_adr_db::pb::yadgar::adr::v1::adr_db_service_server::AdrDbService as _;
use yadgar_adr_db::pb::yadgar::adr::v1::get_adr_request::Key;
use yadgar_adr_db::pb::yadgar::adr::v1::GetAdrRequest;

const CEILING: Duration = Duration::from_secs(10);

fn with_deadline<T>(message: T, timeout: Duration) -> Request<T> {
    let mut request = Request::new(message);
    request.set_timeout(timeout);
    request
}

/// Both RPCs on a pool whose one connection is held: `(rpc, status, took)`.
async fn both(w: &World, timeout: Duration) -> Vec<(&'static str, Status, Duration)> {
    let started = Instant::now();
    let create =
        w.db.create_adr(with_deadline(
            create_req(scope(A, P), valid("late"), "k"),
            timeout,
        ))
        .await
        .expect_err("CreateAdr answered with the pool held");
    let create_took = started.elapsed();
    let started = Instant::now();
    let get =
        w.db.get_adr(with_deadline(
            GetAdrRequest {
                scope: Some(scope(A, P)),
                key: Some(Key::Number(1)),
            },
            timeout,
        ))
        .await
        .expect_err("GetAdr answered with the pool held");
    vec![
        ("CreateAdr", create, create_took),
        ("GetAdr", get, started.elapsed()),
    ]
}

/// 50 ms is inside the 50 ms margin: refused before the pool is touched. 1 s
/// waits on the held pool and gives up inside the caller's time, not at the
/// 10 s ceiling.
#[tokio::test]
async fn a_held_pool_answers_deadline_exceeded_inside_the_callers_deadline() {
    let w = World::exhaustible("adr_db_deadline_held", CEILING).await;
    let held = w.pool.acquire().await.expect("hold the only connection");
    for timeout in [Duration::from_millis(50), Duration::from_secs(1)] {
        for (rpc, status, took) in both(&w, timeout).await {
            assert_eq!(status.code(), Code::DeadlineExceeded, "{rpc}: {status:?}");
            assert!(
                took < Duration::from_secs(1) + Duration::from_millis(100),
                "{rpc}: {took:?}"
            );
        }
    }
    drop(held);
    assert_eq!(w.count("adr").await, 0);
}
