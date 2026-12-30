//! `PROJECT_VALIDATION_ORG_GRANTS` (AO2): required, `counting` or `enforcing`,
//! refused otherwise naming the variable and its chart key, and logged at boot.
//! There is no `mode` knob (yaadgaar #1170, ADR-1785).

mod support;

use support::*;

#[tokio::test]
async fn an_unusable_value_refuses_the_boot_naming_the_variable_and_its_chart_key() {
    let (key, chart_key) = (
        "PROJECT_VALIDATION_ORG_GRANTS",
        "projectValidation.orgGrants",
    );
    {
        for (i, bad) in [None, Some(""), Some("open")].into_iter().enumerate() {
            let db = format!("adr_db_boot_validation_bad_{i}");
            let mut booted = boot_with(&db, false, &[(key, bad)]).await;
            let line = refusal(&mut booted);
            assert!(line.contains(key), "{key} {bad:?}: {line}");
            assert!(line.contains(chart_key), "{key} {bad:?}: {line}");
        }
    }
}

#[tokio::test]
async fn counting_and_enforcing_boot_and_the_log_carries_the_value() {
    for (db, grants) in [
        ("adr_db_boot_validation_counting", "counting"),
        ("adr_db_boot_validation_enforcing", "enforcing"),
    ] {
        let mut booted =
            boot_with(db, true, &[("PROJECT_VALIDATION_ORG_GRANTS", Some(grants))]).await;
        let line = write_configuration_line(&mut booted);
        assert!(
            line.contains(&format!("\"project_validation_org_grants\":\"{grants}\"")),
            "{line}"
        );
        assert!(!line.contains("project_validation_mode"), "{line}");
    }
}
