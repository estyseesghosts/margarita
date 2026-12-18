//! Length-prefixed JSON frame codec (task I-04).
//!
//! Every connection uses the same framing: a `u32` big-endian length
//! `N` (1..=8 MiB, header excluded) followed by exactly `N` bytes of
//! UTF-8 JSON object (the `Envelope`). Newline-delimited JSON is
//! never used.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::io::{self, Read, Write};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Maximum frame payload size in bytes (8 MiB), excluding the header.
pub const MAX_FRAME: usize = 8 * 1024 * 1024;

/// One protocol frame: a typed envelope with an optional request id
/// and session id, plus an opaque JSON object body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    /// Frame type, from the catalogues in I-05 and I-06.
    pub t: String,
    /// Request id: present on requests and replies, absent on
    /// notifications.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// Session id, where the frame concerns a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    /// Frame body; defaults to `{}` when missing on input.
    #[serde(default = "empty_object")]
    pub body: Value,
}

fn empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

impl Envelope {
    /// Creates a notification envelope (no request id).
    #[must_use]
    pub fn notify(t: impl Into<String>, sid: Option<String>, body: Value) -> Self {
        Self {
            t: t.into(),
            id: None,
            sid,
            body,
        }
    }

    /// Creates a request envelope with the given request id.
    #[must_use]
    pub fn request(t: impl Into<String>, id: u64, sid: Option<String>, body: Value) -> Self {
        Self {
            t: t.into(),
            id: Some(id),
            sid,
            body,
        }
    }

    /// Creates a successful reply envelope for request `id`.
    #[must_use]
    pub fn reply_ok(id: u64, result: Value) -> Self {
        // Built from owned pairs so `result` moves into the body without a copy.
        let fields = [
            ("ok".to_owned(), Value::Bool(true)),
            ("result".to_owned(), result),
        ];
        Self {
            t: "reply".to_owned(),
            id: Some(id),
            sid: None,
            body: Value::Object(fields.into_iter().collect()),
        }
    }

    /// Creates an error reply envelope for request `id`.
    #[must_use]
    pub fn reply_err(id: u64, code: &str, message: &str) -> Self {
        Self {
            t: "reply".to_owned(),
            id: Some(id),
            sid: None,
            body: serde_json::json!({
                "ok": false,
                "error": { "code": code, "message": message },
            }),
        }
    }
}

/// Errors from reading or writing a frame.
#[derive(Debug)]
pub enum FrameError {
    /// The stream ended in the middle of a frame.
    Truncated,
    /// The length header was zero.
    ZeroLength,
    /// The declared (or serialised) length exceeds [`MAX_FRAME`].
    Oversize(u32),
    /// The payload was not a single UTF-8 JSON object envelope.
    BadFrame(String),
    /// An underlying I/O error.
    Io(io::Error),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => write!(f, "truncated frame"),
            Self::ZeroLength => write!(f, "zero-length frame"),
            Self::Oversize(len) => {
                write!(f, "frame of {len} bytes exceeds {MAX_FRAME} byte limit")
            }
            Self::BadFrame(detail) => write!(f, "bad frame: {detail}"),
            Self::Io(source) => write!(f, "frame I/O error: {source}"),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(source) => Some(source),
            Self::Truncated | Self::ZeroLength | Self::Oversize(_) | Self::BadFrame(_) => None,
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(source: io::Error) -> Self {
        Self::Io(source)
    }
}

impl FrameError {
    /// The wire [`ErrorCode`](crate::errors::ErrorCode) for this error.
    ///
    /// Frame-level failures are `bad_frame` (the connection is closed);
    /// only a plain I/O error maps to `io`.
    #[must_use]
    pub const fn code(&self) -> crate::errors::ErrorCode {
        match self {
            Self::Io(_) => crate::errors::ErrorCode::Io,
            Self::Truncated | Self::ZeroLength | Self::Oversize(_) | Self::BadFrame(_) => {
                crate::errors::ErrorCode::BadFrame
            }
        }
    }
}

/// Parses one payload into an [`Envelope`], requiring a JSON object.
fn parse_payload(payload: &[u8]) -> Result<Envelope, FrameError> {
    let text = std::str::from_utf8(payload)
        .map_err(|_| FrameError::BadFrame("payload is not valid UTF-8".to_owned()))?;
    let value: Value = serde_json::from_str(text)
        .map_err(|err| FrameError::BadFrame(format!("invalid JSON: {err}")))?;
    if !value.is_object() {
        return Err(FrameError::BadFrame(
            "payload is not a JSON object".to_owned(),
        ));
    }
    serde_json::from_value(value)
        .map_err(|err| FrameError::BadFrame(format!("invalid envelope: {err}")))
}

fn check_length(len: u32) -> Result<usize, FrameError> {
    if len == 0 {
        return Err(FrameError::ZeroLength);
    }
    if len as usize > MAX_FRAME {
        return Err(FrameError::Oversize(len));
    }
    Ok(len as usize)
}

