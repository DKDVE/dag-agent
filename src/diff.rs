//! `--diff`: compares the responses recorded in two cache files, node by node.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use similar::TextDiff;

use dag_agent::replay::{CacheEntry, LineError, ReplayError, FORMAT_VERSION};

/// The entries of one cache file that `--diff` compares.
#[derive(Debug)]
pub(crate) struct Run {
    /// One entry per node ID, in order of each node ID's first line. The last
    /// line of a node ID wins, whatever its format version.
    entries: Vec<CacheEntry>,
    /// Whether any line of the file has format version 0.
    has_old_format: bool,
}

/// Reads a cache file for `--diff`.
///
/// Unlike `ResponseCache`, a malformed line is an error: skipping it could
/// make files that differ look identical. A line from a newer dag-agent is
/// refused with the same error as a cache lookup.
pub(crate) fn read_run(path: &Path) -> anyhow::Result<Run> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("could not read cache file `{}`", path.display()))?;
    parse_run(&text, path)
}

/// Parses the text of the cache file at `path`.
fn parse_run(text: &str, path: &Path) -> anyhow::Result<Run> {
    let mut entries: Vec<CacheEntry> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    let mut has_old_format = false;
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let entry = match CacheEntry::from_json_line(line.as_bytes()) {
            Ok(entry) => entry,
            Err(LineError::Newer { found }) => {
                return Err(ReplayError::NewerVersion {
                    path: path.to_path_buf(),
                    line: i + 1,
                    found,
                    supported: FORMAT_VERSION,
                }
                .into())
            }
            Err(LineError::Malformed(error)) => {
                return Err(error).with_context(|| {
                    format!("invalid cache entry at {}:{}", path.display(), i + 1)
                })
            }
        };
        has_old_format |= entry.version == 0;
        if let Some(&position) = positions.get(&entry.node_id) {
            entries[position] = entry;
        } else {
            positions.insert(entry.node_id.clone(), entries.len());
            entries.push(entry);
        }
    }
    Ok(Run {
        entries,
        has_old_format,
    })
}

/// Writes one note for each distinct file among `runs` that has version 0
/// lines.
pub(crate) fn write_notes(writer: &mut impl Write, runs: &[(&Path, &Run)]) -> io::Result<()> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for &(path, run) in runs {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if run.has_old_format && seen.insert(canonical) {
            writeln!(
                writer,
                "note: `{}` has entries without a format version; \
                 their nodes are compared by cache key only",
                path.display()
            )?;
        }
    }
    Ok(())
}

/// Writes the differences between two runs and returns whether there are any.
///
/// Changed and removed nodes come first, in the order of `old`, followed by
/// added nodes in the order of `new`.
pub(crate) fn write_diff(writer: &mut impl Write, old: &Run, new: &Run) -> io::Result<bool> {
    let old_ids: HashSet<&str> = old.entries.iter().map(|e| e.node_id.as_str()).collect();
    let new_by_id: HashMap<&str, &CacheEntry> = new
        .entries
        .iter()
        .map(|entry| (entry.node_id.as_str(), entry))
        .collect();
    let mut differs = false;

    for before in &old.entries {
        let Some(after) = new_by_id.get(before.node_id.as_str()) else {
            writeln!(writer, "  removed: {}", before.node_id)?;
            differs = true;
            continue;
        };
        if before.key != after.key {
            writeln!(writer, "~ changed: {}", before.node_id)?;
            differs = true;
        }
        if before.response != after.response {
            write_response_diff(writer, before, after)?;
            differs = true;
        }
    }
    for entry in &new.entries {
        if !old_ids.contains(entry.node_id.as_str()) {
            writeln!(writer, "+ added: {}", entry.node_id)?;
            differs = true;
        }
    }
    Ok(differs)
}

/// Writes a unified diff of two responses of one node.
fn write_response_diff(
    writer: &mut impl Write,
    before: &CacheEntry,
    after: &CacheEntry,
) -> io::Result<()> {
    let diff = TextDiff::from_lines(&before.response, &after.response);
    let old_header = format!("{} (run 1)", before.node_id);
    let new_header = format!("{} (run 2)", after.node_id);
    write!(
        writer,
        "{}",
        diff.unified_diff().header(&old_header, &new_header)
    )
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn read_run_keeps_last_line_per_node(
            lines in proptest::collection::vec((0..4_usize, 0..=1_u32, any::<u16>()), 0..20),
        ) {
            let text: String = lines
                .iter()
                .map(|&(node, version, response)| {
                    let mut line = serde_json::json!({
                        "key": format!("k{response}"),
                        "node_id": format!("n{node}"),
                        "response": response.to_string(),
                        "ts": "t",
                    });
                    if version == 1 {
                        line["version"] = 1.into();
                    }
                    format!("{line}\n")
                })
                .collect();
            let run = parse_run(&text, Path::new("run.jsonl"))
                .map_err(|error| TestCaseError::fail(error.to_string()))?;

            let mut first_seen: Vec<usize> = Vec::new();
            for &(node, _, _) in &lines {
                if !first_seen.contains(&node) {
                    first_seen.push(node);
                }
            }
            let ids: Vec<String> = run.entries.iter().map(|e| e.node_id.clone()).collect();
            let expected_ids: Vec<String> = first_seen.iter().map(|n| format!("n{n}")).collect();
            prop_assert_eq!(ids, expected_ids);
            for entry in &run.entries {
                let last = lines
                    .iter()
                    .rev()
                    .find(|&&(node, _, _)| format!("n{node}") == entry.node_id);
                let Some(&(_, version, response)) = last else {
                    return Err(TestCaseError::fail("entry for an unknown node"));
                };
                prop_assert_eq!(entry.version, version);
                prop_assert_eq!(&entry.response, &response.to_string());
            }
            let any_old = lines.iter().any(|&(_, version, _)| version == 0);
            prop_assert_eq!(run.has_old_format, any_old);
        }
    }
}
