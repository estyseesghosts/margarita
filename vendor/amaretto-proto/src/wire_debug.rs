//! Wire-debug logging support (task I-12).
//!
//! When `AMARETTO_DEBUG_WIRE=1` is set, the daemon may log frames
//! at trace level. Frames are always passed through
//! `redact_frame` first, so secrets that should never appear in a
//! frame — auth headers, environment values, file contents written
//! by `fs.write` — cannot reach the log.

use crate::codec::Envelope;
use crate::core::{BLOB_PUT, FS_WRITE, HTTP_STREAM};
use serde_json::{Map, Value};

/// Environment variable enabling wire-debug frame logging.
pub const DEBUG_WIRE_ENV: &str = "AMARETTO_DEBUG_WIRE";

/// Whether wire-debug logging is enabled, reading the environment
/// through `get`.
#[must_use]
pub fn debug_wire_enabled_from(get: &dyn Fn(&str) -> Option<String>) -> bool {
    get(DEBUG_WIRE_ENV).as_deref() == Some("1")
}

/// Whether `AMARETTO_DEBUG_WIRE=1` is set in this process.
#[must_use]
pub fn debug_wire_enabled() -> bool {
    debug_wire_enabled_from(&|name| std::env::var(name).ok())
}

/// Returns the redacted JSON text for `frame` when wire debugging
/// is enabled in this process, otherwise `None`.
#[must_use]
pub fn frame_for_debug_log(frame: &Envelope) -> Option<String> {
    frame_for_debug_log_with(
        if debug_wire_enabled() {
            WireDebug::Enabled
        } else {
            WireDebug::Disabled
        },
        frame,
    )
}

/// Returns the redacted JSON text for `frame` when `enabled`,
/// otherwise `None`. The redaction runs even when the caller only
/// logs the result at trace level.
#[must_use]
pub fn frame_for_debug_log_with(enabled: WireDebug, frame: &Envelope) -> Option<String> {
    (enabled == WireDebug::Enabled).then(|| redact_frame(frame).to_string())
}

/// Redacts a frame for debug logging:
///
/// * values under any `env`/`env_add` key become the list of key
///   names only;
/// * `authorization`, `x-api-key` and `cookie` values under a
///   `headers` key (notably on `http.stream`) become `"***"`;
/// * a string `content` on `fs.write` or `blob.put` becomes
///   `{"length": <bytes>}` (blob.put content is file bytes, up
///   to 32 MiB as base64; it must not land in the log either).
#[must_use]
pub fn redact_frame(frame: &Envelope) -> Value {
    let value = serde_json::to_value(frame).unwrap_or(Value::Null);
    redact_value(&frame.t, &value)
}

