//! Format 3's bytes: the one place that encodes and decodes them.
//!
//! Every payload is CBOR, name-tagged by serde. A reader here never guesses:
//! bytes that don't decode, or that carry what this copy of the format
//! doesn't know, are an error and not an empty value.

use std::fmt;

use serde::de::DeserializeOwned;
use serde::Serialize;

use super::types::{ConfigUnit, FrozenDocs, History, ProducedBy, SchemaUnit, UnknownRecord};

/// Bytes that are not a value of the format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecError {
    what: &'static str,
    reason: String,
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not a format 3 {}: {}", self.what, self.reason)
    }
}

impl std::error::Error for CodecError {}

/// How many arrays and maps a value may nest in one another: ciborium's
/// default recursion limit. A value nested deeper than this can be written and
/// not read back, so [`encode`] refuses it. This adds a refusal and changes no
/// bytes: every value that decodes is under it. What a configuration value may
/// nest is far below it (`MAX_VALUE_DEPTH` in core's `config_value`: 64
/// levels, at most 201 here).
pub const MAX_DECODE_DEPTH: usize = 256;

/// How deep [`decode`] recurses: one level past [`MAX_DECODE_DEPTH`].
/// ciborium spends a level on each array and map and on each enum it reads.
/// An enum written as a map costs that map's level, but a unit variant,
/// written as a string, costs one more than the arrays and maps around it,
/// once, at the bottom (core#327). Without that level, a value [`encode`]
/// writes at the limit doesn't read back.
const RECURSION_LIMIT: usize = MAX_DECODE_DEPTH + 1;

/// `value` as CBOR, or why it can't be read back: nested deeper than
/// [`MAX_DECODE_DEPTH`].
pub fn encode<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, CodecError> {
    let mut bytes = Vec::new();
    ciborium::into_writer(value, &mut bytes).map_err(|e| CodecError {
        what: "value",
        reason: e.to_string(),
    })?;
    check_depth(&bytes)?;
    Ok(bytes)
}

/// The most arrays and maps nested in one another in `cbor`, as the decoder
/// counts them, found without recursing. Strings, numbers and tags add none.
/// Bytes that end inside an item are counted as far as they go.
pub fn depth(cbor: &[u8]) -> usize {
    // For each array or map being read: the items left in it, `None` while
    // it has no length.
    let mut open: Vec<Option<u64>> = Vec::new();
    let mut deepest = 0;
    let mut at = 0;
    // After an item is whole, it is one of its parent's.
    fn done(open: &mut Vec<Option<u64>>) {
        while let Some(Some(left)) = open.last_mut() {
            *left -= 1;
            if *left > 0 {
                return;
            }
            open.pop();
        }
    }
    while at < cbor.len() {
        let head = cbor[at];
        at += 1;
        if head == 0xff {
            open.pop();
            done(&mut open);
            continue;
        }
        let (major, info) = (head >> 5, head & 0x1f);
        let width = match info {
            24 => 1,
            25 => 2,
            26 => 4,
            27 => 8,
            _ => 0,
        };
        let Some(bytes) = cbor.get(at..at + width) else { break };
        at += width;
        let argument = match info {
            0..=23 => Some(u64::from(info)),
            24..=27 => Some(bytes.iter().fold(0, |n, b| n << 8 | u64::from(*b))),
            _ => None,
        };
        match (major, argument) {
            (4 | 5, argument) => {
                deepest = deepest.max(open.len() + 1);
                let items = argument.map(|n| if major == 5 { n.saturating_mul(2) } else { n });
                match items {
                    Some(0) => done(&mut open),
                    items => open.push(items),
                }
            }
            // A string's length is in bytes, which are not heads.
            (2 | 3, Some(length)) => {
                at = at.saturating_add(usize::try_from(length).unwrap_or(usize::MAX));
                done(&mut open);
            }
            // A string of chunks ends in a break, like a container.
            (2 | 3, None) => open.push(None),
            // A tag is followed by the item it tags: not an item of its own.
            (6, _) => {}
            _ => done(&mut open),
        }
    }
    deepest
}

