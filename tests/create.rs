//! What `CreateAdr` refuses before it writes (AO15, the error table), and the
//! 1 MiB record bound (ADR-1636).

mod support;

use support::*;
use tonic::Code;
use yadgar_adr_db::pb::yadgar::adr::v1::Adr;
use yadgar_adr_db::pb::yadgar::common::v1::{Meta, Visibility};
use yadgar_adr_db::write::{MAX_SUPERSEDES, TARGET_REFUSED};

fn meta(m: Meta) -> Adr {
    Adr {
        meta: Some(m),
        ..valid("t")
    }
}

#[tokio::test]
async fn a_field_the_module_assigns_is_refused_and_nothing_is_written() {
    let w = World::fresh("adr_db_create_assigned_fields").await;
    let cases: Vec<(&str, Adr)> = vec![
        (
            "meta.id",
            meta(Meta {
                id: "yadgar:adr:mine".into(),
                ..Default::default()
            }),
        ),
        (
            "meta.team_id",
            meta(Meta {
                team_id: "team-1".into(),
                ..Default::default()
            }),
        ),
        (
            "number",
            Adr {
                number: 7,
                ..valid("t")
            },
        ),
        (
            "superseded_by",
            Adr {
                superseded_by: vec!["yadgar:adr:x".into()],
                ..valid("t")
            },
        ),
        (
            "fields_sha256",
            Adr {
                fields_sha256: vec![0; 32],
                ..valid("t")
            },
        ),
        ("TEAM", with_visibility("t", Visibility::Team as i32)),
        ("ORG", with_visibility("t", Visibility::Org as i32)),
        ("SUPERSEDED", with_status("t", SUPERSEDED)),
        (
            "REJECTED",
            with_status(
                "t",
                yadgar_adr_db::pb::yadgar::adr::v1::AdrStatus::Rejected as i32,
            ),
        ),
        ("UNSPECIFIED", with_status("t", 0)),
    ];
    for (what, adr) in cases {
        let err = try_create(&w.db, scope(A, P), adr).await.expect_err(what);
        assert_eq!(err.code(), Code::InvalidArgument, "{what}: {err:?}");
    }
    assert_eq!(w.footprint().await, (0, 0, 0, None));
}

#[tokio::test]
async fn a_required_field_left_blank_is_refused() {
    let w = World::fresh("adr_db_create_blank").await;
    let blanks: Vec<Adr> = vec![
        Adr {
            title: " ".into(),
            ..valid("t")
        },
        Adr {
            decided_on: "2026-02-30".into(),
            ..valid("t")
        },
        Adr {
            context: "".into(),
            ..valid("t")
        },
        Adr {
            subsystem: "Not Valid!".into(),
            ..valid("t")
        },
        Adr {
            alternatives_rejected: vec!["".into()],
            ..valid("t")
        },
        Adr {
            supersedes: vec!["yadgar:adr:x".into(), "yadgar:adr:x".into()],
            ..valid("t")
        },
    ];
    for adr in blanks {
        let err = try_create(&w.db, scope(A, P), adr.clone())
            .await
            .expect_err("blank");
        assert_eq!(err.code(), Code::InvalidArgument, "{adr:?}: {err:?}");
    }
    assert_eq!(w.footprint().await, (0, 0, 0, None));
}

const MIB: usize = 1024 * 1024;

/// The text of [`valid`] beside its context is `t`, `2026-12-30`, `d` `r` `q`
/// `v` and `a1` `a2`: 19 bytes. The fixture also sets `subsystem` and one
/// `legacy_supersedes` entry, so dropping either from the total moves the
/// bound. The context makes up the rest.
fn of_total(total: usize) -> Adr {
    let (subsystem, legacy) = ("adr.db", "urn:yadgar:ledger:yadgarhq/docs:803");
    let fixed = "t".len()
        + "2026-12-30".len()
        + "dqrv".len()
        + "a1a2".len()
        + subsystem.len()
        + legacy.len();
    Adr {
        context: "x".repeat(total - fixed),
        subsystem: subsystem.into(),
        legacy_supersedes: vec![legacy.into()],
        ..valid("t")
    }
}

#[tokio::test]
async fn a_record_of_1_mib_is_taken_and_one_byte_more_is_refused() {
    let w = World::fresh("adr_db_create_one_mib").await;
    let err = try_create(&w.db, scope(A, P), of_total(MIB + 1))
        .await
        .expect_err("over");
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
    assert_eq!(w.footprint().await, (0, 0, 0, None));

    let (id, _) = create(&w.db, scope(A, P), of_total(MIB)).await;
    let read = get(&w.db, scope(A, P), &id).await;
    assert_eq!(read.context.len(), of_total(MIB).context.len());
}

/// `n` distinct, well-formed ids no record has.
fn unknown_targets(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| format!("yadgar:adr:00000000-0000-7000-8000-{i:012}"))
        .collect()
}

/// The `supersedes` count bound: one entry more is INVALID_ARGUMENT before any
/// SQL; at the bound the call reaches the store and gets the target refusal,
/// not INTERNAL from the placeholder limit.
#[tokio::test]
async fn supersedes_holds_at_most_max_supersedes_entries() {
    let w = World::fresh("adr_db_create_supersedes_bound").await;
    let over = Adr {
        supersedes: unknown_targets(MAX_SUPERSEDES + 1),
        ..valid("t")
    };
    let err = try_create(&w.db, scope(A, P), over)
        .await
        .expect_err("over");
    assert_eq!(err.code(), Code::InvalidArgument, "{:?}", err.code());
    assert!(
        err.message().contains(&MAX_SUPERSEDES.to_string()),
        "{}",
        err.message()
    );
    assert_eq!(w.footprint().await, (0, 0, 0, None));

    let at = Adr {
        supersedes: unknown_targets(MAX_SUPERSEDES),
        ..valid("t")
    };
    let err = try_create(&w.db, scope(A, P), at)
        .await
        .expect_err("unknown targets");
    assert_eq!(err.code(), Code::FailedPrecondition, "{:?}", err.code());
    assert_eq!(err.message(), TARGET_REFUSED);
    assert_eq!(w.footprint().await, (0, 0, 0, None));
}

/// A refusal does not echo a multi-MiB value into the grpc-message trailer.
#[tokio::test]
async fn a_refusal_echoes_at_most_a_short_prefix_of_the_input() {
    let w = World::fresh("adr_db_create_short_echo").await;
    let huge = "Z".repeat(MIB + 1);
    let cases = [
        Adr {
            subsystem: huge.clone(),
            ..valid("t")
        },
        Adr {
            decided_on: huge,
            ..valid("t")
        },
    ];
    for adr in cases {
        let err = try_create(&w.db, scope(A, P), adr)
            .await
            .expect_err("refused");
        assert_eq!(err.code(), Code::InvalidArgument);
        assert!(err.message().len() <= 512, "{} bytes", err.message().len());
    }
    assert_eq!(w.footprint().await, (0, 0, 0, None));
}
