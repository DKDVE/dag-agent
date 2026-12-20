//! The in-memory index of a cache file: for each key, where its latest line
//! sits in the file (item 08, Decision 08.2).

// Used by `ResponseCache` from the next step on.
#![allow(dead_code)]

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::{CacheEntry, LineError};

/// Size of the read buffer of [`load`]; only one line is held besides it.
const READ_BUFFER: usize = 8 * 1024;

/// For each key, the position of its latest line in the cache file.
pub(super) type Index = HashMap<IndexKey, Pos>;

/// Where one line sits in the cache file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Pos {
    /// Byte offset of the line's first byte.
    pub(super) offset: u64,
    /// Length of the line in bytes, without its newline.
    pub(super) len: u64,
}

/// A cache key as 32 bytes, which is half the size of its hex text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct IndexKey([u8; 32]);

impl IndexKey {
    /// Returns the index key of `key`.
    ///
    /// A key of 64 lowercase hex characters, as [`super::ResponseCache::key`]
    /// returns, is decoded to its bytes; any other key is hashed with SHA-256.
    /// Two keys that map to one index key are told apart by the key check of a
    /// hit, which then reports an error rather than the other key's response.
    pub(super) fn of(key: &str) -> Self {
        decode_hex(key).unwrap_or_else(|| Self(Sha256::digest(key.as_bytes()).into()))
    }
}

/// Decodes 64 lowercase hex characters to 32 bytes.
fn decode_hex(key: &str) -> Option<IndexKey> {
    fn digit(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        }
    }
    let bytes = key.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *slot = (digit(pair[0])? << 4) | digit(pair[1])?;
    }
    Some(IndexKey(out))
}

/// Records `pos` for `key` unless the index already holds a later line for it.
///
/// The line with the larger offset wins, so "last line wins" holds whatever
/// the order in which the load and `put`s reach the index.
pub(super) fn insert_latest(index: &mut Index, key: IndexKey, pos: Pos) {
    index
        .entry(key)
        .and_modify(|held| {
            if pos.offset > held.offset {
                *held = pos;
            }
        })
        .or_insert(pos);
}

/// Why [`load`] did not build an index.
#[derive(Debug)]
pub(super) enum LoadError {
    /// The file could not be opened or read.
    Io(std::io::Error),
    /// The file has a line written by a newer dag-agent.
    Newer {
        /// Number of the first such line, counted from 1.
        line: usize,
        /// Its format version.
        found: u32,
    },
}

