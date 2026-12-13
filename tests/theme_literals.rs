//! C1-01 guard: every colour comes from `src/theme.rs` roles.
//!
//! Reads every `src/**/*.rs` file and fails if it finds `Color::Rgb(`,
//! `Color::Indexed(` or any named `Color::` variant other than
//! `Color::Reset` outside `src/theme.rs`. Lines inside a
//! `#[cfg(test)] mod` are skipped by brace-depth tracking, so production
//! code after a test module is still scanned.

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

/// Lexical state carried across lines so braces inside strings and comments
/// do not move the module depth.
#[derive(Clone, Copy)]
enum Lex {
    Normal,
    BlockComment(u32),
    String,
    RawString(usize),
}

/// Strips one line to its code (strings and comments become spaces) and
/// returns its brace events in order, `true` for `{` and `false` for `}`.
fn strip_line(line: &str, lex: &mut Lex) -> (String, Vec<bool>) {
    let chars: Vec<char> = line.chars().collect();
    let mut code = String::with_capacity(line.len());
    let mut events = Vec::new();
    let mut index = 0usize;
    let at = |index: usize, chars: &[char]| chars.get(index).copied();
    while index < chars.len() {
        match *lex {
            Lex::Normal => {
                let ch = chars[index];
                let next = at(index + 1, &chars);
                if ch == '/' && next == Some('/') {
                    break;
                }
                if ch == '/' && next == Some('*') {
                    *lex = Lex::BlockComment(1);
                    code.push_str("  ");
                    index += 2;
                    continue;
                }
                let raw_prefix = if (ch == 'r'
                    && (index == 0
                        || !(chars[index - 1].is_alphanumeric() || chars[index - 1] == '_')))
                    || (ch == 'b' && next == Some('r'))
                {
                    Some(index)
                } else {
                    None
                };
                let mut raw = None;
                if let Some(start) = raw_prefix {
                    let mut cursor = if chars[start] == 'b' {
                        start + 2
                    } else {
                        start + 1
                    };
                    let mut hashes = 0usize;
                    while at(cursor, &chars) == Some('#') {
                        hashes += 1;
                        cursor += 1;
                    }
                    if at(cursor, &chars) == Some('"') {
                        raw = Some((hashes, cursor));
                    }
                }
                if let Some((hashes, cursor)) = raw {
                    *lex = Lex::RawString(hashes);
                    code.push_str(&" ".repeat(cursor - index + 1));
                    index = cursor + 1;
                    continue;
                }
                if ch == '"' {
                    *lex = Lex::String;
                    code.push(' ');
                    index += 1;
                    continue;
                }
                if ch == '\'' {
                    let literal_end = if at(index + 1, &chars) == Some('\\') {
                        let mut cursor = index + 2;
                        while cursor < chars.len() && chars[cursor] != '\'' {
                            cursor += if chars[cursor] == '\\' { 2 } else { 1 };
                        }
                        if cursor < chars.len() {
                            Some(cursor)
                        } else {
                            None
                        }
                    } else if index + 2 < chars.len()
                        && chars[index + 2] == '\''
                        && chars[index + 1] != '\''
                    {
                        Some(index + 2)
                    } else {
                        None
                    };
                    if let Some(end) = literal_end {
                        code.push_str(&" ".repeat(end - index + 1));
                        index = end + 1;
                        continue;
                    }
                    code.push(ch);
                    index += 1;
                    continue;
                }
                if ch == '{' {
                    events.push(true);
                } else if ch == '}' {
                    events.push(false);
                }
                code.push(ch);
                index += 1;
            }
            Lex::BlockComment(depth) => {
                if chars[index] == '/' && at(index + 1, &chars) == Some('*') {
                    *lex = Lex::BlockComment(depth + 1);
                    code.push_str("  ");
                    index += 2;
                } else if chars[index] == '*' && at(index + 1, &chars) == Some('/') {
                    *lex = if depth <= 1 {
                        Lex::Normal
                    } else {
                        Lex::BlockComment(depth - 1)
                    };
                    code.push_str("  ");
                    index += 2;
                } else {
                    code.push(' ');
                    index += 1;
                }
            }
            Lex::String => {
                code.push(' ');
                if chars[index] == '\\' {
                    if index + 1 < chars.len() {
                        code.push(' ');
                        index += 1;
                    }
                } else if chars[index] == '"' {
                    *lex = Lex::Normal;
                }
                index += 1;
            }
            Lex::RawString(hashes) => {
                if chars[index] == '"' {
                    let mut cursor = index + 1;
                    let mut seen = 0usize;
                    while seen < hashes && at(cursor, &chars) == Some('#') {
                        seen += 1;
                        cursor += 1;
                    }
                    if seen == hashes {
                        *lex = Lex::Normal;
                        code.push_str(&" ".repeat(cursor - index));
                        index = cursor;
                        continue;
                    }
                }
                code.push(' ');
                index += 1;
            }
        }
    }
    (code, events)
}

/// True when the stripped line starts a module item (`mod name`).
fn starts_module_item(trimmed: &str) -> bool {
    let mut item = trimmed;
    for prefix in ["pub(crate) ", "pub(super) ", "pub(self) ", "pub "] {
        if let Some(rest) = item.strip_prefix(prefix) {
            item = rest.trim_start();
            break;
        }
    }
    item == "mod" || item.starts_with("mod ") || item.starts_with("mod\t")
}

