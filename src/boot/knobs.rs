//! The three knobs the write and read paths take from the chart (stage S3).
//!
//! **THE NUMBER SEED (ADR-1636, ADR-1651, AO1).** `numberSeed` renders
//! `ADR_NUMBER_SEED`. It is the literal `unseeded` or a whole number from 1 to
//! the `adr_counter.next_number` column's 4,294,967,295. Absent, empty, `0`,
//! negative, or any other text refuses the boot, naming the variable and the
//! chart key (ADR-0569, ADR-0837). `unseeded` is ADR-1651's "unset" as a
//! declared state: every create fails `FAILED_PRECONDITION` until a seeded pod
//! has written the counter row.
//!
//! **THE PROJECT ARM (ADR-1672, AO2).** `projectValidation.mode` and
//! `projectValidation.orgGrants` render `PROJECT_VALIDATION_MODE` and
//! `PROJECT_VALIDATION_ORG_GRANTS`, each `counting` or `enforcing`, with no
//! default. adr-db reads no membership table: a PROJECT record is readable by
//! the members of its project only because the gateway refuses a caller who is
//! not a member. The gateway enforces that only when both of its keys are
//! `enforcing`, so the arm is on only when both of this chart's keys say so.
//! memory-db's `src/project_arm.rs` is the pattern.
//!
//! The boot log carries all three values ([`write_config`]).

use super::{env_required_named, BootError};

/// What this process reads for the seed.
pub const SEED_KEY: &str = "ADR_NUMBER_SEED";
/// What renders it.
pub const SEED_CHART_KEY: &str = "numberSeed";
/// The seed's sentinel for ADR-1651's "unset".
pub const UNSEEDED: &str = "unseeded";

/// The chart's `projectValidation.mode`.
pub const MODE_KEY: &str = "PROJECT_VALIDATION_MODE";
pub const MODE_CHART_KEY: &str = "projectValidation.mode";
/// The chart's `projectValidation.orgGrants`.
pub const ORG_GRANTS_KEY: &str = "PROJECT_VALIDATION_ORG_GRANTS";
pub const ORG_GRANTS_CHART_KEY: &str = "projectValidation.orgGrants";

/// Where the estate counter starts, for the life of the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seed {
    /// No seed: a create counts only from a row a seeded pod wrote.
    Unseeded,
    /// The first number the estate hands out when no counter row exists.
    At(u32),
}

impl std::fmt::Display for Seed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Seed::Unseeded => f.write_str(UNSEEDED),
            Seed::At(n) => write!(f, "{n}"),
        }
    }
}

/// The PROJECT read arm, on or off for the life of the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectArm {
    /// Both knobs state `enforcing`: a PROJECT record reads inside its project.
    On,
    /// Either knob states `counting`: a PROJECT record reads as owner-only.
    Off,
}

impl ProjectArm {
    pub fn is_on(self) -> bool {
        self == ProjectArm::On
    }
}

/// What the write and read paths take from the chart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteConfig {
    pub seed: Seed,
    pub arm: ProjectArm,
}

/// Read `ADR_NUMBER_SEED`, refusing rather than guessing.
pub fn number_seed(env: &impl Fn(&str) -> Option<String>) -> Result<Seed, BootError> {
    let raw = env_required_named(env, SEED_KEY, SEED_CHART_KEY)?;
    if raw == UNSEEDED {
        return Ok(Seed::Unseeded);
    }
    // Digits only: `u32::from_str` also takes a leading `+`, which no chart
    // renders and which this refusal names rather than accepts.
    let number = if raw.bytes().all(|b| b.is_ascii_digit()) {
        raw.parse::<u32>().ok().filter(|n| *n >= 1)
    } else {
        None
    };
    number.map(Seed::At).ok_or_else(|| {
        BootError::MissingKnob(format!(
            "{SEED_KEY} is {raw:?}, which is neither `{UNSEEDED}` nor a whole number from 1 to \
             4294967295. Set the chart value {SEED_CHART_KEY} to `{UNSEEDED}` until the cutover \
             (ADR-1651), then to the first ADR number this estate hands out."
        ))
    })
}

/// Read both `projectValidation` knobs. On only when BOTH state `enforcing`.
pub fn project_arm(env: &impl Fn(&str) -> Option<String>) -> Result<ProjectArm, BootError> {
    Ok(validation(env)?.2)
}

/// Both knobs as read, and the arm they make.
fn validation(
    env: &impl Fn(&str) -> Option<String>,
) -> Result<(String, String, ProjectArm), BootError> {
    let mode = mode_value(env, MODE_KEY, MODE_CHART_KEY)?;
    let grants = mode_value(env, ORG_GRANTS_KEY, ORG_GRANTS_CHART_KEY)?;
    let arm = if mode == "enforcing" && grants == "enforcing" {
        ProjectArm::On
    } else {
        ProjectArm::Off
    };
    Ok((mode, grants, arm))
}

/// One knob, which must be `counting` or `enforcing`.
fn mode_value(
    env: &impl Fn(&str) -> Option<String>,
    key: &str,
    chart_key: &str,
) -> Result<String, BootError> {
    let value = env_required_named(env, key, chart_key)?;
    match value.as_str() {
        "enforcing" | "counting" => Ok(value),
        other => Err(BootError::MissingKnob(format!(
            "{key} is {other:?}; it must be \"counting\" or \"enforcing\". Set the chart value \
             {chart_key} to what the gateway's own {chart_key} states."
        ))),
    }
}

/// All three, logged once at boot so the values are answerable from the log.
pub fn write_config(env: impl Fn(&str) -> Option<String>) -> Result<WriteConfig, BootError> {
    let seed = number_seed(&env)?;
    let (mode, grants, arm) = validation(&env)?;
    tracing::info!(
        number_seed = %seed,
        project_validation_mode = %mode,
        project_validation_org_grants = %grants,
        project_arm = arm.is_on(),
        "adr-db write configuration"
    );
    Ok(WriteConfig { seed, arm })
}

#[cfg(test)]
mod tests;
