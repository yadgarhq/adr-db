//! Everything `CreateAdr` refuses before it takes a connection.
//!
//! - The caller may set no `Meta` field except `visibility`, and may not set
//!   `number`, `superseded_by` or `fields_sha256` (AO15, the error table).
//! - `status` is PROPOSED or ACCEPTED.
//! - `visibility` is the caller's PRIVATE or PROJECT, else the project-class
//!   default (ADR-1672, ADR-1818). PROJECT needs a `Scope.project_id`.
//! - The fields follow the plan's "Fields" table, and the caller-written text
//!   totals at most 1 MiB in UTF-8 bytes (ADR-1636).
//! - `supersedes` holds at most [`MAX_SUPERSEDES`] entries.
//! - The idempotency key is at most 255 BYTES, the claim column's width.
//! - A refusal echoes at most [`MAX_ECHO_BYTES`] of a caller's value, so a
//!   multi-MiB field cannot fill the `grpc-message` trailer.

use prost::Message as _;
use tonic::Status;

use crate::digest::{fields_sha256, Fields};
use crate::pb::yadgar::adr::v1::{Adr, AdrStatus, CreateAdrRequest};
use crate::pb::yadgar::common::v1::{Idempotency, Meta, Scope, ScopeProjectClass, Visibility};
use crate::sql::scope_of;

/// The width of `adr_write.idem_key`, in bytes.
pub const MAX_KEY_BYTES: usize = 255; // ADR-0569-EXCEPTION(CB): the claim column's width (B2), not a knob.
/// The record bound: the caller-written text, summed in UTF-8 bytes.
pub const MAX_TEXT_BYTES: usize = 1024 * 1024; // ADR-0569-EXCEPTION(CB): ruled by ADR-1636, not a knob.
/// `title` is 1 to 256 code points (`VARCHAR(256)`, `ck_adr_title`).
pub const MAX_TITLE_CHARS: usize = 256; // ADR-0569-EXCEPTION(CB): the column's width, not a knob.
/// One `legacy_supersedes` entry, in bytes (the plan, as yaadgaar's `legacy_ref`).
pub const MAX_LEGACY_BYTES: usize = 255; // ADR-0569-EXCEPTION(CB): a contract bound, not a knob.
/// `supersedes` entries, at most: the 1 MiB record bound (ADR-1636) divided by
/// the 47 bytes of one `yadgar:adr:<uuidv7>` id. It keeps every target query
/// far under MariaDB's 65,535 placeholders per statement.
pub const MAX_SUPERSEDES: usize = MAX_TEXT_BYTES / ID_BYTES; // ADR-0569-EXCEPTION(CB): derived from the record bound, not a knob.
/// The most bytes of a caller's value a refusal text quotes.
pub const MAX_ECHO_BYTES: usize = 64; // ADR-0569-EXCEPTION(CB): a message bound, not a knob.
/// The length of one record id, `yadgar:adr:` and a hyphenated UUID.
const ID_BYTES: usize = "yadgar:adr:".len() + 36; // ADR-0569-EXCEPTION(CB): the id's shape (D42), not a knob.
/// `subsystem` is `[a-z0-9._-]{1,64}` when set.
pub const MAX_SUBSYSTEM_CHARS: usize = 64; // ADR-0569-EXCEPTION(CB): a contract bound, not a knob.

/// A create as the transaction needs it, checked.
pub struct Create<'a> {
    pub scope: &'a Scope,
    pub key: &'a str,
    pub adr: &'a Adr,
    pub subsystem: String,
    pub visibility: Visibility,
    pub alternatives_json: String,
    pub legacy_json: String,
    pub sha: [u8; 32],
    /// D9's payload: the request without `idempotency` and `scope`.
    pub payload: Vec<u8>,
}

/// The caller's idempotency key: at most [`MAX_KEY_BYTES`] bytes. An empty key
/// records no claim.
pub fn idem_key(idempotency: &Option<Idempotency>) -> Result<&str, Status> {
    let key = idempotency.as_ref().map_or("", |i| i.key.as_str());
    if key.len() > MAX_KEY_BYTES {
        return Err(Status::invalid_argument(format!(
            "the idempotency key is {} bytes; at most {MAX_KEY_BYTES} are allowed",
            key.len()
        )));
    }
    Ok(key)
}

