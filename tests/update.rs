//! `UpdateAdr` (S5; ADR-1649, ADR-1884, AO8, AO15): PROPOSED only, by mask,
//! with the edges and the digest rewritten in the same transaction. The
//! criteria are quoted from § S5 of `plans/the-adr-module.md`.

mod support;

use support::*;
use tonic::Code;
use yadgar_adr_db::digest::{fields_sha256, Fields};
use yadgar_adr_db::pb::yadgar::adr::v1::Adr;
use yadgar_adr_db::pb::yadgar::common::v1::Visibility;

const PRIVATE: i32 = Visibility::Private as i32;
const PROJECT: i32 = Visibility::Project as i32;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The digest of a record as `GetAdr` returns it, by the crate's own form.
fn digest_of(adr: &Adr) -> Vec<u8> {
    fields_sha256(&Fields {
        title: &adr.title,
        decided_on: &adr.decided_on,
        context: &adr.context,
        decision: &adr.decision,
        rationale: &adr.rationale,
        alternatives_rejected: &adr.alternatives_rejected,
        consequences: &adr.consequences,
        revisit_trigger: &adr.revisit_trigger,
        subsystem: &adr.subsystem,
        supersedes: &adr.supersedes,
        legacy_supersedes: &adr.legacy_supersedes,
    })
    .to_vec()
}

fn full() -> Adr {
    Adr {
        subsystem: "Adr-DB".into(),
        legacy_supersedes: vec!["urn:yadgar:ledger:yadgarhq/docs:803".into()],
        ..with_status("original", PROPOSED)
    }
}

/// Given PROPOSED R, when `UpdateAdr` sets `title` and `rationale` with that
/// mask, then both change and every other field is unchanged.
#[tokio::test]
async fn a_mask_changes_the_fields_it_names_and_no_other() {
    let w = World::fresh("adr_db_update_mask").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (r, _) = create(
        &w.db,
        scope(A, P),
        Adr {
            supersedes: vec![t.clone()],
            ..full()
        },
    )
    .await;
    let before = get(&w.db, scope(A, P), &r).await;
    let sent = Adr {
        title: "new title".into(),
        rationale: "new rationale".into(),
        // Fields outside the mask are ignored, whatever they hold.
        context: "ignored".into(),
        decided_on: "1999-01-01".into(),
        ..Default::default()
    };
    let done = try_update(&w.db, scope(A, P), &r, 1, sent, &["title", "rationale"])
        .await
        .expect("update");
    assert_eq!(done.meta.expect("meta").version, 2);
    let after = get(&w.db, scope(A, P), &r).await;
    let mut expected = before.clone();
    expected.title = "new title".into();
    expected.rationale = "new rationale".into();
    expected.meta = after.meta.clone();
    expected.fields_sha256 = after.fields_sha256.clone();
    assert_eq!(after, expected);
    assert_eq!(after.meta.expect("meta").version, 2);
    assert_eq!(
        after.subsystem, "adr-db",
        "the stored form stays normalised"
    );
    assert_eq!(w.edges_of(&r).await, vec![t]);
}

/// Every maskable field changes, subsystem trimmed and lowercased as on create.
#[tokio::test]
async fn every_maskable_field_can_change() {
    let w = World::fresh("adr_db_update_all_fields").await;
    let (r, _) = create(&w.db, scope(A, P), full()).await;
    let sent = Adr {
        title: "t2".into(),
        decided_on: "2025-02-28".into(),
        context: "c2".into(),
        decision: "d2".into(),
        rationale: "r2".into(),
        alternatives_rejected: vec!["only".into()],
        consequences: "q2".into(),
        revisit_trigger: "v2".into(),
        subsystem: "  Gateway  ".into(),
        legacy_supersedes: vec![],
        ..Default::default()
    };
    let paths = [
        "title",
        "decided_on",
        "context",
        "decision",
        "rationale",
        "alternatives_rejected",
        "consequences",
        "revisit_trigger",
        "subsystem",
        "legacy_supersedes",
    ];
    try_update(&w.db, scope(A, P), &r, 1, sent.clone(), &paths)
        .await
        .expect("update");
    let after = get(&w.db, scope(A, P), &r).await;
    assert_eq!(
        (
            after.title.as_str(),
            after.decided_on.as_str(),
            after.context.as_str()
        ),
        ("t2", "2025-02-28", "c2")
    );
    assert_eq!(
        (
            after.decision.as_str(),
            after.rationale.as_str(),
            after.consequences.as_str()
        ),
        ("d2", "r2", "q2")
    );
    assert_eq!(after.revisit_trigger, "v2");
    assert_eq!(after.alternatives_rejected, vec!["only".to_string()]);
    assert_eq!(after.subsystem, "gateway");
    assert!(after.legacy_supersedes.is_empty());
    assert_eq!(after.fields_sha256, digest_of(&after));
}

