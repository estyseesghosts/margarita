use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::process::Command;

use serde_json::Value;

const FORBIDDEN_GUI: &[&str] = &[
    "sandcat-desktop",
    "sandcat-android",
    "gpui",
    "gpui_windows",
    "gpui_platform",
    "silvestris",
    "makepad-widgets",
];

/// Names of every package reachable from `start` in the resolved graph.
///
/// A package id that appears in the graph but is missing from the name
/// map, or a name with no resolve node, is an error rather than a dead
/// end. Broken metadata must fail the boundary check, never pass it by
/// truncating the walk.
fn reachable_names(
    start: &str,
    names: &BTreeMap<String, String>,
    graph: &BTreeMap<String, Vec<String>>,
) -> Result<BTreeSet<String>, String> {
    let mut pending = VecDeque::from([start.to_owned()]);
    let mut visited_ids = BTreeSet::new();
    let mut reached = BTreeSet::new();
    while let Some(id) = pending.pop_front() {
        if !visited_ids.insert(id.clone()) {
            continue;
        }
        let name = names.get(&id).ok_or_else(|| {
            format!("package id {id} is missing from the cargo metadata package list")
        })?;
        let dependencies = graph.get(&id).ok_or_else(|| {
            format!("package id {id} is missing from the cargo metadata resolve graph")
        })?;
        reached.insert(name.clone());
        pending.extend(dependencies.iter().cloned());
    }
    Ok(reached)
}

fn reaches_forbidden(
    start: &str,
    names: &BTreeMap<String, String>,
    graph: &BTreeMap<String, Vec<String>>,
) -> Result<Option<String>, String> {
    let reached = reachable_names(start, names, graph)?;
    Ok(FORBIDDEN_GUI
        .iter()
        .find(|forbidden| reached.contains(**forbidden))
        .map(|forbidden| (*forbidden).to_owned()))
}

fn reaches_named(
    start: &str,
    wanted: &str,
    names: &BTreeMap<String, String>,
    graph: &BTreeMap<String, Vec<String>>,
) -> Result<bool, String> {
    Ok(reachable_names(start, names, graph)?.contains(wanted))
}

fn resolved_graph() -> (BTreeMap<String, String>, BTreeMap<String, Vec<String>>) {
    let output = Command::new(std::env::var_os("CARGO").expect("CARGO executable"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--all-features",
            "--locked",
        ])
        .output()
        .expect("cargo metadata starts");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Value = serde_json::from_slice(&output.stdout).expect("metadata JSON");
    let names = metadata["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .map(|package| {
            (
                package["id"]
                    .as_str()
                    .expect("package id must be a string")
                    .to_owned(),
                package["name"]
                    .as_str()
                    .expect("package name must be a string")
                    .to_owned(),
            )
        })
        .collect();
    let graph = metadata["resolve"]["nodes"]
        .as_array()
        .expect("resolved nodes")
        .iter()
        .map(|node| {
            (
                node["id"].as_str().expect("node id").to_owned(),
                node["deps"]
                    .as_array()
                    .expect("node deps")
                    .iter()
                    .map(|dependency| {
                        dependency["pkg"]
                            .as_str()
                            .expect("dependency package id must be a string")
                            .to_owned()
                    })
                    .collect(),
            )
        })
        .collect();
    (names, graph)
}

#[test]
fn margarita_has_no_transitive_gui_dependency_and_keeps_terminal_renderers() {
    let (names, graph) = resolved_graph();
    let package = names
        .iter()
        .find_map(|(id, name)| (name == "margarita").then_some(id))
        .expect("margarita package must exist in this workspace");
    let reached = reachable_names(package, &names, &graph)
        .expect("the resolved graph reachable from margarita must be complete");
    let forbidden: Vec<&String> = reached
        .iter()
        .filter(|name| FORBIDDEN_GUI.contains(&name.as_str()))
        .collect();
    assert!(
        forbidden.is_empty(),
        "margarita reaches forbidden GUI packages: {forbidden:?}"
    );
    for allowed in ["ratatui", "crossterm"] {
        assert!(
            reached.contains(allowed),
            "expected margarita to reach terminal renderer {allowed}"
        );
    }
}

#[test]
fn forbidden_gui_dependency_is_detected() {
    let names = BTreeMap::from([
        ("app".to_owned(), "margarita".to_owned()),
        ("renderer".to_owned(), "gpui".to_owned()),
    ]);
    let graph = BTreeMap::from([
        ("app".to_owned(), vec!["renderer".to_owned()]),
        ("renderer".to_owned(), Vec::new()),
    ]);
    assert_eq!(
        reaches_forbidden("app", &names, &graph).expect("complete graph"),
        Some("gpui".to_owned())
    );
}

#[test]
fn unknown_package_id_is_an_error_not_a_pass() {
    let names = BTreeMap::from([("app".to_owned(), "margarita".to_owned())]);
    let graph = BTreeMap::from([("app".to_owned(), vec!["ghost".to_owned()])]);
    let error = reaches_forbidden("app", &names, &graph)
        .expect_err("an id missing from the name map must fail the check");
    assert!(
        error.contains("ghost"),
        "error should name the unknown id: {error}"
    );

    // A known name with no resolve node is a partial graph too.
    let names = BTreeMap::from([
        ("app".to_owned(), "margarita".to_owned()),
        ("leaf".to_owned(), "serde".to_owned()),
    ]);
    let error = reaches_forbidden("app", &names, &graph_with_leaf())
        .expect_err("a node missing from the resolve graph must fail the check");
    assert!(
        error.contains("leaf"),
        "error should name the missing node: {error}"
    );
}

fn graph_with_leaf() -> BTreeMap<String, Vec<String>> {
    BTreeMap::from([("app".to_owned(), vec!["leaf".to_owned()])])
}

#[test]
fn renderer_must_be_reachable_from_margarita_not_just_present() {
    let names = BTreeMap::from([
        ("app".to_owned(), "margarita".to_owned()),
        ("renderer".to_owned(), "ratatui".to_owned()),
        ("other".to_owned(), "some-other-crate".to_owned()),
    ]);
    // Ratatui exists in the graph as another crate's dependency, but
    // margarita itself never reaches it.
    let graph = BTreeMap::from([
        ("app".to_owned(), Vec::new()),
        ("other".to_owned(), vec!["renderer".to_owned()]),
        ("renderer".to_owned(), Vec::new()),
    ]);
    assert_eq!(
        reaches_named("app", "ratatui", &names, &graph).expect("complete graph"),
        false,
        "a renderer reachable only through another crate must not satisfy the check"
    );

    let graph = BTreeMap::from([
        ("app".to_owned(), vec!["renderer".to_owned()]),
        ("other".to_owned(), Vec::new()),
        ("renderer".to_owned(), Vec::new()),
    ]);
    assert_eq!(
        reaches_named("app", "ratatui", &names, &graph).expect("complete graph"),
        true
    );
}
