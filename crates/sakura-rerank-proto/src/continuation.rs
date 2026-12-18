//! Research.5 uses the bounded v1 context field. Empty wire context selects
//! the context-free #29 model. Treat the IDs as sensitive data because
//! they are a deterministic encoding, not anonymization.
use std::io;

pub const MODEL_ID: &str = "Sakura-Rerank-Continuation-research.5";
pub const MODEL_FILE: &str = "continuation.onnx";
pub const MODEL_SHA256: &str = "c16f4305d7db7e059545c9972e891ba68e3e897da1169ec49445fc0a3cf9f62e";
pub const MODEL_BYTES: usize = 5_449_502;
pub const CUTOFF: f64 = 2.5841786861419678;
#[cfg(feature = "continuation-preview")]
pub const DIRECTORY: &str = "sakura-continuation-research.5";
const MAGIC: &[u8; 4] = b"SC05";
const LIMIT: usize = 64;
const VOCAB: u16 = 13_312;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Left {
    ids: [u16; LIMIT],
    len: u8,
}

impl std::fmt::Debug for Left {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Left(<redacted>)")
    }
}

impl Left {
    pub const EMPTY: Self = Self {
        ids: [0; LIMIT],
        len: 0,
    };

    /// A new commit replaces the entire previous context. Bound work even on a
    /// long commit and never take IDs from before an embedded sentence break.
    pub fn from_commit(surface: &str) -> Self {
        let mut result = Self::EMPTY;
        for (slot, ch) in result.ids.iter_mut().zip(surface.chars().rev()) {
            if matches!(ch, '。' | '！' | '？' | '!' | '?' | '\r' | '\n') {
                break;
            }
            *slot = (1 + u64::from(ch as u32) * 2_654_435_761 % u64::from(VOCAB - 1)) as u16;
            result.len += 1;
        }
        result.ids[..usize::from(result.len)].reverse();
        result
    }

    /// No allocation on the key path when comparing against a ready result.
    pub fn encoded_bytes(&self) -> impl Iterator<Item = u8> + '_ {
        MAGIC
            .iter()
            .copied()
            .take(if self.len == 0 { 0 } else { MAGIC.len() })
            .chain(
                self.ids[..usize::from(self.len)]
                    .iter()
                    .flat_map(|id| id.to_le_bytes()),
            )
    }

    pub fn encode(&self) -> Vec<u8> {
        self.encoded_bytes().collect()
    }
}

pub fn decode(bytes: &[u8]) -> io::Result<Vec<i64>> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid continuation context field",
        )
    };
    let data = bytes.strip_prefix(MAGIC).ok_or_else(invalid)?;
    if data.is_empty() || data.len() > 2 * LIMIT || !data.len().is_multiple_of(2) {
        return Err(invalid());
    }
    data.chunks_exact(2)
        .map(|pair| {
            let id = u16::from_le_bytes([pair[0], pair[1]]);
            if (1..VOCAB).contains(&id) {
                Ok(i64::from(id))
            } else {
                Err(invalid())
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_empty_and_unicode_tail_are_bounded() {
        assert!(Left::EMPTY.encode().is_empty());
        let text = "朝𠮷".repeat(32);
        let left = Left::from_commit(&format!("先頭{text}"));
        assert_eq!(left, Left::from_commit(&text));
        let ids = decode(&left.encode()).unwrap();
        assert_eq!(ids.len(), 64);
        assert_eq!(ids[0], 1 + ('朝' as i64 * 2_654_435_761) % 13_311);
        assert_eq!(ids[1], 1 + ('𠮷' as i64 * 2_654_435_761) % 13_311);
        assert_eq!(format!("{left:?}"), "Left(<redacted>)");
    }

    #[test]
    fn embedded_boundaries_prevent_carrying_an_earlier_sentence() {
        assert_eq!(
            Left::from_commit("晴れ。今日も"),
            Left::from_commit("今日も")
        );
        assert_eq!(Left::from_commit("晴れ！"), Left::EMPTY);
        assert!(decode(b"SC05").is_err());
    }

    #[test]
    fn reject_ordinary_foreign_or_malformed_fields() {
        for data in [&b""[..], b"SC04", b"SC05\x01", b"SC05\0\0", b"SC05\0\x34"] {
            assert!(decode(data).is_err());
        }
        let mut long = Left::from_commit(&"あ".repeat(64)).encode();
        long.extend_from_slice(&[1, 0]);
        assert!(decode(&long).is_err());
    }
}
