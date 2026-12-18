//! Margarita's `config.json`, kept beside amaretto's own config file.
//!
//! The file is healed rather than trusted. A missing file is created with
//! defaults, missing keys are filled, invalid values are replaced with their
//! default, and unknown keys are kept so user data is never deleted. Unparseable
//! JSON is moved aside to `config.json.bak-<unix ms>` and a fresh file is
//! written. Each healed problem becomes a notice for the startup banner, and
//! nothing here panics. After a load the file is rewritten in canonical form
//! (sorted keys, two-space indent, trailing newline) only when its bytes differ,
//! through a temporary file and a rename.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use margarita_ui::theme;
use ratatui::style::Color;
use serde_json::{Map, Value};

/// Directory name under the XDG config base, next to amaretto's own.
const APP_DIR: &str = "margarita";
const FILE_NAME: &str = "config.json";
const ACCENT_KEY: &str = "accent";

/// The settings startup applies, plus anything healed on the way.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Loaded {
    pub accent: Color,
    /// Plain-language notices, one per healed or unavailable setting.
    pub notices: Vec<String>,
}

impl Loaded {
    /// The settings when no config file can be used at all.
    #[must_use]
    pub(crate) fn defaults() -> Self {
        Self {
            accent: theme::DEFAULT_ACCENT,
            notices: Vec::new(),
        }
    }
}

/// Resolves `$XDG_CONFIG_HOME/margarita/config.json`, else
/// `~/.config/margarita/config.json`, the same rule amaretto uses for its own
/// directory. `None` when neither variable gives a usable base.
#[must_use]
pub(crate) fn config_file() -> Option<PathBuf> {
    config_file_from(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
}

fn config_file_from(get: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let base = get("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| get("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join(APP_DIR).join(FILE_NAME))
}

/// Loads and heals the config at `path`, rewriting it in canonical form.
#[must_use]
pub(crate) fn load(path: &Path) -> Loaded {
    load_at(path, now_ms())
}

fn load_at(path: &Path, stamp_ms: u128) -> Loaded {
    let existing = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Loaded {
                notices: vec![format!(
                    "could not read {}: {error}; using the default accent",
                    path.display()
                )],
                ..Loaded::defaults()
            };
        }
    };
    let mut notices = Vec::new();
    let mut root = match existing.as_deref() {
        None => Map::new(),
        Some(bytes) => match parse_object(bytes) {
            Some(map) => map,
            None => match move_aside(path, stamp_ms) {
                Ok(backup) => {
                    notices.push(format!(
                        "{} was not valid JSON; moved it to {} and wrote defaults",
                        path.display(),
                        backup.display()
                    ));
                    Map::new()
                }
                // Never overwrite a file we could not move out of the way.
                Err(error) => {
                    return Loaded {
                        notices: vec![format!(
                            "{} is not valid JSON and could not be moved aside ({error}); using the default accent",
                            path.display()
                        )],
                        ..Loaded::defaults()
                    };
                }
            },
        },
    };

    let accent = match root.get(ACCENT_KEY) {
        None => theme::DEFAULT_ACCENT,
        Some(Value::String(text)) => theme::parse_accent(text).unwrap_or_else(|| {
            notices.push(invalid_accent(&format!("{text:?}")));
            theme::DEFAULT_ACCENT
        }),
        Some(other) => {
            notices.push(invalid_accent(&other.to_string()));
            theme::DEFAULT_ACCENT
        }
    };
    root.insert(ACCENT_KEY.to_owned(), Value::String(format_accent(accent)));

    let canonical = canonical_text(&Value::Object(root));
    if existing.as_deref() != Some(canonical.as_bytes()) {
        if let Err(error) = write_atomic(path, canonical.as_bytes()) {
            notices.push(format!("could not save {}: {error}", path.display()));
        }
    }
    Loaded { accent, notices }
}

fn invalid_accent(shown: &str) -> String {
    format!(
        "config accent {shown} is not #RRGGBB; using {}",
        format_accent(theme::DEFAULT_ACCENT)
    )
}

/// The top-level object, or `None` when the bytes are not a JSON object.
fn parse_object(bytes: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// Renames `path` to a free `config.json.bak-<stamp>` beside it.
fn move_aside(path: &Path, stamp_ms: u128) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(FILE_NAME);
    let mut backup = path.with_file_name(format!("{name}.bak-{stamp_ms}"));
    let mut suffix = 1u32;
    while backup.exists() {
        backup = path.with_file_name(format!("{name}.bak-{stamp_ms}-{suffix}"));
        suffix += 1;
    }
    fs::rename(path, &backup)?;
    Ok(backup)
}

/// `#RRGGBB` in upper case, the canonical spelling of an accent.
fn format_accent(color: Color) -> String {
    let (red, green, blue) = theme::components(color).unwrap_or_default();
    format!("#{red:02X}{green:02X}{blue:02X}")
}

