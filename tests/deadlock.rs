//! Deadlock retry (ADR-1616): error 1213 runs the whole transaction again, at
//! most three times, then answers `UNAVAILABLE` with nothing left behind.
//!
//! THE HOOK is a trigger on the edge INSERT that raises the real error number
//! while a MyISAM countdown (which no rollback undoes) is above zero.

mod support;

use support::*;
use tonic::Code;

async fn fail_edges(w: &World, times: u32) {
    w.exec("CREATE TABLE adr_db_hook (n INT NOT NULL) ENGINE=MyISAM")
        .await;
    sqlx::query("INSERT INTO adr_db_hook (n) VALUES (?)")
        .bind(times)
        .execute(&w.pool)
        .await
        .expect("countdown");
    w.exec(
        "CREATE TRIGGER forced_deadlock BEFORE INSERT ON adr_supersedes FOR EACH ROW \
         BEGIN \
           UPDATE adr_db_hook SET n = n - 1 WHERE n > 0; \
           IF ROW_COUNT() > 0 THEN \
             SIGNAL SQLSTATE '40001' SET MYSQL_ERRNO = 1213, MESSAGE_TEXT = 'forced deadlock'; \
           END IF; \
         END",
    )
    .await;
}

#[tokio::test]
async fn three_deadlocks_then_the_fourth_attempt_commits_once() {
    let w = World::fresh("adr_db_deadlock_three").await;
    let (t, _) = create(&w.db, scope(A, P), valid("target")).await;
    fail_edges(&w, 3).await;
    let (_, n) = create(&w.db, scope(A, P), superseding("s", ACCEPTED, &[&t])).await;
    assert_eq!(n, 2);
    assert_eq!(w.footprint().await, (2, 1, 2, Some(2)));
    assert_eq!(w.status_version(&t).await, (SUPERSEDED as i8, 2));
}

#[tokio::test]
async fn four_deadlocks_answer_unavailable_and_leave_nothing() {
    let w = World::fresh("adr_db_deadlock_four").await;
    let (t, _) = create(&w.db, scope(A, P), valid("target")).await;
    fail_edges(&w, 4).await;
    let err = try_create(&w.db, scope(A, P), superseding("s", ACCEPTED, &[&t]))
        .await
        .expect_err("four deadlocks");
    assert_eq!(err.code(), Code::Unavailable, "{err:?}");
    assert_eq!(w.footprint().await, (1, 0, 1, Some(1)));
    assert_eq!(w.status_version(&t).await, (ACCEPTED as i8, 1));
}