fn serialise(env: &Envelope) -> Result<Vec<u8>, FrameError> {
    let mut payload =
        serde_json::to_vec(env).map_err(|err| FrameError::BadFrame(err.to_string()))?;
    if payload.len() > MAX_FRAME {
        return Err(FrameError::Oversize(
            u32::try_from(payload.len()).unwrap_or(u32::MAX),
        ));
    }
    let mut framed = Vec::with_capacity(4 + payload.len());
    framed.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    framed.append(&mut payload);
    Ok(framed)
}

/// Reads one frame asynchronously.
///
/// Returns `Ok(None)` on a clean EOF at a frame boundary. EOF in the
/// middle of a frame (header or payload) is [`FrameError::Truncated`].
/// A zero or oversize length, invalid UTF-8, invalid JSON, or a
/// non-object payload is a protocol error; the caller must close the
/// connection rather than try to resynchronise.
/// # Errors
///
/// Returns [`FrameError::Truncated`] on EOF inside a frame,
/// [`FrameError::ZeroLength`] or [`FrameError::Oversize`] for a bad length
/// header, [`FrameError::BadFrame`] for invalid UTF-8, JSON, or a non-object
/// payload, and [`FrameError::Io`] when the reader fails.
pub async fn read_frame<R>(reader: &mut R) -> Result<Option<Envelope>, FrameError>
where
    R: AsyncRead + Unpin,
{
    let mut first = [0u8; 1];
    let read = reader.read(&mut first).await?;
    if read == 0 {
        return Ok(None);
    }
    let mut header = [first[0], 0, 0, 0];
    reader.read_exact(&mut header[1..]).await.map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            FrameError::Truncated
        } else {
            FrameError::Io(err)
        }
    })?;
    let len = u32::from_be_bytes(header);
    let len = check_length(len)?;
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await.map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            FrameError::Truncated
        } else {
            FrameError::Io(err)
        }
    })?;
    parse_payload(&payload).map(Some)
}

/// Writes one frame asynchronously as a single unit (header and
/// payload in one `write_all`), then flushes. An oversize envelope
/// is refused before anything is written.
/// # Errors
///
/// Returns [`FrameError::Oversize`] when the serialised envelope exceeds
/// [`MAX_FRAME`], and [`FrameError::Io`] when the writer fails.
pub async fn write_frame<W>(writer: &mut W, env: &Envelope) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin,
{
    let framed = serialise(env)?;
    writer.write_all(&framed).await?;
    writer.flush().await?;
    Ok(())
}

/// Blocking equivalent of [`read_frame`], for tests and `fakecore`.
/// # Errors
///
/// Returns the same errors as [`read_frame`].
pub fn read_frame_blocking<R>(reader: &mut R) -> Result<Option<Envelope>, FrameError>
where
    R: Read,
{
    let mut first = [0u8; 1];
    let read = reader.read(&mut first)?;
    if read == 0 {
        return Ok(None);
    }
    let mut header = [first[0], 0, 0, 0];
    reader.read_exact(&mut header[1..]).map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            FrameError::Truncated
        } else {
            FrameError::Io(err)
        }
    })?;
    let len = check_length(u32::from_be_bytes(header))?;
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            FrameError::Truncated
        } else {
            FrameError::Io(err)
        }
    })?;
    parse_payload(&payload).map(Some)
}

