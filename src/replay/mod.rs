//! Response cache, per-node JSONL logging, and re-run support.

mod error;

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::NodeSpec;
use crate::engine::{NodeError, NodeExecutor};
use crate::nodes::format_inputs;
use crate::state::RunContext;

pub use error::ReplayError;

/// One line of the cache file.
#[derive(Debug, Serialize, Deserialize)]
struct CacheEntry {
    key: String,
    node_id: String,
    response: String,
    ts: String,
}

/// A file-backed cache of LLM responses, stored as one JSON object per line.
///
/// The file is only ever appended to, so it doubles as a log of the responses
/// received. If a key occurs more than once, the last line wins.
#[derive(Debug, Clone)]
pub struct ResponseCache {
    path: PathBuf,
}

impl ResponseCache {
    /// Creates a cache stored at `path`, along with its parent directories.
    ///
    /// The file itself is created by the first [`put`](Self::put). A failure to
    /// create the directories is also reported there, since `put` retries it.
    pub fn new(path: PathBuf) -> Self {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        Self { path }
    }

    /// Returns the cache key for a node, its input, its agent settings and the
    /// run's source document: the hex-encoded SHA-256 of
    /// `node_id|input|model|preamble|max_tokens`, followed by `|` and the
    /// hex-encoded SHA-256 of the document if there is one.
    ///
    /// Changing any of these gives a new key, so responses recorded before the
    /// change are no longer returned.
    pub fn key(
        node_id: &str,
        input: &str,
        model: &str,
        preamble: &str,
        max_tokens: u32,
        document: Option<&str>,
    ) -> String {
        let mut hasher = Sha256::new()
            .chain_update(node_id)
            .chain_update("|")
            .chain_update(input)
            .chain_update("|")
            .chain_update(model)
            .chain_update("|")
            .chain_update(preamble)
            .chain_update("|")
            .chain_update(max_tokens.to_string());
        if let Some(document) = document {
            hasher.update("|");
            hasher.update(hex(&Sha256::digest(document)));
        }
        hex(&hasher.finalize())
    }

    /// Returns the latest response stored under `key`, or `None` on a miss.
    ///
    /// An unreadable file counts as a miss. Malformed lines, such as one cut
    /// short by a crash, are skipped.
    pub async fn get(&self, key: &str) -> Option<String> {
        let contents = tokio::fs::read(&self.path).await.ok()?;
        contents
            .rsplit(|&byte| byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<CacheEntry>(line).ok())
            .find(|entry| entry.key == key)
            .map(|entry| entry.response)
    }

    /// Stores `response` under `key` by appending one line to the file.
    ///
    /// `node_id` is recorded in the line for readers of the file; lookups only
    /// use `key`.
    ///
    /// # Errors
    ///
    /// Returns [`ReplayError::IoError`] if the file or its parent directories
    /// cannot be written, or [`ReplayError::JsonError`] if the entry cannot be
    /// serialized.
    pub async fn put(&self, key: &str, node_id: &str, response: &str) -> Result<(), ReplayError> {
        let mut line = serde_json::to_vec(&CacheEntry {
            key: key.to_owned(),
            node_id: node_id.to_owned(),
            response: response.to_owned(),
            ts: Utc::now().to_rfc3339(),
        })?;
        line.push(b'\n');

        let path = self.path.clone();
        // Nodes of a layer store their responses concurrently. Appending each
        // line with a single write keeps them from interleaving, and a blocking
        // task finishes the write even if the node is cancelled by its timeout.
        tokio::task::spawn_blocking(move || {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?
                .write_all(&line)
        })
        .await
        .map_err(std::io::Error::from)??;
        Ok(())
    }
}

/// Returns `bytes` in lowercase hexadecimal.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Puts a [`ResponseCache`] in front of another executor.
pub struct CachedExecutor {
    inner: Box<dyn NodeExecutor>,
    cache: ResponseCache,
}

impl CachedExecutor {
    /// Creates an executor that only calls `inner` for responses not in `cache`.
    pub fn new(inner: Box<dyn NodeExecutor>, cache: ResponseCache) -> Self {
        Self { inner, cache }
    }
}

