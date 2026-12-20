//! Item 08: the cache file is read once per run into an index of line
//! positions (`docs/specs/08-cache-in-memory-index.md`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use dag_agent::config::{AgentSpec, NodeBudget, NodeSpec};
use dag_agent::engine::NodeResponse;
use dag_agent::replay::{CacheKey, ReplayError, ResponseCache};
use dag_agent::state::RunContext;

/// Returns the cache key of a node named `name` with no inputs.
fn key(name: &str) -> CacheKey {
    let spec = NodeSpec {
        id: name.to_owned(),
        agent: AgentSpec {
            model: "m".into(),
            preamble: "p".into(),
            tools: vec![],
            providers: vec![],
            model_overrides: Default::default(),
        },
        inputs: vec![],
        budget: NodeBudget::default(),
    };
    ResponseCache::key_for(&spec, &HashMap::new(), &RunContext::default()).unwrap()
}

/// Returns the key string lookups match on for node `name`.
fn k(name: &str) -> String {
    key(name).key
}

/// Returns a version 1 cache line, without its newline, for node `name`.
fn line(name: &str, response: &str) -> String {
    line_with_version(name, response, 1)
}

/// Returns a cache line in format `version` for node `name`.
fn line_with_version(name: &str, response: &str, version: u32) -> String {
    serde_json::json!({
        "version": version,
        "key": k(name),
        "node_id": name,
        "response": response,
        "ts": "2026-01-01T00:00:00+00:00",
        "components": {
            "input_hash": "i",
            "preamble_hash": "p",
            "document_hash": null,
            "model": "m",
            "max_tokens": 1,
        },
        "upstream": {},
    })
    .to_string()
}

/// Writes `lines`, each followed by a newline, to `path`.
fn write_lines(path: &Path, lines: &[String]) {
    let mut text = String::new();
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    std::fs::write(path, text).unwrap();
}

/// Appends `text` to the file at `path`.
fn append(path: &Path, text: &str) {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

/// Returns a temp dir and the path of a cache file in it, not yet created.
fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.jsonl");
    (dir, path)
}

async fn get(cache: &ResponseCache, name: &str) -> Result<Option<String>, ReplayError> {
    cache.get(&k(name)).await
}

async fn put(cache: &ResponseCache, name: &str, response: &str) {
    cache
        .put(key(name), &NodeResponse::new(response))
        .await
        .unwrap();
}

/// Asserts that `result` is `FileChanged` naming `path`.
fn assert_file_changed<T: std::fmt::Debug>(result: Result<T, ReplayError>, path: &Path) {
    match result {
        Err(ReplayError::FileChanged { path: reported, .. }) => assert_eq!(reported, path),
        other => panic!("expected FileChanged naming {}: {other:?}", path.display()),
    }
}

// Decision P2 — `put` starts on a new line

#[tokio::test]
async fn put_after_unterminated_line_is_found() {
    for load_first in [false, true] {
        let (_dir, path) = temp();
        let fragment = &line("cut", "lost")[..30];
        std::fs::write(&path, format!("{}\n{fragment}", line("a", "A"))).unwrap();
        let cache = ResponseCache::new(path.clone());
        if load_first {
            assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("A"));
        }
        put(&cache, "b", "B").await;

        assert_eq!(get(&cache, "b").await.unwrap().as_deref(), Some("B"));
        assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("A"));
        let fresh = ResponseCache::new(path.clone());
        assert_eq!(get(&fresh, "b").await.unwrap().as_deref(), Some("B"));
        assert_eq!(get(&fresh, "a").await.unwrap().as_deref(), Some("A"));

        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert_eq!(lines[0], line("a", "A"));
        assert_eq!(lines[1], fragment);
        assert!(lines[2].contains(&k("b")), "{}", lines[2]);
    }
}

// AC3 — the file is read once per run

#[tokio::test]
async fn appended_lines_are_not_seen() {
    let (_dir, path) = temp();
    write_lines(&path, &[line("a", "A")]);
    let cache = ResponseCache::new(path.clone());
    assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("A"));
    append(&path, &format!("{}\n", line("b", "B")));
    assert_eq!(get(&cache, "b").await.unwrap(), None);
    assert_eq!(get(&cache.clone(), "b").await.unwrap(), None);
    let fresh = ResponseCache::new(path);
    assert_eq!(get(&fresh, "b").await.unwrap().as_deref(), Some("B"));
}

