//! Every migration adr-db has shipped stays byte for byte as it shipped
//! (the rule task-db learned in yaadgaar #488 and #249).
//!
//! `yadgar-store` records a SHA-256 of each applied migration's exact bytes and
//! refuses to boot when a recorded digest differs from the binary's. So a
//! cosmetic edit to an applied migration (a re-indent, a move to another
//! module, a change to a `format!` constant its SQL is built from) reaches no
//! deployed store as new SQL and instead stops every one of them booting.
//!
//! The digests are of each migration's SQL as the PR that added it shipped it. They are literals, never derived at run time. The
//! comparison uses `Migration::checksum`, the same function the boot check
//! calls, so this test and the boot refusal cannot disagree about what a digest
//! is.

use yadgar_adr_db::schema;

const FROZEN: [(u64, &str, &str); 5] = [
    (
        1,
        "create_adr",
        "72dc49b756968f1ac8d5411c4e6468a431d41b401b7450042f27bbed2630941d",
    ),
    (
        2,
        "create_adr_supersedes",
        "ba9c95825fe53604f24c0c34487a252d2bbc9fb6ede180b86630cdedd4bfa024",
    ),
    (
        3,
        "create_adr_counter",
        "76ef5b8f6b623754140529f029997576c0f3b022845be7e26e729f7e94581c9f",
    ),
    (
        4,
        "adr_write_claim",
        "b6282b93107bcd434277beeb55d4e9c950bd813e365df4570cee9fe4f40499d5",
    ),
    // S3 (ADR-1882): `ALTER TABLE adr ADD COLUMN fields_sha256 BINARY(32) NULL
    // DEFAULT NULL`, on one line, as `tests/migration.rs` pins it.
    (
        5,
        "adr_fields_sha256",
        "2605b56b5270183fbf614ec86cfff6112f86351738ec244fadb6e8ed6bd70797",
    ),
];

#[test]
fn every_shipped_migration_is_unchanged() {
    let set = schema::migrations().expect("set");
    let all: Vec<_> = set.pending_after(0).collect();
    for (version, name, digest) in FROZEN {
        let m = all
            .iter()
            .find(|m| m.version == version)
            .unwrap_or_else(|| panic!("migration {version} is gone"));
        assert_eq!(m.name, name, "migration {version} was renamed");
        assert_eq!(
            m.checksum(),
            digest,
            "migration {version} ({name}) was edited"
        );
    }
}

#[test]
fn the_set_holds_exactly_the_frozen_migrations() {
    // A new migration is added here deliberately, with its digest, in the PR
    // that adds it. Forgetting to is the failure this assertion names.
    let set = schema::migrations().expect("set");
    let expected: Vec<u64> = FROZEN.iter().map(|(v, _, _)| *v).collect();
    assert_eq!(set.versions(), expected);
}