pub fn check(req: &CreateAdrRequest) -> Result<Create<'_>, Status> {
    let scope = scope_of(&req.scope)?;
    let key = idem_key(&req.idempotency)?;
    let adr = req
        .adr
        .as_ref()
        .ok_or_else(|| Status::invalid_argument("adr is required"))?;
    assigned(adr)?;
    let status = AdrStatus::try_from(adr.status);
    if !matches!(status, Ok(AdrStatus::Proposed | AdrStatus::Accepted)) {
        return Err(Status::invalid_argument(format!(
            "adr.status {} may not be created: PROPOSED or ACCEPTED only",
            adr.status
        )));
    }
    let requested = adr.meta.as_ref().map_or(0, |m| m.visibility);
    let visibility = visibility(scope, requested)?;
    let subsystem = text(adr, None)?;
    let sha = fields_sha256(&Fields {
        title: &adr.title,
        decided_on: &adr.decided_on,
        context: &adr.context,
        decision: &adr.decision,
        rationale: &adr.rationale,
        alternatives_rejected: &adr.alternatives_rejected,
        consequences: &adr.consequences,
        revisit_trigger: &adr.revisit_trigger,
        subsystem: &subsystem,
        supersedes: &adr.supersedes,
        legacy_supersedes: &adr.legacy_supersedes,
    });
    let payload = CreateAdrRequest {
        adr: req.adr.clone(),
        ..Default::default()
    }
    .encode_to_vec();
    Ok(Create {
        scope,
        key,
        adr,
        subsystem,
        visibility,
        alternatives_json: json(&adr.alternatives_rejected)?,
        legacy_json: json(&adr.legacy_supersedes)?,
        sha,
        payload,
    })
}

/// The fields the module assigns. `meta` may carry `visibility` and nothing
/// else; `number`, `superseded_by` and `fields_sha256` must be unset.
fn assigned(adr: &Adr) -> Result<(), Status> {
    if let Some(meta) = &adr.meta {
        let only_visibility = Meta {
            visibility: meta.visibility,
            ..Default::default()
        };
        if *meta != only_visibility {
            return Err(Status::invalid_argument(
                "adr.meta may set visibility and nothing else: the module assigns the id, \
                 version, project, owner, team and times",
            ));
        }
    }
    let set = [
        ("number", adr.number != 0),
        ("superseded_by", !adr.superseded_by.is_empty()),
        ("fields_sha256", !adr.fields_sha256.is_empty()),
    ];
    match set.iter().find(|(_, is_set)| *is_set) {
        Some((field, _)) => Err(Status::invalid_argument(format!(
            "adr.{field} is assigned by adr-db and may not be set"
        ))),
        None => Ok(()),
    }
}

/// The visibility to store (memory-db's `src/write/validate.rs:174-198` at
/// `d97637e`, with AO15's two levels). UNSPECIFIED is never stored.
pub fn visibility(scope: &Scope, requested: i32) -> Result<Visibility, Status> {
    match Visibility::try_from(requested) {
        Ok(Visibility::Unspecified) => Ok(default_visibility(scope)),
        Ok(Visibility::Private) => Ok(Visibility::Private),
        // PROJECT needs a project: with none, there are no members.
        Ok(Visibility::Project) if scope.project_id.is_empty() => Err(Status::invalid_argument(
            "adr.meta.visibility PROJECT needs a scope.project_id; there is no project",
        )),
        Ok(Visibility::Project) => Ok(Visibility::Project),
        _ => Err(Status::invalid_argument(format!(
            "adr.meta.visibility {requested} may not be set: PRIVATE or PROJECT only (AO15)"
        ))),
    }
}

/// ADR-1818's default: PROJECT in an org project, PRIVATE in every other case
/// (owned, unspecified, a class this build does not know, or no project).
pub fn default_visibility(scope: &Scope) -> Visibility {
    let org = ScopeProjectClass::try_from(scope.project_class) == Ok(ScopeProjectClass::Org);
    if org && !scope.project_id.is_empty() {
        Visibility::Project
    } else {
        Visibility::Private
    }
}

fn invalid(message: String) -> Status {
    Status::invalid_argument(message)
}

/// At most [`MAX_ECHO_BYTES`] of `value`, cut on a character boundary, with
/// `...` when cut.
pub fn echo(value: &str) -> String {
    if value.len() <= MAX_ECHO_BYTES {
        return value.to_string();
    }
    let mut end = MAX_ECHO_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &value[..end])
}

/// Whether the check covers `field`: every field when `mask` is `None` (a
/// create), only the named ones for an update.
fn covers(mask: Option<&[&str]>, field: &str) -> bool {
    mask.is_none_or(|paths| paths.contains(&field))
}

