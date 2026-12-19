//! `--diff`: compares the responses recorded in two cache files.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use anyhow::Context;
use serde::Deserialize;
use similar::TextDiff;

/// The fields of a cache file line that `--diff` compares.
#[derive(Debug, Deserialize)]
pub(crate) struct Response {
    key: String,
    node_id: String,
    response: String,
}

/// Reads the responses in a cache file, in order of each key's first line.
///
/// If a key occurs more than once, the last line wins, as in `ResponseCache`.
/// Unlike there, a malformed line is an error: skipping it could make files
/// that differ look identical.
pub(crate) fn read_responses(path: &Path) -> anyhow::Result<Vec<Response>> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("could not read cache file `{}`", path.display()))?;
    let mut responses: Vec<Response> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let response: Response = serde_json::from_str(line)
            .with_context(|| format!("invalid cache entry at {}:{}", path.display(), i + 1))?;
        if let Some(&position) = positions.get(&response.key) {
            responses[position] = response;
        } else {
            positions.insert(response.key.clone(), responses.len());
            responses.push(response);
        }
    }
    Ok(responses)
}

/// Writes the differences between two runs and returns whether there are any.
///
/// Changed and removed entries come first, in the order of `old`, followed by
/// added entries in the order of `new`.
pub(crate) fn write_diff(
    writer: &mut impl Write,
    old: &[Response],
    new: &[Response],
) -> io::Result<bool> {
    let old_keys: HashSet<&str> = old.iter().map(|entry| entry.key.as_str()).collect();
    let new_by_key: HashMap<&str, &Response> = new
        .iter()
        .map(|entry| (entry.key.as_str(), entry))
        .collect();
    let mut differs = false;

    for before in old {
        let Some(after) = new_by_key.get(before.key.as_str()) else {
            writeln!(writer, "  removed: {}", before.node_id)?;
            differs = true;
            continue;
        };
        if before.response != after.response {
            let diff = TextDiff::from_lines(&before.response, &after.response);
            let old_header = format!("{} (run 1)", before.node_id);
            let new_header = format!("{} (run 2)", after.node_id);
            write!(
                writer,
                "{}",
                diff.unified_diff().header(&old_header, &new_header)
            )?;
            differs = true;
        }
    }
    for entry in new {
        if !old_keys.contains(entry.key.as_str()) {
            writeln!(writer, "+ added: {}", entry.node_id)?;
            differs = true;
        }
    }
    Ok(differs)
}