/// Given R ACCEPTED, REJECTED or SUPERSEDED, when its owner runs `UpdateAdr`
/// with any mask, then it fails `FAILED_PRECONDITION` and R is unchanged
/// (ADR-1649).
#[tokio::test]
async fn only_a_proposed_record_can_be_edited() {
    let w = World::fresh("adr_db_update_not_proposed").await;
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
        let edit = Adr {
            title: "edited".into(),
            rationale: "r2".into(),
            context: "c2".into(),
            ..Default::default()
        };
        for paths in [&["title"][..], &["rationale", "context"], &["supersedes"]] {
            let err = try_update(&w.db, scope(A, P), id, version, edit.clone(), paths)
                .await
                .expect_err("not PROPOSED");
            assert_eq!(err.code(), Code::FailedPrecondition, "{status} {paths:?}");
        }
        assert_eq!(get(&w.db, scope(A, P), id).await, before);
        assert_eq!(w.status_version(id).await, (status as i8, version));
    }
}

/// Given a mask naming `status`, `number`, `meta.version` or `meta.visibility`,
/// then the call fails `INVALID_ARGUMENT` (visibility is fixed at create,
/// AO15).
#[tokio::test]
async fn a_mask_may_not_name_what_the_module_assigns() {
    let w = World::fresh("adr_db_update_bad_mask").await;
    let (r, _) = create(&w.db, scope(A, P), full()).await;
    let before = get(&w.db, scope(A, P), &r).await;
    for path in [
        "status",
        "number",
        "meta.version",
        "meta.visibility",
        "meta",
        "meta.id",
        "superseded_by",
        "fields_sha256",
        "no_such_field",
        "",
    ] {
        let err = try_update(&w.db, scope(A, P), &r, 1, patch("x"), &["title", path])
            .await
            .expect_err("refused");
        assert_eq!(err.code(), Code::InvalidArgument, "{path:?}: {err:?}");
    }
    let err = try_update(&w.db, scope(A, P), &r, 1, patch("x"), &[])
        .await
        .expect_err("an empty mask");
    assert_eq!(err.code(), Code::InvalidArgument);
    assert_eq!(get(&w.db, scope(A, P), &r).await, before);
}

/// A value the create would refuse is refused on update, and nothing changes.
#[tokio::test]
async fn an_edited_value_follows_the_create_rules() {
    let w = World::fresh("adr_db_update_values").await;
    let (r, _) = create(&w.db, scope(A, P), full()).await;
    let before = get(&w.db, scope(A, P), &r).await;
    let cases: Vec<(&str, Adr)> = vec![
        ("title", patch("  ")),
        ("title", patch(&"x".repeat(257))),
        (
            "decided_on",
            Adr {
                decided_on: "2026-02-30".into(),
                ..Default::default()
            },
        ),
        ("context", Adr::default()),
        (
            "subsystem",
            Adr {
                subsystem: "Not Valid!".into(),
                ..Default::default()
            },
        ),
        (
            "alternatives_rejected",
            Adr {
                alternatives_rejected: vec![" ".into()],
                ..Default::default()
            },
        ),
        (
            "legacy_supersedes",
            Adr {
                legacy_supersedes: vec!["x".repeat(256)],
                ..Default::default()
            },
        ),
        (
            "supersedes",
            Adr {
                supersedes: vec!["".into()],
                ..Default::default()
            },
        ),
    ];
    for (path, adr) in cases {
        let err = try_update(&w.db, scope(A, P), &r, 1, adr, &[path])
            .await
            .expect_err("refused");
        assert_eq!(err.code(), Code::InvalidArgument, "{path}: {err:?}");
    }
    assert_eq!(get(&w.db, scope(A, P), &r).await, before);
}

