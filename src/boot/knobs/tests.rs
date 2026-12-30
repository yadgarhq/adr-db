use super::*;

fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |key| {
        pairs
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
    }
}

#[test]
fn unseeded_and_a_positive_number_are_seeds() {
    assert_eq!(
        number_seed(&env(&[(SEED_KEY, "unseeded")])).unwrap(),
        Seed::Unseeded
    );
    assert_eq!(
        number_seed(&env(&[(SEED_KEY, "1614")])).unwrap(),
        Seed::At(1614)
    );
    assert_eq!(
        number_seed(&env(&[(SEED_KEY, "4294967295")])).unwrap(),
        Seed::At(u32::MAX)
    );
}

#[test]
fn every_other_seed_refuses_naming_the_variable_and_the_chart_key() {
    for bad in ["", "0", "-1", "abc", "+5", "4294967296", "Unseeded", " 1"] {
        let pairs: &'static [(&str, &str)] = Box::leak(Box::new([(SEED_KEY, bad)]));
        let err = number_seed(&env(pairs)).unwrap_err().to_string();
        assert!(err.contains(SEED_KEY), "{bad:?}: {err}");
        assert!(err.contains(SEED_CHART_KEY), "{bad:?}: {err}");
    }
    let err = number_seed(&env(&[])).unwrap_err().to_string();
    assert!(
        err.contains(SEED_KEY) && err.contains(SEED_CHART_KEY),
        "{err}"
    );
}

#[test]
fn the_seed_displays_as_the_chart_writes_it() {
    assert_eq!(Seed::Unseeded.to_string(), "unseeded");
    assert_eq!(Seed::At(1614).to_string(), "1614");
}

#[test]
fn both_enforcing_turns_the_arm_on() {
    let on = env(&[(MODE_KEY, "enforcing"), (ORG_GRANTS_KEY, "enforcing")]);
    assert_eq!(project_arm(&on).unwrap(), ProjectArm::On);
}

#[test]
fn either_counting_turns_the_arm_off() {
    for pairs in [
        &[(MODE_KEY, "counting"), (ORG_GRANTS_KEY, "enforcing")],
        &[(MODE_KEY, "enforcing"), (ORG_GRANTS_KEY, "counting")],
        &[(MODE_KEY, "counting"), (ORG_GRANTS_KEY, "counting")],
    ] {
        assert_eq!(project_arm(&env(pairs)).unwrap(), ProjectArm::Off);
    }
}

#[test]
fn an_absent_empty_or_unknown_value_refuses_naming_the_variable_and_the_chart_key() {
    for bad in [None, Some(""), Some("open"), Some("Enforcing")] {
        let mode_env = move |key: &str| match key {
            MODE_KEY => bad.map(String::from),
            ORG_GRANTS_KEY => Some("enforcing".into()),
            _ => None,
        };
        let err = project_arm(&mode_env).unwrap_err().to_string();
        assert!(
            err.contains(MODE_KEY) && err.contains(MODE_CHART_KEY),
            "{bad:?}: {err}"
        );
        let grants_env = move |key: &str| match key {
            MODE_KEY => Some("enforcing".into()),
            ORG_GRANTS_KEY => bad.map(String::from),
            _ => None,
        };
        let err = project_arm(&grants_env).unwrap_err().to_string();
        assert!(
            err.contains(ORG_GRANTS_KEY) && err.contains(ORG_GRANTS_CHART_KEY),
            "{bad:?}: {err}"
        );
    }
}
