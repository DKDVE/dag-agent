//! Response cache, per-node JSONL logging, and re-run support.

mod error;
mod index;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, MutexGuard};

use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{NodeSpec, ToolSpec};
use crate::engine::{NodeError, NodeExecutor, NodeResponse, ServedBy, ToolCall};
use crate::hash::{hex, sha256_hex};
use crate::nodes::format_inputs;
use crate::state::RunContext;

pub use error::{LineError, ReplayError};

use index::{Index, IndexKey, LoadError, Pos};

/// The newest cache line format this dag-agent reads and the one it writes.
///
/// A line without a `version` field is version 0. Version 1 adds
/// [`CacheEntry::components`] and [`CacheEntry::upstream`]. The version is only
/// raised when the meaning of an existing field changes; new optional fields
/// keep it, and readers ignore fields they do not know.
pub const FORMAT_VERSION: u32 = 1;

/// One line of the cache file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CacheEntry {
    /// Format version of the line; 0 if the line has no `version` field.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub version: u32,
    /// Cache key, as returned by [`ResponseCache::key`]. Lookups match on it.
    pub key: String,
    /// ID of the node that produced the response.
    pub node_id: String,
    /// The node's response.
    pub response: String,
    /// When the line was written, in RFC 3339 format.
    pub ts: String,
    /// The parts of the key, recorded so that two runs can be compared.
    /// `None` on version 0 lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<KeyComponents>,
    /// For each input node ID, the hex-encoded SHA-256 of the response it fed
    /// into this node; empty for a node without inputs. `None` on version 0
    /// lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<BTreeMap<String, String>>,
    /// The provider and model that served the response, for people and
    /// `--diff`; never read by a lookup. `None` on lines written before item
    /// 03 and for responses no provider served.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_by: Option<ServedBy>,
    /// Hash of everything the node's tools add to its key (their `.wasm`
    /// files, declarations and granted folders), so that `--diff` can name
    /// them. `None` for a node without tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_hash: Option<String>,
    /// The tool calls behind the response, in order; never read by a lookup.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
}

/// The parts of a cache key other than the node ID, as recorded in a line.
///
/// Text is stored as hex-encoded SHA-256 hashes; the model and `max_tokens`
/// are stored as they are, so that a change can show the old and new values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct KeyComponents {
    /// Hash of the node's formatted inputs, or of the fixed prompt that a
    /// node without inputs is given.
    pub input_hash: String,
    /// Hash of the agent's preamble.
    pub preamble_hash: String,
    /// Hash of the run's source document; `None` if the run has none.
    pub document_hash: Option<String>,
    /// The model the node asked for (`spec.agent.model`).
    pub model: String,
    /// The node's `max_tokens` budget.
    pub max_tokens: u32,
}

/// A cache key together with the parts recorded next to it, as built by
/// [`ResponseCache::key_for`] and stored by [`ResponseCache::put`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CacheKey {
    /// The key lookups match on, as returned by [`ResponseCache::key`].
    pub key: String,
    /// ID of the node.
    pub node_id: String,
    /// The parts of the key other than the node ID.
    pub components: KeyComponents,
    /// For each input node ID, the hex-encoded SHA-256 of its response.
    pub upstream: BTreeMap<String, String>,
    /// Hash of everything the node's tools add to the key; `None` for a node
    /// without tools.
    pub tools_hash: Option<String>,
}

/// Only the version of a line, so it can be read when nothing else can.
#[derive(Deserialize)]
struct VersionProbe {
    #[serde(default)]
    version: u32,
}

fn is_zero(version: &u32) -> bool {
    *version == 0
}

impl CacheEntry {
    /// Parses one line of a cache file.
    ///
    /// Fields this dag-agent does not know are ignored.
    ///
    /// # Errors
    ///
    /// Returns [`LineError::Newer`] if the line has a format version above
    /// [`FORMAT_VERSION`], even if its other fields cannot be read, and
    /// [`LineError::Malformed`] if it is not a valid entry.
    pub fn from_json_line(line: &[u8]) -> Result<Self, LineError> {
        match serde_json::from_slice::<Self>(line) {
            Ok(entry) if entry.version > FORMAT_VERSION => Err(LineError::Newer {
                found: entry.version,
            }),
            Ok(entry) => Ok(entry),
            Err(error) => match probe_version(line) {
                Some(found) if found > FORMAT_VERSION => Err(LineError::Newer { found }),
                _ => Err(LineError::Malformed(error)),
            },
        }
    }
}

/// Returns the format version of a line, or `None` if it cannot be read.
fn probe_version(line: &[u8]) -> Option<u32> {
    serde_json::from_slice::<VersionProbe>(line)
        .ok()
        .map(|probe| probe.version)
}

