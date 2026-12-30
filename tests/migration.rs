//! The schema of stage S2 (`plans/the-adr-module.md`, "Schema"): migrations 1-4
//! and what the engine enforces itself (D82: a contract binds where it is
//! enforced).
//!
//! Every insert here goes straight to the table. S2 has no RPC that writes a
//! row, and the point is what the ENGINE refuses, whoever the writer is.

mod support;

use sqlx::MySqlPool;
use support::World;

/// `4025` is `ER_CONSTRAINT_FAILED` (a `CHECK`). `1406` is `ER_DATA_TOO_LONG`:
/// under the strict `sql_mode` MariaDB ships with, a value wider than its
/// `VARCHAR` is refused. `1062` is `ER_DUP_ENTRY`. `1452` is a foreign key
/// that names no parent row.
const CHECK_FAILED: &str = "4025";
const DATA_TOO_LONG: &str = "1406";
const DUPLICATE: &str = "1062";
const NO_PARENT: &str = "1452";

/// MariaDB's own error number, not the SQLSTATE: `CHECK` and duplicate-key
/// refusals share SQLSTATE `23000`, so only the number tells them apart.
fn code(err: &sqlx::Error) -> String {
    err.as_database_error()
        .and_then(|e| e.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>())
        .map(|e| e.number().to_string())
        .unwrap_or_else(|| panic!("not a MariaDB refusal: {err}"))
}

/// One column of `information_schema.COLUMNS`, every text field cast to
/// `CHAR` so sqlx decodes it the same way on every engine version.
#[derive(Debug)]
struct Column {
    column_type: String,
    nullable: String,
    collation: Option<String>,
    default: Option<String>,
}

async fn column(pool: &MySqlPool, table: &str, name: &str) -> Column {
    let row: (String, String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT CAST(column_type AS CHAR), CAST(is_nullable AS CHAR), \
         CAST(collation_name AS CHAR), CAST(column_default AS CHAR) FROM information_schema.columns \
         WHERE table_schema = DATABASE() AND table_name = ? AND column_name = ?",
    )
    .bind(table)
    .bind(name)
    .fetch_optional(pool)
    .await
    .expect("columns")
    .unwrap_or_else(|| panic!("{table}.{name} does not exist"));
    Column {
        column_type: row.0,
        nullable: row.1,
        collation: row.2,
        default: row.3,
    }
}

/// The columns of index `index` on `table`, in key order, and whether it is
/// unique.
async fn index_columns(pool: &MySqlPool, table: &str, index: &str) -> (Vec<String>, bool) {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT CAST(column_name AS CHAR), CAST(non_unique AS SIGNED) \
         FROM information_schema.statistics \
         WHERE table_schema = DATABASE() AND table_name = ? AND index_name = ? \
         ORDER BY seq_in_index",
    )
    .bind(table)
    .bind(index)
    .fetch_all(pool)
    .await
    .expect("statistics");
    let unique = rows.first().is_some_and(|r| r.1 == 0);
    (rows.into_iter().map(|r| r.0).collect(), unique)
}

/// Insert one `adr` row with the given id, project, number and title; every
/// other column takes a valid value.
async fn insert_adr(
    pool: &MySqlPool,
    id: &str,
    project: &str,
    number: u32,
    title: &str,
) -> Result<(), sqlx::Error> {
    insert_adr_with_context(pool, id, project, number, title, "context").await
}

async fn insert_adr_with_context(
    pool: &MySqlPool,
    id: &str,
    project: &str,
    number: u32,
    title: &str,
    context: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO adr (id, project_id, owner_user_id, visibility, created_by, updated_by, \
         number, title, status, decided_on, decision, context, rationale, consequences, \
         revisit_trigger, alternatives_rejected, legacy_supersedes) \
         VALUES (?, ?, 'u1', 1, 'u1', 'u1', ?, ?, 1, '2026-12-12', 'd', ?, 'r', 'c', 't', '[]', '[]')",
    )
    .bind(id)
    .bind(project)
    .bind(number)
    .bind(title)
    .bind(context)
    .execute(pool)
    .await
    .map(|_| ())
}

