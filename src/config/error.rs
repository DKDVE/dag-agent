//! Errors produced while loading and validating a pipeline configuration.

use std::path::PathBuf;

use thiserror::Error;

/// Reasons a pipeline configuration can fail to load.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// The configuration file could not be read.
    #[error("failed to read config file `{}`", path.display())]
    Io {
        /// Path of the file that could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },

    /// The configuration file is not valid TOML or does not match the schema.
    #[error("failed to parse config file `{}`", path.display())]
    Parse {
        /// Path of the file that could not be parsed.
        path: PathBuf,
        /// Underlying TOML error, boxed to keep the `Result` small.
        source: Box<toml::de::Error>,
    },

    /// A generated pipeline has no nodes.
    #[error("pipeline has no nodes")]
    Empty,

    /// A generated pipeline has more nodes than the planner allows.
    #[error("planner returned {count} nodes; maximum is {max}")]
    TooManyNodes {
        /// Number of nodes in the pipeline.
        count: usize,
        /// Largest number of nodes allowed.
        max: usize,
    },

    /// Two or more nodes share the same ID.
    #[error("duplicate node ID `{id}`")]
    DuplicateNodeId {
        /// The repeated ID.
        id: String,
    },

    /// A node's model is not of the form `openai:<model-name>`.
    #[error("node `{node}`: unsupported model prefix `{prefix}` (expected 'openai:')")]
    ValidationError {
        /// Node with the invalid model.
        node: String,
        /// Text before the first colon, or the whole model string if it has none.
        prefix: String,
    },

    /// A node lists an input that is not the ID of any node.
    #[error("node `{node}` references unknown input `{input}`")]
    UnknownInput {
        /// Node containing the bad reference.
        node: String,
        /// The ID that does not exist.
        input: String,
    },

    /// The node inputs form a cycle, so no execution order exists.
    #[error("cycle detected: {}", path.join(" -> "))]
    CycleDetected {
        /// Node IDs along the cycle in data-flow order; first and last are equal.
        path: Vec<String>,
    },

    /// A provider setting is out of range.
    #[error("provider `{provider}`: {reason}")]
    InvalidProvider {
        /// Name of the provider; `default` for the `[provider]` section.
        provider: String,
        /// What is wrong with the setting.
        reason: String,
    },

    /// A generated pipeline sets a provider section, which only a person may
    /// add.
    #[error(
        "generated pipelines may not set {section}; add the {section} section to the saved file by hand"
    )]
    GeneratedProvider {
        /// The section, `[provider]` or `[providers.<name>]`.
        section: &'static str,
    },

    /// A refined pipeline sets a provider setting, which is kept from the
    /// file being refined.
    #[error(
        "a refined pipeline may not set {section}; the original file's provider settings are kept"
    )]
    ProviderInRefinement {
        /// The setting: `[provider]`, `[providers.<name>]` or
        /// `default_provider`.
        section: &'static str,
    },

    /// The file has both the `[provider]` shorthand and `[providers.<name>]`
    /// tables.
    #[error("use either [provider] or [providers.<name>], not both")]
    ConflictingProviderSections,

    /// Several providers are defined and `default_provider` is absent.
    #[error("default_provider is required when several providers are defined ({})", defined.join(", "))]
    MissingDefaultProvider {
        /// Names of the defined providers, in name order.
        defined: Vec<String>,
    },

    /// A setting names a provider that is not defined.
    #[error("{setting} names undefined provider `{name}`")]
    UnknownProvider {
        /// The setting, e.g. `default_provider` or ``node `a`: providers``.
        setting: String,
        /// The name that is not defined.
        name: String,
    },

    /// A node's `providers` list or `model_overrides` table is inconsistent.
    #[error("node `{node}`: {reason}")]
    InvalidRoute {
        /// ID of the node.
        node: String,
        /// What is wrong.
        reason: String,
    },

    /// The pipeline has a tool, and this build cannot run tools.
    #[error(
        "node `{node}`: tool `{tool}` needs the `wasm-tools` feature; rebuild with `--features wasm-tools`"
    )]
    ToolsUnavailable {
        /// ID of the first node with a tool.
        node: String,
        /// Name of its first tool.
        tool: String,
    },

    /// A tool's settings or granted folders are not usable.
    #[error("node `{node}`: tool `{tool}`: {reason}")]
    InvalidTool {
        /// ID of the node.
        node: String,
        /// Name of the tool.
        tool: String,
        /// What is wrong.
        reason: String,
    },

    /// A tool's `.wasm` file or a file of a granted folder could not be read.
    #[error("node `{node}`: tool `{tool}`: could not read `{}`", path.display())]
    ToolFile {
        /// ID of the node.
        node: String,
        /// Name of the tool.
        tool: String,
        /// The file or folder that could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },

    /// The files of a granted folder hold too much.
    #[error(
        "node `{node}`: tool `{tool}`: the files of folder `{folder}` total more than {limit} bytes (50 MiB)"
    )]
    FolderTooLarge {
        /// ID of the node.
        node: String,
        /// Name of the tool.
        tool: String,
        /// The folder, as declared.
        folder: String,
        /// Most bytes a folder may hold.
        limit: u64,
    },

    /// A generated pipeline has a tool, or a refined one has a tool its node
    /// did not have. Only a person may add tools.
    #[error(
        "node `{node}`: tool `{tool}`: generated pipelines may not add or change tools; add them to the saved file by hand"
    )]
    GeneratedTool {
        /// ID of the node.
        node: String,
        /// Name of the tool.
        tool: String,
    },
}