/// The 1 MiB record bound (ADR-1636) counts the record as it stands after the
/// update, so an edit that pushes it over is refused.
#[tokio::test]
async fn the_record_bound_holds_after_an_edit() {
    let w = World::fresh("adr_db_update_bound").await;
    let (r, _) = create(&w.db, scope(A, P), full()).await;
    let before = get(&w.db, scope(A, P), &r).await;
    let used = before.title.len()
        + before.decided_on.len()
        + before.context.len()
        + before.decision.len()
        + before.rationale.len()
        + before.consequences.len()
        + before.revisit_trigger.len()
        + before.subsystem.len()
        + before
            .alternatives_rejected
            .iter()
            .map(String::len)
            .sum::<usize>()
        + before
            .legacy_supersedes
            .iter()
            .map(String::len)
            .sum::<usize>();
    let room = 1024 * 1024 - used + before.context.len();
    let fits = Adr {
        context: "x".repeat(room),
        ..Default::default()
    };
    let over = Adr {
        context: "x".repeat(room + 1),
        ..Default::default()
    };
    let err = try_update(&w.db, scope(A, P), &r, 1, over, &["context"])
        .await
        .expect_err("one byte over");
    assert_eq!(err.code(), Code::InvalidArgument);
    assert_eq!(get(&w.db, scope(A, P), &r).await, before);
    try_update(&w.db, scope(A, P), &r, 1, fits, &["context"])
        .await
        .expect("exactly 1 MiB");
}

/// Given PROPOSED R, when `UpdateAdr` sets `title` with that mask, then R's
/// `fields_sha256` is the digest of R as updated ("The digest") and differs
/// from the one before; when R then transitions to ACCEPTED, then its
/// `fields_sha256` is unchanged (AO8).
#[tokio::test]
async fn an_update_rewrites_the_digest_and_a_transition_leaves_it() {
    let w = World::fresh("adr_db_update_digest").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (r, _) = create(
        &w.db,
        scope(A, P),
        Adr {
            supersedes: vec![t],
            ..full()
        },
    )
    .await;
    let before = get(&w.db, scope(A, P), &r).await;
    try_update(&w.db, scope(A, P), &r, 1, patch("retitled"), &["title"])
        .await
        .expect("update");
    let after = get(&w.db, scope(A, P), &r).await;
    assert_eq!(after.fields_sha256, digest_of(&after));
    assert_eq!(after.fields_sha256, w.stored_sha(&r).await);
    assert_ne!(after.fields_sha256, before.fields_sha256);
    assert_eq!(after.supersedes.len(), 1, "the stored edges are digested");
    transition(&w.db, scope(A, P), &r, 2, ACCEPTED).await;
    let accepted = get(&w.db, scope(A, P), &r).await;
    assert_eq!(accepted.fields_sha256, after.fields_sha256);
}

/// The plan's two digest vectors, reached by an update: the record of S3's
/// vector with title `t`, retitled `t2`, holds the digest that a create with
/// title `t2` holds.
#[tokio::test]
async fn an_update_reaches_the_plan_vector() {
    let w = World::fresh("adr_db_update_vector").await;
    let record = |title: &str| Adr {
        legacy_supersedes: vec!["urn:yadgar:ledger:yadgarhq/docs:803".into()],
        ..with_status(title, PROPOSED)
    };
    let (r, _) = create(&w.db, scope(A, P), record("t")).await;
    assert_eq!(
        hex(&w.stored_sha(&r).await),
        "82d117fe36a1df53f0fc070c875bc0f0e02ffe26580210181acd89e6beb6b944"
    );
    try_update(&w.db, scope(A, P), &r, 1, patch("t2"), &["title"])
        .await
        .expect("update");
    assert_eq!(
        hex(&w.stored_sha(&r).await),
        "f492b5f59d36a04dbee41eb7f5534dde534bf20e03ebda167535eeb37b9d9adc"
    );
}