#[tokio::test]
async fn an_empty_database_boots_to_migration_5_with_the_four_tables() {
    let w = World::fresh("adr_db_migration_boot").await;
    assert_eq!(w.applied, 5, "migrations 1-5 apply, and no other");
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT CAST(table_name AS CHAR) FROM information_schema.tables \
         WHERE table_schema = DATABASE() AND table_name LIKE 'adr%' \
         ORDER BY table_name",
    )
    .fetch_all(&w.pool)
    .await
    .expect("tables");
    assert_eq!(
        tables,
        ["adr", "adr_counter", "adr_supersedes", "adr_write"]
    );
}

/// Migration 5 (S3, ADR-1882): one nullable `ADD COLUMN`, the digest column.
#[tokio::test]
async fn migration_5_adds_the_nullable_digest_column_in_one_statement() {
    let set = yadgar_adr_db::schema::migrations().expect("set");
    let m5 = set
        .pending_after(4)
        .find(|m| m.version == 5)
        .expect("migration 5");
    assert_eq!(
        m5.sql,
        "ALTER TABLE adr ADD COLUMN fields_sha256 BINARY(32) NULL DEFAULT NULL"
    );
    let w = World::fresh("adr_db_migration_five").await;
    let c = column(&w.pool, "adr", "fields_sha256").await;
    assert_eq!(c.column_type, "binary(32)");
    assert_eq!(c.nullable, "YES");
    assert_eq!(c.default.as_deref().unwrap_or("NULL"), "NULL");
}

#[tokio::test]
async fn the_columns_have_the_planned_types() {
    let w = World::fresh("adr_db_migration_columns").await;
    for (table, name, expected) in [
        ("adr", "id", "varchar(96)"),
        ("adr", "number", "int(10) unsigned"),
        ("adr", "title", "varchar(256)"),
        ("adr", "status", "tinyint(4)"),
        ("adr", "decided_on", "date"),
        ("adr", "decision", "mediumtext"),
        ("adr", "context", "mediumtext"),
        ("adr", "rationale", "mediumtext"),
        ("adr", "consequences", "mediumtext"),
        ("adr", "revisit_trigger", "mediumtext"),
        ("adr", "subsystem", "varchar(128)"),
        ("adr_supersedes", "adr_id", "varchar(96)"),
        ("adr_supersedes", "target_id", "varchar(96)"),
        ("adr_counter", "id", "tinyint(3) unsigned"),
        ("adr_counter", "next_number", "int(10) unsigned"),
    ] {
        let c = column(&w.pool, table, name).await;
        assert_eq!(c.column_type, expected, "{table}.{name}");
    }
    // MariaDB spells JSON as LONGTEXT with a `JSON_VALID` CHECK; the CHECK is
    // what `an_alternatives_column_refuses_text_that_is_not_json` holds.
    for name in ["alternatives_rejected", "legacy_supersedes"] {
        let c = column(&w.pool, "adr", name).await;
        assert_eq!(c.column_type, "longtext", "adr.{name}");
        assert_eq!(c.nullable, "NO", "adr.{name}");
    }
}

#[tokio::test]
async fn two_projects_cannot_hold_the_same_number() {
    let w = World::fresh("adr_db_migration_unique_number").await;
    insert_adr(&w.pool, "adr-1", "proj-a", 7, "first")
        .await
        .expect("the first row takes number 7");
    let err = insert_adr(&w.pool, "adr-2", "proj-b", 7, "second")
        .await
        .expect_err("number 7 is taken estate-wide (ADR-1636)");
    assert_eq!(code(&err), DUPLICATE, "{err}");
    insert_adr(&w.pool, "adr-3", "proj-b", 8, "third")
        .await
        .expect("a different number is free");
}

#[tokio::test]
async fn the_number_key_is_unique_on_number_alone() {
    let w = World::fresh("adr_db_migration_keys").await;
    let (cols, unique) = index_columns(&w.pool, "adr", "uq_adr_number").await;
    assert_eq!(cols, ["number"]);
    assert!(unique, "uq_adr_number is unique");
    let (cols, unique) = index_columns(&w.pool, "adr", "ix_adr_project_status").await;
    assert_eq!(cols, ["project_id", "status"]);
    assert!(!unique, "ix_adr_project_status is a plain key");
    let (cols, unique) = index_columns(&w.pool, "adr_supersedes", "PRIMARY").await;
    assert_eq!(cols, ["adr_id", "target_id"]);
    assert!(unique);
    let (cols, unique) = index_columns(&w.pool, "adr_supersedes", "ix_adr_supersedes_target").await;
    assert_eq!(cols, ["target_id"]);
    assert!(!unique);
}

