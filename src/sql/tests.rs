use super::*;

fn scope(project: &str, set: &[&str]) -> Scope {
    Scope {
        user_id: "u1".into(),
        project_id: project.into(),
        project_ids: set.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

#[test]
fn an_empty_set_reads_the_resolved_project_alone() {
    assert_eq!(
        read_set_of(&scope("p", &[])).unwrap(),
        vec!["p".to_string()]
    );
}

#[test]
fn a_set_without_the_resolved_project_or_over_1024_ids_is_invalid_argument() {
    let err = read_set_of(&scope("p", &["q"])).unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
    let many: Vec<String> = (0..=MAX_PROJECT_IDS).map(|i| format!("p{i}")).collect();
    let mut s = scope("p0", &[]);
    s.project_ids = many;
    assert_eq!(
        read_set_of(&s).unwrap_err().code(),
        tonic::Code::InvalidArgument
    );
    s.project_ids.truncate(MAX_PROJECT_IDS);
    assert_eq!(read_set_of(&s).unwrap().len(), MAX_PROJECT_IDS);
}

#[test]
fn the_project_arm_is_pinned_to_the_resolved_project_not_the_read_set() {
    let reach = Reach::read(&scope("p", &["p", "q"]), ProjectArm::On).unwrap();
    let (sql, binds) = reach.predicate("");
    assert_eq!(
        sql,
        "project_id IN (?, ?) AND (owner_user_id = ? OR (visibility = 4 AND project_id = ?)) \
         AND deleted_at IS NULL"
    );
    assert_eq!(binds, ["p", "q", "u1", "p"]);
}

#[test]
fn the_arm_is_off_when_the_chart_counts_or_there_is_no_project() {
    for (project, arm) in [("p", ProjectArm::Off), ("", ProjectArm::On)] {
        let reach = Reach::read(&scope(project, &[]), arm).unwrap();
        let (sql, binds) = reach.predicate("a.");
        assert_eq!(
            sql,
            "a.project_id IN (?) AND (a.owner_user_id = ?) AND a.deleted_at IS NULL"
        );
        assert_eq!(binds, [project, "u1"]);
    }
}

#[test]
fn a_scope_needs_a_user_and_not_a_project() {
    assert!(scope_of(&None).is_err());
    let mut s = scope("", &[]);
    assert!(scope_of(&Some(s.clone())).is_ok());
    s.user_id.clear();
    assert_eq!(
        scope_of(&Some(s)).unwrap_err().code(),
        tonic::Code::InvalidArgument
    );
}
