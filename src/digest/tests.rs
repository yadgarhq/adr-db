use super::*;

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// The vector the plan's criterion states, recomputed by a reviewer and by
/// `hashlib` (see the PR body): an unset subsystem is one empty item.
fn record(title: &str) -> [u8; 32] {
    let alternatives = strings(&["a1", "a2"]);
    let legacy = strings(&["urn:yadgar:ledger:yadgarhq/docs:803"]);
    fields_sha256(&Fields {
        title,
        decided_on: "2026-12-30",
        context: "c",
        decision: "d",
        rationale: "r",
        alternatives_rejected: &alternatives,
        consequences: "q",
        revisit_trigger: "v",
        subsystem: "",
        supersedes: &[],
        legacy_supersedes: &legacy,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn the_plan_vectors_hold() {
    assert_eq!(
        hex(&record("t")),
        "82d117fe36a1df53f0fc070c875bc0f0e02ffe26580210181acd89e6beb6b944"
    );
    assert_eq!(
        hex(&record("t2")),
        "f492b5f59d36a04dbee41eb7f5534dde534bf20e03ebda167535eeb37b9d9adc"
    );
}

#[test]
fn the_form_is_counts_then_length_prefixed_items_in_the_fixed_order() {
    let empty: Vec<String> = Vec::new();
    let two = strings(&["b", "a"]);
    let bytes = canonical(&Fields {
        title: "T",
        decided_on: "D",
        context: "C",
        decision: "E",
        rationale: "R",
        alternatives_rejected: &empty,
        consequences: "Q",
        revisit_trigger: "V",
        subsystem: "",
        supersedes: &two,
        legacy_supersedes: &empty,
    });
    let mut want = Vec::new();
    for s in ["T", "D", "C", "E", "R"] {
        want.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1]);
        want.extend_from_slice(s.as_bytes());
    }
    want.extend_from_slice(&[0, 0, 0, 0]); // alternatives_rejected: no items
    for s in ["Q", "V"] {
        want.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1]);
        want.extend_from_slice(s.as_bytes());
    }
    want.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0]); // subsystem: one empty item
    want.extend_from_slice(&[0, 0, 0, 2, 0, 0, 0, 1, b'a', 0, 0, 0, 1, b'b']); // sorted
    want.extend_from_slice(&[0, 0, 0, 0]); // legacy_supersedes
    assert_eq!(bytes, want);
}

#[test]
fn the_supersedes_order_does_not_move_the_digest_and_a_field_swap_does() {
    let empty: Vec<String> = Vec::new();
    let digest = |context: &str, decision: &str, supersedes: &[String]| {
        fields_sha256(&Fields {
            title: "t",
            decided_on: "2026-12-30",
            context,
            decision,
            rationale: "r",
            alternatives_rejected: &empty,
            consequences: "q",
            revisit_trigger: "v",
            subsystem: "",
            supersedes,
            legacy_supersedes: &empty,
        })
    };
    let ab = strings(&["yadgar:adr:a", "yadgar:adr:b"]);
    let ba = strings(&["yadgar:adr:b", "yadgar:adr:a"]);
    assert_eq!(digest("c", "d", &ab), digest("c", "d", &ba));
    assert_ne!(digest("c", "d", &ab), digest("d", "c", &ab));
}
