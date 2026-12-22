//! Task 00 — validate the versioned canonical fixture corpus.
//!
//! This test is intentionally independent of the terminal client: it proves
//! the fixture source is versioned, complete, byte-stable, and that the same
//! bytes always normalize to the same canonical cases. The corpus is consumed
//! by the in-crate `test_support` loader for buffer snapshots.

use std::collections::BTreeSet;

use serde_json::json;
use serde_json::Value;

const CORPUS: &str = include_str!("fixtures/corpus.json");
const EXPECTED_FNV1A: &str = "e5c6db66cc291209";
const EXPECTED_BYTES: usize = 17_378;
const BASELINE_SANDCAT: &str = "1d3d1860282d81fb8e9eb2d3e1d6cebc4f66844f";
const BASELINE_TS: &str = "fe212134632c198b65c69b723a318c6e42823b9b";
const TARGET_SIZES: [(u64, u64); 6] = [
    (40, 12),
    (60, 18),
    (80, 24),
    (100, 30),
    (120, 35),
    (160, 48),
];

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn corpus() -> Value {
    serde_json::from_str(CORPUS).expect("corpus is valid JSON")
}

const ITEM_KINDS: [&str; 10] = [
    "UserText",
    "AssistantText",
    "Reasoning",
    "Tool",
    "ToolGroup",
    "Shell",
    "System",
    "Skill",
    "Compaction",
    "Marker",
];
const ITEM_STATUSES: [&str; 5] = ["", "Running", "Completed", "Failed", "Marker"];
const CHILD_STATUSES: [&str; 4] = ["", "Running", "Failed", "Completed"];
const MARKERS: [&str; 2] = ["Interrupted", "Cancelled"];
const MAX_REPEAT: u64 = 10_000;
const MAX_ROWS_CAP: u64 = 1_700;
const MAX_DETAILED_ROWS_CAP: u64 = 5_000;

fn string_fields(spec: &Value, id: &str, fields: &[&str]) -> Result<(), String> {
    for field in fields {
        let value = &spec[field];
        if !value.is_null() && !value.is_string() {
            return Err(format!("{id} field {field} must be a string"));
        }
    }
    Ok(())
}

fn patch_lines(spec: &Value, id: &str) -> Result<(), String> {
    let patch = &spec["patch"];
    if patch.is_null() {
        return Ok(());
    }
    let lines = patch
        .as_array()
        .ok_or_else(|| format!("{id} patch must be an array of strings"))?;
    if lines.iter().all(|line| line.is_string()) {
        Ok(())
    } else {
        Err(format!("{id} patch must be an array of strings"))
    }
}

/// Validates one item or child spec against the loader allowlists in
/// src/test_support.rs (build_item / build_child), recursing through
/// generator repeats and children so a bad nested field cannot pass
/// under a valid top-level kind.
fn validate_spec(spec: &Value, id: &str, child: bool) -> Result<(), String> {
    if !spec.is_object() {
        return Err(format!("{id} item specs must be objects"));
    }
    if !spec["repeat"].is_null() {
        let repeat = spec["repeat"]
            .as_u64()
            .filter(|count| (1..=MAX_REPEAT).contains(count))
            .ok_or_else(|| format!("{id} has an invalid repeat cap"))?;
        let _ = repeat;
        let template = spec["of"]
            .as_object()
            .ok_or_else(|| format!("{id} repeat needs an of template"))?;
        return validate_spec(&Value::Object(template.clone()), id, child);
    }
    patch_lines(spec, id)?;
    if child {
        string_fields(spec, id, &["name", "label", "body"])?;
        if !spec["status"].is_null() {
            let status = spec["status"]
                .as_str()
                .ok_or_else(|| format!("{id} has an unknown child status"))?;
            if !CHILD_STATUSES.contains(&status) {
                return Err(format!("{id} has an unknown child status {status}"));
            }
        }
        return Ok(());
    }
    let kind = spec["kind"]
        .as_str()
        .ok_or_else(|| format!("{id} has an item without a kind"))?;
    if !ITEM_KINDS.contains(&kind) {
        return Err(format!("{id} has an unknown item kind `{kind}`"));
    }
    string_fields(spec, id, &["heading", "body", "location", "server"])?;
    if !spec["status"].is_null() {
        let status = spec["status"]
            .as_str()
            .ok_or_else(|| format!("{id} has an unknown item status"))?;
        if !ITEM_STATUSES.contains(&status) {
            return Err(format!("{id} has an unknown item status {status}"));
        }
    }
    if !spec["marker"].is_null() {
        let marker = spec["marker"]
            .as_str()
            .ok_or_else(|| format!("{id} has an unknown marker"))?;
        if !MARKERS.contains(&marker) {
            return Err(format!("{id} has an unknown marker {marker}"));
        }
    }
    if !spec["stale"].is_null() && !spec["stale"].is_boolean() {
        return Err(format!("{id} stale must be a boolean"));
    }
    if !spec["exit_code"].is_null() {
        let valid = spec["exit_code"]
            .as_i64()
            .is_some_and(|code| i32::try_from(code).is_ok());
        if !valid {
            return Err(format!("{id} exit_code must be an i32"));
        }
    }
    if !spec["since_compaction_tokens"].is_null() {
        let valid = spec["since_compaction_tokens"]
            .as_f64()
            .is_some_and(|tokens| tokens >= 0.0 && tokens.is_finite());
        if !valid {
            return Err(format!(
                "{id} since_compaction_tokens must be a non-negative number"
            ));
        }
    }
    if let Some(children) = spec["children"].as_array() {
        for child_spec in children {
            validate_spec(child_spec, id, true)?;
        }
    } else if !spec["children"].is_null() {
        return Err(format!("{id} children must be an array"));
    }
    Ok(())
}

