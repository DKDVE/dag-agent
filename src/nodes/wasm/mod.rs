//! Runs WebAssembly tools in a sandbox (spec 07, Design 5).

mod agent;
mod host;

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::{oneshot, OnceCell};
use wasmtime::component::types::{ComponentItem, Type};
use wasmtime::component::{Component, InstancePre};
use wasmtime::{Config, Engine, Store, Trap, UpdateDeadline};
use wasmtime_wasi::I32Exit;

use crate::config::{LoadedFolder, ToolLimits, ToolSpec};
use crate::engine::{NodeError, ToolResult};
use crate::hash::sha256_hex;

pub(super) use agent::Toolbox;
use host::{Host, Stop};

/// Runs tools, each call in a WebAssembly sandbox of its own.
///
/// A tool has no network, clock, random numbers or environment, and can only
/// read the folders its [`ToolSpec`] grants. Clones share the compiled tools
/// and the count of calls, so a module is compiled once per run.
#[derive(Clone, Default)]
pub struct WasmTools {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    /// Locked only in synchronous code, never across an `.await`.
    state: Mutex<State>,
    calls: AtomicU64,
}

#[derive(Default)]
struct State {
    /// Created by the first tool.
    engine: Option<Engine>,
    /// Compiled tools by the SHA-256 of their `.wasm` file. Nodes that need
    /// the same one at the same time wait for a single compilation.
    modules: HashMap<String, Arc<OnceCell<InstancePre<Host>>>>,
}

impl fmt::Debug for WasmTools {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WasmTools")
            .field("calls", &self.calls())
            .finish_non_exhaustive()
    }
}

impl WasmTools {
    /// Creates a runner that has compiled nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns how many tool calls were started.
    pub fn calls(&self) -> u64 {
        self.inner.calls.load(Ordering::Relaxed)
    }

    /// Compiles `tools` unless that is done, so that a broken one is found
    /// before a model is asked anything.
    ///
    /// # Errors
    ///
    /// Returns [`NodeError::ValidationError`] if a `.wasm` file was not
    /// loaded ([`Dag::load_tools`](crate::config::Dag::load_tools)), changed
    /// since, or is not a component a tool can be.
    async fn prepare(&self, tools: &[ToolSpec]) -> Result<(), NodeError> {
        for tool in tools {
            self.module(tool).await?;
        }
        Ok(())
    }

    /// Calls `tool` with `input` and returns its result.
    ///
    /// Each call starts from a fresh instance, on a thread of its own rather
    /// than an async worker. Dropping the returned future stops the tool.
    ///
    /// # Errors
    ///
    /// - [`NodeError::BudgetExhausted`] if the tool exceeds its fuel or
    ///   memory limit.
    /// - [`NodeError::Timeout`] if it exceeds its time limit, counted from
    ///   when the call starts to run.
    /// - [`NodeError::ValidationError`] if it calls a function that is
    ///   denied, panics or exits, or cannot be compiled.
    pub async fn call(&self, tool: &ToolSpec, input: &str) -> Result<ToolResult, NodeError> {
        let module = self.module(tool).await?;
        let loaded = tool.loaded().map_err(NodeError::ValidationError)?;
        self.inner.calls.fetch_add(1, Ordering::Relaxed);

        let stop = StopOnDrop {
            engine: module.engine().clone(),
            flag: Arc::default(),
        };
        let (started, running) = oneshot::channel();
        // The thread may outlive this future, so it owns all it uses.
        let call = Call {
            module,
            folders: loaded.folders.clone(),
            limits: tool.limits.clone(),
            input: input.to_owned(),
            stop: Arc::clone(&stop.flag),
        };
        let task = tokio::task::spawn_blocking(move || {
            // Fails only if nobody waits any more; the flag then stops the call.
            let _ = started.send(());
            call.run()
        });
        // Fails only if the task ended without starting, which it reports.
        let _ = running.await;
        let limit = Duration::from_millis(tool.limits.timeout_ms);
        let result = match tokio::time::timeout(limit, task).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => return Err(failed(tool, error)),
            Err(_) => Err(Stop::Time.into()),
        };
        match result {
            Ok(Ok(output)) => Ok(ToolResult::Ok(output)),
            Ok(Err(message)) => Ok(ToolResult::Err(message)),
            Err(error) => Err(call_error(tool, &error)),
        }
    }

    /// Returns the compiled `tool`, compiling it if this is its first use.
    async fn module(&self, tool: &ToolSpec) -> Result<InstancePre<Host>, NodeError> {
        let loaded = tool.loaded().map_err(NodeError::ValidationError)?;
        let (engine, cell) = {
            let mut state = self.state()?;
            let engine = match &state.engine {
                Some(engine) => engine.clone(),
                None => {
                    let engine = new_engine().map_err(|error| failed(tool, error))?;
                    state.engine = Some(engine.clone());
                    engine
                }
            };
            let cell = state.modules.entry(loaded.module_hash.clone()).or_default();
            (engine, Arc::clone(cell))
        };
        let module = cell
            .get_or_try_init(|| async {
                let (path, hash) = (loaded.module.clone(), loaded.module_hash.clone());
                tokio::task::spawn_blocking(move || compile(&engine, &path, &hash))
                    .await
                    .map_err(|error| failed(tool, error))?
                    .map_err(|reason| {
                        NodeError::ValidationError(format!(
                            "tool `{}` cannot be used: {reason}",
                            tool.name
                        ))
                    })
            })
            .await?;
        Ok(module.clone())
    }

    fn state(&self) -> Result<MutexGuard<'_, State>, NodeError> {
        self.inner
            .state
            .lock()
            .map_err(|_| NodeError::ValidationError("the tool cache lock was poisoned".into()))
    }
}