fn redact_value(frame_type: &str, value: &Value) -> Value {
    match value {
        Value::Object(table) => {
            let mut redacted = Map::new();
            for (key, child) in table {
                let replacement = if (key == "env" || key == "env_add")
                    && let Value::Object(env) = child
                {
                    Value::Array(env.keys().map(|name| Value::String(name.clone())).collect())
                } else if frame_type == HTTP_STREAM
                    && key == "headers"
                    && let Value::Object(headers) = child
                {
                    let mut clean = Map::new();
                    for (name, header_value) in headers {
                        let clean_value = if is_sensitive_header(name) {
                            Value::String("***".to_owned())
                        } else {
                            redact_value(frame_type, header_value)
                        };
                        clean.insert(name.clone(), clean_value);
                    }
                    Value::Object(clean)
                } else if (frame_type == FS_WRITE || frame_type == BLOB_PUT) && key == "content" {
                    match child {
                        Value::String(contents) => serde_json::json!({
                            "length": contents.len()
                        }),
                        _ => redact_value(frame_type, child),
                    }
                } else {
                    redact_value(frame_type, child)
                };
                redacted.insert(key.clone(), replacement);
            }
            Value::Object(redacted)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| redact_value(frame_type, item))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn is_sensitive_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("x-api-key")
        || name.eq_ignore_ascii_case("cookie")
}

/// Whether wire frames are logged in debug form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireDebug {
    /// Frames are logged.
    Enabled,
    /// Frames are not logged.
    Disabled,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::SESSION_CREATE;

    #[test]
    fn session_create_env_values_are_redacted_to_key_names() {
        let frame = Envelope::request(
            SESSION_CREATE,
            7,
            None,
            serde_json::json!({
                "cwd": "/work/project",
                "env": {
                    "ANTHROPIC_API_KEY": "canary-secret-value",
                    "EXAMPLE": "also-secret"
                }
            }),
        );
        let text = frame_for_debug_log_with(crate::wire_debug::WireDebug::Enabled, &frame)
            .expect("enabled");
        assert!(!text.contains("canary-secret-value"), "{text}");
        assert!(!text.contains("also-secret"), "{text}");
        let redacted = redact_frame(&frame);
        let env = &redacted["body"]["env"];
        assert!(env.is_array(), "{env}");
        let names: Vec<&str> = env
            .as_array()
            .expect("env keys array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(names, vec!["ANTHROPIC_API_KEY", "EXAMPLE"]);
    }

    #[test]
    fn http_stream_auth_headers_are_redacted() {
        let frame = Envelope::notify(
            HTTP_STREAM,
            Some("sess1".to_owned()),
            serde_json::json!({
                "provider": "anthropic",
                "method": "POST",
                "path": "/v1/messages",
                "headers": {
                    "authorization": "Bearer canary-secret",
                    "X-Api-Key": "canary-key",
                    "x-request-id": "req-1"
                },
                "body": {}
            }),
        );
        let redacted = redact_frame(&frame);
        let headers = &redacted["body"]["headers"];
        assert_eq!(headers["authorization"], "***");
        assert_eq!(headers["X-Api-Key"], "***");
        assert_eq!(headers["x-request-id"], "req-1");
        let text = redacted.to_string();
        assert!(!text.contains("canary-secret"), "{text}");
        assert!(!text.contains("canary-key"), "{text}");
    }

    #[test]
    fn fs_write_content_becomes_length_only() {
        let frame = Envelope::notify(
            FS_WRITE,
            Some("sess1".to_owned()),
            serde_json::json!({
                "path": "/tmp/out.txt",
                "content": "hello contents"
            }),
        );
        let redacted = redact_frame(&frame);
        assert_eq!(redacted["body"]["content"]["length"], 14);
        assert!(!redacted.to_string().contains("hello contents"));
    }

    #[test]
    fn blob_put_content_becomes_length_only() {
        // Regression (b5 P2): blob.put content (file bytes) was
        // logged verbatim under AMARETTO_DEBUG_WIRE=1; only
        // fs.write content was redacted.
        let frame = Envelope::request(
            BLOB_PUT,
            3,
            None,
            serde_json::json!({"content": "canary-file-bytes", "encoding": "utf8"}),
        );
        let redacted = redact_frame(&frame);
        assert_eq!(redacted["body"]["content"]["length"], 17);
        assert!(!redacted.to_string().contains("canary-file-bytes"));
    }

    #[test]
    fn http_stream_cookie_header_is_redacted() {
        let frame = Envelope::notify(
            HTTP_STREAM,
            Some("sess1".to_owned()),
            serde_json::json!({"headers": {"cookie": "session=canary", "x-request-id": "r1"}}),
        );
        let redacted = redact_frame(&frame);
        assert_eq!(redacted["body"]["headers"]["cookie"], "***");
        assert_eq!(redacted["body"]["headers"]["x-request-id"], "r1");
        assert!(!redacted.to_string().contains("canary"));
    }

    #[test]
    fn disabled_wire_debug_produces_no_log_text() {
        let frame = Envelope::request(SESSION_CREATE, 1, None, serde_json::json!({}));
        assert_eq!(
            frame_for_debug_log_with(crate::wire_debug::WireDebug::Disabled, &frame),
            None
        );
    }

    #[test]
    fn enabled_flag_requires_exact_one() {
        let get = |value: &'static str| move |_: &str| Some(value.to_owned());
        assert!(debug_wire_enabled_from(&get("1")));
        assert!(!debug_wire_enabled_from(&get("true")));
        assert!(!debug_wire_enabled_from(&get("0")));
        assert!(!debug_wire_enabled_from(&|_| None));
    }
}