/// Pretty JSON with keys sorted at every level and a trailing newline.
fn canonical_text(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(&sorted(value)).unwrap_or_else(|_| "{}".to_owned());
    text.push('\n');
    text
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let ordered: BTreeMap<&String, Value> =
                map.iter().map(|(key, item)| (key, sorted(item))).collect();
            Value::Object(
                ordered
                    .into_iter()
                    .map(|(key, item)| (key.clone(), item))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// Writes `contents` to a sibling temporary file, then renames it over `path`.
fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    ensure_dir(dir)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(FILE_NAME);
    let temp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    // A temp file left by an earlier crash may not exist; removing it is best-effort.
    drop(fs::remove_file(&temp));
    let result = (|| {
        let mut file = private_options().write(true).create_new(true).open(&temp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        // Remove the temp file so a failed write leaves nothing behind; the write error is returned.
        drop(fs::remove_file(&temp));
    }
    result
}

/// Creates `dir` when missing. A new directory is private (0700 on Unix).
fn ensure_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    set_private_dir(dir)
}

#[cfg(unix)]
fn set_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn set_private_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

fn private_options() -> fs::OpenOptions {
    #[cfg(unix)]
    let mut options = fs::OpenOptions::new();
    #[cfg(not(unix))]
    let options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config path inside a fresh temp dir, never the real config dir.
    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("margarita").join(FILE_NAME);
        (dir, path)
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
        fs::write(path, text).expect("write fixture");
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).expect("read config")
    }

    const DEFAULT_TEXT: &str = "{\n  \"accent\": \"#E4677E\"\n}\n";

    #[test]
    fn resolves_like_amaretto_beside_its_config() {
        let absolute = config_file_from(|name| match name {
            "XDG_CONFIG_HOME" => Some("/xdg".to_owned()),
            _ => None,
        });
        assert_eq!(absolute, Some(PathBuf::from("/xdg/margarita/config.json")));
        let relative = config_file_from(|name| match name {
            "XDG_CONFIG_HOME" => Some("relative".to_owned()),
            "HOME" => Some("/home/u".to_owned()),
            _ => None,
        });
        assert_eq!(
            relative,
            Some(PathBuf::from("/home/u/.config/margarita/config.json"))
        );
        assert_eq!(config_file_from(|_| None), None);
    }

    #[test]
    fn missing_file_is_created_with_defaults() {
        let (_dir, path) = fixture();
        let loaded = load_at(&path, 1);
        assert_eq!(loaded.accent, theme::DEFAULT_ACCENT);
        assert!(loaded.notices.is_empty(), "{:?}", loaded.notices);
        assert_eq!(read(&path), DEFAULT_TEXT);
    }

    #[test]
    fn missing_key_is_filled_with_its_default() {
        let (_dir, path) = fixture();
        write(&path, "{\"zeta\": 1}");
        let loaded = load_at(&path, 1);
        assert_eq!(loaded.accent, theme::DEFAULT_ACCENT);
        assert!(loaded.notices.is_empty(), "{:?}", loaded.notices);
        assert_eq!(
            read(&path),
            "{\n  \"accent\": \"#E4677E\",\n  \"zeta\": 1\n}\n"
        );
    }

    #[test]
    fn invalid_accent_is_healed_and_reported() {
        for bad in ["\"orange\"", "\"E4677E\"", "5", "null"] {
            let (_dir, path) = fixture();
            write(&path, &format!("{{\"accent\": {bad}}}"));
            let loaded = load_at(&path, 1);
            assert_eq!(loaded.accent, theme::DEFAULT_ACCENT, "{bad}");
            assert_eq!(loaded.notices.len(), 1, "{bad}: {:?}", loaded.notices);
            assert!(
                loaded.notices[0].contains("accent"),
                "{}",
                loaded.notices[0]
            );
            assert_eq!(read(&path), DEFAULT_TEXT, "{bad} is replaced");
        }
    }

    #[test]
    fn unknown_keys_are_kept() {
        let (_dir, path) = fixture();
        write(
            &path,
            "{\"accent\": \"#00ff7f\", \"zeta\": {\"b\": [1, 2], \"a\": true}, \"alpha\": 3}",
        );
        let loaded = load_at(&path, 1);
        assert_eq!(loaded.accent, Color::Rgb(0x00, 0xff, 0x7f));
        assert!(loaded.notices.is_empty(), "{:?}", loaded.notices);
        let saved: Value = serde_json::from_str(&read(&path)).expect("valid json");
        assert_eq!(saved["alpha"], 3);
        assert_eq!(saved["zeta"]["a"], true);
        assert_eq!(saved["accent"], "#00FF7F", "accent is written canonically");
    }

    #[test]
    fn broken_json_is_backed_up_and_replaced() {
        let (_dir, path) = fixture();
        let broken = "{\"accent\": ";
        write(&path, broken);
        let loaded = load_at(&path, 4242);
        assert_eq!(loaded.accent, theme::DEFAULT_ACCENT);
        assert_eq!(loaded.notices.len(), 1, "{:?}", loaded.notices);
        assert!(loaded.notices[0].contains("not valid JSON"));
        let backup = path.with_file_name("config.json.bak-4242");
        assert_eq!(read(&backup), broken, "original kept byte for byte");
        assert_eq!(read(&path), DEFAULT_TEXT);
    }

    #[test]
    fn unformatted_file_is_prettified_with_sorted_keys() {
        let (_dir, path) = fixture();
        write(&path, "{\"zeta\":1,\"accent\":\"#E4677E\"}");
        let loaded = load_at(&path, 1);
        assert!(loaded.notices.is_empty(), "{:?}", loaded.notices);
        assert_eq!(
            read(&path),
            "{\n  \"accent\": \"#E4677E\",\n  \"zeta\": 1\n}\n"
        );
    }

    #[test]
    fn canonical_file_is_not_rewritten() {
        let (_dir, path) = fixture();
        write(&path, DEFAULT_TEXT);
        let past = UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        fs::File::options()
            .write(true)
            .open(&path)
            .expect("open fixture")
            .set_modified(past)
            .expect("set mtime");
        let loaded = load_at(&path, 1);
        assert_eq!(loaded.accent, theme::DEFAULT_ACCENT);
        assert!(loaded.notices.is_empty(), "{:?}", loaded.notices);
        let modified = fs::metadata(&path)
            .expect("metadata")
            .modified()
            .expect("mtime");
        assert_eq!(modified, past, "canonical file is untouched");
        assert_eq!(read(&path), DEFAULT_TEXT);
    }
}