#[tokio::test]
async fn newer_line_after_load_is_not_seen() {
    let (_dir, path) = temp();
    write_lines(&path, &[line("a", "A")]);
    let cache = ResponseCache::new(path.clone());
    cache.check_version().await.unwrap();
    append(&path, &format!("{}\n", line_with_version("b", "B", 2)));
    // `check_version` does not read the file again, and loaded keys still hit.
    cache.check_version().await.unwrap();
    assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("A"));
    cache.clone().check_version().await.unwrap();
    let fresh = ResponseCache::new(path);
    let result = get(&fresh, "a").await;
    assert!(
        matches!(
            result,
            Err(ReplayError::NewerVersion {
                line: 2,
                found: 2,
                ..
            })
        ),
        "{result:?}"
    );
}

#[tokio::test]
async fn rewritten_file_is_an_error() {
    let (_dir, path) = temp();
    write_lines(&path, &[line("a", "A"), line("b", "B")]);
    let cache = ResponseCache::new(path.clone());
    assert_eq!(get(&cache, "b").await.unwrap().as_deref(), Some("B"));
    write_lines(&path, &[line("b", "B"), line("a", "A")]);
    assert_file_changed(get(&cache, "b").await, &path);
    assert_file_changed(get(&cache, "a").await, &path);
}

#[tokio::test]
async fn unreadable_line_after_load_is_an_error() {
    let (_dir, path) = temp();
    write_lines(&path, &[line("a", "A"), line("b", "B")]);
    let cache = ResponseCache::new(path.clone());
    assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("A"));
    std::fs::remove_file(&path).unwrap();
    assert_file_changed(get(&cache, "a").await, &path);

    // Cut short before the line.
    write_lines(&path, &[line("a", "A"), line("b", "B")]);
    let fresh = ResponseCache::new(path.clone());
    assert_eq!(get(&fresh, "b").await.unwrap().as_deref(), Some("B"));
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(line("a", "A").len() as u64 + 1).unwrap();
    assert_file_changed(get(&fresh, "b").await, &path);
}

#[tokio::test]
async fn same_length_rewrite_is_returned() {
    let (_dir, path) = temp();
    write_lines(&path, &[line("a", "AAAA")]);
    let cache = ResponseCache::new(path.clone());
    assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("AAAA"));
    // Decision 08.4's accepted, undetected case: same key, same length, same
    // offset, other response. A change to this is deliberate.
    write_lines(&path, &[line("a", "BBBB")]);
    assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("BBBB"));
}

#[tokio::test]
async fn line_written_before_first_load_then_deleted_is_an_error() {
    let (_dir, path) = temp();
    let cache = ResponseCache::new(path.clone());
    put(&cache, "a", "A").await;
    std::fs::remove_file(&path).unwrap();
    assert_file_changed(get(&cache, "a").await, &path);
    assert_file_changed(get(&cache, "unknown").await, &path);
    assert_file_changed(cache.check_version().await, &path);
}

#[tokio::test]
async fn unknown_key_after_loss_is_a_miss() {
    for delete in [true, false] {
        let (_dir, path) = temp();
        write_lines(&path, &[line("a", "A")]);
        let cache = ResponseCache::new(path.clone());
        assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("A"));
        if delete {
            std::fs::remove_file(&path).unwrap();
        } else {
            std::fs::write(&path, "").unwrap();
        }
        assert_eq!(get(&cache, "unknown").await.unwrap(), None);
        assert_file_changed(get(&cache, "a").await, &path);
    }
}

#[tokio::test]
async fn missing_file_is_not_remembered() {
    let (_dir, path) = temp();
    let cache = ResponseCache::new(path.clone());
    assert_eq!(get(&cache, "a").await.unwrap(), None);
    write_lines(&path, &[line("a", "A")]);
    assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("A"));
}

#[tokio::test]
async fn failed_load_is_retried() {
    let (_dir, path) = temp();
    write_lines(&path, &[line_with_version("x", "X", 2), line("a", "A")]);
    let cache = ResponseCache::new(path.clone());
    for _ in 0..2 {
        let result = get(&cache, "a").await;
        assert!(
            matches!(
                result,
                Err(ReplayError::NewerVersion {
                    line: 1,
                    found: 2,
                    ..
                })
            ),
            "{result:?}"
        );
    }
    write_lines(&path, &[line("a", "A")]);
    assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("A"));
}

// AC4 — the last line of a key wins

#[tokio::test]
async fn last_line_wins_from_file() {
    let (_dir, path) = temp();
    write_lines(
        &path,
        &[
            line("a", "1"),
            line("b", "B"),
            line("a", "2"),
            line("a", "3"),
        ],
    );
    let cache = ResponseCache::new(path);
    assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("3"));
    assert_eq!(get(&cache, "b").await.unwrap().as_deref(), Some("B"));
}