/// Reads the cache file at `path` once, a line at a time, and returns the
/// position of the latest valid line of each key.
///
/// The rules are those of [`CacheEntry::from_json_line`]: malformed lines are
/// skipped, and the first line with a newer format version stops the load.
pub(super) fn load(path: &Path) -> Result<Index, LoadError> {
    let file = File::open(path).map_err(LoadError::Io)?;
    let mut reader = BufReader::with_capacity(READ_BUFFER, file);
    let mut index = Index::new();
    let mut buffer = Vec::new();
    let mut offset = 0u64;
    let mut number = 0usize;
    loop {
        buffer.clear();
        let read = reader
            .read_until(b'\n', &mut buffer)
            .map_err(LoadError::Io)?;
        if read == 0 {
            return Ok(index);
        }
        number += 1;
        let line = buffer.strip_suffix(b"\n").unwrap_or(&buffer);
        match CacheEntry::from_json_line(line) {
            Ok(entry) => insert_latest(
                &mut index,
                IndexKey::of(&entry.key),
                Pos {
                    offset,
                    len: line.len() as u64,
                },
            ),
            Err(LineError::Malformed(_)) => {}
            Err(LineError::Newer { found }) => {
                return Err(LoadError::Newer {
                    line: number,
                    found,
                })
            }
        }
        offset += read as u64;
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn v1_line(key: &str, response: &str) -> String {
        serde_json::json!({
            "version": 1, "key": key, "node_id": "n", "response": response, "ts": "t",
        })
        .to_string()
    }

    #[test]
    fn index_key_decodes_hex_and_hashes_others() {
        let hex = "0123456789abcdef".repeat(4);
        let IndexKey(bytes) = IndexKey::of(&hex);
        assert_eq!(bytes[..8], [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);

        let upper = hex.to_uppercase();
        let short = &hex[..63];
        for other in ["key", upper.as_str(), short] {
            let IndexKey(hashed) = IndexKey::of(other);
            let digest: [u8; 32] = Sha256::digest(other.as_bytes()).into();
            assert_eq!(hashed, digest, "{other}");
        }
        let keys = [hex.as_str(), upper.as_str(), short, "key", "other"];
        for (i, a) in keys.iter().enumerate() {
            for b in &keys[i + 1..] {
                assert_ne!(IndexKey::of(a), IndexKey::of(b), "{a} and {b}");
            }
        }
    }

    #[test]
    fn insert_latest_keeps_larger_offset() {
        let mut index = Index::new();
        let key = IndexKey::of("k");
        insert_latest(&mut index, key, Pos { offset: 10, len: 1 });
        insert_latest(&mut index, key, Pos { offset: 5, len: 2 });
        assert_eq!(index[&key], Pos { offset: 10, len: 1 });
        insert_latest(&mut index, key, Pos { offset: 20, len: 3 });
        assert_eq!(index[&key], Pos { offset: 20, len: 3 });
    }

    #[test]
    fn load_reports_first_newer_line() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("c.jsonl");
        let newer = r#"{"version":2,"key":"x"}"#;
        let text = [v1_line("a", "A").as_str(), newer, "junk", newer].join("\n");
        std::fs::write(&path, text)?;
        let result = load(&path);
        assert!(
            matches!(result, Err(LoadError::Newer { line: 2, found: 2 })),
            "{result:?}"
        );
        let missing = load(&dir.path().join("missing"));
        assert!(matches!(missing, Err(LoadError::Io(_))), "{missing:?}");
        Ok(())
    }

    /// One line of a generated file: a valid line with key `k{n}` and the
    /// given response, or a malformed line.
    #[derive(Debug, Clone)]
    enum Gen {
        Valid(u8, String),
        Malformed(String),
    }

    fn gen_line() -> impl Strategy<Value = Gen> {
        prop_oneof![
            (0u8..5, "[a-z ]{0,12}").prop_map(|(k, r)| Gen::Valid(k, r)),
            "[{a-z\" ]{0,12}".prop_map(Gen::Malformed),
        ]
    }

    proptest! {
        #[test]
        fn load_matches_linear_scan(lines in proptest::collection::vec(gen_line(), 0..50),
                                    trailing_newline in any::<bool>()) {
            let dir = tempfile::tempdir().map_err(|e| TestCaseError::fail(e.to_string()))?;
            let path = dir.path().join("c.jsonl");
            let text: Vec<String> = lines
                .iter()
                .map(|line| match line {
                    Gen::Valid(k, r) => v1_line(&format!("k{k}"), r),
                    Gen::Malformed(text) => text.clone(),
                })
                .collect();
            let mut contents = text.join("\n");
            if trailing_newline {
                contents.push('\n');
            }
            std::fs::write(&path, &contents).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let bytes = contents.as_bytes();

            let index = load(&path).map_err(|e| TestCaseError::fail(format!("{e:?}")))?;
            for k in 0u8..5 {
                let key = format!("k{k}");
                // Today's `get` rule: the last valid line with the key wins.
                let expected = text
                    .iter()
                    .rev()
                    .find_map(|line| CacheEntry::from_json_line(line.as_bytes()).ok().filter(|e| e.key == key))
                    .map(|e| e.response);
                let found = index.get(&IndexKey::of(&key)).map(|pos| {
                    let start = pos.offset as usize;
                    let line = &bytes[start..start + pos.len as usize];
                    CacheEntry::from_json_line(line).map(|e| e.response).ok()
                });
                prop_assert_eq!(found.flatten(), expected);
            }
        }
    }
}