/// `Ok` unless `cbor` is nested deeper than the decoder reads.
pub fn check_depth(cbor: &[u8]) -> Result<(), CodecError> {
    match depth(cbor) {
        depth if depth > MAX_DECODE_DEPTH => Err(CodecError {
            what: "value",
            reason: format!(
                "it is nested {depth} arrays and maps deep, and a decoder reads {MAX_DECODE_DEPTH} \
                 at most, so it could be written and never read back"
            ),
        }),
        _ => Ok(()),
    }
}

/// A `T` from CBOR, naming `what` it was meant to be when it isn't one.
pub fn decode<T: DeserializeOwned>(what: &'static str, bytes: &[u8]) -> Result<T, CodecError> {
    ciborium::de::from_reader_with_recursion_limit(bytes, RECURSION_LIMIT).map_err(|e| CodecError {
        what,
        reason: e.to_string(),
    })
}

/// A schema unit's blob content.
pub fn decode_unit(bytes: &[u8]) -> Result<SchemaUnit, CodecError> {
    decode("schema unit", bytes)
}

/// A `config` blob's content: a version's, or a vendored dependency's.
pub fn decode_config(bytes: &[u8]) -> Result<Vec<ConfigUnit>, CodecError> {
    decode("config", bytes)
}

/// A `docs` blob's content.
pub fn decode_docs(bytes: &[u8]) -> Result<FrozenDocs, CodecError> {
    decode("docs", bytes)
}

/// A `facts` blob's content.
pub fn decode_history(bytes: &[u8]) -> Result<History, CodecError> {
    decode("facts", bytes)
}

/// An `unknown` blob's content. Fails on a record with a field this copy of
/// the format doesn't have: such a version is refused, not read short.
pub fn decode_unknown(bytes: &[u8]) -> Result<Vec<UnknownRecord>, CodecError> {
    decode("unknown list", bytes)
}