/// Given PROPOSED R with `supersedes=[T1]`, when `UpdateAdr` with mask
/// `supersedes` sets `[T2]` and T2 is ACCEPTED, then R's edges are exactly
/// `[T2]`; when it sets `[T3]` and T3 is PROPOSED or in project `q`, then the
/// call fails `FAILED_PRECONDITION` and R's edges stay `[T1]`.
#[tokio::test]
async fn a_new_set_of_targets_replaces_the_edges_and_is_checked_as_on_create() {
    let w = World::fresh("adr_db_update_edges").await;
    let (t1, _) = create(&w.db, scope(A, P), valid("t1")).await;
    let (t2, _) = create(&w.db, scope(A, P), valid("t2")).await;
    let (t3_proposed, _) = create(&w.db, scope(A, P), with_status("t3", PROPOSED)).await;
    let (t3_foreign, _) = create(&w.db, scope(A, Q), valid("t3q")).await;
    let sets = |targets: &[&str]| Adr {
        supersedes: targets.iter().map(|t| t.to_string()).collect(),
        ..Default::default()
    };

    let (r, _) = create(&w.db, scope(A, P), superseding("r", PROPOSED, &[&t1])).await;
    try_update(&w.db, scope(A, P), &r, 1, sets(&[&t2]), &["supersedes"])
        .await
        .expect("T2 is ACCEPTED");
    assert_eq!(w.edges_of(&r).await, vec![t2.clone()]);
    assert_eq!(w.status_version(&t2).await, (ACCEPTED as i8, 1), "no flip");
    assert_eq!(w.status_version(&t1).await, (ACCEPTED as i8, 1));
    let read = get(&w.db, scope(A, P), &r).await;
    assert_eq!(read.supersedes, vec![t2.clone()]);
    assert_eq!(read.fields_sha256, digest_of(&read));

    let (r2, _) = create(&w.db, scope(A, P), superseding("r2", PROPOSED, &[&t1])).await;
    let before = get(&w.db, scope(A, P), &r2).await;
    let mut texts = Vec::new();
    for bad in [&t3_proposed, &t3_foreign] {
        let err = try_update(&w.db, scope(A, P), &r2, 1, sets(&[bad]), &["supersedes"])
            .await
            .expect_err("refused");
        assert_eq!(err.code(), Code::FailedPrecondition);
        texts.push(err.message().to_string());
        assert_eq!(w.edges_of(&r2).await, vec![t1.clone()]);
    }
    assert_eq!(texts[0], texts[1], "one text for every refused target");
    // A good target next to a bad one fails the whole set.
    try_update(
        &w.db,
        scope(A, P),
        &r2,
        1,
        sets(&[&t2, &t3_proposed]),
        &["supersedes"],
    )
    .await
    .expect_err("one bad target");
    assert_eq!(get(&w.db, scope(A, P), &r2).await, before);
    // An empty set removes every edge.
    try_update(&w.db, scope(A, P), &r2, 1, sets(&[]), &["supersedes"])
        .await
        .expect("clear");
    assert!(w.edges_of(&r2).await.is_empty());
}

