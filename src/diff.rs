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
        if before.key != after.key || before.tools_hash != after.tools_hash {
            match reasons(before, after) {
                None => writeln!(writer, "~ changed: {}", before.node_id)?,
                Some(reasons) if reasons.is_empty() => {
                    writeln!(writer, "~ changed (reason unknown): {}", before.node_id)?;
                }
                Some(reasons) => {
                    writeln!(writer, "~ changed: {}", before.node_id)?;
                    for reason in reasons {
                        writeln!(writer, "    {reason}")?;
                    }
                }
            }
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

/// Returns why a node's key or tools changed, in a fixed order, or `None` if either
/// entry has no recorded components to compare (a version 0 line, or a
/// version 1 line not written by dag-agent). An empty list means every
/// recorded component matches, so the reason is unknown.
fn reasons(before: &CacheEntry, after: &CacheEntry) -> Option<Vec<String>> {
    if before.version == 0 || after.version == 0 {
        return None;
    }
    let (old, new) = (before.components.as_ref()?, after.components.as_ref()?);
    let mut reasons = Vec::new();
    if old.model != new.model {
        reasons.push(format!("model: {} → {}", old.model, new.model));
    }
    if old.max_tokens != new.max_tokens {
        reasons.push(format!(
            "max_tokens: {} → {}",
            old.max_tokens, new.max_tokens
        ));
    }
    if old.preamble_hash != new.preamble_hash {
        reasons.push("preamble changed".to_owned());
    }
    if old.input_hash != new.input_hash {
        reasons.push(input_reason(before, after));
    }
    if old.document_hash != new.document_hash {
        reasons.push("document changed".to_owned());
    }
    // Compared in every build, with or without the `wasm-tools` feature
    // (spec 07, Decision 07.14).
    if before.tools_hash != after.tools_hash {
        reasons.push("tools changed".to_owned());
    }
    Some(reasons)
}

/// Says why a node's input changed: because of the upstream nodes whose
/// responses changed, if both entries name the same upstream nodes and at
/// least one response differs; otherwise only that the input changed.
fn input_reason(before: &CacheEntry, after: &CacheEntry) -> String {
    let (Some(old), Some(new)) = (&before.upstream, &after.upstream) else {
        return "input changed".to_owned();
    };
    if !old.keys().eq(new.keys()) {
        return "input changed".to_owned();
    }
    let changed: Vec<String> = old
        .iter()
        .filter(|&(id, hash)| new.get(id) != Some(hash))
        .map(|(id, _)| format!("`{id}`"))
        .collect();
    if changed.is_empty() {
        "input changed".to_owned()
    } else {
        format!(
            "input changed because upstream {} changed",
            changed.join(", ")
        )
    }
}

/// Writes a unified diff of two responses of one node. When either entry
/// records who served it, each header names the serving provider.
fn write_response_diff(
    writer: &mut impl Write,
    before: &CacheEntry,
    after: &CacheEntry,
) -> io::Result<()> {
    let diff = TextDiff::from_lines(&before.response, &after.response);
    let named = before.served_by.is_some() || after.served_by.is_some();
    let header = |entry: &CacheEntry, run: u8| {
        if !named {
            return format!("{} (run {run})", entry.node_id);
        }
        let provider = entry
            .served_by
            .as_ref()
            .map_or("unknown".to_owned(), |served| {
                format!("`{}`", served.provider)
            });
        format!("{} (run {run}, served by {provider})", entry.node_id)
    };
    let (old_header, new_header) = (header(before, 1), header(after, 2));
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

    /// One line for node `n` with `response`, served by `provider` if given.
    fn line(response: &str, provider: Option<&str>) -> String {
        let mut line = serde_json::json!({
            "version": 1, "key": "k", "node_id": "n", "response": response, "ts": "t",
        });
        if let Some(provider) = provider {
            line["served_by"] = serde_json::json!({"provider": provider, "model": "openai:auto"});
        }
        format!("{line}\n")
    }

    fn diff_of(old: &str, new: &str) -> String {
        let parse = |text| parse_run(text, Path::new("run.jsonl"));
        let (Ok(old), Ok(new)) = (parse(old), parse(new)) else {
            panic!("unparsable test input");
        };
        let mut out = Vec::new();
        let _ = write_diff(&mut out, &old, &new);
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn headers_name_the_serving_provider() {
        let diff = diff_of(&line("a\n", Some("primary")), &line("b\n", Some("backup")));
        assert!(
            diff.contains("--- n (run 1, served by `primary`)"),
            "{diff}"
        );
        assert!(diff.contains("+++ n (run 2, served by `backup`)"), "{diff}");
        let diff = diff_of(&line("a\n", None), &line("b\n", Some("backup")));
        assert!(diff.contains("--- n (run 1, served by unknown)"), "{diff}");
        let diff = diff_of(&line("a\n", None), &line("b\n", None));
        assert!(diff.contains("--- n (run 1)\n"), "{diff}");
    }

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
