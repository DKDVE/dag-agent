//! Deterministic multi-agent DAG runtime.
//!
//! A pipeline is a set of LLM agent nodes whose inputs form a directed acyclic
//! graph. The runtime orders the nodes into layers, runs each layer
//! concurrently, and records every response so a run can be replayed byte for
//! byte.
//!
//! # Stability
//!
//! This library API is **unstable while the version is 0.x**: any 0.x release
//! may change it in a breaking way. The `dag-agent` command-line tool is the
//! main product; the library exposes what it is built from.
//!
//! # Modules
//!
//! - [`config`]: parse and validate a pipeline file ([`config::Dag`]).
//! - [`engine`]: topological sort and concurrent execution
//!   ([`engine::topological_sort`], [`engine::execute`], [`engine::NodeExecutor`]).
//! - [`nodes`]: executors, live ([`nodes::RigNodeExecutor`]) and canned
//!   ([`nodes::MockNodeExecutor`]).
//! - [`replay`]: the response cache that records and replays runs
//!   ([`replay::ResponseCache`]).
//! - [`state`]: state shared by every node of a run ([`state::RunContext`]).
//!
//! # Example
//!
//! Run a two-node pipeline with canned outputs, without calling an LLM:
//!
//! ```
//! use std::path::Path;
//! use dag_agent::config::Dag;
//! use dag_agent::engine::{execute, topological_sort};
//! use dag_agent::nodes::MockNodeExecutor;
//! use dag_agent::state::RunContext;
//!
//! # tokio::runtime::Runtime::new().unwrap().block_on(async {
//! let text = r#"
//! [[nodes]]
//! id = "researcher"
//! model = "openai:auto"
//! preamble = "Summarize the topic."
//!
//! [[nodes]]
//! id = "writer"
//! model = "openai:auto"
//! preamble = "Draft an article."
//! inputs = ["researcher"]
//! "#;
//! let dag = Dag::parse(text, Path::new("pipeline.toml")).unwrap();
//! let layers = topological_sort(&dag.nodes).unwrap();
//! let executor = MockNodeExecutor::new([("researcher", "notes"), ("writer", "article")]);
//! let outputs = execute(&layers, &executor, &RunContext::default()).await.unwrap();
//! assert_eq!(outputs[1].output, "article");
//! # });
//! ```
//!
//! The planner (`dag-agent plan`) is part of the command-line tool, not of
//! this library. So is the terminal UI (`dag-agent --ui`).

#![warn(missing_docs)]

pub mod config;
pub mod engine;
mod hash;
pub mod nodes;
pub mod replay;
pub mod state;

/// These doctests guard spec 06, AC7: the planner and the terminal UI are not
/// part of the library. They are here, in a module that only `cargo test --doc`
/// compiles, so that the public documentation does not show them.
///
/// ```compile_fail
/// use dag_agent::planner;
/// ```
///
/// ```compile_fail
/// use dag_agent::ui;
/// ```
#[cfg(doctest)]
mod api_boundary {}
