//! C1-01 guard: every colour comes from `crates/ui/src/theme.rs` roles.
//!
//! Reads every `src/**/*.rs` file and fails if it finds `Color::Rgb`,
//! `Color::Indexed` or any named `Color::` variant other than
//! `Color::Reset` outside `crates/ui/src/theme.rs`. The scan runs over the
//! stripped code text (string literals and comments blanked out), so
//! colour names inside strings or comments never count, and spacing
//! around `::` or before `(` does not hide a literal. Aliases for
//! `Color` itself (an import alias such as `Color as Colour`, a
//! grouped `self as C`, or a `type C = Color;` alias) and variants
//! imported by name are tracked, so an aliased literal is caught like
//! a direct one. Lines inside a `#[cfg(test)] mod` are skipped by
//! brace-depth tracking, so production code after a test module is
//! still scanned.

use std::collections::{BTreeMap, BTreeSet};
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

/// True for a variant that must come from \`src/theme.rs\`: every named
/// variant plus the two data-carrying ones. \`Reset\` is allowed.
fn is_forbidden_variant(name: &str) -> bool {
    NAMED.contains(&name) || matches!(name, "Rgb" | "Indexed")
}

/// The canonical report text for a forbidden variant, whatever alias or
/// spacing the source used.
fn canonical_violation(variant: &str) -> String {
    match variant {
        "Rgb" => "Color::Rgb(".to_owned(),
        "Indexed" => "Color::Indexed(".to_owned(),
        other => format!("Color::{other}"),
    }
}

/// Splits stripped code into identifier and punctuation tokens, dropping
/// whitespace, so \`Color :: Rgb (\` and \`Color::Rgb(\` tokenise alike.
fn tokenize(code: &str) -> Vec<String> {
    let chars: Vec<char> = code.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch.is_whitespace() {
            index += 1;
        } else if ch.is_ascii_alphabetic() || ch == '_' {
            let start = index;
            while index < chars.len()
                && (chars[index].is_ascii_alphanumeric() || chars[index] == '_')
            {
                index += 1;
            }
            tokens.push(chars[start..index].iter().collect());
        } else if ch == ':' && chars.get(index + 1) == Some(&':') {
            tokens.push("::".to_owned());
            index += 2;
        } else if ch.is_ascii_digit() {
            // Numbers carry no colour meaning; keep them out of identifiers.
            while index < chars.len() && chars[index].is_ascii_alphanumeric() {
                index += 1;
            }
        } else {
            tokens.push(ch.to_string());
            index += 1;
        }
    }
    tokens
}

/// What one \`use\` line teaches the scan: \`Color\` aliases to track,
/// variants imported by name (imported name -> canonical variant), and
/// grouped variant imports, which are violations on the import line
/// itself.
#[derive(Default)]
struct UseAliases {
    type_aliases: BTreeSet<String>,
    bare_variants: BTreeMap<String, String>,
    imported_variants: Vec<String>,
}

