//! This module's migrations. `yadgar-store` runs them; it never holds them (D7).
//!
//! Migrations are APPENDED, never edited. A store that has applied version 1
//! never applies it again, and `yadgar-store` refuses to boot when an applied
//! migration's bytes changed, so `tests/migrations_frozen.rs` pins each digest.
//!
//! One function each rather than one list of literals: a migration is an
//! independent, immutable unit, and a name puts its reasoning next to its SQL.
//!
//! EACH MIGRATION IS ONE STATEMENT, a plain string literal: the argocd E4 pin
//! audit admits a `CREATE TABLE` without a human only as class A, and a second
//! statement, a `format!` or a table option other than ENGINE, CHARSET, COLLATE
//! and COMMENT is red there.
//!
//! EVERY TABLE IS `utf8mb4_nopad_bin` (#1107). Ids, keys and claim keys compare
//! byte for byte, with no case or accent folding and no trailing-space padding.
//! No column here is searched by a folded comparison, so the table default
//! carries it to every text column rather than one clause per column.
//!
//! NO `ROW_FORMAT=DYNAMIC` CLAUSE: the E4 class A grammar refuses the option.
//! MariaDB's default row format is DYNAMIC.
//!
//! LATER MIGRATIONS ARE APPENDED BY THEIR OWN STAGES (`plans/the-adr-module.md`):
//! a migration is added to [`migrations`] after the last one, in merge order.

use yadgar_store::migrate::{Migration, MigrationError, MigrationSet};

pub fn migrations() -> Result<MigrationSet, MigrationError> {
    MigrationSet::new(vec![
        create_adr(),
        create_adr_supersedes(),
        create_adr_counter(),
        adr_write_claim(),
        adr_fields_sha256(),
    ])
}

/// One row per decision record.
///
/// WHO READS AND WHO WRITES (ADR-1650). Every member of a record's project
/// reads it (get and list). Writes that change an existing record stay with its
/// owner. This table holds the facts that rule runs on: `project_id` is the
/// project whose members read the row, and `owner_user_id` is the one writer.
/// The table enforces neither: `adr` and the gateway check membership, and
/// `adr-db` checks the owner in its handlers (S3 to S5).
///
/// NUMBERS COME FROM ONE COUNTER FOR THE WHOLE ESTATE (ADR-1636). `number` is
/// unique across all projects, so `UNIQUE (number)` carries no `project_id`:
/// "Two projects can never both hold the same ADR number." The counter is
/// [`create_adr_counter`]'s one row. A deleted record keeps its row (`deleted_at`
/// is set), so its number is never handed out again.
///
/// - The `Meta` envelope columns are task-db's.
/// - `title` is 1 to 256 code points. `VARCHAR(256)` counts characters under
///   `utf8mb4`, so strict mode refuses a 257th first; the `CHECK` refuses an
///   empty title and is the backstop where the mode is lax.
/// - `visibility` is `common.v1.Visibility`: PRIVATE 1, TEAM 2, ORG 3,
///   PROJECT 4. The `CHECK` refuses 0 (UNSPECIFIED, never persisted) and any
///   number past 4, whoever writes the row.
/// - `status` is PROPOSED 1, ACCEPTED 2, SUPERSEDED 3, REJECTED 4. NO `CHECK`
///   holds it: the enum may grow (AO5), and a changed `CHECK` needs a
///   human-gated migration.
/// - The prose columns are `MEDIUMTEXT`: the 1 MiB record bound (ADR-1636)
///   exceeds the 65,535 bytes of `TEXT`.
/// - `alternatives_rejected` and `legacy_supersedes` are JSON arrays of strings.
///   MariaDB spells JSON as `LONGTEXT` with a `JSON_VALID` `CHECK`, and forces
///   the column to `utf8mb4_bin`: the JSON columns are the one exception to the
///   table's `utf8mb4_nopad_bin`.
/// - `subsystem` is empty when unset. `superseded_by` is not stored: it is
///   derived on every read from `adr_supersedes` (ADR-1636).
fn create_adr() -> Migration {
    Migration {
        version: 1,
        name: "create_adr".into(),
        sql: "CREATE TABLE adr (
                  id                    VARCHAR(96)  NOT NULL PRIMARY KEY,
                  version               BIGINT UNSIGNED NOT NULL DEFAULT 1,
                  project_id            VARCHAR(255) NOT NULL,
                  owner_user_id         VARCHAR(64)  NOT NULL,
                  team_id               VARCHAR(64)  NOT NULL DEFAULT '',
                  visibility            TINYINT      NOT NULL,
                  created_by            VARCHAR(64)  NOT NULL,
                  updated_by            VARCHAR(64)  NOT NULL,
                  created_at            TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP,
                  updated_at            TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP
                                                     ON UPDATE CURRENT_TIMESTAMP,
                  deleted_at            TIMESTAMP    NULL DEFAULT NULL,
                  number                INT UNSIGNED NOT NULL,
                  title                 VARCHAR(256) NOT NULL,
                  status                TINYINT      NOT NULL,
                  decided_on            DATE         NOT NULL,
                  decision              MEDIUMTEXT   NOT NULL,
                  context               MEDIUMTEXT   NOT NULL,
                  rationale             MEDIUMTEXT   NOT NULL,
                  consequences          MEDIUMTEXT   NOT NULL,
                  revisit_trigger       MEDIUMTEXT   NOT NULL,
                  alternatives_rejected JSON         NOT NULL,
                  subsystem             VARCHAR(128) NOT NULL DEFAULT '',
                  legacy_supersedes     JSON         NOT NULL,
                  UNIQUE KEY uq_adr_number (number),
                  KEY ix_adr_project_status (project_id, status),
                  CONSTRAINT ck_adr_title CHECK (CHAR_LENGTH(title) BETWEEN 1 AND 256),
                  CONSTRAINT ck_adr_visibility CHECK (visibility BETWEEN 1 AND 4)
              ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_nopad_bin"
            .into(),
    }
}