/// Blocking equivalent of [`write_frame`], for tests and `fakecore`.
/// # Errors
///
/// Returns the same errors as [`write_frame`].
pub fn write_frame_blocking<W>(writer: &mut W, env: &Envelope) -> Result<(), FrameError>
where
    W: Write,
{
    let framed = serialise(env)?;
    writer.write_all(&framed)?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prop_assert_eq;
    use std::io::Cursor;

    fn sample() -> Envelope {
        Envelope::request(
            "session.input",
            17,
            Some("01JF3KEXAMPLE00000000000".to_owned()),
            serde_json::json!({ "text": "héllo — ünïcode ✓" }),
        )
    }

    fn framed_bytes(payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn blocking_round_trip() {
        let mut buf: Vec<u8> = Vec::new();
        write_frame_blocking(&mut buf, &sample()).expect("write");
        // Length counts UTF-8 bytes, not characters.
        let declared = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
        assert_eq!(declared as usize, buf.len() - 4);
        let mut cursor = Cursor::new(buf);
        let got = read_frame_blocking(&mut cursor)
            .expect("read")
            .expect("one frame");
        assert_eq!(got, sample());
        assert_eq!(read_frame_blocking(&mut cursor).expect("clean EOF"), None);
    }

    #[tokio::test]
    async fn async_round_trip_over_duplex() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        write_frame(&mut client, &sample()).await.expect("write");
        let got = read_frame(&mut server)
            .await
            .expect("read")
            .expect("one frame");
        assert_eq!(got, sample());
    }

    #[test]
    fn zero_length_is_an_error() {
        let mut cursor = Cursor::new(vec![0, 0, 0, 0]);
        match read_frame_blocking(&mut cursor) {
            Err(FrameError::ZeroLength) => {}
            other => panic!("expected ZeroLength, got {other:?}"),
        }
    }

    #[test]
    fn oversize_writer_refuses_before_writing_anything() {
        let big = Envelope::notify(
            "blob.put",
            None,
            serde_json::json!({ "content": "x".repeat(MAX_FRAME) }),
        );
        let mut buf: Vec<u8> = Vec::new();
        match write_frame_blocking(&mut buf, &big) {
            Err(FrameError::Oversize(_)) => {}
            other => panic!("expected Oversize, got {other:?}"),
        }
        assert!(buf.is_empty(), "nothing may be written on refusal");
    }

    #[test]
    fn oversize_header_is_an_error() {
        let len = (MAX_FRAME as u32) + 1;
        let mut cursor = Cursor::new(len.to_be_bytes().to_vec());
        match read_frame_blocking(&mut cursor) {
            Err(FrameError::Oversize(got)) => assert_eq!(got, len),
            other => panic!("expected Oversize, got {other:?}"),
        }
    }

    #[test]
    fn truncated_header_is_an_error() {
        let mut cursor = Cursor::new(vec![0, 0]);
        match read_frame_blocking(&mut cursor) {
            Err(FrameError::Truncated) => {}
            other => panic!("expected Truncated, got {other:?}"),
        }
    }

    #[test]
    fn truncated_payload_is_an_error() {
        let mut bytes = framed_bytes(b"{\"t\":\"x\",\"body\":{}}");
        bytes.truncate(bytes.len() - 3);
        let mut cursor = Cursor::new(bytes);
        match read_frame_blocking(&mut cursor) {
            Err(FrameError::Truncated) => {}
            other => panic!("expected Truncated, got {other:?}"),
        }
    }

    #[test]
    fn non_object_json_is_a_bad_frame() {
        let mut cursor = Cursor::new(framed_bytes(b"[1,2]"));
        match read_frame_blocking(&mut cursor) {
            Err(FrameError::BadFrame(_)) => {}
            other => panic!("expected BadFrame, got {other:?}"),
        }
    }

    #[test]
    fn invalid_utf8_is_a_bad_frame() {
        let mut cursor = Cursor::new(framed_bytes(&[0xff, 0xfe, 0xfd]));
        match read_frame_blocking(&mut cursor) {
            Err(FrameError::BadFrame(_)) => {}
            other => panic!("expected BadFrame, got {other:?}"),
        }
    }

    #[test]
    fn missing_body_defaults_to_empty_object() {
        let mut cursor = Cursor::new(framed_bytes(b"{\"t\":\"session.detach\"}"));
        let got = read_frame_blocking(&mut cursor)
            .expect("read")
            .expect("one frame");
        assert_eq!(got.t, "session.detach");
        assert_eq!(got.body, serde_json::json!({}));
        assert_eq!(got.id, None);
    }

    #[test]
    fn multibyte_length_is_a_byte_count() {
        // "é" is two UTF-8 bytes; the header must say so.
        let env = Envelope::notify("notice", None, serde_json::json!({ "text": "é" }));
        let mut buf: Vec<u8> = Vec::new();
        write_frame_blocking(&mut buf, &env).expect("write");
        let declared = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let text = std::str::from_utf8(&buf[4..]).expect("utf8");
        assert_eq!(declared, buf.len() - 4);
        assert_eq!(declared, text.len());
        assert!(declared > text.chars().count());
    }

    // Task T-15 property tests (bounded case counts for CI).

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(256))]

        #[test]
        fn arbitrary_envelopes_round_trip(
            t in "[a-z][a-z0-9_.]{0,24}",
            id in proptest::option::of(0u64..1_000_000),
            sid in proptest::option::of("[A-Za-z0-9]{1,16}"),
            text in "[^\\x00-\\x1f]{0,64}",
            number in -1_000_000i64..1_000_000,
        ) {
            let env = Envelope {
                t,
                id,
                sid,
                body: serde_json::json!({ "text": text, "n": number }),
            };
            let mut buf: Vec<u8> = Vec::new();
            write_frame_blocking(&mut buf, &env).expect("write");
            let mut cursor = Cursor::new(buf);
            let got = read_frame_blocking(&mut cursor)
                .expect("read")
                .expect("one frame");
            prop_assert_eq!(got, env);
        }

        #[test]
        fn arbitrary_bytes_never_panic_read_frame(bytes in proptest::collection::vec(0u8..=255, 0..512)) {
            let mut cursor = Cursor::new(bytes);
            // Either a frame, an error, or a clean EOF: never a panic.
            drop(read_frame_blocking(&mut cursor));
        }
    }
}
