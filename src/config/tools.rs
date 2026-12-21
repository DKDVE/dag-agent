//! WASM tools of a node: their TOML fields, and the hashes of their files.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{ConfigError, Dag, NodeSpec};
use crate::hash::hex;

/// Most bytes the files of one granted folder may hold: 50 MiB.
const MAX_FOLDER_BYTES: u64 = 50 * 1024 * 1024;

/// Longest tool name OpenAI-compatible endpoints accept.
const MAX_NAME_CHARS: usize = 64;

/// A tool made available to an agent: a WebAssembly component that exports
/// `run(input: string) -> result<string, string>`.
///
/// Running a node with tools needs the `wasm-tools` Cargo feature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSpec {
    /// Name the model uses to call the tool: 1 to 64 letters, digits, `_`
    /// and `-`, unique in its node.
    pub name: String,
    /// Description of the tool shown to the model.
    pub description: String,
    /// The component's `.wasm` file, absolute or relative to the pipeline
    /// file.
    pub module: PathBuf,
    /// Folders the tool may read, relative to the pipeline file and with `/`
    /// separators. The tool sees each under the path written here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
    /// Limits of each call of the tool.
    #[serde(default)]
    pub limits: ToolLimits,
    /// What [`Dag::load_tools`] read from disk; `None` before it ran.
    #[serde(skip)]
    loaded: Option<LoadedTool>,
}

impl ToolSpec {
    /// Creates a tool without granted folders and with the default limits.
    ///
    /// Call [`Dag::load_tools`] on the pipeline before running it.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        module: impl Into<PathBuf>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            module: module.into(),
            folders: Vec::new(),
            limits: ToolLimits::default(),
            loaded: None,
        }
    }

    /// Returns what [`Dag::load_tools`] read from disk, or a message saying
    /// why there is nothing.
    pub(crate) fn loaded(&self) -> Result<&LoadedTool, String> {
        self.loaded.as_ref().ok_or_else(|| {
            if cfg!(feature = "wasm-tools") {
                format!(
                    "the files of tool `{}` were not read; call `Dag::load_tools` first",
                    self.name
                )
            } else {
                format!(
                    "tool `{}` needs the `wasm-tools` feature; \
                     rebuild with `--features wasm-tools`",
                    self.name
                )
            }
        })
    }
}

/// Limits of one tool call. Omitted fields take their default value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolLimits {
    /// Fuel, about one unit per WebAssembly instruction (default
    /// 5 000 000 000). A call stopped by it stops at the same point on every
    /// machine.
    pub fuel: u64,
    /// Memory in MiB, over all memories and tables of the call (default 64,
    /// at most 4096).
    pub memory_mib: u32,
    /// Wall-clock time in milliseconds (default 2000, at most 3 600 000).
    pub timeout_ms: u64,
}

impl ToolLimits {
    const MAX_MEMORY_MIB: u32 = 4096;
    const MAX_TIMEOUT_MS: u64 = 3_600_000;

    /// Checks every limit; on failure returns what is wrong.
    fn check(&self) -> Result<(), String> {
        if self.fuel == 0 {
            return Err("limits.fuel must be at least 1".into());
        }
        if !(1..=Self::MAX_MEMORY_MIB).contains(&self.memory_mib) {
            return Err(format!(
                "limits.memory_mib must be between 1 and {}, got {}",
                Self::MAX_MEMORY_MIB,
                self.memory_mib
            ));
        }
        if !(1..=Self::MAX_TIMEOUT_MS).contains(&self.timeout_ms) {
            return Err(format!(
                "limits.timeout_ms must be between 1 and {}, got {}",
                Self::MAX_TIMEOUT_MS,
                self.timeout_ms
            ));
        }
        Ok(())
    }
}

impl Default for ToolLimits {
    fn default() -> Self {
        Self {
            fuel: 5_000_000_000,
            memory_mib: 64,
            timeout_ms: 2000,
        }
    }
}

