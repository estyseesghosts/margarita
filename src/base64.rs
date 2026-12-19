//! Minimal standard base64 (RFC 4648) for data URIs and OSC 52.
//!
//! Only the padded standard alphabet is supported. Anything else is
//! refused, never repaired: a data URI this decoder cannot read is an
//! attachment Margarita reports as unreadable instead of guessing.

const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes bytes with padding.
pub(crate) fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let value = chunk.iter().enumerate().fold(0u32, |acc, (index, byte)| {
            acc | u32::from(*byte) << (16 - 8 * index)
        });
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(char::from(TABLE[(value >> (18 - 6 * index)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Decodes padded standard base64, or returns `None` for anything else.
pub(crate) fn decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let mut value = 0u32;
        let mut padding = 0;
        for (index, byte) in chunk.iter().enumerate() {
            let digit = match byte {
                b'=' if index >= 2 => {
                    padding += 1;
                    0
                }
                b'=' => return None,
                other => u32::try_from(TABLE.iter().position(|entry| entry == other)?).ok()?,
            };
            value |= digit << (18 - 6 * index);
        }
        if padding > 2 {
            return None;
        }
        for index in 0..3 - padding {
            out.push(u8::try_from((value >> (16 - 8 * index)) & 0xff).ok()?);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::decode;
    use super::encode;

    #[test]
    fn encode_matches_the_standard_alphabet() {
        assert_eq!(encode(b""), "");
        assert_eq!(encode(b"f"), "Zg==");
        assert_eq!(encode(b"fo"), "Zm8=");
        assert_eq!(encode(b"foo"), "Zm9v");
        assert_eq!(encode("ünï".as_bytes()), "w7xuw68=");
    }

    #[test]
    fn decode_round_trips_and_refuses_malformed_input() {
        for sample in [&b""[..], b"f", b"fo", b"foo", "ünï".as_bytes()] {
            assert_eq!(decode(&encode(sample)).as_deref(), Some(sample));
        }
        assert_eq!(decode("Zg==").as_deref(), Some(&b"f"[..]));
        assert_eq!(decode("Zg"), None, "length must be a multiple of four");
        assert_eq!(decode("Z==="), None, "at most two padding bytes");
        assert_eq!(decode("=Zg="), None, "padding only at the end");
        assert_eq!(decode("Zg$="), None, "outside the alphabet");
    }
}