#[tokio::test]
async fn the_counter_holds_no_row_and_refuses_id_2() {
    let w = World::fresh("adr_db_migration_counter").await;
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM adr_counter")
        .fetch_one(&w.pool)
        .await
        .expect("count");
    assert_eq!(rows, 0, "the migration inserts no row (S3 creates it)");

    let err = sqlx::query("INSERT INTO adr_counter (id, next_number) VALUES (2, 1)")
        .execute(&w.pool)
        .await
        .expect_err("id 2 fails the CHECK");
    assert_eq!(code(&err), CHECK_FAILED, "{err}");

    sqlx::query("INSERT INTO adr_counter (id, next_number) VALUES (1, 1)")
        .execute(&w.pool)
        .await
        .expect("id 1 is the one row");
    let err = sqlx::query("INSERT INTO adr_counter (id, next_number) VALUES (1, 9)")
        .execute(&w.pool)
        .await
        .expect_err("a second id 1 is a duplicate key");
    assert_eq!(code(&err), DUPLICATE, "{err}");
}

#[tokio::test]
async fn a_title_of_257_code_points_is_refused_and_256_of_four_bytes_is_taken() {
    let w = World::fresh("adr_db_migration_title").await;
    let too_long = "é".repeat(257);
    let err = insert_adr(&w.pool, "adr-1", "p", 1, &too_long)
        .await
        .expect_err("257 code points are refused");
    // Under the strict sql_mode the column width refuses first (1406); the
    // CHECK is the backstop where the mode is lax.
    assert!(
        [CHECK_FAILED, DATA_TOO_LONG].contains(&code(&err).as_str()),
        "{err}"
    );

    let four_bytes = "😀".repeat(256);
    assert_eq!(four_bytes.chars().count(), 256);
    assert_eq!(four_bytes.len(), 1024);
    insert_adr(&w.pool, "adr-2", "p", 2, &four_bytes)
        .await
        .expect("256 code points of 4-byte characters fit");
    let back: String = sqlx::query_scalar("SELECT title FROM adr WHERE id = 'adr-2'")
        .fetch_one(&w.pool)
        .await
        .expect("read back");
    assert_eq!(back, four_bytes);
}

#[tokio::test]
async fn the_title_check_refuses_an_empty_title() {
    let w = World::fresh("adr_db_migration_title_check").await;
    let err = insert_adr(&w.pool, "adr-1", "p", 1, "")
        .await
        .expect_err("a title has 1 to 256 code points");
    assert_eq!(code(&err), CHECK_FAILED, "{err}");
}

#[tokio::test]
async fn a_supersedes_row_must_name_real_adrs_on_both_ends() {
    let w = World::fresh("adr_db_migration_fk").await;
    insert_adr(&w.pool, "adr-1", "p", 1, "one")
        .await
        .expect("1");
    insert_adr(&w.pool, "adr-2", "p", 2, "two")
        .await
        .expect("2");

    let err =
        sqlx::query("INSERT INTO adr_supersedes (adr_id, target_id) VALUES ('adr-2', 'nope')")
            .execute(&w.pool)
            .await
            .expect_err("a target that names no adr row is refused");
    assert_eq!(code(&err), NO_PARENT, "{err}");
    let err =
        sqlx::query("INSERT INTO adr_supersedes (adr_id, target_id) VALUES ('nope', 'adr-1')")
            .execute(&w.pool)
            .await
            .expect_err("an adr_id that names no adr row is refused");
    assert_eq!(code(&err), NO_PARENT, "{err}");

    sqlx::query("INSERT INTO adr_supersedes (adr_id, target_id) VALUES ('adr-2', 'adr-1')")
        .execute(&w.pool)
        .await
        .expect("an edge between two real records");
    let err =
        sqlx::query("INSERT INTO adr_supersedes (adr_id, target_id) VALUES ('adr-2', 'adr-1')")
            .execute(&w.pool)
            .await
            .expect_err("the pair is the primary key");
    assert_eq!(code(&err), DUPLICATE, "{err}");
}