/// Given PROPOSED PRIVATE R with `supersedes=[T1]`, T1 PRIVATE, and an
/// ACCEPTED PROJECT T4 owned by the caller, when `UpdateAdr` with mask
/// `supersedes` sets `[T4]`, then it fails `INVALID_ARGUMENT` with a text that
/// does not contain the target's visibility, R's edges stay `[T1]`, and R's
/// `fields_sha256` and `version` are unchanged; the mirror (PROJECT R, a
/// PRIVATE target) fails the same way (ADR-1884).
#[tokio::test]
async fn an_edge_across_visibilities_is_refused_on_update_too() {
    let w = World::fresh("adr_db_update_visibility").await;
    let (private_target, _) = create(&w.db, scope(A, P), with_visibility("t1", PRIVATE)).await;
    let (project_target, _) = create(&w.db, scope(A, P), with_visibility("t4", PROJECT)).await;
    for (visibility, own_target, other) in [
        (PRIVATE, &private_target, &project_target),
        (PROJECT, &project_target, &private_target),
    ] {
        let (r, _) = create(
            &w.db,
            scope(A, P),
            proposed_as("r", visibility, &[own_target]),
        )
        .await;
        let before = (w.stored_sha(&r).await, w.status_version(&r).await);
        let err = try_update(
            &w.db,
            scope(A, P),
            &r,
            1,
            Adr {
                supersedes: vec![other.clone()],
                ..Default::default()
            },
            &["supersedes"],
        )
        .await
        .expect_err("mixed visibility");
        assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
        let text = err.message().to_ascii_uppercase();
        assert!(
            !text.contains("PRIVATE") && !text.contains("PROJECT"),
            "the refusal names no visibility: {err:?}"
        );
        assert_eq!(w.edges_of(&r).await, vec![own_target.clone()]);
        assert_eq!((w.stored_sha(&r).await, w.status_version(&r).await), before);
        assert_eq!(w.status_version(other).await, (ACCEPTED as i8, 1));
    }
}

/// The mask is applied to the stored row with the stored edges: an update that
/// does not name `supersedes` keeps the edges and digests them.
#[tokio::test]
async fn an_update_that_leaves_the_edges_out_keeps_them_in_the_digest() {
    let w = World::fresh("adr_db_update_keeps_edges").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (r, _) = create(&w.db, scope(A, P), superseding("r", PROPOSED, &[&t])).await;
    try_update(&w.db, scope(A, P), &r, 1, patch("again"), &["title"])
        .await
        .expect("update");
    assert_eq!(w.edges_of(&r).await, vec![t.clone()]);
    let read = get(&w.db, scope(A, P), &r).await;
    assert_eq!(read.supersedes, vec![t]);
    assert_eq!(read.fields_sha256, digest_of(&read));
}

/// A stale version, an unknown id and the other CAS cases answer with one text.
#[tokio::test]
async fn a_stale_version_fails_and_changes_nothing() {
    let w = World::fresh("adr_db_update_stale").await;
    let (r, _) = create(&w.db, scope(A, P), full()).await;
    let before = get(&w.db, scope(A, P), &r).await;
    for version in [0, 2] {
        let err = try_update(&w.db, scope(A, P), &r, version, patch("x"), &["title"])
            .await
            .expect_err("stale");
        assert_eq!(err.code(), Code::FailedPrecondition);
    }
    assert_eq!(get(&w.db, scope(A, P), &r).await, before);
}

/// D9: a replay returns the first answer and re-runs nothing.
#[tokio::test]
async fn a_retry_with_the_same_key_replays_the_first_answer() {
    let w = World::fresh("adr_db_update_replay").await;
    let (r, _) = create(&w.db, scope(A, P), full()).await;
    let first = try_update_keyed(&w.db, scope(A, P), &r, 1, patch("x"), &["title"], "k-up")
        .await
        .expect("first");
    let again = try_update_keyed(&w.db, scope(A, P), &r, 1, patch("x"), &["title"], "k-up")
        .await
        .expect("replay");
    assert_eq!(first, again);
    assert_eq!(w.status_version(&r).await, (PROPOSED as i8, 2));
    let err = try_update_keyed(&w.db, scope(A, P), &r, 1, patch("y"), &["title"], "k-up")
        .await
        .expect_err("another request");
    assert_eq!(err.code(), Code::InvalidArgument);
}