/// A tool's files as they were when the pipeline was loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadedTool {
    /// Where the `.wasm` file was read.
    pub(crate) module: PathBuf,
    /// Hex-encoded SHA-256 of the `.wasm` file.
    pub(crate) module_hash: String,
    /// The granted folders, in declared order.
    pub(crate) folders: Vec<LoadedFolder>,
}

/// A granted folder as it was when the pipeline was loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadedFolder {
    /// Where the folder is on this machine; never part of a cache key.
    pub(crate) host: PathBuf,
    /// The declared path, cleaned: the one in the cache key and the one the
    /// tool sees.
    pub(crate) path: String,
    /// Hex-encoded SHA-256 of the folder's contents.
    pub(crate) hash: String,
}

/// Why a granted folder could not be hashed.
#[derive(Debug)]
pub(crate) enum FolderError {
    /// A file or folder could not be read.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The folder holds something that cannot be hashed.
    Invalid(String),
    /// The folder's files hold more than [`MAX_FOLDER_BYTES`].
    TooLarge,
}

impl FolderError {
    fn into_config(self, node: &str, tool: &str, folder: &str) -> ConfigError {
        let (node, tool) = (node.to_owned(), tool.to_owned());
        match self {
            Self::Io { path, source } => ConfigError::ToolFile {
                node,
                tool,
                path,
                source,
            },
            Self::Invalid(reason) => ConfigError::InvalidTool {
                node,
                tool,
                reason: format!("folder `{folder}`: {reason}"),
            },
            Self::TooLarge => ConfigError::FolderTooLarge {
                node,
                tool,
                folder: folder.to_owned(),
                limit: MAX_FOLDER_BYTES,
            },
        }
    }
}

/// Returns `path` without `.` components, repeated `/` and a trailing `/`;
/// `.` if nothing is left. `..` is kept.
fn clean(path: &str) -> String {
    let parts: Vec<&str> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

impl NodeSpec {
    /// Checks the node's tools without reading their files.
    pub(super) fn validate_tools(&self) -> Result<(), ConfigError> {
        let mut names = HashSet::new();
        for tool in &self.agent.tools {
            check_tool(tool, &mut names).map_err(|reason| ConfigError::InvalidTool {
                node: self.id.clone(),
                tool: tool.name.clone(),
                reason,
            })?;
        }
        Ok(())
    }
}

/// Checks one tool, whose node has the tools `names` before it; on failure
/// returns what is wrong.
fn check_tool<'a>(tool: &'a ToolSpec, names: &mut HashSet<&'a str>) -> Result<(), String> {
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if tool.name.is_empty()
        || tool.name.chars().count() > MAX_NAME_CHARS
        || !tool.name.chars().all(valid)
    {
        return Err(format!(
            "name must be 1 to {MAX_NAME_CHARS} letters, digits, `_` and `-`"
        ));
    }
    if !names.insert(&tool.name) {
        return Err("another tool of the node has the same name".into());
    }
    if tool.module.as_os_str().is_empty() {
        return Err("module must not be empty".into());
    }
    tool.limits.check()?;
    let mut folders = HashSet::new();
    for folder in &tool.folders {
        if folder.is_empty() {
            return Err("a folder path must not be empty".into());
        }
        if folder.contains('\\') {
            return Err(format!("folder `{folder}` must use `/` as its separator"));
        }
        // Checked by text too: `/x` is not absolute on Windows.
        if folder.starts_with('/') || Path::new(folder).is_absolute() {
            return Err(format!(
                "folder `{folder}` must be relative to the pipeline file"
            ));
        }
        if !folders.insert(clean(folder)) {
            return Err(format!("folder `{folder}` is listed twice"));
        }
    }
    Ok(())
}