/// Stops the call holding `flag` when dropped: at its time limit, or when the
/// node is cancelled. After a call has ended it does nothing.
struct StopOnDrop {
    engine: Engine,
    flag: Arc<AtomicBool>,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::SeqCst);
        // The call holds the flag until it ends.
        if Arc::strong_count(&self.flag) == 1 {
            return;
        }
        // Every running call now checks its own flag; the others go on.
        self.engine.increment_epoch();
        // A call that was checking its flag at this moment, because another
        // call was stopped, may have missed both the flag and the new epoch.
        // So this repeats until the call has ended. If no thread can be
        // started, the call's fuel limit still ends it.
        let (engine, flag) = (self.engine.clone(), Arc::clone(&self.flag));
        let _ = std::thread::Builder::new().spawn(move || {
            while Arc::strong_count(&flag) > 1 {
                std::thread::sleep(Duration::from_millis(10));
                engine.increment_epoch();
            }
        });
    }
}

/// One tool call, ready to run.
struct Call {
    module: InstancePre<Host>,
    folders: Vec<LoadedFolder>,
    limits: ToolLimits,
    input: String,
    stop: Arc<AtomicBool>,
}

impl Call {
    /// Runs the call on the current thread and returns what `run` returned.
    fn run(self) -> wasmtime::Result<Result<String, String>> {
        let Self {
            module,
            folders,
            limits,
            input,
            stop,
        } = self;
        let host = Host::new(&folders, limits.memory_mib)?;
        let mut store = Store::new(module.engine(), host);
        store.limiter(Host::memory);
        store.set_fuel(limits.fuel)?;
        let flag = Arc::clone(&stop);
        store.epoch_deadline_callback(move |_| {
            if flag.load(Ordering::SeqCst) {
                Err(Stop::Time.into())
            } else {
                #[cfg(test)]
                tests::pause_after_flag_check();
                Ok(UpdateDeadline::Continue(1))
            }
        });
        store.set_epoch_deadline(1);
        // A stop before the deadline was set would otherwise be missed; one
        // after it passes the deadline.
        if stop.load(Ordering::SeqCst) {
            return Err(Stop::Time.into());
        }
        let instance = module.instantiate(&mut store)?;
        let run =
            instance.get_typed_func::<(&str,), (Result<String, String>,)>(&mut store, "run")?;
        let (result,) = run.call(&mut store, (&input,))?;
        Ok(result)
    }
}

/// Creates the engine: calls are bounded and can be stopped, and the same
/// call gives the same result on every machine.
fn new_engine() -> wasmtime::Result<Engine> {
    let mut config = Config::new();
    config
        .consume_fuel(true)
        .epoch_interruption(true)
        .cranelift_nan_canonicalization(true)
        .wasm_relaxed_simd(false);
    Engine::new(&config)
}

/// Compiles and links the component at `path`, whose SHA-256 must be `hash`;
/// on failure returns why it cannot be a tool.
fn compile(engine: &Engine, path: &Path, hash: &str) -> Result<InstancePre<Host>, String> {
    let bytes = std::fs::read(path)
        .map_err(|error| format!("could not read `{}`: {error}", path.display()))?;
    // The bytes that are compiled are the ones whose hash is in the key.
    if sha256_hex(&bytes) != hash {
        return Err(format!(
            "`{}` changed since the pipeline was loaded; load it again",
            path.display()
        ));
    }
    let component = Component::from_binary(engine, &bytes)
        .map_err(|error| format!("`{}` is not a valid component: {error:#}", path.display()))?;
    if !exports_run(engine, &component) {
        return Err(format!(
            "`{}` does not export `run: func(input: string) -> result<string, string>`",
            path.display()
        ));
    }
    host::linker(engine, &component)
        .and_then(|linker| linker.instantiate_pre(&component))
        .map_err(|error| format!("{error:#}"))
}

