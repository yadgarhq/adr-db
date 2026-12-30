//! `ADR_NUMBER_SEED` (AO1, ADR-1651): required, `unseeded` or a positive
//! whole number, refused otherwise naming the variable and `numberSeed`, and
//! logged at boot.

mod support;

use support::*;

#[tokio::test]
async fn an_unusable_seed_refuses_the_boot_naming_the_variable_and_the_chart_key() {
    for (i, bad) in [None, Some(""), Some("0"), Some("-1"), Some("abc")]
        .into_iter()
        .enumerate()
    {
        let db = format!("adr_db_boot_seed_bad_{i}");
        let mut booted = boot_with(&db, false, &[("ADR_NUMBER_SEED", bad)]).await;
        let line = refusal(&mut booted);
        assert!(line.contains("ADR_NUMBER_SEED"), "{bad:?}: {line}");
        assert!(line.contains("numberSeed"), "{bad:?}: {line}");
    }
}

#[tokio::test]
async fn unseeded_and_a_number_boot_and_the_log_carries_the_value() {
    for (db, value) in [
        ("adr_db_boot_seed_unseeded", "unseeded"),
        ("adr_db_boot_seed_1614", "1614"),
    ] {
        let mut booted = boot_with(db, true, &[("ADR_NUMBER_SEED", Some(value))]).await;
        let line = write_configuration_line(&mut booted);
        assert!(
            line.contains(&format!("\"number_seed\":\"{value}\"")),
            "{value}: {line}"
        );
    }
}