impl Dag {
    /// Reads and hashes the files of every tool: its `.wasm` file and its
    /// granted folders, whose paths are taken relative to `base`.
    /// [`Dag::from_toml`] calls it with the pipeline file's directory; call
    /// it yourself after [`Dag::parse`] or after adding tools in code.
    ///
    /// The hashes are part of the cache key of the tool's node.
    ///
    /// # Errors
    ///
    /// - [`ConfigError::ToolsUnavailable`] if there is any tool and
    ///   dag-agent was built without the `wasm-tools` feature.
    /// - [`ConfigError::ToolFile`] if a file or folder is missing or cannot
    ///   be read.
    /// - [`ConfigError::FolderTooLarge`] if the files of a granted folder
    ///   total more than 50 MiB.
    /// - [`ConfigError::InvalidTool`] if a granted folder is inside another
    ///   one of the same tool, or holds a name that is not UTF-8, something
    ///   that is not a file, folder or symlink, or two hard links to one
    ///   file.
    pub fn load_tools(&mut self, base: &Path) -> Result<(), ConfigError> {
        if !cfg!(feature = "wasm-tools") {
            let first = self
                .nodes
                .iter()
                .find_map(|node| Some((node, node.agent.tools.first()?)));
            return match first {
                Some((node, tool)) => Err(ConfigError::ToolsUnavailable {
                    node: node.id.clone(),
                    tool: tool.name.clone(),
                }),
                None => Ok(()),
            };
        }
        self.hash_tools(base)
    }

    /// [`Dag::load_tools`] for a build that can run tools.
    fn hash_tools(&mut self, base: &Path) -> Result<(), ConfigError> {
        // By canonical path, so a folder granted to several tools is read
        // once.
        let mut scans: HashMap<PathBuf, FolderScan> = HashMap::new();
        for node in &mut self.nodes {
            for tool in &mut node.agent.tools {
                tool.loaded = Some(load_tool(&node.id, tool, base, &mut scans)?);
            }
        }
        Ok(())
    }
}

/// Hashes the files of `tool`, a tool of the node `node`.
fn load_tool(
    node: &str,
    tool: &ToolSpec,
    base: &Path,
    scans: &mut HashMap<PathBuf, FolderScan>,
) -> Result<LoadedTool, ConfigError> {
    let unreadable = |path: &Path, source| ConfigError::ToolFile {
        node: node.to_owned(),
        tool: tool.name.clone(),
        path: path.to_path_buf(),
        source,
    };
    let invalid = |reason: String| ConfigError::InvalidTool {
        node: node.to_owned(),
        tool: tool.name.clone(),
        reason,
    };

    let module = base.join(&tool.module);
    let module_hash = File::open(&module)
        .and_then(|mut file| hash_reader(&mut file, u64::MAX))
        .map_err(|source| unreadable(&module, source))?
        .map(|(digest, _)| hex(&digest))
        .ok_or_else(|| unreadable(&module, std::io::ErrorKind::FileTooLarge.into()))?;

    let mut granted: Vec<(String, PathBuf, PathBuf)> = Vec::new();
    for folder in &tool.folders {
        let path = clean(folder);
        let host = base.join(&path);
        let canonical = fs::canonicalize(&host).map_err(|source| unreadable(&host, source))?;
        granted.push((path, host, canonical));
    }
    for (i, (inner, _, inner_canonical)) in granted.iter().enumerate() {
        for (j, (outer, _, outer_canonical)) in granted.iter().enumerate() {
            if i != j && inner_canonical.starts_with(outer_canonical) {
                return Err(invalid(if inner_canonical == outer_canonical {
                    format!("folders `{inner}` and `{outer}` are the same folder")
                } else {
                    format!("folder `{inner}` is inside `{outer}`")
                }));
            }
        }
    }

    let mut seen: HashMap<FileId, String> = HashMap::new();
    let mut folders = Vec::with_capacity(granted.len());
    for (path, host, canonical) in granted {
        if !scans.contains_key(&canonical) {
            let scan =
                scan_folder(&host).map_err(|error| error.into_config(node, &tool.name, &path))?;
            scans.insert(canonical.clone(), scan);
        }
        let Some(scan) = scans.get(&canonical) else {
            continue;
        };
        for (id, file) in &scan.files {
            let file = format!("{path}/{file}");
            if let Some(other) = seen.insert(*id, file.clone()) {
                return Err(invalid(format!(
                    "`{other}` and `{file}` are hard links to the same file"
                )));
            }
        }
        folders.push(LoadedFolder {
            host,
            path,
            hash: scan.hash.clone(),
        });
    }
    Ok(LoadedTool {
        module,
        module_hash,
        folders,
    })
}

