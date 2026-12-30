//! `fields_sha256`: the SHA-256 of a record's caller-written fields in the
//! canonical form of the adr plan ("The digest", AO8).
//!
//! The docs renderer (Python) computes the same bytes, so the form is fixed
//! here and nowhere else in this crate:
//!
//! - **The fields, in this order:** `title`, `decided_on`, `context`,
//!   `decision`, `rationale`, `alternatives_rejected`, `consequences`,
//!   `revisit_trigger`, `subsystem`, `supersedes`, `legacy_supersedes`.
//! - **The values are the stored ones.** `subsystem` trimmed and lowercased
//!   (unset is ONE item of length 0, not an empty list); `decided_on` as
//!   `YYYY-MM-DD`; `supersedes` sorted ascending by byte value, because an edge
//!   set has no order; the two JSON arrays in their stored order.
//! - **The encoding:** per field, a 4-byte big-endian item count (1 for a
//!   string), then each item as a 4-byte big-endian byte length and its UTF-8
//!   bytes. The digest is SHA-256 of the concatenation.
//! - **Excluded:** `meta` (visibility included), `number`, `status` and
//!   `superseded_by`. So the digest moves only when a caller rewrites text.

use sha2::{Digest, Sha256};

/// The eleven fields, as stored.
pub struct Fields<'a> {
    pub title: &'a str,
    pub decided_on: &'a str,
    pub context: &'a str,
    pub decision: &'a str,
    pub rationale: &'a str,
    pub alternatives_rejected: &'a [String],
    pub consequences: &'a str,
    pub revisit_trigger: &'a str,
    pub subsystem: &'a str,
    /// In any order: [`fields_sha256`] sorts a copy.
    pub supersedes: &'a [String],
    pub legacy_supersedes: &'a [String],
}

/// The canonical bytes. Public so a test can pin the form, not only the hash.
pub fn canonical<'a>(f: &Fields<'a>) -> Vec<u8> {
    let mut supersedes: Vec<&str> = f.supersedes.iter().map(String::as_str).collect();
    supersedes.sort_unstable();
    let list = |items: &'a [String]| -> Vec<&'a str> { items.iter().map(String::as_str).collect() };
    let fields: [Vec<&str>; 11] = [
        vec![f.title],
        vec![f.decided_on],
        vec![f.context],
        vec![f.decision],
        vec![f.rationale],
        list(f.alternatives_rejected),
        vec![f.consequences],
        vec![f.revisit_trigger],
        vec![f.subsystem],
        supersedes,
        list(f.legacy_supersedes),
    ];
    let mut out = Vec::new();
    for items in fields {
        out.extend_from_slice(&count(items.len()).to_be_bytes());
        for item in items {
            out.extend_from_slice(&count(item.len()).to_be_bytes());
            out.extend_from_slice(item.as_bytes());
        }
    }
    out
}

/// The digest of [`canonical`].
pub fn fields_sha256(f: &Fields<'_>) -> [u8; 32] {
    Sha256::digest(canonical(f)).into()
}

/// A length as the form's u32. The 1 MiB record bound (ADR-1636) and the 4 MiB
/// gRPC limit keep every count far below `u32::MAX`; saturating is the
/// backstop, never the path.
fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests;
