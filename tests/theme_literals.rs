//! C1-01 guard: every colour comes from `src/theme.rs` roles.
//!
//! Reads every `src/**/*.rs` file, stops scanning a file at a
//! `#[cfg(test)]` line followed by `mod tests`, and fails if it finds
//! `Color::Rgb(`, `Color::Indexed(` or any named `Color::` variant other
//! than `Color::Reset` outside `src/theme.rs`.

use std::path::Path;
use std::path::PathBuf;

const NAMED: &[&str] = &[
    "Black",
    "Red",
    "Green",
    "Yellow",
    "Blue",
    "Magenta",
    "Cyan",
    "Gray",
    "DarkGray",
    "LightRed",
    "LightGreen",
    "LightYellow",
    "LightBlue",
    "LightMagenta",
    "LightCyan",
    "White",
];

fn source_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).expect("read src directory");
    for entry in entries {
        let entry = entry.expect("src entry");
        let path = entry.path();
        if path.is_dir() {
            source_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_colour_literals_outside_theme_rs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    source_files(&root, &mut files);
    files.sort();
    let mut violations = Vec::new();
    for path in &files {
        if path.ends_with("theme.rs") {
            continue;
        }
        let text = std::fs::read_to_string(path).expect("read source file");
        let lines: Vec<&str> = text.lines().collect();
        let mut scanned = lines.len();
        for (index, line) in lines.iter().enumerate() {
            if line.trim() == "#[cfg(test)]"
                && lines
                    .get(index + 1)
                    .is_some_and(|next| next.trim().starts_with("mod tests"))
            {
                scanned = index;
                break;
            }
        }
        for (index, line) in lines[..scanned].iter().enumerate() {
            for needle in ["Color::Rgb(", "Color::Indexed("] {
                if line.contains(needle) {
                    violations.push(format!("{}:{}: {needle}", path.display(), index + 1));
                }
            }
            for name in NAMED {
                if line.contains(&format!("Color::{name}")) {
                    violations.push(format!("{}:{}: Color::{name}", path.display(), index + 1));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "colour literals outside src/theme.rs:\n{}",
        violations.join("\n")
    );
}