/// Identifies a file on disk: device and inode.
type FileId = (u64, u64);

#[cfg(unix)]
fn file_id(metadata: &fs::Metadata) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

/// Hard links are not detected here, a known limit (spec 07, Design 3).
#[cfg(not(unix))]
fn file_id(_metadata: &fs::Metadata) -> Option<FileId> {
    None
}

/// What reading a granted folder gives.
#[derive(Debug)]
struct FolderScan {
    /// Hex-encoded SHA-256 of the contents.
    hash: String,
    /// Which file on disk each file is, where the platform can tell.
    files: Vec<(FileId, String)>,
}

/// One thing in a granted folder that its hash covers.
enum Kind {
    File(PathBuf),
    /// A symlink with this target text.
    Link(String),
    EmptyDir,
}

/// Returns the hash of the folder at `host`, as [`Dag::load_tools`] computes
/// it.
#[cfg(any(feature = "wasm-tools", test))]
pub(crate) fn hash_folder(host: &Path) -> Result<String, FolderError> {
    scan_folder(host).map(|scan| scan.hash)
}

/// Reads and hashes the folder at `host` (spec 07, Design 3).
///
/// The digest covers every file, symlink and empty directory, in the byte
/// order of their `/`-separated relative paths, whatever order the
/// filesystem lists them in. Symlinks are recorded by target, not followed.
fn scan_folder(host: &Path) -> Result<FolderScan, FolderError> {
    let mut entries: Vec<(String, Kind)> = Vec::new();
    let mut files = Vec::new();
    let mut total: u64 = 0;
    let mut pending = vec![(host.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        let unreadable = |source| FolderError::Io {
            path: dir.clone(),
            source,
        };
        let mut empty = true;
        for entry in fs::read_dir(&dir).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            empty = false;
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_str().ok_or_else(|| {
                FolderError::Invalid(format!("the name of `{}` is not UTF-8", path.display()))
            })?;
            let relative = format!("{prefix}{name}");
            // Not followed if the entry is a symlink.
            let metadata = entry.metadata().map_err(|source| FolderError::Io {
                path: path.clone(),
                source,
            })?;
            let kind = metadata.file_type();
            if kind.is_dir() {
                pending.push((path, format!("{relative}/")));
            } else if kind.is_symlink() {
                let target = fs::read_link(&path).map_err(|source| FolderError::Io {
                    path: path.clone(),
                    source,
                })?;
                let target = target.to_str().ok_or_else(|| {
                    FolderError::Invalid(format!(
                        "the target of the symlink `{}` is not UTF-8",
                        path.display()
                    ))
                })?;
                entries.push((relative, Kind::Link(target.to_owned())));
            } else if kind.is_file() {
                total = total.saturating_add(metadata.len());
                if total > MAX_FOLDER_BYTES {
                    return Err(FolderError::TooLarge);
                }
                files.extend(file_id(&metadata).map(|id| (id, relative.clone())));
                entries.push((relative, Kind::File(path)));
            } else {
                return Err(FolderError::Invalid(format!(
                    "`{}` is not a file, folder or symlink",
                    path.display()
                )));
            }
        }
        // The granted folder itself is not an entry.
        if empty && !prefix.is_empty() {
            let path = prefix.trim_end_matches('/').to_owned();
            entries.push((path, Kind::EmptyDir));
        }
    }
    entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    files.sort_unstable_by(|(_, a), (_, b)| a.cmp(b));

    let mut digest = Sha256::new();
    // Counted again: a file may have grown since the walk.
    let mut left = MAX_FOLDER_BYTES;
    for (relative, kind) in &entries {
        let (tag, content): (&[u8], [u8; 32]) = match kind {
            Kind::File(path) => {
                let hashed = File::open(path)
                    .and_then(|mut file| hash_reader(&mut file, left))
                    .map_err(|source| FolderError::Io {
                        path: path.clone(),
                        source,
                    })?;
                let (content, read) = hashed.ok_or(FolderError::TooLarge)?;
                left = left.saturating_sub(read);
                (b"F", content)
            }
            Kind::Link(target) => (b"L", Sha256::digest(target).into()),
            Kind::EmptyDir => (b"D", Sha256::digest([]).into()),
        };
        digest.update(tag);
        digest.update((relative.len() as u64).to_le_bytes());
        digest.update(relative);
        digest.update(content);
    }
    Ok(FolderScan {
        hash: hex(&digest.finalize()),
        files,
    })
}