/// A file-backed cache of LLM responses, stored as one JSON object per line.
///
/// The file is only ever appended to, so it doubles as a log of the responses
/// received. If a key occurs more than once, the last line wins.
///
/// The file is read once per run, at the first lookup, into an index of where
/// each key's latest line sits; a hit reads back only that line. A run (this
/// cache and its clones) sees the file as it was when first read, plus its own
/// writes. [`new_run`](Self::new_run) starts a run that reads the file afresh.
#[derive(Clone)]
pub struct ResponseCache {
    path: PathBuf,
    run: Arc<RunState>,
}

/// What one run knows of the cache file, shared by the clones of a cache.
#[derive(Default)]
struct RunState {
    /// Serialises loads, so concurrent first lookups read the file once.
    load: tokio::sync::Mutex<()>,
    /// Locked only in synchronous code, never across an `.await`.
    state: std::sync::Mutex<State>,
}

#[derive(Default)]
struct State {
    /// A load of an existing file succeeded.
    loaded: bool,
    /// A `put` of this run succeeded.
    wrote: bool,
    /// For each key, the position of its latest line.
    index: Index,
}

impl fmt::Debug for ResponseCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("ResponseCache");
        debug.field("path", &self.path);
        match self.run.state.try_lock() {
            Ok(state) => debug
                .field("loaded", &state.loaded)
                .field("wrote", &state.wrote)
                .field("entries", &state.index.len()),
            Err(_) => debug.field("state", &format_args!("<locked>")),
        };
        debug.finish()
    }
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
        Self {
            path,
            run: Arc::default(),
        }
    }

    /// Returns a cache on the same path that has not read the file yet, for a
    /// new run. Its clones share its state; `self` and its clones are
    /// unaffected.
    pub fn new_run(&self) -> Self {
        Self {
            path: self.path.clone(),
            run: Arc::default(),
        }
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
            hasher.update(sha256_hex(document));
        }
        hex(&hasher.finalize())
    }

    /// Returns the cache key of a node given its inputs and the run context,
    /// with the parts recorded next to it in the cache file.
    ///
    /// The key is [`key`](Self::key) of the node ID, its formatted inputs, its
    /// model, preamble and `max_tokens`, and the run's document. For a node
    /// with tools it is the hex-encoded SHA-256 of that key, `|tools|` and
    /// [`CacheKey::tools_hash`]. Every executor that reads or writes the cache
    /// builds its keys here.
    ///
    /// # Errors
    ///
    /// Returns [`NodeError::ValidationError`] if one of the node's inputs is
    /// missing from `inputs`, or the node has tools whose files were not read
    /// ([`Dag::load_tools`](crate::config::Dag::load_tools)).
    pub fn key_for(
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<CacheKey, NodeError> {
        let input = format_inputs(spec, inputs)?;
        let document = ctx.document.as_deref();
        let key = Self::key(
            &spec.id,
            &input,
            &spec.agent.model,
            &spec.agent.preamble,
            spec.budget.max_tokens,
            document,
        );
        let tools_hash = tools_hash(&spec.agent.tools)?;
        let key = match &tools_hash {
            Some(tools) => sha256_hex(format!("{key}|tools|{tools}")),
            None => key,
        };
        let upstream = spec
            .inputs
            .iter()
            .filter_map(|id| Some((id.to_owned(), sha256_hex(inputs.get(id)?))))
            .collect();
        Ok(CacheKey {
            key,
            node_id: spec.id.to_owned(),
            components: KeyComponents {
                input_hash: sha256_hex(&input),
                preamble_hash: sha256_hex(&spec.agent.preamble),
                document_hash: document.map(sha256_hex),
                model: spec.agent.model.to_owned(),
                max_tokens: spec.budget.max_tokens,
            },
            upstream,
            tools_hash,
        })
    }

    /// Returns the latest response stored under `key`, or `None` on a miss.
    ///
    /// The first call of a run reads the file into the index; later calls
    /// answer from the index and read back only the matching line. A missing
    /// or unreadable file is a miss while the run has neither loaded it nor
    /// written to it; it is then read again at the next call. Malformed lines,
    /// such as one cut short by a crash, are skipped. Lines another process
    /// appends after the run read the file are not seen.
    ///
    /// # Errors
    ///
    /// - [`ReplayError::NewerVersion`] if any line of the file, when it is
    ///   read, has a format version above [`FORMAT_VERSION`]: skipping it
    ///   would turn its response into a confusing miss. The first such line
    ///   is reported.
    /// - [`ReplayError::FileChanged`] if the line the run recorded for `key`
    ///   is gone or holds another key, or the file this run wrote to before
    ///   reading it is gone.
    pub async fn get(&self, key: &str) -> Result<Option<String>, ReplayError> {
        self.ensure_loaded().await?;
        let pos = self.state()?.index.get(&IndexKey::of(key)).copied();
        match pos {
            Some(pos) => self.read_line(key, pos).map(Some),
            None => Ok(None),
        }
    }

    /// Checks that every line of the file can be read by this dag-agent, so a
    /// run can refuse to start before it appends to a file written by a newer
    /// one.
    ///
    /// This is the run's one read of the file: it reads the file at most once
    /// per run, and lookups after it use what it read. A missing or
    /// unreadable file passes, as [`get`](Self::get) treats it as a miss.
    /// Malformed lines are skipped.
    ///
    /// # Errors
    ///
    /// Returns [`ReplayError::NewerVersion`] for the first line with a format
    /// version above [`FORMAT_VERSION`], and [`ReplayError::FileChanged`] if
    /// the run wrote to the file before reading it and the file is gone.
    pub async fn check_version(&self) -> Result<(), ReplayError> {
        self.ensure_loaded().await
    }

    /// Reads the file into the index, once per run (item 08, Design 4).
    async fn ensure_loaded(&self) -> Result<(), ReplayError> {
        if self.state()?.loaded {
            return Ok(());
        }
        let _load = self.run.load.lock().await;
        let wrote_before = {
            let state = self.state()?;
            if state.loaded {
                return Ok(());
            }
            state.wrote
        };
        let path = self.path.clone();
        let loaded = tokio::task::spawn_blocking(move || index::load(&path))
            .await
            .map_err(std::io::Error::from)?;
        match loaded {
            Ok(mut loaded) => {
                let mut state = self.state()?;
                // Lines this run's `put`s wrote before the load; the later
                // line of a key wins.
                for (key, pos) in state.index.drain() {
                    index::insert_latest(&mut loaded, key, pos);
                }
                state.index = loaded;
                state.loaded = true;
                Ok(())
            }
            // The run knows a line it can no longer read (Decision 08.6).
            Err(LoadError::Io(error)) if wrote_before => {
                Err(self.file_changed(format!("it can no longer be opened: {error}")))
            }
            Err(LoadError::Io(_)) => Ok(()),
            Err(LoadError::Newer { line, found }) => Err(self.newer_version(line, found)),
        }
    }

    /// Reads back the line at `pos` and returns its response if it still
    /// holds `key`.
    ///
    /// The read is synchronous, on the calling task: one open, seek and read
    /// of one line takes a few microseconds, while a hop to the blocking pool
    /// costs about 58 µs (item 08, "Measurement that settles AC1's stop
    /// rule"; Decision P1). Opening by path makes a deleted file an error.
    /// On a slow or network filesystem this read blocks the calling worker
    /// thread for as long as the read takes.
    fn read_line(&self, key: &str, pos: Pos) -> Result<String, ReplayError> {
        let offset = pos.offset;
        let mut file = File::open(&self.path)
            .map_err(|error| self.file_changed(format!("it can no longer be opened: {error}")))?;
        // Read the byte before the line too, which must end the line before.
        let (start, extra) = match offset.checked_sub(1) {
            Some(start) => (start, 1),
            None => (0, 0),
        };
        let unreadable = |error: std::io::Error| {
            self.file_changed(format!(
                "the line at byte {offset} can no longer be read: {error}"
            ))
        };
        let len = usize::try_from(pos.len + extra)
            .map_err(|error| unreadable(std::io::Error::other(error)))?;
        let mut buffer = vec![0; len];
        file.seek(SeekFrom::Start(start))
            .and_then(|_| file.read_exact(&mut buffer))
            .map_err(unreadable)?;
        let line = match (extra, buffer.split_first()) {
            (0, _) => &buffer[..],
            (_, Some((b'\n', rest))) => rest,
            _ => {
                return Err(
                    self.file_changed(format!("the line at byte {offset} no longer starts a line"))
                )
            }
        };
        match CacheEntry::from_json_line(line) {
            Ok(entry) if entry.key == key => Ok(entry.response),
            _ => Err(self.file_changed(format!(
                "the line at byte {offset} no longer holds the expected key"
            ))),
        }
    }

    fn state(&self) -> Result<MutexGuard<'_, State>, ReplayError> {
        lock_state(&self.run)
    }

    fn file_changed(&self, detail: String) -> ReplayError {
        ReplayError::FileChanged {
            path: self.path.clone(),
            detail,
        }
    }

    fn newer_version(&self, line: usize, found: u32) -> ReplayError {
        ReplayError::NewerVersion {
            path: self.path.clone(),
            line,
            found,
            supported: FORMAT_VERSION,
        }
    }

    /// Stores `response` under `key` by appending one line to the file, in
    /// format version [`FORMAT_VERSION`].
    ///
    /// If the file ends mid-line, as after a crash cut its last line short,
    /// the new line starts with a newline, so the fragment stays a malformed
    /// line of its own and the new line can be read.
    ///
    /// The node ID, the key's parts, the upstream hashes, who served the
    /// response, if anyone, and the tool calls behind it are recorded in the
    /// line for readers of the file;
    /// lookups only use the key itself.
    ///
    /// # Errors
    ///
    /// Returns [`ReplayError::IoError`] if the file or its parent directories
    /// cannot be written, or [`ReplayError::JsonError`] if the entry cannot be
    /// serialized. If the index lock was poisoned by an earlier panic, the
    /// error is returned after the line was written: a later run reads it.
    pub async fn put(&self, key: CacheKey, response: &NodeResponse) -> Result<(), ReplayError> {
        let CacheKey {
            key,
            node_id,
            components,
            upstream,
            tools_hash,
        } = key;
        let index_key = IndexKey::of(&key);
        let mut line = serde_json::to_vec(&CacheEntry {
            version: FORMAT_VERSION,
            key,
            node_id,
            response: response.output.clone(),
            ts: Utc::now().to_rfc3339(),
            components: Some(components),
            upstream: Some(upstream),
            served_by: response.served_by.clone(),
            tools_hash,
            tool_calls: response.tool_calls.clone(),
        })?;
        line.push(b'\n');
        // Length of the line without its newline, and without the newline
        // that may be put before it.
        let len = line.len() as u64 - 1;

        let path = self.path.clone();
        // Nodes of a layer store their responses concurrently. Appending each
        // line with a single write keeps them from interleaving, and a blocking
        // task finishes the write even if the node is cancelled by its timeout.
        let run = Arc::clone(&self.run);
        tokio::task::spawn_blocking(move || {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut file = OpenOptions::new()
                .read(true)
                .create(true)
                .append(true)
                .open(path)?;
            // The run's state lock is held from the last-byte check through
            // the write and the index update, so concurrent `put`s of this
            // process (nodes of one layer) cannot see each other's line half
            // written and add a spurious newline (Decision B4). The lock is
            // only taken inside this blocking task, never across an `.await`.
            // Appenders in other processes can still race; that is a non-goal.
            let mut state = lock_state(&run)?;
            if ends_mid_line(&mut file)? {
                line.insert(0, b'\n');
            }
            file.write_all(&line)?;
            // With `O_APPEND` the kernel leaves the file offset at the end of
            // this write, whatever other appenders do.
            let offset = (&file).stream_position()? - len - 1;
            // Indexed in the same task as the write, so a node cancelled after
            // the write started still has its line indexed exactly when the
            // file holds it.
            index::insert_latest(&mut state.index, index_key, Pos { offset, len });
            state.wrote = true;
            Ok::<_, ReplayError>(())
        })
        .await
        .map_err(std::io::Error::from)??;
        Ok(())
    }
}