/// The single validation gate for both the committed corpus and malformed
/// inputs. Returning a `String` keeps the failure reason in test output.
fn validate(value: &Value) -> Result<(), String> {
    if value["schema"] != json!("margarita.fixture-corpus.v1") {
        return Err("unsupported corpus schema version".to_owned());
    }
    if value["baseline_sandcat"] != json!(BASELINE_SANDCAT)
        || value["baseline_ts"] != json!(BASELINE_TS)
    {
        return Err("baseline revision changed without a corpus revision".to_owned());
    }
    let cases = value["cases"]
        .as_array()
        .ok_or_else(|| "cases must be an array".to_owned())?;
    if cases.len() != 17 {
        return Err(format!("expected 17 canonical cases, got {}", cases.len()));
    }
    let mut ids = BTreeSet::new();
    for case in cases {
        for field in [
            "id",
            "task",
            "severity",
            "source",
            "reference",
            "defect",
            "items",
            "expected",
        ] {
            if case[field].is_null() {
                return Err(format!("case is missing `{field}`"));
            }
        }
        let id = case["id"]
            .as_str()
            .ok_or_else(|| "case id must be a string".to_owned())?;
        if !ids.insert(id) {
            return Err(format!("duplicate case id `{id}`"));
        }
        if !case["source"]["ts"].is_string() || !case["source"]["audit"].is_string() {
            return Err(format!("{id} needs a TS and an audit citation"));
        }
        if !matches!(case["severity"].as_str(), Some("P0" | "P1" | "P2" | "P3")) {
            return Err(format!("{id} has an invalid severity"));
        }
        let items = case["items"]
            .as_array()
            .ok_or_else(|| format!("{id}.items must be an array"))?;
        if items.is_empty() {
            return Err(format!("{id} must name at least one item"));
        }
        for item in items {
            validate_spec(item, id, false)?;
        }
        let expected = &case["expected"];
        let mut expectations = 0_usize;
        let mut present: BTreeSet<&str> = BTreeSet::new();
        let mut absent: BTreeSet<&str> = BTreeSet::new();
        for field in ["compact", "detailed", "absent"] {
            let markers = expected[field]
                .as_array()
                .ok_or_else(|| format!("{id}.expected.{field} must be an array"))?;
            for marker in markers {
                let text = marker
                    .as_str()
                    .filter(|text| !text.is_empty())
                    .ok_or_else(|| format!("{id}.expected.{field} must hold non-empty strings"))?;
                expectations += 1;
                if field == "absent" {
                    absent.insert(text);
                } else {
                    present.insert(text);
                }
            }
        }
        if expectations == 0 {
            return Err(format!("{id} expects nothing in either mode"));
        }
        if let Some(overlap) = absent.intersection(&present).next() {
            return Err(format!("{id} has an absent/present overlap on {overlap}"));
        }
        let max_rows = expected["max_rows"].as_u64();
        if !max_rows.is_some_and(|rows| (TARGET_SIZES[0].1..=MAX_ROWS_CAP).contains(&rows)) {
            return Err(format!("{id} has an invalid max_rows"));
        }
        if !expected["detailed_max_rows"].is_null() {
            let detailed_ok = expected["detailed_max_rows"].as_u64().is_some_and(|rows| {
                (TARGET_SIZES[0].1..=MAX_DETAILED_ROWS_CAP).contains(&rows)
                    && max_rows.is_some_and(|cap| rows >= cap)
            });
            if !detailed_ok {
                return Err(format!("{id} has an invalid detailed_max_rows"));
            }
        }
    }
    let matrix = value["size_matrix"]
        .as_array()
        .ok_or_else(|| "size_matrix must be an array".to_owned())?;
    for (width, height) in TARGET_SIZES {
        if !matrix
            .iter()
            .any(|row| row[0].as_u64() == Some(width) && row[1].as_u64() == Some(height))
        {
            return Err(format!("size matrix is missing {width}x{height}"));
        }
    }
    Ok(())
}