#[tokio::test]
async fn a_27303_byte_context_reads_back_byte_identical() {
    let w = World::fresh("adr_db_migration_context").await;
    // The largest ADR body today (F3), in two-byte characters plus one ASCII
    // byte so the length is odd and the bytes are not all ASCII.
    let context = format!("{}x", "é".repeat(13_651));
    assert_eq!(context.len(), 27_303);
    insert_adr_with_context(&w.pool, "adr-1", "p", 1, "t", &context)
        .await
        .expect("insert");
    let back: Vec<u8> =
        sqlx::query_scalar("SELECT CAST(context AS BINARY) FROM adr WHERE id = 'adr-1'")
            .fetch_one(&w.pool)
            .await
            .expect("read back");
    assert_eq!(back, context.as_bytes());
}

#[tokio::test]
async fn a_context_past_the_text_limit_is_stored_because_the_column_is_mediumtext() {
    let w = World::fresh("adr_db_migration_context_1mib").await;
    // One MiB is the bound on a whole record (ADR-1636). TEXT holds 65,535
    // bytes; MEDIUMTEXT holds 16 MiB.
    let context = "é".repeat(500_000);
    assert_eq!(context.len(), 1_000_000);
    insert_adr_with_context(&w.pool, "adr-1", "p", 1, "t", &context)
        .await
        .expect("insert");
    let back: Vec<u8> =
        sqlx::query_scalar("SELECT CAST(context AS BINARY) FROM adr WHERE id = 'adr-1'")
            .fetch_one(&w.pool)
            .await
            .expect("read back");
    assert_eq!(back.len(), 1_000_000);
    assert_eq!(back, context.as_bytes());
}

#[tokio::test]
async fn an_alternatives_column_refuses_text_that_is_not_json() {
    let w = World::fresh("adr_db_migration_json").await;
    insert_adr(&w.pool, "adr-1", "p", 1, "t")
        .await
        .expect("valid");
    for column in ["alternatives_rejected", "legacy_supersedes"] {
        let err = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE adr SET {column} = 'not json' WHERE id = 'adr-1'"
        )))
        .execute(&w.pool)
        .await
        .expect_err("not JSON");
        assert_eq!(code(&err), CHECK_FAILED, "{column}: {err}");
    }
}

#[tokio::test]
async fn adr_write_has_the_claim_columns_and_key() {
    let w = World::fresh("adr_db_migration_write").await;
    assert_eq!(
        column(&w.pool, "adr_write", "idem_key").await.column_type,
        "varchar(255)"
    );
    for (name, expected, nullable) in [
        ("project_id", "varchar(255)", "NO"),
        ("user_id", "varchar(64)", "NO"),
        ("rpc", "varchar(32)", "NO"),
        ("response", "blob", "NO"),
        ("request_fingerprint", "binary(32)", "YES"),
        ("caller_fingerprint", "binary(32)", "YES"),
        ("created_at", "timestamp", "NO"),
    ] {
        let c = column(&w.pool, "adr_write", name).await;
        assert_eq!(c.column_type, expected, "adr_write.{name}");
        assert_eq!(c.nullable, nullable, "adr_write.{name}");
    }
    let (cols, unique) = index_columns(&w.pool, "adr_write", "PRIMARY").await;
    assert_eq!(cols, ["project_id", "user_id", "idem_key"]);
    assert!(unique);
}

#[tokio::test]
async fn adr_write_takes_a_255_character_key_and_refuses_256() {
    let w = World::fresh("adr_db_migration_write_key").await;
    for (len, expect_ok) in [(255usize, true), (256, false)] {
        let key = "k".repeat(len);
        let res = sqlx::query(
            "INSERT INTO adr_write (project_id, user_id, idem_key, rpc, response) \
             VALUES ('p', 'u', ?, 'CreateAdr', '')",
        )
        .bind(&key)
        .execute(&w.pool)
        .await;
        if expect_ok {
            res.expect("255 characters fit");
        } else {
            let err = res.expect_err("256 characters are refused");
            assert_eq!(code(&err), DATA_TOO_LONG, "{err}");
        }
    }
}