/// Returns the SHA-256 of everything `reader` yields and how many bytes that
/// was, or `None` if it is more than `limit`.
fn hash_reader(reader: &mut impl Read, limit: u64) -> std::io::Result<Option<([u8; 32], u64)>> {
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut read: u64 = 0;
    loop {
        let n = match reader.read(&mut buffer) {
            Ok(0) => return Ok(Some((digest.finalize().into(), read))),
            Ok(n) => n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        read = read.saturating_add(n as u64);
        if read > limit {
            return Ok(None);
        }
        digest.update(&buffer[..n]);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use proptest::prelude::*;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// A pipeline with one node `a` that has the tools given as TOML inline
    /// tables.
    fn pipeline(tools: &str) -> Result<Dag, ConfigError> {
        Dag::parse(
            &format!(
                "[[nodes]]\nid = \"a\"\nmodel = \"openai:auto\"\npreamble = \"p\"\ntools = [{tools}]\n"
            ),
            Path::new("test.toml"),
        )
    }

    /// One valid tool with `extra` settings.
    fn tool(extra: &str) -> String {
        format!("{{ name = \"t\", description = \"d\", module = \"t.wasm\"{extra} }}")
    }

    fn message<T>(result: Result<T, ConfigError>) -> String {
        result.err().map(|e| e.to_string()).unwrap_or_default()
    }

    /// A folder with a module `t.wasm`, and the files given as
    /// `(path, contents)`.
    fn folder(files: &[(&str, &str)]) -> std::io::Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        for (path, contents) in [("t.wasm", "module")].iter().chain(files) {
            let path = dir.path().join(path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, contents)?;
        }
        Ok(dir)
    }

    /// Loads a pipeline whose tool is granted `folders` below `base`, also
    /// in a build without the feature.
    fn load(base: &Path, folders: &[&str]) -> Result<Dag, ConfigError> {
        let mut dag = pipeline(&tool(&format!(", folders = {folders:?}")))?;
        dag.hash_tools(base)?;
        Ok(dag)
    }

    fn loaded(dag: &Dag) -> Result<&LoadedTool, String> {
        dag.nodes[0].agent.tools[0].loaded()
    }

    #[test]
    fn parses_every_field_and_the_defaults() -> TestResult {
        let dag = pipeline(&tool(""))?;
        assert_eq!(
            dag.nodes[0].agent.tools,
            [ToolSpec::new("t", "d", "t.wasm")]
        );
        let limits = &dag.nodes[0].agent.tools[0].limits;
        assert_eq!(limits.fuel, 5_000_000_000);
        assert_eq!((limits.memory_mib, limits.timeout_ms), (64, 2000));

        let dag = pipeline(&tool(
            ", folders = [\"data/prices\"], limits = { memory_mib = 128 }",
        ))?;
        let spec = &dag.nodes[0].agent.tools[0];
        assert_eq!(spec.folders, ["data/prices"]);
        assert_eq!(
            spec.limits,
            ToolLimits {
                memory_mib: 128,
                ..ToolLimits::default()
            }
        );
        assert!(matches!(
            pipeline(&tool(", network = true")),
            Err(ConfigError::Parse { .. })
        ));
        assert!(matches!(
            pipeline("{ name = \"t\", description = \"d\" }"),
            Err(ConfigError::Parse { .. })
        ));
        Ok(())
    }

    #[test]
    fn rejects_invalid_settings() {
        let long = "x".repeat(65);
        let named = |name: &str| {
            format!("{{ name = \"{name}\", description = \"d\", module = \"t.wasm\" }}")
        };
        let bad_name = "name must be 1 to 64 letters, digits, `_` and `-`";
        let cases = [
            (named(""), "", bad_name),
            (named("a b"), "a b", bad_name),
            (named(&long), &long, bad_name),
            (
                format!("{}, {}", tool(""), tool("")),
                "t",
                "another tool of the node has the same name",
            ),
            (
                "{ name = \"t\", description = \"d\", module = \"\" }".to_owned(),
                "t",
                "module must not be empty",
            ),
            (
                tool(", limits = { fuel = 0 }"),
                "t",
                "limits.fuel must be at least 1",
            ),
            (
                tool(", limits = { memory_mib = 0 }"),
                "t",
                "limits.memory_mib must be between 1 and 4096, got 0",
            ),
            (
                tool(", limits = { memory_mib = 4097 }"),
                "t",
                "limits.memory_mib must be between 1 and 4096, got 4097",
            ),
            (
                tool(", limits = { timeout_ms = 0 }"),
                "t",
                "limits.timeout_ms must be between 1 and 3600000, got 0",
            ),
            (
                tool(", limits = { timeout_ms = 3600001 }"),
                "t",
                "limits.timeout_ms must be between 1 and 3600000, got 3600001",
            ),
            (
                tool(", folders = [\"\"]"),
                "t",
                "a folder path must not be empty",
            ),
            (
                tool(", folders = [\"/etc\"]"),
                "t",
                "folder `/etc` must be relative to the pipeline file",
            ),
            (
                tool(", folders = ['a\\b']"),
                "t",
                "folder `a\\b` must use `/` as its separator",
            ),
            (
                tool(", folders = [\"a/b\", \"./a//b/\"]"),
                "t",
                "folder `./a//b/` is listed twice",
            ),
        ];
        for (tools, name, reason) in cases {
            assert_eq!(
                message(pipeline(&tools)),
                format!("node `a`: tool `{name}`: {reason}"),
                "{tools}"
            );
        }
        // The longest name is accepted, and so are the limits' upper bounds.
        assert_eq!(message(pipeline(&named(&"x".repeat(64)))), "");
        assert_eq!(
            message(pipeline(&tool(
                ", limits = { memory_mib = 4096, timeout_ms = 3600000 }"
            ))),
            ""
        );
    }

    #[test]
    fn loads_module_and_folder_hashes() -> TestResult {
        let dir = folder(&[("data/x", "1"), ("data/sub/y", "2")])?;
        let dag = load(dir.path(), &["./data/"])?;
        let tool = loaded(&dag)?;
        assert_eq!(tool.module, dir.path().join("t.wasm"));
        assert_eq!(tool.module_hash, crate::hash::sha256_hex("module"));
        assert_eq!(tool.folders.len(), 1);
        assert_eq!(tool.folders[0].path, "data");
        // The encoding is written out, so a change to it is noticed.
        let mut expected = Sha256::new();
        for (path, contents) in [("sub/y", "2"), ("x", "1")] {
            expected.update(b"F");
            expected.update((path.len() as u64).to_le_bytes());
            expected.update(path);
            expected.update(Sha256::digest(contents));
        }
        assert_eq!(tool.folders[0].hash, hex(&expected.finalize()));
        Ok(())
    }

    #[test]
    fn missing_files_name_the_path() -> TestResult {
        let dir = folder(&[("file", "x")])?;
        let result = load(dir.path(), &["ghost"]);
        assert!(
            matches!(&result, Err(ConfigError::ToolFile { path, .. }) if path.ends_with("ghost")),
            "{result:?}"
        );
        // A granted path that is a file.
        let result = load(dir.path(), &["file"]);
        assert!(
            matches!(result, Err(ConfigError::ToolFile { .. })),
            "{result:?}"
        );
        fs::remove_file(dir.path().join("t.wasm"))?;
        let result = load(dir.path(), &[]);
        assert_eq!(
            message(result),
            format!(
                "node `a`: tool `t`: could not read `{}`",
                dir.path().join("t.wasm").display()
            )
        );
        Ok(())
    }

    #[test]
    fn empty_directories_count() -> TestResult {
        let dir = folder(&[("data/x", "1")])?;
        let hash = |name: &str| hash_folder(&dir.path().join(name)).map_err(|e| format!("{e:?}"));
        let before = hash("data")?;
        fs::create_dir(dir.path().join("data/empty"))?;
        let with_empty = hash("data")?;
        assert_ne!(before, with_empty);
        // A directory that holds one is not itself recorded as empty.
        fs::create_dir(dir.path().join("data/empty/inner"))?;
        assert_ne!(with_empty, hash("data")?);
        Ok(())
    }

    #[test]
    fn nested_grants_are_refused() -> TestResult {
        let dir = folder(&[("data/prices/x", "1"), ("other/y", "2")])?;
        assert_eq!(
            message(load(dir.path(), &["data", "data/prices"])),
            "node `a`: tool `t`: folder `data/prices` is inside `data`"
        );
        assert_eq!(
            message(load(dir.path(), &["data/prices", "."])),
            "node `a`: tool `t`: folder `data/prices` is inside `.`"
        );
        assert_eq!(
            message(load(dir.path(), &["data", "other/../data"])),
            "node `a`: tool `t`: folders `data` and `other/../data` are the same folder"
        );
        assert_eq!(message(load(dir.path(), &["data", "other"])), "");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_recorded_by_target() -> TestResult {
        use std::os::unix::fs::symlink;
        let dir = folder(&[("data/x", "1"), ("data/y", "1"), ("outside", "secret")])?;
        let data = dir.path().join("data");
        let hash = || hash_folder(&data).map_err(|e| format!("{e:?}"));
        let link = data.join("link");
        symlink("x", &link)?;
        let to_x = hash()?;
        // The same contents behind another target give another hash.
        fs::remove_file(&link)?;
        symlink("y", &link)?;
        assert_ne!(to_x, hash()?);
        // A target outside, or one that does not exist, is not read.
        fs::remove_file(&link)?;
        symlink("../outside", &link)?;
        let outside = hash()?;
        fs::write(dir.path().join("outside"), "changed")?;
        assert_eq!(outside, hash()?);
        fs::remove_file(dir.path().join("outside"))?;
        assert_eq!(outside, hash()?);
        // A link to its own folder is not followed forever.
        symlink(".", data.join("self"))?;
        hash()?;
        // A granted folder may itself be a symlink.
        symlink("data", dir.path().join("alias"))?;
        let dag = load(dir.path(), &["alias"])?;
        let alias = loaded(&dag)?;
        assert_eq!(alias.folders[0].hash, hash()?);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_and_special_files_are_refused() -> TestResult {
        use std::os::unix::ffi::OsStringExt;
        let dir = folder(&[("a/x", "1"), ("b/y", "2")])?;
        fs::hard_link(dir.path().join("a/x"), dir.path().join("b/z"))?;
        assert_eq!(
            message(load(dir.path(), &["a", "b"])),
            "node `a`: tool `t`: `a/x` and `b/z` are hard links to the same file"
        );
        // The other name is outside what this tool can see.
        assert_eq!(message(load(dir.path(), &["a"])), "");
        fs::hard_link(dir.path().join("b/y"), dir.path().join("b/y2"))?;
        assert_eq!(
            message(load(dir.path(), &["b"])),
            "node `a`: tool `t`: `b/y` and `b/y2` are hard links to the same file"
        );

        let _socket = std::os::unix::net::UnixListener::bind(dir.path().join("a/socket"))?;
        let error = message(load(dir.path(), &["a"]));
        assert!(
            error.ends_with("a/socket` is not a file, folder or symlink"),
            "{error}"
        );
        fs::remove_file(dir.path().join("a/socket"))?;

        let name = std::ffi::OsString::from_vec(vec![b'n', 0xff]);
        // Some filesystems refuse such a name; then there is nothing to test.
        if fs::write(dir.path().join("a").join(name), "").is_ok() {
            let error = message(load(dir.path(), &["a"]));
            assert!(error.ends_with("is not UTF-8"), "{error}");
        }
        Ok(())
    }

    /// Files by path, in directories named so that they cannot clash with
    /// file names.
    fn tree() -> impl Strategy<Value = BTreeMap<String, Vec<u8>>> {
        proptest::collection::btree_map(
            "(d[a-c]/){0,2}f[a-e]",
            proptest::collection::vec(any::<u8>(), 0..8),
            1..6,
        )
    }

    fn write_tree<'a>(
        files: impl Iterator<Item = (&'a String, &'a Vec<u8>)>,
    ) -> std::io::Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        for (path, contents) in files {
            let path = dir.path().join(path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, contents)?;
        }
        Ok(dir)
    }

    fn hash_of(dir: &tempfile::TempDir) -> Result<String, TestCaseError> {
        hash_folder(dir.path()).map_err(|error| TestCaseError::fail(format!("{error:?}")))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn folder_hash_ignores_creation_order(files in tree()) {
            let forwards = write_tree(files.iter())?;
            let backwards = write_tree(files.iter().rev())?;
            prop_assert_eq!(hash_of(&forwards)?, hash_of(&backwards)?);
        }

        #[test]
        fn folder_hash_changes_with_path_byte_or_kind(
            files in tree(),
            pick in any::<proptest::sample::Index>(),
        ) {
            let dir = write_tree(files.iter())?;
            let before = hash_of(&dir)?;
            let paths: Vec<&String> = files.keys().collect();
            let path = dir.path().join(pick.get(&paths));

            // One byte more.
            let mut contents = fs::read(&path)?;
            contents.push(0);
            fs::write(&path, &contents)?;
            let longer = hash_of(&dir)?;
            prop_assert_ne!(&before, &longer);
            // One byte changed.
            if let Some(last) = contents.last_mut() {
                *last = 1;
            }
            fs::write(&path, &contents)?;
            prop_assert_ne!(&longer, &hash_of(&dir)?);
            contents.pop();
            fs::write(&path, &contents)?;
            prop_assert_eq!(&before, &hash_of(&dir)?);
            // Another path, which the generator never uses.
            let moved = path.with_file_name("moved");
            fs::rename(&path, &moved)?;
            prop_assert_ne!(&before, &hash_of(&dir)?);
            // Another kind at the same path: an empty directory.
            fs::remove_file(&moved)?;
            fs::create_dir(&path)?;
            prop_assert_ne!(&before, &hash_of(&dir)?);
        }

        #[test]
        fn cleaning_twice_is_cleaning_once(path in "[a./]{0,12}") {
            let once = clean(&path);
            prop_assert_eq!(clean(&once), once);
        }
    }
}