#[async_trait]
impl NodeExecutor for CachedExecutor {
    /// Returns the cached response for the node, its inputs and the document. On a miss, runs
    /// the inner executor and stores its response. Errors are not cached.
    ///
    /// # Errors
    ///
    /// - [`NodeError::ValidationError`] if an input is missing.
    /// - [`NodeError::ProviderError`] if the response cannot be stored.
    /// - Any error returned by the inner executor.
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<String, NodeError> {
        let key = ResponseCache::key(
            &spec.id,
            &format_inputs(spec, inputs)?,
            &spec.agent.model,
            &spec.agent.preamble,
            spec.budget.max_tokens,
            ctx.document.as_deref(),
        );
        if let Some(cached) = self.cache.get(&key).await {
            return Ok(cached);
        }
        let response = self.inner.execute(spec, inputs, ctx).await?;
        self.cache.put(&key, &spec.id, &response).await?;
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns a cache in a new temp dir, which is deleted when dropped.
    fn temp_cache() -> Result<(tempfile::TempDir, ResponseCache), ReplayError> {
        let dir = tempfile::tempdir()?;
        let cache = ResponseCache::new(dir.path().join("runs/run.jsonl"));
        Ok((dir, cache))
    }

    #[test]
    fn key_is_sha256_of_all_fields() {
        // printf 'node|input|model|preamble|100' | sha256sum
        let expected = "b06a8d5ba2636b6a64d715eab56f6f21f0ce045ed3d30857a9061c5c80abeb2b";
        let key = || ResponseCache::key("node", "input", "model", "preamble", 100, None);
        assert_eq!(key(), expected);
        assert_eq!(key(), expected);
    }

    #[test]
    fn key_differs_for_different_inputs() {
        let key =
            |node_id, input| ResponseCache::key(node_id, input, "model", "preamble", 100, None);
        assert_ne!(key("node", "input"), key("node", "other"));
        assert_ne!(key("node", "input"), key("other", "input"));
    }

    #[test]
    fn key_differs_for_different_preambles() {
        let key = |preamble| ResponseCache::key("node", "input", "model", preamble, 100, None);
        assert_ne!(key("preamble"), key("other"));
    }

    #[test]
    fn key_differs_for_different_documents() {
        let key =
            |document| ResponseCache::key("node", "input", "model", "preamble", 100, document);
        assert_eq!(key(Some("paper")), key(Some("paper")));
        assert_ne!(key(Some("paper")), key(Some("other")));
        assert_ne!(key(Some("paper")), key(None));
        assert_ne!(key(Some("")), key(None));
    }

    #[tokio::test]
    async fn new_creates_parent_dirs() -> Result<(), ReplayError> {
        let (dir, _cache) = temp_cache()?;
        assert!(dir.path().join("runs").is_dir());
        Ok(())
    }

    #[tokio::test]
    async fn get_on_empty_cache_misses() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        assert_eq!(cache.get("key").await, None);
        Ok(())
    }

    #[tokio::test]
    async fn put_then_get_returns_response() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        let response = "line one\nline \"two\" — ü";
        cache.put("key", "node", response).await?;
        assert_eq!(cache.get("key").await.as_deref(), Some(response));
        assert_eq!(cache.get("other").await, None);
        Ok(())
    }

    #[tokio::test]
    async fn latest_put_wins() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        cache.put("key", "node", "old").await?;
        cache.put("key", "node", "new").await?;
        assert_eq!(cache.get("key").await.as_deref(), Some("new"));
        Ok(())
    }

    #[tokio::test]
    async fn malformed_lines_are_skipped() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        cache.put("key", "node", "response").await?;
        let mut contents = std::fs::read(&cache.path)?;
        contents.extend(b"{\"key\":\"key\",\"resp\xff");
        std::fs::write(&cache.path, contents)?;
        assert_eq!(cache.get("key").await.as_deref(), Some("response"));
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_puts_are_all_stored() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        let keys: Vec<String> = (0..50).map(|i| i.to_string()).collect();
        let response = "x".repeat(10_000);
        let puts = keys.iter().map(|key| cache.put(key, "node", &response));
        futures::future::try_join_all(puts).await?;
        for key in &keys {
            assert_eq!(cache.get(key).await.as_ref(), Some(&response));
        }
        Ok(())
    }

    #[tokio::test]
    async fn put_reports_unwritable_path() -> Result<(), ReplayError> {
        let dir = tempfile::tempdir()?;
        // The path is a directory, so it cannot be opened for writing.
        let cache = ResponseCache::new(dir.path().to_path_buf());
        let result = cache.put("key", "node", "response").await;
        assert!(matches!(result, Err(ReplayError::IoError(_))), "{result:?}");
        Ok(())
    }
}