fn parse_use_aliases(tokens: &[String]) -> UseAliases {
    let mut found = UseAliases::default();
    let Some(use_index) = tokens.iter().position(|token| token == "use") else {
        return found;
    };
    let rest = &tokens[use_index + 1..];
    let mut index = 0usize;
    while index < rest.len() {
        if rest[index] == "style" {
            match (rest.get(index + 1).map(String::as_str), rest.get(index + 2)) {
                (Some("::"), Some(open)) if open == "{" => {
                    // `use ratatui::style::{Color, Rgb}`: the group hangs
                    // off `style`, so its items are variants imported by
                    // name, not `Color` variants, and the Color branch
                    // below never sees them.
                    let mut item: Vec<String> = Vec::new();
                    let mut depth = 0usize;
                    let mut cursor = index + 3;
                    while cursor < rest.len() {
                        let token = &rest[cursor];
                        match token.as_str() {
                            "{" => {
                                depth += 1;
                                item.push(token.clone());
                            }
                            "}" if depth == 0 => {
                                record_style_group_item(&item, &mut found);
                                cursor += 1;
                                break;
                            }
                            "}" => {
                                depth -= 1;
                                item.push(token.clone());
                            }
                            "," if depth == 0 => {
                                record_style_group_item(&item, &mut found);
                                item.clear();
                            }
                            _ => item.push(token.clone()),
                        }
                        cursor += 1;
                    }
                    index = cursor;
                    continue;
                }
                (Some("::"), Some(variant)) if is_forbidden_variant(variant) => {
                    found.bare_variants.insert(variant.clone(), variant.clone());
                    found.imported_variants.push(canonical_violation(variant));
                    index += 3;
                    continue;
                }
                _ => {}
            }
        }
        if rest[index] != "Color" {
            index += 1;
            continue;
        }
        match (rest.get(index + 1).map(String::as_str), rest.get(index + 2)) {
            (Some("as"), Some(alias)) if is_identifier(alias) => {
                found.type_aliases.insert(alias.clone());
                index += 3;
            }
            (Some("::"), Some(open)) if open == "{" => {
                let mut item: Vec<String> = Vec::new();
                let mut cursor = index + 3;
                while cursor < rest.len() && rest[cursor] != "}" {
                    if rest[cursor] == "," {
                        record_group_item(&item, &mut found);
                        item.clear();
                    } else {
                        item.push(rest[cursor].clone());
                    }
                    cursor += 1;
                }
                record_group_item(&item, &mut found);
                index = cursor + 1;
            }
            (Some("::"), Some(star)) if star == "*" => {
                found.imported_variants.push(canonical_violation("*"));
                index += 3;
            }
            (Some("::"), Some(variant)) if is_forbidden_variant(variant) => {
                let imported = match (rest.get(index + 3).map(String::as_str), rest.get(index + 4))
                {
                    (Some("as"), Some(alias)) if is_identifier(alias) => alias.clone(),
                    _ => variant.clone(),
                };
                found.bare_variants.insert(imported, variant.clone());
                index += 3;
            }
            _ => {
                index += 1;
            }
        }
    }
    found
}

/// One item of a `style::{...}` group: either a variant imported by
/// name (`Rgb`, `Rgb as MyRgb`), a `Color` alias (`Color as Colour`),
/// or a nested `Color::{...}` group whose variants are handled by
/// the usual group recording.
fn record_style_group_item(item: &[String], found: &mut UseAliases) {
    if item.is_empty() {
        return;
    }
    if item[0] == "Color" {
        if let Some(alias) = item
            .iter()
            .position(|token| token == "as")
            .and_then(|at| item.get(at + 1))
            .filter(|alias| is_identifier(alias))
        {
            found.type_aliases.insert(alias.clone());
            return;
        }
        if let Some(open) = item.iter().position(|token| token == "{") {
            let mut sub: Vec<String> = Vec::new();
            let mut depth = 0usize;
            for token in &item[open + 1..] {
                match token.as_str() {
                    "{" => {
                        depth += 1;
                        sub.push(token.clone());
                    }
                    "}" if depth == 0 => break,
                    "}" => {
                        depth -= 1;
                        sub.push(token.clone());
                    }
                    "," if depth == 0 => {
                        record_group_item(&sub, found);
                        sub.clear();
                    }
                    _ => sub.push(token.clone()),
                }
            }
            record_group_item(&sub, found);
        }
        return;
    }
    record_group_item(item, found);
}

fn record_group_item(item: &[String], found: &mut UseAliases) {
    if item.is_empty() {
        return;
    }
    if item[0] == "*" {
        found.imported_variants.push(canonical_violation("*"));
        return;
    }
    if item[0] == "self" {
        if let Some(alias) = item
            .iter()
            .position(|token| token == "as")
            .and_then(|at| item.get(at + 1))
            .filter(|alias| is_identifier(alias))
        {
            found.type_aliases.insert(alias.clone());
        }
        return;
    }
    if is_forbidden_variant(&item[0]) {
        let imported = item
            .iter()
            .position(|token| token == "as")
            .and_then(|at| item.get(at + 1))
            .filter(|alias| is_identifier(alias))
            .cloned()
            .unwrap_or_else(|| item[0].clone());
        found.bare_variants.insert(imported, item[0].clone());
        found.imported_variants.push(canonical_violation(&item[0]));
    }
}

fn is_identifier(token: &str) -> bool {
    token
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
}