/// Returns the hash of everything `tools` add to their node's key, or `None`
/// if there are none: for each tool, in declared order, its name and
/// description, the hash of its `.wasm` file, its limits, and the path and
/// content hash of each granted folder.
///
/// Every field is preceded by its length, so no two declarations are encoded
/// alike.
fn tools_hash(tools: &[ToolSpec]) -> Result<Option<String>, NodeError> {
    if tools.is_empty() {
        return Ok(None);
    }
    let mut hasher = Sha256::new().chain_update("dag-agent-tools-v1");
    let mut field = |bytes: &[u8]| {
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    for tool in tools {
        let loaded = tool.loaded().map_err(NodeError::ValidationError)?;
        field(tool.name.as_bytes());
        field(tool.description.as_bytes());
        field(loaded.module_hash.as_bytes());
        field(&tool.limits.fuel.to_le_bytes());
        field(&tool.limits.memory_mib.to_le_bytes());
        field(&tool.limits.timeout_ms.to_le_bytes());
        field(&(loaded.folders.len() as u64).to_le_bytes());
        for folder in &loaded.folders {
            field(folder.path.as_bytes());
            field(folder.hash.as_bytes());
        }
    }
    Ok(Some(hex(&hasher.finalize())))
}

/// Locks the state of a run; a poisoned lock is reported as an I/O error.
fn lock_state(run: &RunState) -> Result<MutexGuard<'_, State>, ReplayError> {
    run.state
        .lock()
        .map_err(|_| ReplayError::IoError(std::io::Error::other("cache index lock poisoned")))
}