/// The supersede edges: `adr_id` supersedes `target_id`.
///
/// The primary key is the pair. `KEY (target_id)` serves the derived
/// `superseded_by` read (the edges that point at a record). Both columns are
/// foreign keys to `adr.id`, so an edge never names a record that does not
/// exist.
fn create_adr_supersedes() -> Migration {
    Migration {
        version: 2,
        name: "create_adr_supersedes".into(),
        sql: "CREATE TABLE adr_supersedes (
                  adr_id    VARCHAR(96) NOT NULL,
                  target_id VARCHAR(96) NOT NULL,
                  PRIMARY KEY (adr_id, target_id),
                  KEY ix_adr_supersedes_target (target_id),
                  CONSTRAINT fk_adr_supersedes_adr FOREIGN KEY (adr_id) REFERENCES adr (id),
                  CONSTRAINT fk_adr_supersedes_target FOREIGN KEY (target_id) REFERENCES adr (id)
              ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_nopad_bin"
            .into(),
    }
}

/// The estate's one number counter (ADR-1636).
///
/// ONE ROW FOR THE WHOLE ESTATE, not one per project: `CHECK (id = 1)` leaves
/// room for exactly that row. `next_number` is the last number handed out, as
/// task-db's. THIS MIGRATION INSERTS NO ROW. S3 creates it, from the seed, on
/// the first create after the seed is set; until then a create fails closed.
fn create_adr_counter() -> Migration {
    Migration {
        version: 3,
        name: "create_adr_counter".into(),
        sql: "CREATE TABLE adr_counter (
                  id          TINYINT UNSIGNED NOT NULL PRIMARY KEY,
                  next_number INT UNSIGNED     NOT NULL,
                  CONSTRAINT ck_adr_counter_id CHECK (id = 1)
              ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_nopad_bin"
            .into(),
    }
}

/// The idempotency claim table, in the column contract of `yadgar-store`'s
/// claim unit (tag S1, ADR-1620), as block-db's `block_write` and task-db's
/// `task_write` once migrations 4 and 6 had landed.
///
/// - The key is `(project_id, user_id, idem_key)`.
/// - `idem_key` is `VARCHAR(255)`, the bound the S2 criterion states. `adr`
///   and `adr-db` refuse a longer key before any write.
/// - `response` is a `BLOB`: the stored answer the claim replays.
/// - `request_fingerprint` and `caller_fingerprint` exist from the first
///   migration (D9 as amended, ADR-1051), nullable.
fn adr_write_claim() -> Migration {
    Migration {
        version: 4,
        name: "adr_write_claim".into(),
        sql: "CREATE TABLE adr_write (
                  project_id          VARCHAR(255) NOT NULL,
                  user_id             VARCHAR(64)  NOT NULL,
                  idem_key            VARCHAR(255) NOT NULL,
                  rpc                 VARCHAR(32)  NOT NULL,
                  response            BLOB         NOT NULL,
                  request_fingerprint BINARY(32)   NULL DEFAULT NULL,
                  caller_fingerprint  BINARY(32)   NULL DEFAULT NULL,
                  created_at          TIMESTAMP    NOT NULL DEFAULT CURRENT_TIMESTAMP,
                  PRIMARY KEY (project_id, user_id, idem_key)
              ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_nopad_bin"
            .into(),
    }
}

/// The digest column (S3, AO8, "The digest"): SHA-256 of the record's
/// caller-written fields in the canonical form (`src/digest.rs`).
///
/// NULLABLE, AND ONE STATEMENT ON ONE LINE. ADR-1882: "Columns that later
/// stages need and that the plan defers (for example a digest column) are
/// added later as nullable columns, which E4 admits without a human." The
/// argocd E4 audit rates an `ADD COLUMN ... NOT NULL` without a literal
/// default as human-gated. No row predates it (every S2 RPC answered
/// `UNIMPLEMENTED`), and S3's create writes it in the create transaction, so
/// no row this code writes holds NULL.
fn adr_fields_sha256() -> Migration {
    Migration {
        version: 5,
        name: "adr_fields_sha256".into(),
        sql: "ALTER TABLE adr ADD COLUMN fields_sha256 BINARY(32) NULL DEFAULT NULL".into(),
    }
}