/// A `produced_by` blob's content, with the same refusal.
pub fn decode_produced_by(bytes: &[u8]) -> Result<ProducedBy, CodecError> {
    decode("produced_by record", bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `depth` nested one-element arrays, around a number.
    fn nested(depth: usize) -> Vec<u8> {
        let mut bytes = vec![0x81; depth];
        bytes.push(0x01);
        bytes
    }

    #[test]
    fn depth_counts_arrays_and_maps_and_nothing_else() {
        assert_eq!(depth(&[]), 0);
        assert_eq!(depth(&[0x01]), 0);
        assert_eq!(depth(b"\x63abc"), 0, "a string's bytes are not heads");
        assert_eq!(depth(&[0x80]), 1, "an empty array is a level");
        assert_eq!(depth(&nested(5)), 5);
        // {"a": [1, {"b": 2}]}: a map, an array and a map in it.
        assert_eq!(depth(&[0xa1, 0x61, b'a', 0x82, 0x01, 0xa1, 0x61, b'b', 0x02]), 3);
        // The same, with no lengths: breaks close the containers.
        assert_eq!(depth(&[0xbf, 0x61, b'a', 0x9f, 0x01, 0xbf, 0x61, b'b', 0x02, 0xff, 0xff, 0xff]), 3);
        // Two arrays side by side are one level, not two.
        assert_eq!(depth(&[0x82, 0x81, 0x01, 0x81, 0x01]), 2);
        // A tag adds none.
        assert_eq!(depth(&[0xc1, 0x81, 0x01]), 1);
        // A truncated item counts as far as it goes.
        assert_eq!(depth(&[0x81, 0x81, 0x81]), 3);
    }

    #[test]
    fn encode_refuses_past_the_limit_and_the_decoder_stays_bounded() {
        assert!(check_depth(&nested(MAX_DECODE_DEPTH)).is_ok());
        assert!(check_depth(&nested(MAX_DECODE_DEPTH + 1)).is_err());
        // The decoder reads the one level a unit variant adds, and no more.
        let read = |bytes: &[u8]| decode::<ciborium::value::Value>("value", bytes);
        assert!(read(&nested(RECURSION_LIMIT)).is_ok());
        assert!(read(&nested(RECURSION_LIMIT + 1)).is_err());
    }

    /// Each `Node` is two levels by both counts (the variant's map, the
    /// array in it); a `Leaf`, written as a string, is none to [`depth`] and
    /// one to the decoder.
    #[derive(Debug, PartialEq, Serialize, serde::Deserialize)]
    enum Tree {
        Leaf,
        Node(Vec<Tree>),
    }

    fn tree(nodes: usize) -> Tree {
        (0..nodes).fold(Tree::Leaf, |inside, _| Tree::Node(vec![inside]))
    }

    #[test]
    fn what_encode_writes_at_the_limit_reads_back() {
        // A unit variant at the bottom of a value exactly at the limit: what
        // the store_migrate fuzz target found (core#327).
        let value = tree(MAX_DECODE_DEPTH / 2);
        let bytes = encode(&value).expect("at the limit");
        assert_eq!(depth(&bytes), MAX_DECODE_DEPTH);
        assert_eq!(decode::<Tree>("value", &bytes).unwrap(), value);
        // ciborium's own limit is a level short for it.
        assert!(ciborium::de::from_reader::<Tree, _>(&bytes[..]).is_err());
        // One node more is past the limit, and refused.
        assert!(encode(&tree(MAX_DECODE_DEPTH / 2 + 1)).is_err());
    }

    fn record() -> UnknownRecord {
        UnknownRecord {
            path: "/schemas/0/1/ty".into(),
            step: "3-4".into(),
            reason: "format 3 froze `f32` as `float`".into(),
            original: Some(b"float".to_vec()),
        }
    }

    #[test]
    fn an_unknown_list_round_trips() {
        let list = vec![
            record(),
            UnknownRecord {
                original: None,
                ..record()
            },
        ];
        assert_eq!(decode_unknown(&encode(&list).unwrap()).unwrap(), list);
        assert_eq!(
            decode_unknown(&encode(&Vec::<UnknownRecord>::new()).unwrap()).unwrap(),
            vec![]
        );
    }

    #[test]
    fn an_unknown_record_with_a_field_this_copy_lacks_is_refused() {
        #[derive(Serialize)]
        struct Newer {
            path: String,
            step: String,
            reason: String,
            confidence: u8,
        }
        let bytes = encode(&vec![Newer {
            path: "/x".into(),
            step: "3-4".into(),
            reason: "r".into(),
            confidence: 1,
        }])
        .unwrap();
        assert!(decode_unknown(&bytes).is_err());
    }

    #[test]
    fn bytes_that_are_not_an_unknown_list_are_an_error_not_an_empty_one() {
        for bytes in [&b""[..], &b"\xff"[..], &b"\x01"[..], &b"\xa0"[..]] {
            assert!(decode_unknown(bytes).is_err(), "{bytes:?}");
        }
    }

    #[test]
    fn produced_by_round_trips_and_refuses_what_it_does_not_know() {
        let record = ProducedBy {
            core: "0.1.0".into(),
            spec: "0.11".into(),
        };
        assert_eq!(
            decode_produced_by(&encode(&record).unwrap()).unwrap(),
            record
        );

        #[derive(Serialize)]
        struct Newer {
            core: String,
            spec: String,
            toolchain: String,
        }
        let newer = Newer {
            core: "0.2.0".into(),
            spec: "0.12".into(),
            toolchain: "1.99".into(),
        };
        let error = decode_produced_by(&encode(&newer).unwrap()).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("not a format 3 produced_by record"),
            "{error}"
        );
        assert!(decode_produced_by(b"").is_err());
    }
}