/// The \`Color\` alias declared by a \`type C = ...Color...;\` line, if any.
fn type_alias_of(tokens: &[String]) -> Option<String> {
    let type_index = tokens.iter().position(|token| token == "type")?;
    let alias = tokens.get(type_index + 1)?;
    if !is_identifier(alias) || tokens.get(type_index + 2).map(String::as_str) != Some("=") {
        return None;
    }
    let rhs = &tokens[type_index + 3..];
    let end = rhs
        .iter()
        .position(|token| token == ";")
        .unwrap_or(rhs.len());
    rhs[..end]
        .iter()
        .any(|token| token == "Color")
        .then(|| alias.clone())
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
    let mut type_aliases: BTreeSet<String> = BTreeSet::from(["Color".to_owned()]);
    let mut bare_variants: BTreeMap<String, String> = BTreeMap::new();
    // Tokens of a `use` item not yet closed by its semicolon. A grouped
    // import may span lines; accumulating until `;` keeps its aliases
    // from escaping detection on the later lines.
    let mut pending_use: Vec<String> = Vec::new();
    let mut pending_use_line = 0usize;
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
        // Scan the stripped code, never the raw line: literals and
        // comments are blank in `code`, so they cannot produce (or
        // hide) a violation. Tokenising also makes the scan blind to
        // spacing around `::` and before `(`.
        let tokens = tokenize(&code);
        let is_use_line = tokens.first().map(String::as_str) == Some("use")
            || tokens
                .first()
                .map(String::as_str)
                .zip(tokens.get(1).map(String::as_str))
                .is_some_and(|(first, second)| first == "pub" && second == "use");
        let mut imported_here: Vec<String> = Vec::new();
        let mut imported_line = index + 1;
        let in_use_item = is_use_line || !pending_use.is_empty();
        if in_use_item {
            if pending_use.is_empty() {
                pending_use_line = index + 1;
            }
            pending_use.extend(tokens.iter().cloned());
            if tokens.iter().any(|token| token == ";") {
                let aliases = parse_use_aliases(&pending_use);
                type_aliases.extend(aliases.type_aliases);
                bare_variants.extend(aliases.bare_variants);
                imported_here = aliases.imported_variants;
                imported_line = pending_use_line;
                pending_use.clear();
            }
        } else if let Some(alias) = type_alias_of(&tokens) {
            type_aliases.insert(alias);
        }
        let report = |violations: &mut Vec<String>, variant: &str| {
            violations.push(format!(
                "{}:{}: {}",
                display,
                index + 1,
                canonical_violation(variant)
            ));
        };
        for window in tokens.windows(3) {
            if type_aliases.contains(&window[0])
                && window[1] == "::"
                && is_forbidden_variant(&window[2])
            {
                report(&mut violations, &window[2]);
            }
        }
        for imported in &imported_here {
            violations.push(format!("{}:{}: {}", display, imported_line, imported));
        }
        if !in_use_item {
            for (position, token) in tokens.iter().enumerate() {
                let Some(variant) = bare_variants.get(token) else {
                    continue;
                };
                // A `::` or `.` directly before the name means the
                // qualified scan above already judged this occurrence.
                if position > 0 && (tokens[position - 1] == "::" || tokens[position - 1] == ".") {
                    continue;
                }
                report(&mut violations, variant);
            }
        }
    }
    violations
}

