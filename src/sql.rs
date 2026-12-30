//! The read predicate: the project axis (ADR-1785) and the visibility arms
//! (ADR-1650, ADR-1672).
//!
//! **THE PROJECT AXIS IS THE READ SET, BY EQUALITY.** `project_id IN
//! (Scope.project_ids)`, or `= Scope.project_id` when the set is empty. Every
//! member is a URN matched by equality (ADR-1781): nothing is expanded, no
//! subtree, no `LIKE`, no prefix. The checks are memory-db's `read_set_of`
//! (`src/sql.rs:131` at `d97637e`): a non-empty set without
//! `Scope.project_id`, or over 1,024 ids, is `INVALID_ARGUMENT`.
//!
//! **INSIDE THE AXIS, TWO ARMS.** The owner reads every visibility of a record
//! they own. A PROJECT record (`visibility = 4`) also reads for anyone whose
//! `Scope.project_id` is the record's project, when the PROJECT arm is on and
//! `Scope.project_id` is non-empty. That arm is PINNED to `Scope.project_id`,
//! never to the read set: the gateway attests membership of `Scope.project_id`
//! alone (AO13). Every other stored value (PRIVATE, and TEAM, ORG or a number
//! adr-db never writes) reads as owner-only. There is no TEAM or ORG arm, so
//! ADR-0522's setting is not composed and there is no `src/setting.rs`.
//!
//! MariaDB, so the predicate is SQL text with `?` placeholders and a list of
//! values bound in order. No value is ever interpolated.

use tonic::Status;

use crate::boot::ProjectArm;
use crate::pb::yadgar::common::v1::{Scope, Visibility};

pub mod status;

/// The most project ids one read set may hold (`Scope.project_ids`), as
/// memory-db and task-db state it.
pub const MAX_PROJECT_IDS: usize = 1024; // ADR-0569-EXCEPTION(CB): contract bound the proto lets a -db state, not a knob.

/// The scope every RPC needs: present, with a user. `Scope.project_id` may be
/// empty: a create with no project stores PRIVATE (ADR-1818).
pub fn scope_of(scope: &Option<Scope>) -> Result<&Scope, Status> {
    let scope = scope.as_ref().ok_or_else(|| {
        Status::invalid_argument("scope is required and is attested by the gateway")
    })?;
    if scope.user_id.is_empty() {
        return Err(Status::invalid_argument("scope.user_id is required"));
    }
    Ok(scope)
}

/// The projects a READ matches (ADR-1785): `scope.project_ids`, or
/// `{scope.project_id}` when the set is empty.
pub fn read_set_of(scope: &Scope) -> Result<Vec<String>, Status> {
    let set = &scope.project_ids;
    if set.is_empty() {
        return Ok(vec![scope.project_id.clone()]);
    }
    if set.len() > MAX_PROJECT_IDS {
        return Err(Status::invalid_argument(format!(
            "scope.project_ids holds {} ids; at most {MAX_PROJECT_IDS} are allowed",
            set.len()
        )));
    }
    if !set.contains(&scope.project_id) {
        return Err(Status::invalid_argument(
            "scope.project_ids does not hold scope.project_id; the read set must contain \
             the resolved project",
        ));
    }
    Ok(set.clone())
}

/// What one caller can read.
pub struct Reach {
    project: String,
    projects: Vec<String>,
    user: String,
    arm: ProjectArm,
}

impl Reach {
    /// The reach of a READ: every project in the read set.
    pub fn read(scope: &Scope, arm: ProjectArm) -> Result<Self, Status> {
        Ok(Self {
            project: scope.project_id.clone(),
            projects: read_set_of(scope)?,
            user: scope.user_id.clone(),
            arm,
        })
    }

    /// The project axis, as memory-db's `Reach::within` (`src/sql.rs:208` at
    /// `d97637e`): set membership, one placeholder per member.
    pub fn within(&self, alias: &str, sql: &mut String, binds: &mut Vec<String>) {
        let holes = vec!["?"; self.projects.len()].join(", ");
        sql.push_str(&format!("{alias}project_id IN ({holes})"));
        binds.extend(self.projects.iter().cloned());
    }

    /// The owner arm, and the PROJECT arm where the chart turns it on.
    pub fn visible(&self, alias: &str, sql: &mut String, binds: &mut Vec<String>) {
        sql.push_str(&format!("({alias}owner_user_id = ?"));
        binds.push(self.user.clone());
        // NO ARM WITHOUT A PROJECT: `project_id = ''` would make every
        // project-less PROJECT row readable by every project-less caller.
        if self.arm.is_on() && !self.project.is_empty() {
            let project = Visibility::Project as i32;
            sql.push_str(&format!(
                " OR ({alias}visibility = {project} AND {alias}project_id = ?)"
            ));
            binds.push(self.project.clone());
        }
        sql.push(')');
    }

    /// The whole read predicate: axis AND arms AND live.
    pub fn predicate(&self, alias: &str) -> (String, Vec<String>) {
        let (mut sql, mut binds) = (String::new(), Vec::new());
        self.within(alias, &mut sql, &mut binds);
        sql.push_str(" AND ");
        self.visible(alias, &mut sql, &mut binds);
        sql.push_str(&format!(" AND {alias}deleted_at IS NULL"));
        (sql, binds)
    }
}

#[cfg(test)]
mod tests;