/// The text fields, checked: all of them for a create (`mask` is `None`), the
/// named ones for an update. Returns the stored `subsystem` (trimmed and
/// lowercased), empty when it is not covered.
pub fn text(adr: &Adr, mask: Option<&[&str]>) -> Result<String, Status> {
    if covers(mask, "title")
        && (adr.title.trim().is_empty() || adr.title.chars().count() > MAX_TITLE_CHARS)
    {
        return Err(invalid(format!(
            "adr.title must be 1 to {MAX_TITLE_CHARS} code points and not blank"
        )));
    }
    if covers(mask, "decided_on") && !real_date(&adr.decided_on) {
        return Err(invalid(format!(
            "adr.decided_on {:?} is not a calendar date as YYYY-MM-DD",
            echo(&adr.decided_on)
        )));
    }
    let prose = [
        ("context", &adr.context),
        ("decision", &adr.decision),
        ("rationale", &adr.rationale),
        ("consequences", &adr.consequences),
        ("revisit_trigger", &adr.revisit_trigger),
    ];
    if let Some((field, _)) = prose
        .iter()
        .find(|(f, v)| covers(mask, f) && v.trim().is_empty())
    {
        return Err(invalid(format!("adr.{field} is required and not blank")));
    }
    entries(adr, mask)?;
    let mut subsystem = String::new();
    if covers(mask, "subsystem") {
        subsystem = adr.subsystem.trim().to_lowercase();
        let shaped = subsystem.chars().count() <= MAX_SUBSYSTEM_CHARS
            && subsystem.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
            });
        if !shaped {
            return Err(invalid(format!(
                "adr.subsystem {:?} must match [a-z0-9._-]{{1,{MAX_SUBSYSTEM_CHARS}}} once \
                 trimmed and lowercased",
                echo(&adr.subsystem)
            )));
        }
    }
    if mask.is_none() {
        bound(adr, &subsystem)?;
    }
    Ok(subsystem)
}

/// The 1 MiB record bound (ADR-1636) over `adr` as it will be stored, with its
/// stored `subsystem`.
///
/// The plan counts `title`, "the six prose fields", every list entry and
/// `subsystem`. The proto has five prose fields; `decided_on` is read as the
/// sixth (ADR-1804: the stricter reading, ten bytes).
pub fn bound(adr: &Adr, subsystem: &str) -> Result<(), Status> {
    let total = [&adr.title, &adr.decided_on, &adr.context, &adr.decision]
        .iter()
        .chain([&adr.rationale].iter())
        .chain([&adr.consequences, &adr.revisit_trigger].iter())
        .map(|s| s.len())
        .chain([subsystem.len()])
        .chain(adr.alternatives_rejected.iter().map(String::len))
        .chain(adr.legacy_supersedes.iter().map(String::len))
        .sum::<usize>();
    if total > MAX_TEXT_BYTES {
        return Err(invalid(format!(
            "the record's text is {total} bytes; at most {MAX_TEXT_BYTES} are allowed (ADR-1636)"
        )));
    }
    Ok(())
}

/// The list fields: no blank entry, a legacy reference of at most 255 bytes,
/// at most [`MAX_SUPERSEDES`] targets, and no target named twice.
fn entries(adr: &Adr, mask: Option<&[&str]>) -> Result<(), Status> {
    let (supersedes, alternatives, legacy) = (
        covers(mask, "supersedes"),
        covers(mask, "alternatives_rejected"),
        covers(mask, "legacy_supersedes"),
    );
    if supersedes && adr.supersedes.len() > MAX_SUPERSEDES {
        return Err(invalid(format!(
            "adr.supersedes holds {} entries; at most {MAX_SUPERSEDES} are allowed",
            adr.supersedes.len()
        )));
    }
    if alternatives
        && adr
            .alternatives_rejected
            .iter()
            .any(|a| a.trim().is_empty())
    {
        return Err(invalid(
            "adr.alternatives_rejected holds a blank entry".into(),
        ));
    }
    if legacy
        && adr
            .legacy_supersedes
            .iter()
            .any(|l| l.trim().is_empty() || l.len() > MAX_LEGACY_BYTES)
    {
        return Err(invalid(format!(
            "adr.legacy_supersedes entries are non-blank and at most {MAX_LEGACY_BYTES} bytes"
        )));
    }
    if supersedes {
        let mut targets: Vec<&str> = adr.supersedes.iter().map(String::as_str).collect();
        targets.sort_unstable();
        if targets.iter().any(|t| t.trim().is_empty()) || targets.windows(2).any(|w| w[0] == w[1]) {
            return Err(invalid(
                "adr.supersedes holds a blank entry or names a record twice".into(),
            ));
        }
    }
    Ok(())
}

/// `YYYY-MM-DD`, and a day the calendar has.
pub fn real_date(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !digits(0..4) || !digits(5..7) {
        return false;
    }
    if !digits(8..10) {
        return false;
    }
    let num = |r: std::ops::Range<usize>| s[r].parse::<u32>().unwrap_or(0);
    let (year, month, day) = (num(0..4), num(5..7), num(8..10));
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year >= 1000 && (1..=days).contains(&day)
}

pub fn json(items: &[String]) -> Result<String, Status> {
    serde_json::to_string(items).map_err(|e| {
        tracing::error!(error = %e, "adr-db could not encode a string list");
        Status::internal("storage error")
    })
}

#[cfg(test)]
mod tests;