#[tokio::test]
async fn every_key_and_id_column_is_utf8mb4_nopad_bin() {
    let w = World::fresh("adr_db_migration_collation").await;
    for (table, name) in [
        ("adr", "id"),
        ("adr", "project_id"),
        ("adr", "subsystem"),
        ("adr", "owner_user_id"),
        ("adr", "created_by"),
        ("adr", "updated_by"),
        ("adr", "team_id"),
        ("adr_supersedes", "adr_id"),
        ("adr_supersedes", "target_id"),
        ("adr_write", "project_id"),
        ("adr_write", "user_id"),
        ("adr_write", "idem_key"),
        ("adr_write", "rpc"),
    ] {
        let c = column(&w.pool, table, name).await;
        assert_eq!(
            c.collation.as_deref(),
            Some("utf8mb4_nopad_bin"),
            "{table}.{name}"
        );
    }
}

/// MariaDB forces a JSON column to `utf8mb4_bin`, whatever the table default
/// says, so the two JSON columns are the one exception to the test above.
#[tokio::test]
async fn the_json_columns_are_the_one_exception_to_nopad_bin() {
    let w = World::fresh("adr_db_migration_json_collation").await;
    for name in ["alternatives_rejected", "legacy_supersedes"] {
        let c = column(&w.pool, "adr", name).await;
        assert_eq!(c.collation.as_deref(), Some("utf8mb4_bin"), "adr.{name}");
    }
}

/// The `Meta` envelope columns as task-db's: what each one is, whether it takes
/// NULL and what it defaults to.
#[tokio::test]
async fn the_meta_envelope_columns_have_the_planned_shape() {
    let w = World::fresh("adr_db_migration_envelope").await;
    let version = column(&w.pool, "adr", "version").await;
    assert_eq!(version.column_type, "bigint(20) unsigned");
    assert_eq!(version.nullable, "NO");
    assert_eq!(version.default.as_deref(), Some("1"));

    let visibility = column(&w.pool, "adr", "visibility").await;
    assert_eq!(visibility.column_type, "tinyint(4)");
    assert_eq!(visibility.nullable, "NO");

    let deleted_at = column(&w.pool, "adr", "deleted_at").await;
    assert_eq!(deleted_at.nullable, "YES");
    assert_eq!(deleted_at.default.as_deref(), Some("NULL"));
}

#[tokio::test]
async fn visibility_is_1_to_4_and_nothing_else() {
    let w = World::fresh("adr_db_migration_visibility").await;
    for (n, visibility, ok) in [
        (1u32, 0i32, false),
        (2, 1, true),
        (3, 4, true),
        (4, 5, false),
    ] {
        let res = sqlx::query(
            "INSERT INTO adr (id, project_id, owner_user_id, visibility, created_by, updated_by, \
             number, title, status, decided_on, decision, context, rationale, consequences, \
             revisit_trigger, alternatives_rejected, legacy_supersedes) \
             VALUES (?, 'p', 'u1', ?, 'u1', 'u1', ?, 't', 1, '2026-12-12', 'd', 'c', 'r', 'c', 't', '[]', '[]')",
        )
        .bind(format!("adr-{n}"))
        .bind(visibility)
        .bind(n)
        .execute(&w.pool)
        .await;
        if ok {
            res.unwrap_or_else(|e| panic!("visibility {visibility} is taken: {e}"));
        } else {
            let err = res.expect_err("visibility outside 1..4 is refused");
            assert_eq!(code(&err), CHECK_FAILED, "visibility {visibility}: {err}");
        }
    }
}

#[tokio::test]
async fn idem_keys_compare_byte_for_byte() {
    let w = World::fresh("adr_db_migration_write_bytes").await;
    for key in ["Key", "key", "key "] {
        sqlx::query(
            "INSERT INTO adr_write (project_id, user_id, idem_key, rpc, response) \
             VALUES ('p', 'u', ?, 'CreateAdr', '')",
        )
        .bind(key)
        .execute(&w.pool)
        .await
        .unwrap_or_else(|e| panic!("{key:?} is its own key: {e}"));
    }
}