#[tokio::test]
async fn put_overrides_loaded_line() {
    for load_first in [false, true] {
        let (_dir, path) = temp();
        write_lines(&path, &[line("a", "old")]);
        let cache = ResponseCache::new(path.clone());
        if load_first {
            assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("old"));
        }
        put(&cache, "a", "new").await;
        assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("new"));
        let fresh = ResponseCache::new(path);
        assert_eq!(get(&fresh, "a").await.unwrap().as_deref(), Some("new"));
    }
}

// AC5 — the first newer line in the file is reported

#[tokio::test]
async fn first_newer_line_is_reported() {
    let (_dir, path) = temp();
    write_lines(
        &path,
        &[
            line("x", "X"),
            line_with_version("n1", "N", 2),
            line("y", "Y"),
            line_with_version("n2", "N", 2),
            line("z", "Z"),
        ],
    );
    let cache = ResponseCache::new(path.clone());
    for name in ["absent", "x", "z"] {
        let result = get(&cache, name).await;
        assert!(
            matches!(
                result,
                Err(ReplayError::NewerVersion {
                    line: 2,
                    found: 2,
                    ..
                })
            ),
            "{name}: {result:?}"
        );
    }
    let result = cache.check_version().await;
    assert!(
        matches!(
            result,
            Err(ReplayError::NewerVersion {
                line: 2,
                found: 2,
                ..
            })
        ),
        "{result:?}"
    );
}

// AC6 — missing or unreadable files miss; malformed lines are skipped

#[tokio::test]
async fn missing_file_is_a_miss() {
    let (_dir, path) = temp();
    let cache = ResponseCache::new(path);
    assert_eq!(get(&cache, "a").await.unwrap(), None);
    cache.check_version().await.unwrap();
}

#[tokio::test]
async fn unreadable_file_is_a_miss() {
    let (_dir, path) = temp();
    std::fs::create_dir(&path).unwrap();
    let cache = ResponseCache::new(path);
    assert_eq!(get(&cache, "a").await.unwrap(), None);
    cache.check_version().await.unwrap();
}

#[tokio::test]
async fn malformed_lines_are_skipped() {
    let (_dir, path) = temp();
    let truncated = line("cut", "lost")[..25].to_owned();
    write_lines(
        &path,
        &[
            line("a", "A"),
            truncated,
            "not json".to_owned(),
            line("b", "B"),
        ],
    );
    let cache = ResponseCache::new(path);
    assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("A"));
    assert_eq!(get(&cache, "b").await.unwrap().as_deref(), Some("B"));
}

// AC7 — concurrent puts are all kept; a failed put is never returned

#[tokio::test]
async fn concurrent_puts_are_all_kept() {
    for load_first in [false, true] {
        let (_dir, path) = temp();
        let cache = ResponseCache::new(path.clone());
        let mut expected_lines = 32;
        if load_first {
            write_lines(&path, &[line("seed", "S")]);
            assert_eq!(get(&cache, "seed").await.unwrap().as_deref(), Some("S"));
            expected_lines += 1;
        }
        let names: Vec<String> = (0..32).map(|i| format!("n{i}")).collect();
        let clones: Vec<ResponseCache> = names.iter().map(|_| cache.clone()).collect();
        let puts = names
            .iter()
            .zip(&clones)
            .map(|(name, clone)| put(clone, name, name));
        futures::future::join_all(puts).await;

        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), expected_lines);
        for line in &lines {
            serde_json::from_str::<serde_json::Value>(line).unwrap();
        }
        let fresh = ResponseCache::new(path.clone());
        for name in &names {
            assert_eq!(
                get(&cache, name).await.unwrap().as_deref(),
                Some(name.as_str())
            );
            assert_eq!(
                get(&fresh, name).await.unwrap().as_deref(),
                Some(name.as_str())
            );
        }
    }
}

#[tokio::test]
async fn failed_put_is_not_returned() {
    let (dir, path) = temp();
    write_lines(&path, &[line("a", "A")]);
    let before = std::fs::read(&path).unwrap();
    let cache = ResponseCache::new(path.clone());
    assert_eq!(get(&cache, "a").await.unwrap().as_deref(), Some("A"));

    let aside = dir.path().join("aside.jsonl");
    std::fs::rename(&path, &aside).unwrap();
    std::fs::create_dir(&path).unwrap();
    let result = cache.put(key("new"), &NodeResponse::new("N")).await;
    assert!(matches!(result, Err(ReplayError::IoError(_))), "{result:?}");
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&aside, &path).unwrap();

    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(get(&cache, "new").await.unwrap(), None);
}
