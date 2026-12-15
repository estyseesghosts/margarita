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
const EXPECTED_FNV1A: &str = "28edc2f8dfd2b8bd";
const EXPECTED_BYTES: usize = 17385;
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
            // A generator spec carries its kind on the template it repeats.
            let template = if item.get("repeat").is_some() {
                &item["of"]
            } else {
                item
            };
            let kind = template["kind"]
                .as_str()
                .ok_or_else(|| format!("{id} has an item without a kind"))?;
            if !matches!(
                kind,
                "UserText"
                    | "AssistantText"
                    | "Reasoning"
                    | "Tool"
                    | "ToolGroup"
                    | "Shell"
                    | "System"
                    | "Skill"
                    | "Compaction"
                    | "Marker"
            ) {
                return Err(format!("{id} has an unknown item kind `{kind}`"));
            }
        }
        let expected = &case["expected"];
        let mut expectations = 0_usize;
        for field in ["compact", "detailed", "absent"] {
            let markers = expected[field]
                .as_array()
                .ok_or_else(|| format!("{id}.expected.{field} must be an array"))?;
            for marker in markers {
                if !marker.as_str().is_some_and(|text| !text.is_empty()) {
                    return Err(format!("{id}.expected.{field} must hold non-empty strings"));
                }
                expectations += 1;
            }
        }
        if expectations == 0 {
            return Err(format!("{id} expects nothing in either mode"));
        }
        if !expected["max_rows"]
            .as_u64()
            .is_some_and(|rows| rows >= TARGET_SIZES[0].1)
        {
            return Err(format!("{id} has an invalid max_rows"));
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
}
