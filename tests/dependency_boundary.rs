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

fn reaches_forbidden(
    start: &str,
    names: &BTreeMap<String, String>,
    graph: &BTreeMap<String, Vec<String>>,
) -> Option<String> {
    let mut pending = VecDeque::from([start.to_owned()]);
    let mut visited = BTreeSet::new();
    while let Some(id) = pending.pop_front() {
        if !visited.insert(id.clone()) {
            continue;
        }
        let name = names.get(&id)?;
        if FORBIDDEN_GUI.contains(&name.as_str()) {
            return Some(name.clone());
        }
        pending.extend(graph.get(&id).into_iter().flatten().cloned());
    }
    None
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
        .filter_map(|package| {
            Some((
                package["id"].as_str()?.to_owned(),
                package["name"].as_str()?.to_owned(),
            ))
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
                    .filter_map(|dependency| dependency["pkg"].as_str().map(str::to_owned))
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
    assert_eq!(reaches_forbidden(package, &names, &graph), None);
    for allowed in ["ratatui", "crossterm"] {
        assert!(
            names.values().any(|name| name == allowed),
            "expected terminal renderer {allowed} in dependency metadata"
        );
    }
}

#[test]
fn forbidden_gui_dependency_is_detected() {
    let names = BTreeMap::from([
        ("app".to_owned(), "margarita".to_owned()),
        ("renderer".to_owned(), "gpui".to_owned()),
    ]);
    let graph = BTreeMap::from([("app".to_owned(), vec!["renderer".to_owned()])]);
    assert_eq!(
        reaches_forbidden("app", &names, &graph).as_deref(),
        Some("gpui")
    );
}
