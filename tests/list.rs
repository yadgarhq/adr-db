//! `ListAdrs` (stage S4): the statuses filter, the SUMMARY view, keyset pages
//! bounded in bytes, the read predicate and the digest.
//!
//! The data of the first criteria is 3 PROPOSED, 4 ACCEPTED and 2 SUPERSEDED
//! records. A SUPERSEDED record exists only because an ACCEPTED one superseded
//! it, so two ACCEPTED records here are the superseders.

mod support;

use prost::Message as _;
use support::*;
use tonic::Code;
use yadgar_adr_db::boot::{ProjectArm, Seed, WriteConfig};
use yadgar_adr_db::pb::yadgar::adr::v1::{Adr, AdrStatus, AdrSummary, ListAdrsRequest};
use yadgar_adr_db::pb::yadgar::common::v1::Visibility;

const PRIVATE: i32 = Visibility::Private as i32;
const PROJECT: i32 = Visibility::Project as i32;
const FOUR_MIB: usize = 4 * 1024 * 1024;

/// The mixed data. Returns `(proposed, accepted, superseded)` ids.
async fn nine(w: &World) -> (Vec<String>, Vec<String>, Vec<String>) {
    let s = || scope(A, P);
    let mut proposed = Vec::new();
    for i in 0..3 {
        let (id, _) = create(&w.db, s(), with_status(&format!("prop{i}"), PROPOSED)).await;
        proposed.push(id);
    }
    let (t1, _) = create(&w.db, s(), valid("t1")).await;
    let (t2, _) = create(&w.db, s(), valid("t2")).await;
    let (s1, _) = create(&w.db, s(), superseding("s1", ACCEPTED, &[&t1])).await;
    let (s2, _) = create(&w.db, s(), superseding("s2", ACCEPTED, &[&t2])).await;
    let (x1, _) = create(&w.db, s(), valid("x1")).await;
    let (x2, _) = create(&w.db, s(), valid("x2")).await;
    (proposed, vec![s1, s2, x1, x2], vec![t1, t2])
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

#[tokio::test]
async fn statuses_filter_returns_the_binding_set_in_id_order() {
    let w = World::fresh("adr_db_list_statuses").await;
    let (proposed, accepted, _) = nine(&w).await;
    let mut req = list_req(scope(A, P));
    req.statuses = vec![PROPOSED, ACCEPTED];
    let page = list(&w.db, req).await;
    let want = sorted([proposed, accepted].concat());
    assert_eq!(want.len(), 7);
    assert_eq!(ids(&page), want);
    assert!(page.summaries.is_empty());
}

#[tokio::test]
async fn no_filter_returns_all_and_the_shipped_status_alone_still_filters() {
    let w = World::fresh("adr_db_list_no_filter").await;
    let (proposed, accepted, superseded) = nine(&w).await;
    let page = list(&w.db, list_req(scope(A, P))).await;
    assert_eq!(
        ids(&page),
        sorted([proposed, accepted, superseded.clone()].concat())
    );
    let mut req = list_req(scope(A, P));
    req.status = Some(SUPERSEDED);
    assert_eq!(ids(&list(&w.db, req).await), sorted(superseded));
}

#[tokio::test]
async fn both_status_and_statuses_is_invalid_argument() {
    let w = World::fresh("adr_db_list_both").await;
    nine(&w).await;
    let mut req = list_req(scope(A, P));
    req.status = Some(SUPERSEDED);
    req.statuses = vec![ACCEPTED];
    let err = try_list(&w.db, req).await.expect_err("both");
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
}

#[tokio::test]
async fn an_unknown_status_or_view_is_invalid_argument() {
    let w = World::fresh("adr_db_list_unknown_enum").await;
    nine(&w).await;
    let cases: Vec<ListAdrsRequest> = vec![
        ListAdrsRequest {
            statuses: vec![AdrStatus::Unspecified as i32],
            ..list_req(scope(A, P))
        },
        ListAdrsRequest {
            statuses: vec![99],
            ..list_req(scope(A, P))
        },
        ListAdrsRequest {
            status: Some(99),
            ..list_req(scope(A, P))
        },
        ListAdrsRequest {
            view: 9,
            ..list_req(scope(A, P))
        },
    ];
    for req in cases {
        let err = try_list(&w.db, req.clone()).await.expect_err("refused");
        assert_eq!(err.code(), Code::InvalidArgument, "{req:?}: {err:?}");
    }
}

#[tokio::test]
async fn summary_view_has_no_prose_and_matches_get_for_every_row() {
    let w = World::fresh("adr_db_list_summary").await;
    let (_, accepted, superseded) = nine(&w).await;
    // A record with a subsystem and a legacy edge, so those fields are not blank.
    let rich = Adr {
        subsystem: " Adr-DB ".into(),
        legacy_supersedes: vec!["urn:yadgar:ledger:yadgarhq/docs:803".into()],
        ..valid("rich")
    };
    create(&w.db, scope(A, P), rich).await;
    let mut req = list_req(scope(A, P));
    req.view = SUMMARY;
    let page = list(&w.db, req).await;
    assert!(page.adrs.is_empty());
    assert_eq!(page.summaries.len(), 10);
    let number_of = |id: &str| {
        let id = id.to_string();
        let db = &w.db;
        async move { get(db, scope(A, P), &id).await.number }
    };
    for s in &page.summaries {
        let g = get(&w.db, scope(A, P), &s.id).await;
        assert_eq!(s.number, g.number, "{}", s.id);
        assert_eq!(s.title, g.title);
        assert_eq!(s.status, g.status);
        assert_eq!(s.decided_on, g.decided_on);
        assert_eq!(s.subsystem, g.subsystem);
        assert_eq!(s.version, g.meta.as_ref().expect("meta").version);
        assert_eq!(s.legacy_supersedes, g.legacy_supersedes);
        let mut supersedes = Vec::new();
        for id in &g.supersedes {
            supersedes.push(number_of(id).await);
        }
        assert_eq!(s.supersedes_numbers, supersedes, "{}", s.title);
        let mut by = Vec::new();
        for id in &g.superseded_by {
            by.push(number_of(id).await);
        }
        assert_eq!(s.superseded_by_numbers, by, "{}", s.title);
    }
    // The edges are present in the data: a vacuous match proves nothing.
    assert!(page
        .summaries
        .iter()
        .any(|s| !s.supersedes_numbers.is_empty()));
    assert!(page
        .summaries
        .iter()
        .any(|s| !s.superseded_by_numbers.is_empty()));
    assert_eq!(
        page.summaries.len(),
        accepted.len() + superseded.len() + 3 + 1
    );
}

#[tokio::test]
async fn a_full_page_stops_before_4_mib_and_paging_returns_every_record_once() {
    let w = World::fresh("adr_db_list_bytes").await;
    let context = "x".repeat(27_303);
    let mut all = Vec::new();
    for i in 0..200 {
        let adr = Adr {
            context: context.clone(),
            ..valid(&format!("big{i}"))
        };
        all.push(create(&w.db, scope(A, P), adr).await.0);
    }
    let (mut seen, mut token, mut pages) = (Vec::new(), String::new(), 0);
    loop {
        let mut req = list_req(scope(A, P));
        req.page_size = 500;
        req.page_token = token.clone();
        let page = list(&w.db, req).await;
        pages += 1;
        assert!(page.encoded_len() < FOUR_MIB, "page {pages}");
        assert!(!page.adrs.is_empty(), "a non-empty page holds a record");
        seen.extend(ids(&page));
        token = page.next_page_token.clone();
        if token.is_empty() {
            break;
        }
        assert!(pages < 20, "paging does not end");
    }
    assert!(pages >= 2, "200 x 27 KB passes one 4 MiB page");
    assert_eq!(seen, sorted(all));
}

#[tokio::test]
async fn records_near_the_1_mib_bound_fill_a_page_to_the_byte_budget_and_never_empty_it() {
    let w = World::fresh("adr_db_list_one_record").await;
    // Five records of about 1 MiB each (ADR-1636): three fit in 4 MiB.
    let big = || Adr {
        context: "y".repeat(1024 * 1024 - 64),
        ..valid("big")
    };
    let mut made = Vec::new();
    for _ in 0..5 {
        made.push(create(&w.db, scope(A, P), big()).await.0);
    }
    let mut req = list_req(scope(A, P));
    req.page_size = 500;
    let first = list(&w.db, req.clone()).await;
    assert_eq!(first.adrs.len(), 3);
    assert!(first.encoded_len() < FOUR_MIB);
    assert_eq!(first.next_page_token, ids(&first)[2]);
    req.page_token = first.next_page_token.clone();
    let second = list(&w.db, req).await;
    assert_eq!(second.adrs.len(), 2);
    assert!(second.next_page_token.is_empty());
    assert_eq!([ids(&first), ids(&second)].concat(), sorted(made));
}

#[tokio::test]
async fn page_size_defaults_to_50_and_is_capped_at_500() {
    let w = World::fresh("adr_db_list_page_size").await;
    for i in 0..510 {
        create(&w.db, scope(A, P), valid(&format!("n{i}"))).await;
    }
    let size = |n: i32| {
        let mut req = list_req(scope(A, P));
        req.page_size = n;
        req.view = SUMMARY;
        let db = &w.db;
        async move { list(db, req).await }
    };
    let first = size(0).await;
    assert_eq!(first.summaries.len(), 50);
    assert!(!first.next_page_token.is_empty());
    assert_eq!(size(-3).await.summaries.len(), 50);
    assert_eq!(size(501).await.summaries.len(), 500);
    assert_eq!(size(500).await.summaries.len(), 500);
    assert_eq!(size(1).await.summaries.len(), 1);
    // The last page of a set that ends exactly on the page holds no token.
    let mut req = list_req(scope(A, P));
    req.page_size = 500;
    req.view = SUMMARY;
    let page = list(&w.db, req.clone()).await;
    req.page_token = page.next_page_token;
    let rest = list(&w.db, req).await;
    assert_eq!(rest.summaries.len(), 10);
    assert!(rest.next_page_token.is_empty());
}

/// A's three records in `p`: two PROJECT, one PRIVATE.
async fn three(w: &World) -> (Vec<String>, String) {
    let (a, _) = create(&w.db, scope(A, P), with_visibility("pr1", PROJECT)).await;
    let (b, _) = create(&w.db, scope(A, P), with_visibility("pr2", PROJECT)).await;
    let (c, _) = create(&w.db, scope(A, P), with_visibility("mine", PRIVATE)).await;
    (vec![a, b], c)
}

async fn both_views(
    db: &yadgar_adr_db::service::AdrDb,
    scope: yadgar_adr_db::pb::yadgar::common::v1::Scope,
) -> (Vec<String>, Vec<String>) {
    let full = ids(&list(db, list_req(scope.clone())).await);
    let mut req = list_req(scope);
    req.view = SUMMARY;
    let summary = summary_ids(&list(db, req).await);
    (full, summary)
}

#[tokio::test]
async fn a_member_lists_the_project_records_and_not_the_private_one() {
    let w = World::fresh("adr_db_list_member").await;
    let (project, private) = three(&w).await;
    let (full, summary) = both_views(&w.db, scope(B, P)).await;
    assert_eq!(full, sorted(project.clone()));
    assert_eq!(summary, sorted(project.clone()));
    let (full, summary) = both_views(&w.db, scope(A, P)).await;
    let all = sorted([project, vec![private]].concat());
    assert_eq!(full, all);
    assert_eq!(summary, all);
}

#[tokio::test]
async fn with_the_project_arm_off_a_member_lists_nothing_and_the_owner_lists_all() {
    let w = World::fresh("adr_db_list_counting").await;
    let (project, private) = three(&w).await;
    let off = w.with(WriteConfig {
        seed: Seed::At(1),
        arm: ProjectArm::Off,
    });
    let (full, summary) = both_views(&off, scope(B, P)).await;
    assert!(full.is_empty() && summary.is_empty());
    let (full, summary) = both_views(&off, scope(A, P)).await;
    let all = sorted([project, vec![private]].concat());
    assert_eq!(full, all);
    assert_eq!(summary, all);
}

#[tokio::test]
async fn a_list_in_another_project_holds_only_that_project() {
    let w = World::fresh("adr_db_list_other_project").await;
    three(&w).await;
    let (q1, _) = create(&w.db, scope(A, Q), valid("q1")).await;
    let (q2, _) = create(&w.db, scope(A, Q), valid("q2")).await;
    let (full, summary) = both_views(&w.db, scope(A, Q)).await;
    assert_eq!(full, sorted(vec![q1, q2]));
    assert_eq!(full, summary);
}

#[tokio::test]
async fn the_read_set_widens_the_axis_but_the_project_arm_stays_on_the_project() {
    let w = World::fresh("adr_db_list_read_set").await;
    let (in_p, _) = create(&w.db, scope(A, P), with_visibility("p", PROJECT)).await;
    let (in_q, _) = create(&w.db, scope(A, Q), with_visibility("q", PROJECT)).await;
    let set = |user: &str| {
        let mut s = scope(user, P);
        s.project_ids = vec![P.into(), Q.into()];
        s
    };
    let (full, _) = both_views(&w.db, set(A)).await;
    assert_eq!(full, sorted(vec![in_p.clone(), in_q]));
    // B's PROJECT arm reaches p only, never another member of the set.
    let (full, _) = both_views(&w.db, set(B)).await;
    assert_eq!(full, vec![in_p]);
}

#[tokio::test]
async fn the_read_set_checks_refuse_a_set_without_the_project_or_over_1024() {
    let w = World::fresh("adr_db_list_read_set_checks").await;
    let mut s = scope(A, P);
    s.project_ids = vec![Q.into()];
    let err = try_list(&w.db, list_req(s)).await.expect_err("no p");
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
    let mut s = scope(A, P);
    s.project_ids = (0..1025).map(|i| format!("yadgar:project:{i}")).collect();
    s.project_ids[0] = P.into();
    let err = try_list(&w.db, list_req(s)).await.expect_err("1025");
    assert_eq!(err.code(), Code::InvalidArgument, "{err:?}");
}

#[tokio::test]
async fn a_stored_team_or_org_row_lists_for_its_owner_only_and_a_deleted_row_for_nobody() {
    let w = World::fresh("adr_db_list_unknown_levels").await;
    let (team, _) = create(&w.db, scope(A, P), valid("team")).await;
    let (org, _) = create(&w.db, scope(A, P), valid("org")).await;
    let (gone, _) = create(&w.db, scope(A, P), with_visibility("gone", PROJECT)).await;
    w.exec(&format!(
        "UPDATE adr SET visibility = 2 WHERE id = '{team}'"
    ))
    .await;
    w.exec(&format!("UPDATE adr SET visibility = 3 WHERE id = '{org}'"))
        .await;
    w.exec(&format!(
        "UPDATE adr SET deleted_at = NOW() WHERE id = '{gone}'"
    ))
    .await;
    let (b, _) = both_views(&w.db, scope(B, P)).await;
    assert!(b.is_empty(), "{b:?}");
    let (a, _) = both_views(&w.db, scope(A, P)).await;
    assert_eq!(a, sorted(vec![team, org]));
}

#[tokio::test]
async fn a_full_record_carries_the_digest_get_returns_and_a_summary_has_none() {
    let w = World::fresh("adr_db_list_digest").await;
    let (_, accepted, _) = nine(&w).await;
    let page = list(&w.db, list_req(scope(A, P))).await;
    assert_eq!(page.adrs.len(), 9);
    for adr in &page.adrs {
        let id = adr.meta.as_ref().expect("meta").id.clone();
        let g = get(&w.db, scope(A, P), &id).await;
        assert_eq!(adr.fields_sha256.len(), 32, "{id}");
        assert_eq!(adr.fields_sha256, g.fields_sha256, "{id}");
        assert_eq!(adr, &g, "a listed record is the record GetAdr returns");
    }
    assert!(accepted.len() == 4);
    // AdrSummary has no digest field: this destructuring names every field and
    // fails to compile if one is added (AO8).
    let AdrSummary {
        id: _,
        version: _,
        number: _,
        title: _,
        status: _,
        decided_on: _,
        subsystem: _,
        supersedes_numbers: _,
        superseded_by_numbers: _,
        legacy_supersedes: _,
    } = AdrSummary::default();
}

#[tokio::test]
async fn superseded_by_counts_only_live_accepted_or_superseded_superseders_as_get_does() {
    let w = World::fresh("adr_db_list_superseded_by").await;
    let (t, _) = create(&w.db, scope(A, P), valid("t")).await;
    let (u, _) = create(&w.db, scope(A, P), valid("u")).await;
    // A PROPOSED superseder: its edge waits and counts for nothing.
    create(&w.db, scope(A, P), superseding("waits", PROPOSED, &[&t])).await;
    // An ACCEPTED superseder that is then soft-deleted: its edge stops counting.
    let (gone, _) = create(&w.db, scope(A, P), superseding("gone", ACCEPTED, &[&u])).await;
    w.exec(&format!(
        "UPDATE adr SET deleted_at = NOW() WHERE id = '{gone}'"
    ))
    .await;
    let mut req = list_req(scope(A, P));
    req.view = SUMMARY;
    let summaries = list(&w.db, req).await.summaries;
    let full = list(&w.db, list_req(scope(A, P))).await.adrs;
    for id in [&t, &u] {
        assert!(get(&w.db, scope(A, P), id).await.superseded_by.is_empty());
        let s = summaries.iter().find(|s| &s.id == id).expect("summary");
        assert!(s.superseded_by_numbers.is_empty(), "{id}");
        let f = full
            .iter()
            .find(|a| a.meta.as_ref().expect("meta").id == *id)
            .expect("full");
        assert!(f.superseded_by.is_empty(), "{id}");
    }
}
