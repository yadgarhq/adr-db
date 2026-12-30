use super::*;

#[test]
fn a_real_date_is_a_day_the_calendar_has() {
    for ok in ["2026-12-30", "2024-02-29", "2000-02-29", "1000-01-01"] {
        assert!(real_date(ok), "{ok}");
    }
    for bad in [
        "2026-02-29",
        "1900-02-29",
        "2026-13-01",
        "2026-04-31",
        "2026-00-10",
        "2026-1-01",
        "26-12-30",
        "2026/12/30",
        "",
        "0999-12-31",
    ] {
        assert!(!real_date(bad), "{bad}");
    }
}

#[test]
fn the_default_is_project_only_for_an_org_class_with_a_project() {
    let s = |class: i32, project: &str| Scope {
        user_id: "u".into(),
        project_id: project.into(),
        project_class: class,
        ..Default::default()
    };
    assert_eq!(default_visibility(&s(1, "p")), Visibility::Project);
    for (class, project) in [(1, ""), (2, "p"), (0, "p"), (7, "p")] {
        assert_eq!(default_visibility(&s(class, project)), Visibility::Private);
    }
}