/// Returns whether `file` is non-empty and its last byte is not a newline,
/// as after a crash cut a line short.
///
/// In append mode a seek only moves where reads happen; writes still go to
/// the end of the file.
fn ends_mid_line(file: &mut File) -> std::io::Result<bool> {
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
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
    /// - [`NodeError::ValidationError`] if an input is missing, or the cache file
    ///   has a line written by a newer dag-agent.
    /// - [`NodeError::ProviderError`] if the response cannot be stored.
    /// - Any error returned by the inner executor.
    async fn execute(
        &self,
        spec: &NodeSpec,
        inputs: &HashMap<String, String>,
        ctx: &RunContext,
    ) -> Result<NodeResponse, NodeError> {
        let key = ResponseCache::key_for(spec, inputs, ctx)?;
        if let Some(cached) = self.cache.get(&key.key).await? {
            // Nothing was served live.
            return Ok(NodeResponse::new(cached));
        }
        let response = self.inner.execute(spec, inputs, ctx).await?;
        self.cache.put(key, &response).await?;
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::config::{AgentSpec, NodeBudget};

    /// Returns a key whose recorded parts are placeholders.
    fn test_key(key: &str) -> CacheKey {
        CacheKey {
            key: key.to_owned(),
            node_id: "node".to_owned(),
            components: KeyComponents {
                input_hash: "i".to_owned(),
                preamble_hash: "p".to_owned(),
                document_hash: None,
                model: "m".to_owned(),
                max_tokens: 1,
            },
            upstream: BTreeMap::new(),
            tools_hash: None,
        }
    }

    fn sha256(text: &str) -> String {
        sha256_hex(text)
    }

    proptest! {
        #[test]
        fn key_for_matches_key(
            id in "[a-z]{1,8}",
            upstream in proptest::collection::btree_map("[a-z]{1,6}", any::<String>(), 0..=3),
            model in any::<String>(),
            preamble in any::<String>(),
            max_tokens in any::<u32>(),
            document in proptest::option::of(any::<String>()),
        ) {
            let spec = NodeSpec {
                id: id.clone(),
                agent: AgentSpec { model: model.clone(), preamble: preamble.clone(), tools: vec![], providers: vec![], model_overrides: Default::default() },
                inputs: upstream.keys().cloned().collect(),
                budget: NodeBudget { max_tokens, ..NodeBudget::default() },
            };
            let inputs: HashMap<String, String> = upstream.clone().into_iter().collect();
            let ctx = RunContext { document: document.clone() };

            let built = ResponseCache::key_for(&spec, &inputs, &ctx)
                .map_err(|error| TestCaseError::fail(error.to_string()))?;
            let input = format_inputs(&spec, &inputs)
                .map_err(|error| TestCaseError::fail(error.to_string()))?;
            let key = ResponseCache::key(&id, &input, &model, &preamble, max_tokens, document.as_deref());
            prop_assert_eq!(&built.key, &key);
            prop_assert_eq!(&built.node_id, &id);
            prop_assert_eq!(&built.components.input_hash, &sha256(&input));
            prop_assert_eq!(&built.components.preamble_hash, &sha256(&preamble));
            prop_assert_eq!(&built.components.document_hash, &document.as_deref().map(sha256));
            prop_assert_eq!(&built.components.model, &model);
            prop_assert_eq!(built.components.max_tokens, max_tokens);
            let expected: BTreeMap<String, String> = upstream
                .iter()
                .map(|(id, text)| (id.clone(), sha256(text)))
                .collect();
            prop_assert_eq!(&built.upstream, &expected);
        }
    }

    #[test]
    fn key_for_reports_missing_input() {
        let spec = NodeSpec {
            id: "writer".into(),
            agent: AgentSpec {
                model: "m".into(),
                preamble: "p".into(),
                tools: vec![],
                providers: vec![],
                model_overrides: Default::default(),
            },
            inputs: vec!["researcher".into()],
            budget: NodeBudget::default(),
        };
        let result = ResponseCache::key_for(&spec, &HashMap::new(), &RunContext::default());
        assert!(
            matches!(result, Err(NodeError::ValidationError(_))),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn put_writes_version_and_components() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        let key = test_key("key");
        let components = key.components.clone();
        cache.put(key, &NodeResponse::new("response")).await?;
        let contents = std::fs::read(&cache.path)?;
        let line = contents.strip_suffix(b"\n").unwrap_or(&contents);
        let entry = CacheEntry::from_json_line(line).map_err(std::io::Error::other)?;
        assert_eq!(entry.version, FORMAT_VERSION);
        assert_eq!(entry.node_id, "node");
        assert_eq!(entry.components, Some(components));
        assert_eq!(entry.upstream, Some(BTreeMap::new()));
        Ok(())
    }

    #[tokio::test]
    async fn put_records_tool_use() -> Result<(), Box<dyn std::error::Error>> {
        use crate::engine::ToolResult;
        let (_dir, cache) = temp_cache()?;
        let calls = vec![
            ToolCall::new("add", "1 2", ToolResult::Ok("3".into())),
            ToolCall::new("add", "x", ToolResult::Err("x: not a number".into())),
        ];
        let mut key = test_key("key");
        key.tools_hash = Some("t".into());
        let response = NodeResponse::new("three").with_tool_calls(calls.clone());
        cache.put(key, &response).await?;
        let line = std::fs::read(&cache.path)?;
        let json: serde_json::Value = serde_json::from_slice(&line)?;
        assert_eq!(json["version"], 1);
        assert_eq!(json["tools_hash"], "t");
        assert_eq!(
            json["tool_calls"],
            serde_json::json!([
                {"name": "add", "input": "1 2", "result": {"ok": "3"}},
                {"name": "add", "input": "x", "result": {"err": "x: not a number"}},
            ])
        );
        assert_eq!(CacheEntry::from_json_line(&line)?.tool_calls, calls);
        // Only the response comes back on a hit.
        assert_eq!(cache.get("key").await?.as_deref(), Some("three"));
        Ok(())
    }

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
        assert_eq!(cache.get("key").await?, None);
        Ok(())
    }

    #[tokio::test]
    async fn put_then_get_returns_response() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        let response = "line one\nline \"two\" — ü";
        cache
            .put(test_key("key"), &NodeResponse::new(response))
            .await?;
        assert_eq!(cache.get("key").await?.as_deref(), Some(response));
        assert_eq!(cache.get("other").await?, None);
        Ok(())
    }

    #[tokio::test]
    async fn latest_put_wins() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        cache
            .put(test_key("key"), &NodeResponse::new("old"))
            .await?;
        cache
            .put(test_key("key"), &NodeResponse::new("new"))
            .await?;
        assert_eq!(cache.get("key").await?.as_deref(), Some("new"));
        Ok(())
    }

    #[tokio::test]
    async fn malformed_lines_are_skipped() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        cache
            .put(test_key("key"), &NodeResponse::new("response"))
            .await?;
        let mut contents = std::fs::read(&cache.path)?;
        contents.extend(b"{\"key\":\"key\",\"resp\xff");
        std::fs::write(&cache.path, contents)?;
        assert_eq!(cache.get("key").await?.as_deref(), Some("response"));
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_puts_are_all_stored() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        let keys: Vec<String> = (0..50).map(|i| i.to_string()).collect();
        let response = "x".repeat(10_000);
        let served = NodeResponse::new(response.as_str());
        let puts = keys.iter().map(|key| cache.put(test_key(key), &served));
        futures::future::try_join_all(puts).await?;
        for key in &keys {
            assert_eq!(cache.get(key).await?.as_ref(), Some(&response));
        }
        Ok(())
    }

    const V0_LINE: &[u8] = br#"{"key":"k","node_id":"n","response":"r","ts":"t"}"#;
    const V1_LINE: &[u8] = br#"{"version":1,"key":"k","node_id":"n","response":"r","ts":"t","components":{"input_hash":"i","preamble_hash":"p","document_hash":null,"model":"m","max_tokens":7},"upstream":{"a":"h"}}"#;

    #[test]
    fn from_json_line_reads_version_0() -> Result<(), LineError> {
        let entry = CacheEntry::from_json_line(V0_LINE)?;
        assert_eq!(entry.version, 0);
        assert_eq!(entry.key, "k");
        assert_eq!(entry.components, None);
        assert_eq!(entry.upstream, None);
        Ok(())
    }

    #[test]
    fn from_json_line_reads_version_1() -> Result<(), LineError> {
        let entry = CacheEntry::from_json_line(V1_LINE)?;
        assert_eq!(entry.version, 1);
        let Some(components) = entry.components else {
            panic!("version 1 line read without components");
        };
        assert_eq!(components.input_hash, "i");
        assert_eq!(components.document_hash, None);
        assert_eq!(components.model, "m");
        assert_eq!(components.max_tokens, 7);
        let upstream = BTreeMap::from([("a".to_owned(), "h".to_owned())]);
        assert_eq!(entry.upstream, Some(upstream));
        Ok(())
    }

    #[test]
    fn from_json_line_refuses_newer_version() {
        let line = br#"{"version":2,"key":"k","node_id":"n","response":"r","ts":"t"}"#;
        let result = CacheEntry::from_json_line(line);
        assert!(
            matches!(result, Err(LineError::Newer { found: 2 })),
            "{result:?}"
        );
    }

    #[test]
    fn from_json_line_refuses_newer_version_with_broken_fields() {
        // Version 2 may change a field's type; the line is still refused, not
        // reported as malformed.
        let line = br#"{"version":2,"key":["k"],"response":{"text":"r"}}"#;
        let result = CacheEntry::from_json_line(line);
        assert!(
            matches!(result, Err(LineError::Newer { found: 2 })),
            "{result:?}"
        );
    }

    #[test]
    fn from_json_line_reports_malformed_line() {
        for line in [&b"{\"key\":\"k\""[..], b"", b"not json", br#"{"key":1}"#] {
            let result = CacheEntry::from_json_line(line);
            assert!(matches!(result, Err(LineError::Malformed(_))), "{result:?}");
        }
    }

    #[tokio::test]
    async fn get_refuses_newer_version() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        let newer_lines: [&[u8]; 2] = [
            br#"{"version":2,"key":"other","node_id":"n","response":"r","ts":"t"}"#,
            br#"{"version":2,"key":["k"],"response":{"text":"r"}}"#,
        ];
        for newer in newer_lines {
            // The newer line comes before the matching entry, so a scan that
            // stopped at the match would never see it.
            let mut contents = Vec::from(V0_LINE);
            contents.push(b'\n');
            contents.extend(newer);
            contents.push(b'\n');
            contents.extend(V0_LINE);
            contents.push(b'\n');
            std::fs::write(&cache.path, &contents)?;
            let result = cache.get("k").await;
            let Err(error) = result else {
                panic!("newer line was not refused: {result:?}");
            };
            assert!(
                matches!(
                    &error,
                    ReplayError::NewerVersion {
                        line: 2,
                        found: 2,
                        supported: FORMAT_VERSION,
                        ..
                    }
                ),
                "{error:?}"
            );
            let message = error.to_string();
            for text in [
                cache.path.display().to_string().as_str(),
                "line 2",
                "version 2",
                "up to 1",
                "upgrade dag-agent",
            ] {
                assert!(message.contains(text), "`{text}` not in: {message}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn check_version_refuses_newer_line() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        // A missing file is not an error: a live run creates it.
        cache.check_version().await?;

        let newer = br#"{"version":2,"key":"k","node_id":"n","response":"r","ts":"t"}"#;
        for position in 0..3 {
            let mut lines = vec![V0_LINE, V1_LINE];
            lines.insert(position, newer);
            std::fs::write(&cache.path, lines.join(&b'\n'))?;
            let result = cache.check_version().await;
            let expected_line = position + 1;
            assert!(
                matches!(
                    result,
                    Err(ReplayError::NewerVersion { line, found: 2, .. }) if line == expected_line
                ),
                "{result:?}"
            );
        }

        std::fs::write(&cache.path, [V0_LINE, b"{broken", V1_LINE].join(&b'\n'))?;
        cache.check_version().await?;
        Ok(())
    }

    #[tokio::test]
    async fn get_ignores_unknown_fields() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        let line = br#"{"version":1,"key":"k","node_id":"n","response":"r","ts":"t","tools_hash":"x","components":{"input_hash":"i","preamble_hash":"p","document_hash":null,"model":"m","max_tokens":7,"extra":true},"upstream":{}}"#;
        std::fs::write(&cache.path, line)?;
        assert_eq!(cache.get("k").await?.as_deref(), Some("r"));
        Ok(())
    }

    #[tokio::test]
    async fn line_without_served_by_parses() -> Result<(), Box<dyn std::error::Error>> {
        let line = br#"{"version":1,"key":"k","node_id":"n","response":"r","ts":"t","components":{"input_hash":"i","preamble_hash":"p","document_hash":null,"model":"m","max_tokens":7},"upstream":{}}"#;
        let entry = CacheEntry::from_json_line(line)?;
        assert_eq!(entry.served_by, None);

        // `served_by` is written when there is one, and read back; `fallback`
        // may be absent.
        let (_dir, cache) = temp_cache()?;
        let served = ServedBy::new("backup", "openai:small", true);
        cache
            .put(test_key("a"), &NodeResponse::served("r", served.clone()))
            .await?;
        cache.put(test_key("b"), &NodeResponse::new("r")).await?;
        let text = std::fs::read_to_string(&cache.path)?;
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines[0].ends_with(
                r#","served_by":{"provider":"backup","model":"openai:small","fallback":true}}"#
            ),
            "{}",
            lines[0]
        );
        assert!(!lines[1].contains("served_by"), "{}", lines[1]);
        let read = CacheEntry::from_json_line(lines[0].as_bytes())?;
        assert_eq!(read.served_by, Some(served));
        let old = br#"{"version":1,"key":"k","node_id":"n","response":"r","ts":"t","served_by":{"provider":"p","model":"m"}}"#;
        let old = CacheEntry::from_json_line(old)?;
        assert_eq!(old.served_by, Some(ServedBy::new("p", "m", false)));
        Ok(())
    }

    #[test]
    fn file_changed_maps_to_validation_error() {
        let path = PathBuf::from("/tmp/some/cache.jsonl");
        let error = ReplayError::FileChanged {
            path: path.clone(),
            detail: "the line at byte 7 no longer holds the expected key".to_owned(),
        };
        let NodeError::ValidationError(message) = NodeError::from(error) else {
            panic!("FileChanged is not a ValidationError");
        };
        for text in ["/tmp/some/cache.jsonl", "byte 7", "changed during this run"] {
            assert!(message.contains(text), "`{text}` not in: {message}");
        }
    }

    #[tokio::test]
    async fn index_holds_one_entry_per_key() -> Result<(), ReplayError> {
        let (_dir, cache) = temp_cache()?;
        let line = |key: &str, response: &str| {
            format!(
                r#"{{"version":1,"key":"{key}","node_id":"n","response":"{response}","ts":"t"}}"#
            )
        };
        let lines = [
            line("k", "1"),
            line("a", "A"),
            line("k", "2"),
            line("k", "3"),
            line("b", "B"),
            line("k", "4"),
            line("k", "5"),
            line("c", "C"),
        ];
        std::fs::write(&cache.path, lines.join("\n") + "\n")?;
        assert_eq!(cache.get("k").await?.as_deref(), Some("5"));
        let last_offset: usize = lines[..6].iter().map(|line| line.len() + 1).sum();
        let state = cache.state()?;
        assert_eq!(state.index.len(), 4);
        assert_eq!(
            state.index.get(&IndexKey::of("k")),
            Some(&Pos {
                offset: last_offset as u64,
                len: lines[6].len() as u64,
            })
        );
        Ok(())
    }

    /// Loads an existing file into a multi-thread cache for the dropped-put
    /// tests, and returns the file's bytes.
    async fn loaded_cache() -> Result<(tempfile::TempDir, ResponseCache, Vec<u8>), ReplayError> {
        let (dir, cache) = temp_cache()?;
        cache.put(test_key("seed"), &NodeResponse::new("S")).await?;
        let fresh = cache.new_run();
        assert_eq!(fresh.get("seed").await?.as_deref(), Some("S"));
        let bytes = std::fs::read(&fresh.path)?;
        Ok((dir, fresh, bytes))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dropped_put_is_still_indexed() -> Result<(), ReplayError> {
        let (_dir, cache, _) = loaded_cache().await?;
        let response = NodeResponse::new("N");
        {
            let mut put = std::pin::pin!(cache.put(test_key("new"), &response));
            // The first poll starts the blocking write; then the node's
            // future is dropped, as by its timeout.
            let _ = futures::poll!(put.as_mut());
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while cache.get("new").await?.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the dropped put's line was never indexed"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(cache.get("new").await?.as_deref(), Some("N"));
        let text = std::fs::read_to_string(&cache.path)?;
        assert!(
            text.lines().any(|line| line.contains(r#""key":"new""#)),
            "{text}"
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dropped_failed_put_is_not_indexed() -> Result<(), ReplayError> {
        let (dir, cache, before) = loaded_cache().await?;
        let aside = dir.path().join("aside.jsonl");
        std::fs::rename(&cache.path, &aside)?;
        std::fs::create_dir(&cache.path)?;
        let response = NodeResponse::new("N");
        {
            let mut put = std::pin::pin!(cache.put(test_key("new"), &response));
            // The first poll starts the blocking write, which then fails.
            let _ = futures::poll!(put.as_mut());
        }
        // The blocking write task holds a clone of the run's `Arc` until it
        // returns, so the count falling back to one means the failed write
        // has finished. Polled every 10 ms, failing after 2 s.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while Arc::strong_count(&cache.run) > 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the dropped put's blocking task did not finish within 2 s"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        std::fs::remove_dir(&cache.path)?;
        std::fs::rename(&aside, &cache.path)?;
        assert!(
            !cache.state()?.wrote,
            "a failed put marked the run as written"
        );
        assert_eq!(cache.get("new").await?, None);
        assert_eq!(std::fs::read(&cache.path)?, before);
        Ok(())
    }

    #[tokio::test]
    async fn put_reports_unwritable_path() -> Result<(), ReplayError> {
        let dir = tempfile::tempdir()?;
        // The path is a directory, so it cannot be opened for writing.
        let cache = ResponseCache::new(dir.path().to_path_buf());
        let result = cache
            .put(test_key("key"), &NodeResponse::new("response"))
            .await;
        assert!(matches!(result, Err(ReplayError::IoError(_))), "{result:?}");
        Ok(())
    }
}