#[test]
fn corpus_bytes_are_versioned_and_unchanged() {
    assert_eq!(
        CORPUS.len(),
        EXPECTED_BYTES,
        "corpus byte length changed; review and update the recorded digest"
    );
    assert_eq!(
        format!("{:016x}", fnv1a(CORPUS.as_bytes())),
        EXPECTED_FNV1A,
        "corpus bytes changed; review and update the recorded digest"
    );
    validate(&corpus()).expect("committed corpus must validate");
}

const EXPECTED_IDS: [&str; 17] = [
    "actual-and-unavailable-reasoning",
    "child-agent",
    "huge-minified-json",
    "interrupted-work",
    "large-diff",
    "many-reads-live-call",
    "moved-project",
    "nested-execute-late-failure",
    "non-ascii-paths",
    "read-edit-read",
    "shell-running-done-failed",
    "stale-offline-snapshot",
    "success-and-failed-tool-results",
    "ten-thousand-short-messages",
    "three-edits-same-file",
    "two-servers-same-id",
    "usage-before-after-compaction",
];

#[test]
fn every_case_has_a_canonical_source_and_expectations() {
    let value = corpus();
    validate(&value).expect("committed corpus must validate");
    let cases = value["cases"].as_array().expect("cases array");
    let ids = cases
        .iter()
        .map(|case| case["id"].as_str().expect("id"))
        .collect::<BTreeSet<_>>();
    let expected: BTreeSet<&str> = EXPECTED_IDS.iter().copied().collect();
    assert_eq!(ids, expected, "the full canonical inventory");
}

#[test]
fn malformed_corpora_are_rejected_for_specific_reasons() {
    let mut bad = corpus();
    bad["schema"] = json!("margarita.fixture-corpus.v0");
    assert_eq!(
        validate(&bad).err().as_deref(),
        Some("unsupported corpus schema version"),
        "an old corpus must not silently pass"
    );

    let mut bad = corpus();
    bad["cases"][0]
        .as_object_mut()
        .expect("case object")
        .remove("source");
    assert_eq!(
        validate(&bad).err().as_deref(),
        Some("case is missing `source`"),
        "a case without a citation must not silently pass"
    );

    let mut bad = corpus();
    bad["cases"][0]["items"][0]["kind"] = json!("Bogus");
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("unknown item kind")),
        "an unknown item kind must not silently pass"
    );

    let mut bad = corpus();
    bad["cases"][0]["expected"]["compact"] = json!([]);
    bad["cases"][0]["expected"]["detailed"] = json!([]);
    bad["cases"][0]["expected"]["absent"] = json!([]);
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("expects nothing")),
        "a case expecting nothing must not silently pass"
    );

    let mut bad = corpus();
    bad["cases"][0]["expected"]["max_rows"] = json!(1);
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("max_rows")),
        "an impossible row budget must be rejected"
    );

    let mut bad = corpus();
    bad["cases"][0]["expected"]["max_rows"] = json!(100_000);
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("max_rows")),
        "an unbounded row budget must be rejected"
    );

    let mut bad = corpus();
    bad["cases"][0]["expected"]["detailed_max_rows"] = json!(100_000);
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("detailed_max_rows")),
        "an unbounded detailed row budget must be rejected"
    );

    let mut bad = corpus();
    bad["cases"][0]["expected"]["absent"] = bad["cases"][0]["expected"]["compact"].clone();
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("overlap")),
        "a marker both present and absent must be rejected"
    );

    let mut bad = corpus();
    bad["cases"][0]["items"][0]["status"] = json!("Bogus");
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("unknown item status")),
        "an unknown item status must not silently pass"
    );

    let mut bad = corpus();
    bad["cases"][0]["items"][1]["children"][0]["of"]["status"] = json!("Bogus");
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("unknown child status")),
        "an unknown child status must not silently pass"
    );

    let mut bad = corpus();
    bad["cases"][0]["items"][1]["children"][0]["repeat"] = json!(10_001);
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("repeat")),
        "a child repeat over the loader cap must be rejected"
    );

    let mut bad = corpus();
    bad["cases"][0]["items"][0]["body"] = json!(42);
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("must be a string")),
        "a non-string body must not silently pass"
    );

    let mut bad = corpus();
    bad["cases"][0]["items"][0]["marker"] = json!("Bogus");
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("unknown marker")),
        "an unknown marker must not silently pass"
    );

    let mut bad = corpus();
    bad["cases"][0]["items"][0]["exit_code"] = json!(1.5);
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("exit_code")),
        "a fractional exit code must not silently pass"
    );
}