/// Whether `component` exports `run` with the type of the WIT world `tool`.
fn exports_run(engine: &Engine, component: &Component) -> bool {
    let ty = component.component_type();
    let Some(export) = ty.get_export(engine, "run") else {
        return false;
    };
    let ComponentItem::ComponentFunc(run) = export.ty else {
        return false;
    };
    let params: Vec<Type> = run.params().map(|(_, ty)| ty).collect();
    let results: Vec<Type> = run.results().collect();
    let string_result = |ty: &Type| {
        matches!(ty, Type::Result(result)
            if result.ok() == Some(Type::String) && result.err() == Some(Type::String))
    };
    !run.async_()
        && params == [Type::String]
        && matches!(results.as_slice(), [ty] if string_result(ty))
}

/// Maps a call that did not return to the error its node fails with.
fn call_error(tool: &ToolSpec, error: &wasmtime::Error) -> NodeError {
    let (name, limits) = (&tool.name, &tool.limits);
    if let Some(stop) = error.downcast_ref::<Stop>() {
        return match stop {
            Stop::Memory => NodeError::BudgetExhausted(format!(
                "tool `{name}` exceeded its memory limit of {} MiB",
                limits.memory_mib
            )),
            Stop::Time => NodeError::Timeout(format!(
                "tool `{name}` exceeded its time limit of {} ms",
                limits.timeout_ms
            )),
            Stop::Denied(_) => failed(tool, stop),
        };
    }
    if let Some(I32Exit(code)) = error.downcast_ref::<I32Exit>() {
        return failed(tool, format!("it exited with code {code}"));
    }
    if error.downcast_ref::<Trap>() == Some(&Trap::OutOfFuel) {
        return NodeError::BudgetExhausted(format!(
            "tool `{name}` exceeded its fuel limit of {}",
            limits.fuel
        ));
    }
    // The outer messages are a backtrace.
    failed(tool, error.root_cause())
}

/// The error of a node whose tool broke for the reason `cause`.
fn failed(tool: &ToolSpec, cause: impl fmt::Display) -> NodeError {
    NodeError::ValidationError(format!("tool `{}` failed: {cause}", tool.name))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::config::Dag;

    /// Makes every call pause between checking its flag and setting its next
    /// deadline, the moment at which it could miss its stop.
    static PAUSE: AtomicBool = AtomicBool::new(false);

    pub(super) fn pause_after_flag_check() {
        if PAUSE.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Each stop interrupts the other calls too. One that is checking its own
    /// flag just then must still see its own stop, which comes right after.
    #[tokio::test]
    async fn calls_stopped_together_all_stop() {
        const LIMIT: Duration = Duration::from_secs(10);
        let toml = r#"
            [[nodes]]
            id = "a"
            model = "openai:auto"
            preamble = "p"
            [[nodes.tools]]
            name = "probe"
            description = "d"
            module = "probe.wasm"
            limits = { fuel = 1_000_000_000_000_000, timeout_ms = 60000 }
        "#;
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tools");
        let mut dag = Dag::parse(toml, Path::new("p.toml")).unwrap();
        dag.load_tools(&fixtures).unwrap();
        let tool = Arc::new(dag.nodes.remove(0).agent.tools.remove(0));
        let tools = WasmTools::new();
        tools.call(&tool, "echo").await.unwrap();

        PAUSE.store(true, Ordering::SeqCst);
        let elapsed = tokio::task::spawn_blocking(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                for _ in 0..5 {
                    let calls: Vec<_> = (0..8)
                        .map(|_| {
                            let (tools, tool) = (tools.clone(), Arc::clone(&tool));
                            tokio::spawn(async move { tools.call(&tool, "loop").await })
                        })
                        .collect();
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    calls.iter().for_each(|call| call.abort());
                }
            });
            // Waits for the threads running the calls, but not for ever.
            let cancelled = Instant::now();
            runtime.shutdown_timeout(LIMIT);
            cancelled.elapsed()
        })
        .await
        .unwrap();
        PAUSE.store(false, Ordering::SeqCst);
        assert!(elapsed < LIMIT, "a stopped call was still running");
    }
}
