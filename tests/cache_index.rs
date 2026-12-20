//! Item 08: the cache file is read once per run into an index of line
//! positions (`docs/specs/08-cache-in-memory-index.md`).

use std::collections::HashMap;
use std::path::PathBuf;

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
