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
const EXPECTED_FNV1A: &str = "3755f6659960df43";
const EXPECTED_BYTES: usize = 12983;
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
        let expected = &case["expected"];
        for field in ["compact", "detailed", "absent"] {
            if !expected[field].is_array() {
                return Err(format!("{id}.expected.{field} must be an array"));
            }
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

#[test]
fn every_case_has_a_canonical_source_and_expectations() {
    let value = corpus();
    let cases = value["cases"].as_array().expect("cases array");
    let ids = cases
        .iter()
        .map(|case| case["id"].as_str().expect("id"))
        .collect::<BTreeSet<_>>();
    assert!(
        ids.contains("many-reads-live-call"),
        "fixture inventory: {ids:?}"
    );
    assert!(
        ids.contains("nested-execute-late-failure"),
        "fixture inventory: {ids:?}"
    );
    assert!(
        ids.contains("ten-thousand-short-messages"),
        "fixture inventory: {ids:?}"
    );
    assert!(
        ids.contains("non-ascii-paths"),
        "fixture inventory: {ids:?}"
    );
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
    bad["cases"][0]["expected"]["max_rows"] = json!(1);
    assert!(
        validate(&bad)
            .err()
            .as_deref()
            .is_some_and(|reason| reason.contains("max_rows")),
        "an impossible row budget must be rejected"
    );
}

#[test]
fn identical_bytes_produce_equivalent_normalized_cases() {
    let included: Value = serde_json::from_str(CORPUS).expect("included corpus");
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/corpus.json");
    let from_disk = std::fs::read_to_string(path).expect("read corpus from disk");
    let disk: Value = serde_json::from_str(&from_disk).expect("disk corpus");
    assert_eq!(
        serde_json::to_string(&included["cases"]).expect("normalize included"),
        serde_json::to_string(&disk["cases"]).expect("normalize disk"),
        "the same fixture bytes must produce the same canonical cases"
    );
}
