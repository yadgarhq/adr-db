//! `PROJECT_VALIDATION_MODE` and `PROJECT_VALIDATION_ORG_GRANTS` (AO2):
//! required, `counting` or `enforcing`, refused otherwise naming the variable
//! and its chart key, and both logged at boot.

mod support;

use support::*;

#[tokio::test]
async fn an_unusable_value_refuses_the_boot_naming_the_variable_and_its_chart_key() {
    let keys = [
        ("PROJECT_VALIDATION_MODE", "projectValidation.mode"),
        (
            "PROJECT_VALIDATION_ORG_GRANTS",
            "projectValidation.orgGrants",
        ),
    ];
    for (k, (key, chart_key)) in keys.into_iter().enumerate() {
        for (i, bad) in [None, Some(""), Some("open")].into_iter().enumerate() {
            let db = format!("adr_db_boot_validation_bad_{k}_{i}");
            let mut booted = boot_with(&db, false, &[(key, bad)]).await;
            let line = refusal(&mut booted);
            assert!(line.contains(key), "{key} {bad:?}: {line}");
            assert!(line.contains(chart_key), "{key} {bad:?}: {line}");
        }
    }
}

#[tokio::test]
async fn counting_and_enforcing_boot_and_the_log_carries_both_values() {
    for (db, mode, grants) in [
        ("adr_db_boot_validation_ce", "counting", "enforcing"),
        ("adr_db_boot_validation_ec", "enforcing", "counting"),
    ] {
        let mut booted = boot_with(
            db,
            true,
            &[
                ("PROJECT_VALIDATION_MODE", Some(mode)),
                ("PROJECT_VALIDATION_ORG_GRANTS", Some(grants)),
            ],
        )
        .await;
        let line = write_configuration_line(&mut booted);
        assert!(
            line.contains(&format!("\"project_validation_mode\":\"{mode}\"")),
            "{line}"
        );
        assert!(
            line.contains(&format!("\"project_validation_org_grants\":\"{grants}\"")),
            "{line}"
        );
    }
}