/// True when an attribute line also carries the module item, as in
/// `#[cfg(test)] mod tests { ... }`.
fn attribute_carries_module(trimmed: &str) -> bool {
    trimmed.contains("] mod ") || trimmed.contains("]\tmod")
}

/// Finds colour literals outside `#[cfg(test)]` modules in one source text.
/// The scan resumes at the line after a test module's closing brace, so
/// production code between or after test modules is still checked.
fn violations_in(source: &str, display: &str) -> Vec<String> {
    let mut violations = Vec::new();
    let mut lex = Lex::Normal;
    let mut depth: i64 = 0;
    let mut test_depth: Option<i64> = None;
    let mut pending_cfg_test = false;
    let mut pending_test_module = false;
    for (index, line) in source.lines().enumerate() {
        let (code, events) = strip_line(line, &mut lex);
        let trimmed = code.trim();
        let was_in_test = test_depth.is_some();
        let mut skip_line = was_in_test;
        if !was_in_test {
            if trimmed.starts_with("#[") {
                if trimmed.contains("cfg(test)") {
                    pending_cfg_test = true;
                }
                if pending_cfg_test && attribute_carries_module(trimmed) {
                    pending_test_module = true;
                    skip_line = true;
                }
            } else if trimmed.is_empty() {
                // Blank lines carry the pending state over.
            } else if starts_module_item(trimmed) {
                if pending_cfg_test {
                    pending_test_module = true;
                    skip_line = true;
                }
            } else if !(pending_test_module && trimmed == "{") {
                // Some other item consumed the attribute (a `#[cfg(test)]`
                // function or field), so it is not a module to skip.
                pending_cfg_test = false;
                pending_test_module = false;
            }
            let semicolon_before_brace = match (code.find(';'), code.find('{')) {
                (Some(semi), Some(brace)) => semi < brace,
                (Some(_), None) => true,
                _ => false,
            };
            if pending_test_module && semicolon_before_brace {
                pending_cfg_test = false;
                pending_test_module = false;
            }
        }
        if !was_in_test && pending_test_module && test_depth.is_none() {
            let mut before_open = depth;
            for is_open in &events {
                if *is_open {
                    test_depth = Some(before_open);
                    skip_line = true;
                    break;
                }
                before_open -= 1;
            }
        }
        for is_open in &events {
            if *is_open {
                depth += 1;
            } else {
                depth -= 1;
            }
        }
        if let Some(outside) = test_depth {
            if depth <= outside {
                test_depth = None;
                pending_cfg_test = false;
                pending_test_module = false;
            }
        }
        if skip_line {
            continue;
        }
        for needle in ["Color::Rgb(", "Color::Indexed("] {
            if line.contains(needle) {
                violations.push(format!("{}:{}: {needle}", display, index + 1));
            }
        }
        for name in NAMED {
            if line.contains(&format!("Color::{name}")) {
                violations.push(format!("{}:{}: Color::{name}", display, index + 1));
            }
        }
    }
    violations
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
        violations.extend(violations_in(&text, &path.display().to_string()));
    }
    assert!(
        violations.is_empty(),
        "colour literals outside src/theme.rs:\n{}",
        violations.join("\n")
    );
}

#[cfg(test)]
mod tests {
    use super::violations_in;

    #[test]
    fn literal_after_a_test_module_is_still_found() {
        let source = concat!(
            "const BEFORE: Color = Color::Rgb(1, 2, 3);\n",
            "fn braces_in_strings() { let _ = \"}\"; }\n",
            "#[cfg(test)]\n",
            "mod tests {\n",
            "    fn inside() { let _ = Color::Red; }\n",
            "}\n",
            "const AFTER: Color = Color::Blue;\n",
        );
        let found = violations_in(source, "synthetic.rs");
        assert_eq!(
            found,
            vec![
                "synthetic.rs:1: Color::Rgb(".to_owned(),
                "synthetic.rs:7: Color::Blue".to_owned(),
            ],
            "production code after the test module must be scanned again"
        );
    }

    #[test]
    fn code_between_two_test_modules_is_scanned() {
        let source = concat!(
            "#[cfg(test)]\n",
            "mod tests { fn ignored() { let _ = Color::Indexed(1); } }\n",
            "const BETWEEN: Color = Color::Green;\n",
            "#[cfg(test)] mod more_tests { fn ignored() { let _ = Color::Rgb(0, 0, 0); } }\n",
            "const AFTER: Color = Color::Rgb(9, 9, 9);\n",
        );
        let found = violations_in(source, "synthetic.rs");
        assert_eq!(
            found,
            vec![
                "synthetic.rs:3: Color::Green".to_owned(),
                "synthetic.rs:5: Color::Rgb(".to_owned(),
            ]
        );
    }

    #[test]
    fn cfg_test_function_is_not_a_module_and_stays_scanned() {
        let source = concat!("#[cfg(test)]\n", "fn helper() { let _ = Color::White; }\n",);
        assert_eq!(
            violations_in(source, "synthetic.rs"),
            vec!["synthetic.rs:2: Color::White".to_owned()]
        );
    }
}