#[test]
fn no_colour_literals_outside_theme_rs() {
    let mut files = Vec::new();
    for root in ["src", "crates/transcript/src", "crates/ui/src"] {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(root);
        source_files(&root, &mut files);
    }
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
        "colour literals outside crates/ui/src/theme.rs:\n{}",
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
    fn colour_names_in_strings_and_comments_do_not_count() {
        let source = concat!(
            "const TEXT: &str = \"Color::Red Color::Rgb(1, 2, 3)\";\n",
            "// Color::Blue in a comment\n",
            "/* Color::Green */\n",
            "const OTHER: &str = r#\"Color::Indexed(4)\"#;\n",
            "let unrelated = MyColor::Red;\n",
        );
        assert_eq!(
            violations_in(source, "synthetic.rs"),
            Vec::<String>::new(),
            "the scan must run on stripped code, not raw lines"
        );
    }

    #[test]
    fn spaced_colour_literals_are_found() {
        let source = concat!(
            "let a = Color::Rgb (1, 2, 3);\n",
            "let b = Color :: Indexed (4);\n",
            "let c = Color :: Red;\n",
        );
        assert_eq!(
            violations_in(source, "synthetic.rs"),
            vec![
                "synthetic.rs:1: Color::Rgb(".to_owned(),
                "synthetic.rs:2: Color::Indexed(".to_owned(),
                "synthetic.rs:3: Color::Red".to_owned(),
            ]
        );
    }

    #[test]
    fn grouped_style_imports_are_found() {
        let source = concat!(
            "use ratatui::style::{Color, Rgb};\n",
            "let c = Rgb(1, 2, 3);\n",
            "let d = Color::Reset;\n",
        );
        let found = violations_in(source, "synthetic.rs");
        assert_eq!(
            found,
            vec![
                "synthetic.rs:1: Color::Rgb(".to_owned(),
                "synthetic.rs:2: Color::Rgb(".to_owned(),
            ],
            "a variant imported through the style group is still a literal"
        );
    }

    #[test]
    fn aliased_colour_imports_are_found() {
        let source = concat!(
            "use ratatui::style::Color as Colour;\n",
            "let a = Colour::Red;\n",
            "let b = Colour :: Rgb (0, 0, 0);\n",
            "let allowed = Colour::Reset;\n",
        );
        assert_eq!(
            violations_in(source, "synthetic.rs"),
            vec![
                "synthetic.rs:2: Color::Red".to_owned(),
                "synthetic.rs:3: Color::Rgb(".to_owned(),
            ]
        );
    }

    #[test]
    fn grouped_and_bare_variant_imports_are_found() {
        let source = concat!(
            "use ratatui::style::Color::{self as C, Red as R, Blue};\n",
            "let a = C::Green;\n",
            "let b = R;\n",
            "let c = Blue;\n",
            "let allowed = C::Reset;\n",
        );
        assert_eq!(
            violations_in(source, "synthetic.rs"),
            vec![
                "synthetic.rs:1: Color::Red".to_owned(),
                "synthetic.rs:1: Color::Blue".to_owned(),
                "synthetic.rs:2: Color::Green".to_owned(),
                "synthetic.rs:3: Color::Red".to_owned(),
                "synthetic.rs:4: Color::Blue".to_owned(),
            ]
        );

        let source = concat!("use ratatui::style::Color::Yellow;\n", "let a = Yellow;\n",);
        assert_eq!(
            violations_in(source, "synthetic.rs"),
            vec![
                "synthetic.rs:1: Color::Yellow".to_owned(),
                "synthetic.rs:2: Color::Yellow".to_owned(),
            ]
        );
    }

    #[test]
    fn type_alias_for_colour_is_found() {
        let source = concat!(
            "type Shade = Color;\n",
            "let a = Shade::Magenta;\n",
            "let b = Shade :: Indexed (2);\n",
        );
        assert_eq!(
            violations_in(source, "synthetic.rs"),
            vec![
                "synthetic.rs:2: Color::Magenta".to_owned(),
                "synthetic.rs:3: Color::Indexed(".to_owned(),
            ]
        );
    }

    #[test]
    fn multi_line_grouped_import_is_found() {
        let source = concat!(
            "use ratatui::style::Color::{\n",
            "    self as C,\n",
            "    Red as R,\n",
            "    Blue,\n",
            "};\n",
            "let a = C::Green;\n",
            "let b = R;\n",
            "let c = Blue;\n",
            "let allowed = C::Reset;\n",
        );
        assert_eq!(
            violations_in(source, "synthetic.rs"),
            vec![
                "synthetic.rs:1: Color::Red".to_owned(),
                "synthetic.rs:1: Color::Blue".to_owned(),
                "synthetic.rs:6: Color::Green".to_owned(),
                "synthetic.rs:7: Color::Red".to_owned(),
                "synthetic.rs:8: Color::Blue".to_owned(),
            ]
        );

        let source = concat!(
            "use ratatui::style::{\n",
            "    Color as Colour,\n",
            "};\n",
            "let a = Colour::Magenta;\n",
        );
        assert_eq!(
            violations_in(source, "synthetic.rs"),
            vec!["synthetic.rs:4: Color::Magenta".to_owned()]
        );
    }

    #[test]
    fn glob_import_of_colour_is_found() {
        let source = concat!(
            "use ratatui::style::Color::*;\n",
            "let allowed = Color::Reset;\n",
        );
        assert_eq!(
            violations_in(source, "synthetic.rs"),
            vec!["synthetic.rs:1: Color::*".to_owned()]
        );

        let source = "use ratatui::style::Color::{*};\n";
        assert_eq!(
            violations_in(source, "synthetic.rs"),
            vec!["synthetic.rs:1: Color::*".to_owned()]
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
