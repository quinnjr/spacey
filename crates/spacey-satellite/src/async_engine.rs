//! Asynchronous JavaScript engine APIs.
//!
//! A [`Context`](crate::Context) belongs to one thread, so [`AsyncEngine`]
//! keeps an [`Engine`] on a thread of its own and talks to it over
//! channels: its methods queue a script and await the result without
//! blocking the async executor. Results cross threads as [`OwnedValue`]s.
//!
//! # Example
//!
//! ```
//! use spacey_satellite::{AsyncEngine, OwnedValue};
//!
//! # tokio::runtime::Runtime::new().unwrap().block_on(async {
//! let engine = AsyncEngine::new();
//! engine.eval("var x = 40;").await.unwrap();
//! assert_eq!(engine.eval("x + 2;").await.unwrap(), OwnedValue::Number(42.0));
//! # });
//! ```

#[cfg(feature = "async")]
use tokio::fs;
#[cfg(feature = "async")]
use tokio::sync::oneshot;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};
use std::thread::JoinHandle;

use crate::compiler::Compiler;
use crate::parser::Parser;
use crate::{Engine, Error, InterruptHandle, SourceMode, file_module_loader};

pub use crate::OwnedValue;

/// A script for the engine thread to run.
struct Job {
    /// Identifies the job for cancellation; never 0.
    id: u64,
    source: String,
    /// The origin name for error reports.
    name: String,
    /// Whether the source is a module, run with the file module loader
    /// unless the engine has a loader.
    module: bool,
    reply: oneshot::Sender<Result<OwnedValue, Error>>,
}

/// An asynchronous JavaScript engine.
///
/// It owns an [`Engine`] on a dedicated thread. Scripts run one at a time,
/// in the order they were queued, and share the engine's global state.
/// Awaiting a result does not block the async executor.
///
/// # Cancellation
///
/// Dropping an `eval` future before it completes cancels its script: if
/// the script has not started, it never runs; if it is running, it is
/// interrupted through the engine's [`InterruptHandle`] (as
/// [`AsyncEngine::interrupt_handle`] would), so the engine is free for the
/// next script. A script already finished is not undone. With an interrupt
/// handler set on the engine's context, the handler decides, as for any
/// interrupt. A request from [`AsyncEngine::interrupt_handle`] that arrives
/// in the same instant as a cancellation may be cleared along with it; it
/// would have stopped the cancelled script anyway.
///
/// # Blocking
///
/// [`AsyncEngine::new`] blocks briefly (about a millisecond) while the
/// thread creates the context. Dropping the engine terminates the script
/// that is running, if any, discards the scripts still queued and joins
/// the thread; it blocks until the running script reaches its next
/// safepoint (a loop iteration or a call), which is normally immediate.
///
/// # Examples
///
/// ```
/// use spacey_satellite::{AsyncEngine, OwnedValue};
///
/// fn assert_send_sync<T: Send + Sync>() {}
/// assert_send_sync::<AsyncEngine>();
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let engine = AsyncEngine::new();
/// let v = engine.eval("'a' + 'b';").await.unwrap();
/// assert_eq!(v, OwnedValue::String("ab".into()));
/// # });
/// ```
#[cfg(feature = "async")]
pub struct AsyncEngine {
    /// Queues scripts for the engine thread; `None` once dropping.
    jobs: Option<mpsc::Sender<Job>>,
    interrupt: InterruptHandle,
    /// Set when dropping: the thread discards queued scripts.
    closing: Arc<AtomicBool>,
    /// Which job runs and which one was cancelled while running.
    running: Arc<Mutex<Running>>,
    /// The id of the next job.
    next_id: AtomicU64,
    thread: Option<JoinHandle<()>>,
}

/// The job the engine thread is running, shared with the futures waiting
/// for jobs so that a cancelled one can interrupt its own script only.
#[derive(Default)]
struct Running {
    /// The id of the running job; 0 when none runs.
    job: u64,
    /// The id of a running job whose future was dropped and which was
    /// interrupted for that reason; 0 if none.
    cancelled: u64,
}

/// Cancels a job when the future waiting for it is dropped early.
struct CancelGuard<'a> {
    id: u64,
    running: &'a Mutex<Running>,
    interrupt: &'a InterruptHandle,
    /// The job's reply channel, owned here so that it is closed before
    /// the running state is checked.
    result: oneshot::Receiver<Result<OwnedValue, Error>>,
    done: bool,
}

impl Drop for CancelGuard<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        // Close the reply channel first, then check under the lock. The
        // thread marks a job running and checks the channel in one
        // critical section, so either it sees the channel closed and
        // skips the job, or this sees the job running and interrupts it.
        // The lock also keeps the request from reaching a later job: the
        // thread takes it when the job ends and drops a request made for it.
        self.result.close();
        let mut running = lock(self.running);
        if running.job == self.id {
            running.cancelled = self.id;
            self.interrupt.request();
        }
    }
}

#[cfg(feature = "async")]
impl AsyncEngine {
    /// Creates an engine and starts its thread. It waits for the thread to
    /// create the engine's context, which takes about a millisecond.
    ///
    /// # Panics
    ///
    /// Panics if the operating system cannot start a thread.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::AsyncEngine;
    ///
    /// let engine = AsyncEngine::new();
    /// drop(engine);
    /// ```
    pub fn new() -> Self {
        Self::with_setup(|_| {})
    }

    /// Creates an engine as [`AsyncEngine::new`] does, running `setup` on
    /// it on its thread first, to configure it (see
    /// [`Engine::set_unhandled_rejection_errors`], say).
    ///
    /// # Panics
    ///
    /// Panics if the operating system cannot start a thread.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{AsyncEngine, Error};
    ///
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// let engine = AsyncEngine::with_setup(|e| e.set_unhandled_rejection_errors(true));
    /// assert_eq!(
    ///     engine.eval("Promise.reject(3);").await,
    ///     Err(Error::UnhandledRejection("3".to_owned()))
    /// );
    /// # });
    /// ```
    pub fn with_setup(setup: impl FnOnce(&mut Engine) + Send + 'static) -> Self {
        let (jobs, queue) = mpsc::channel::<Job>();
        let (handle_tx, handle_rx) = mpsc::channel();
        let closing = Arc::new(AtomicBool::new(false));
        let thread_closing = Arc::clone(&closing);
        let running = Arc::new(Mutex::new(Running::default()));
        let thread_running = Arc::clone(&running);
        let thread = std::thread::Builder::new()
            .name("spacey-engine".to_owned())
            .spawn(move || {
                let mut engine = Engine::new();
                setup(&mut engine);
                let _ = handle_tx.send(engine.context().interrupt_handle());

                for job in queue {
                    if job.reply.is_closed() {
                        // Cancelled before it started.
                        continue;
                    }
                    if thread_closing.load(Ordering::Acquire) {
                        let _ = job.reply.send(Err(Error::Terminated));
                        continue;
                    }
                    {
                        // Mark the job running and re-check its channel in
                        // one critical section (see `CancelGuard::drop`).
                        let mut running = lock(&thread_running);
                        if job.reply.is_closed() {
                            continue;
                        }
                        running.job = job.id;
                    }
                    let result = run_job(&mut engine, &job);
                    {
                        let mut running = lock(&thread_running);
                        running.job = 0;
                        if running.cancelled == job.id {
                            // The script may have ended before seeing the
                            // cancelling request: keep it from the next one.
                            running.cancelled = 0;
                            engine.context().clear_interrupt();
                        }
                    }
                    // The caller may have stopped waiting.
                    let _ = job.reply.send(result);
                }
            })
            .expect("failed to start the engine thread");
        let interrupt = handle_rx
            .recv()
            .expect("the engine thread sends its interrupt handle");
        Self {
            jobs: Some(jobs),
            interrupt,
            closing,
            running,
            next_id: AtomicU64::new(1),
            thread: Some(thread),
        }
    }

    /// Evaluates JavaScript source code as global code on the engine
    /// thread and returns its completion value.
    ///
    /// Dropping the returned future before it completes cancels the
    /// script (see [Cancellation](AsyncEngine#cancellation)).
    ///
    /// # Errors
    ///
    /// As [`Engine::eval`]; [`Error::InternalError`] if the engine thread
    /// has stopped (after a panic in a native function, say).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{AsyncEngine, Error, OwnedValue};
    ///
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// let engine = AsyncEngine::new();
    /// assert_eq!(engine.eval("1 + 2;").await, Ok(OwnedValue::Number(3.0)));
    /// assert!(matches!(engine.eval("var = 5;").await, Err(Error::SyntaxError(_))));
    /// # });
    /// ```
    pub async fn eval(&self, source: &str) -> Result<OwnedValue, Error> {
        self.submit(source.to_owned(), "<eval>".to_owned(), false)
            .await
    }

    /// Evaluates a JavaScript file. The file is read with tokio's async
    /// file I/O, then run as [`AsyncEngine::eval`] does, named by its path
    /// in error reports.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, otherwise as
    /// [`AsyncEngine::eval`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{AsyncEngine, Error};
    ///
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// let engine = AsyncEngine::new();
    /// let r = engine.eval_file("/no/such/script.js").await;
    /// assert!(matches!(r, Err(Error::Io(_))));
    /// # });
    /// ```
    pub async fn eval_file(&self, path: impl AsRef<Path>) -> Result<OwnedValue, Error> {
        let path = path.as_ref();
        if path.extension().and_then(|e| e.to_str()) == Some("mjs") {
            return self.eval_file_module(path).await;
        }
        let source = fs::read_to_string(path)
            .await
            .map_err(|e| Error::Io(format!("Failed to read {}: {}", path.display(), e)))?;
        self.submit(source, path.display().to_string(), false).await
    }

    /// Evaluates the file at `path` as a module on the engine thread (see
    /// [`Engine::eval_file_module`]) and returns its namespace object.
    /// `eval_file` runs a `.mjs` file this way.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read, otherwise as
    /// [`Engine::eval_module`].
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{AsyncEngine, Error};
    ///
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// let engine = AsyncEngine::new();
    /// let r = engine.eval_file_module("/no/such/module.mjs").await;
    /// assert!(matches!(r, Err(Error::Io(_))));
    /// # });
    /// ```
    pub async fn eval_file_module(&self, path: impl AsRef<Path>) -> Result<OwnedValue, Error> {
        let path = path.as_ref();
        let failed =
            |e: std::io::Error| Error::Io(format!("Failed to read {}: {}", path.display(), e));
        let canonical = fs::canonicalize(path).await.map_err(failed)?;
        let source = fs::read_to_string(&canonical).await.map_err(failed)?;
        self.submit(source, canonical.display().to_string(), true)
            .await
    }

    /// Evaluates several JavaScript files: they are read concurrently and
    /// each runs as soon as it has been read, so they run in the order
    /// their reads finish. The results are in the order of `paths`.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::AsyncEngine;
    ///
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// let engine = AsyncEngine::new();
    /// let results = engine.eval_files(&["/no/such/a.js", "/no/such/b.js"]).await;
    /// assert_eq!(results.len(), 2);
    /// assert!(results.iter().all(|r| r.is_err()));
    /// # });
    /// ```
    pub async fn eval_files(&self, paths: &[impl AsRef<Path>]) -> Vec<Result<OwnedValue, Error>> {
        let futures: Vec<_> = paths.iter().map(|p| self.eval_file(p)).collect();

        futures::future::join_all(futures).await
    }

    /// Evaluates several JavaScript files one after another, in the order
    /// of `paths`, each read only when the previous one has run.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::AsyncEngine;
    ///
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// let engine = AsyncEngine::new();
    /// let results = engine.eval_files_ordered(&["/no/such/a.js"]).await;
    /// assert!(results[0].is_err());
    /// # });
    /// ```
    pub async fn eval_files_ordered(
        &self,
        paths: &[impl AsRef<Path>],
    ) -> Vec<Result<OwnedValue, Error>> {
        let mut results = Vec::with_capacity(paths.len());
        for path in paths {
            results.push(self.eval_file(path).await);
        }
        results
    }

    /// A handle that interrupts the engine's running script from any
    /// thread (see [`InterruptHandle`]): with no interrupt handler, the
    /// script is terminated and its `eval` returns [`Error::Terminated`]. A
    /// request made while no script runs terminates the next one.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::{AsyncEngine, Error};
    ///
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// let engine = AsyncEngine::new();
    /// engine.interrupt_handle().request();
    /// assert_eq!(engine.eval("while (true) {}").await, Err(Error::Terminated));
    /// # });
    /// ```
    pub fn interrupt_handle(&self) -> InterruptHandle {
        self.interrupt.clone()
    }

    /// Queues a script and waits for its result.
    async fn submit(
        &self,
        source: String,
        name: String,
        module: bool,
    ) -> Result<OwnedValue, Error> {
        let stopped = || Error::InternalError("the engine thread has stopped".to_owned());
        let (reply, result) = oneshot::channel();
        let jobs = self.jobs.as_ref().ok_or_else(stopped)?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut guard = CancelGuard {
            id,
            running: &self.running,
            interrupt: &self.interrupt,
            result,
            done: false,
        };
        jobs.send(Job {
            id,
            source,
            name,
            module,
            reply,
        })
        .map_err(|_| stopped())?;
        let result = (&mut guard.result).await;
        guard.done = true;
        result.map_err(|_| stopped())?
    }
}

/// Locks the shared running state, ignoring poisoning (the state stays
/// consistent: each update is a single field store).
fn lock(m: &Mutex<Running>) -> std::sync::MutexGuard<'_, Running> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs one script on the engine thread.
fn run_job(engine: &mut Engine, job: &Job) -> Result<OwnedValue, Error> {
    if !job.module {
        return engine.run(&job.source, &job.name, SourceMode::Script);
    }
    if engine.context.module_loader.is_none() {
        engine.set_module_loader(file_module_loader());
    }
    engine.run(&job.source, &job.name, SourceMode::Module)
}

#[cfg(feature = "async")]
impl Default for AsyncEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "async")]
impl Drop for AsyncEngine {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        // Terminates a running script; harmless if none runs, since the
        // thread then exits without running another.
        self.interrupt.request();
        // Closing the queue ends the thread's loop.
        drop(self.jobs.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A thread pool that parses and compiles JavaScript sources in parallel.
///
/// # Examples
///
/// ```
/// use spacey_satellite::ParallelExecutor;
///
/// let executor = ParallelExecutor::with_threads(2);
/// let results = executor.compile_parallel(&["1 + 2;", "var = ;"]);
/// assert!(results[0].is_ok());
/// assert!(results[1].is_err());
/// ```
#[cfg(all(feature = "async", feature = "parallel"))]
pub struct ParallelExecutor {
    /// Thread pool for CPU-bound work
    pool: rayon::ThreadPool,
}

#[cfg(all(feature = "async", feature = "parallel"))]
impl ParallelExecutor {
    /// Creates a new parallel executor with the default number of threads.
    ///
    /// # Panics
    ///
    /// Panics if the thread pool cannot be created.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::ParallelExecutor;
    ///
    /// let executor = ParallelExecutor::new();
    /// assert_eq!(executor.parse_parallel(&["1;"]).len(), 1);
    /// ```
    pub fn new() -> Self {
        Self {
            pool: rayon::ThreadPoolBuilder::new()
                .build()
                .expect("Failed to create thread pool"),
        }
    }

    /// Creates a parallel executor with a specific number of threads.
    ///
    /// # Panics
    ///
    /// Panics if the thread pool cannot be created.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::ParallelExecutor;
    ///
    /// let executor = ParallelExecutor::with_threads(1);
    /// assert_eq!(executor.compile_parallel(&["1;"]).len(), 1);
    /// ```
    pub fn with_threads(num_threads: usize) -> Self {
        Self {
            pool: rayon::ThreadPoolBuilder::new()
                .num_threads(num_threads)
                .build()
                .expect("Failed to create thread pool"),
        }
    }

    /// Compiles multiple source files in parallel.
    ///
    /// Returns compiled bytecode for each source.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::ParallelExecutor;
    ///
    /// let results = ParallelExecutor::new().compile_parallel(&["let x = 1;", "var = 2;"]);
    /// assert!(results[0].is_ok() && results[1].is_err());
    /// ```
    pub fn compile_parallel(
        &self,
        sources: &[&str],
    ) -> Vec<Result<crate::compiler::Bytecode, Error>> {
        use rayon::prelude::*;

        self.pool.install(|| {
            sources
                .par_iter()
                .map(|source| {
                    let mut parser = Parser::new(source);
                    let ast = parser.parse_program()?;
                    let mut compiler = Compiler::new();
                    compiler.compile(&ast)
                })
                .collect()
        })
    }

    /// Parses multiple source files in parallel.
    ///
    /// Returns ASTs for each source.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::ParallelExecutor;
    ///
    /// let results = ParallelExecutor::new().parse_parallel(&["1 + 2;", "let = ;"]);
    /// assert!(results[0].is_ok() && results[1].is_err());
    /// ```
    pub fn parse_parallel(&self, sources: &[&str]) -> Vec<Result<crate::ast::Program, Error>> {
        use rayon::prelude::*;

        self.pool.install(|| {
            sources
                .par_iter()
                .map(|source| {
                    let mut parser = Parser::new(source);
                    parser.parse_program()
                })
                .collect()
        })
    }
}

#[cfg(all(feature = "async", feature = "parallel"))]
impl Default for ParallelExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(all(test, feature = "async"))]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn test_async_engine_new() {
        let _engine = AsyncEngine::new();
        // Engine should be created successfully
    }

    #[tokio::test]
    async fn test_async_engine_default() {
        let _engine = AsyncEngine::default();
        // Engine should be created successfully
    }

    #[tokio::test]
    async fn test_async_eval_file_runs_mjs_as_module() {
        let dir = std::env::temp_dir().join(format!("spacey-async-modules-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let main = dir.join("main.mjs");
        tokio::fs::write(&main, "import { v } from './dep.mjs'; report.v = v;")
            .await
            .unwrap();
        tokio::fs::write(dir.join("dep.mjs"), "export let v = 7;")
            .await
            .unwrap();
        let engine = AsyncEngine::new();
        engine.eval("var report = {};").await.unwrap();
        assert!(engine.eval_file(&main).await.is_ok());
        assert_eq!(
            engine.eval("report.v;").await.unwrap(),
            OwnedValue::Number(7.0)
        );
        // A module error is reported like a script's.
        let bad = dir.join("bad.js");
        tokio::fs::write(&bad, "export { nothing };").await.unwrap();
        assert!(matches!(
            engine.eval_file_module(&bad).await,
            Err(Error::SyntaxError(_))
        ));
        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[tokio::test]
    async fn test_async_eval() {
        let engine = AsyncEngine::new();
        let result = engine.eval("1 + 2;").await.unwrap();
        assert_eq!(result, OwnedValue::Number(3.0));
    }

    #[tokio::test]
    async fn test_async_eval_string() {
        let engine = AsyncEngine::new();
        let result = engine.eval("\"hello\";").await.unwrap();
        assert_eq!(result, OwnedValue::String("hello".to_owned()));
    }

    #[tokio::test]
    async fn test_async_eval_number() {
        let engine = AsyncEngine::new();
        let result = engine.eval("42;").await.unwrap();
        assert_eq!(result, OwnedValue::Number(42.0));
    }

    #[tokio::test]
    async fn test_async_eval_boolean() {
        let engine = AsyncEngine::new();
        assert_eq!(
            engine.eval("true;").await.unwrap(),
            OwnedValue::Boolean(true)
        );
        assert_eq!(
            engine.eval("false;").await.unwrap(),
            OwnedValue::Boolean(false)
        );
    }

    #[tokio::test]
    async fn test_async_eval_null() {
        let engine = AsyncEngine::new();
        let result = engine.eval("null;").await.unwrap();
        assert_eq!(result, OwnedValue::Null);
    }

    #[tokio::test]
    async fn test_async_eval_variable() {
        let engine = AsyncEngine::new();
        let result = engine.eval("let x = 5; x;").await.unwrap();
        assert_eq!(result, OwnedValue::Number(5.0));
    }

    #[tokio::test]
    async fn test_async_eval_arithmetic() {
        let engine = AsyncEngine::new();
        assert_eq!(
            engine.eval("10 - 3;").await.unwrap(),
            OwnedValue::Number(7.0)
        );
        assert_eq!(
            engine.eval("4 * 5;").await.unwrap(),
            OwnedValue::Number(20.0)
        );
        assert_eq!(
            engine.eval("15 / 3;").await.unwrap(),
            OwnedValue::Number(5.0)
        );
    }

    #[tokio::test]
    async fn test_async_eval_comparison() {
        let engine = AsyncEngine::new();
        assert_eq!(
            engine.eval("1 < 2;").await.unwrap(),
            OwnedValue::Boolean(true)
        );
        assert_eq!(
            engine.eval("2 > 1;").await.unwrap(),
            OwnedValue::Boolean(true)
        );
        assert_eq!(
            engine.eval("1 == 1;").await.unwrap(),
            OwnedValue::Boolean(true)
        );
    }

    #[tokio::test]
    async fn test_async_eval_empty() {
        let engine = AsyncEngine::new();
        let result = engine.eval("").await.unwrap();
        assert!(result.is_undefined());
    }

    #[tokio::test]
    async fn test_async_eval_multiple_statements() {
        let engine = AsyncEngine::new();
        let result = engine.eval("let a = 1; let b = 2; a + b;").await.unwrap();
        assert_eq!(result, OwnedValue::Number(3.0));
    }

    #[tokio::test]
    async fn test_async_eval_syntax_error() {
        let engine = AsyncEngine::new();
        let result = engine.eval("var = 5;").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_async_eval_control_flow() {
        let engine = AsyncEngine::new();
        let result = engine
            .eval("let x = 0; if (true) { x = 1; } x;")
            .await
            .unwrap();
        assert_eq!(result, OwnedValue::Number(1.0));
    }

    #[tokio::test]
    async fn test_async_eval_loop() {
        let engine = AsyncEngine::new();
        let result = engine
            .eval("let sum = 0; let i = 0; while (i < 5) { sum = sum + i; i = i + 1; } sum;")
            .await
            .unwrap();
        assert_eq!(result, OwnedValue::Number(10.0));
    }

    #[tokio::test]
    async fn test_async_eval_objects_cross_as_strings() {
        let engine = AsyncEngine::new();
        assert_eq!(
            engine.eval("[1, 2];").await.unwrap(),
            OwnedValue::Object("1,2".to_owned())
        );
        assert_eq!(
            engine.eval("Symbol('s');").await.unwrap(),
            OwnedValue::Object("Symbol(s)".to_owned())
        );
    }

    #[tokio::test]
    async fn test_async_state_persists_between_evals() {
        let engine = AsyncEngine::new();
        engine.eval("var counter = 1;").await.unwrap();
        engine.eval("counter++;").await.unwrap();
        assert_eq!(engine.eval("counter;").await, Ok(OwnedValue::Number(2.0)));
    }

    #[tokio::test]
    async fn test_async_eval_errors() {
        let engine = AsyncEngine::new();
        assert!(matches!(
            engine.eval("null.x;").await,
            Err(Error::TypeError(_))
        ));
        assert_eq!(
            engine.eval("throw 'x';").await,
            Err(Error::Thrown("x".to_owned()))
        );
    }

    #[tokio::test]
    async fn test_async_eval_files() {
        let dir = std::env::temp_dir().join(format!("spacey-async-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.js");
        let b = dir.join("b.js");
        std::fs::write(&a, "var fromA = 1; fromA;").unwrap();
        std::fs::write(&b, "2;").unwrap();
        let engine = AsyncEngine::new();
        let results = engine.eval_files(&[&a, &b]).await;
        assert_eq!(
            results,
            [Ok(OwnedValue::Number(1.0)), Ok(OwnedValue::Number(2.0))]
        );
        let results = engine.eval_files_ordered(&[&b, &a]).await;
        assert_eq!(
            results,
            [Ok(OwnedValue::Number(2.0)), Ok(OwnedValue::Number(1.0))]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn test_async_interrupt_terminates_running_script() {
        let engine = AsyncEngine::new();
        let handle = engine.interrupt_handle();
        let stopper = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            handle.request();
        });
        assert_eq!(engine.eval("while (true) {}").await, Err(Error::Terminated));
        stopper.await.unwrap();
        // The engine keeps working.
        assert_eq!(engine.eval("7;").await, Ok(OwnedValue::Number(7.0)));
    }

    #[tokio::test]
    async fn test_async_cancelled_running_eval_is_interrupted() {
        let engine = AsyncEngine::new();
        let abandoned =
            tokio::time::timeout(Duration::from_millis(50), engine.eval("while (true) {}")).await;
        assert!(abandoned.is_err());
        // The engine is free again: no interrupt request from outside.
        let next = tokio::time::timeout(Duration::from_secs(10), engine.eval("6 * 7;")).await;
        assert_eq!(
            next.expect("the engine is free"),
            Ok(OwnedValue::Number(42.0))
        );
        // The cancelling request did not linger for the script after it.
        assert_eq!(
            engine.eval("for (var i = 0; i < 1000; i++) {} i;").await,
            Ok(OwnedValue::Number(1000.0))
        );
    }

    #[tokio::test]
    async fn test_async_cancelled_queued_eval_never_runs() {
        use futures::FutureExt;

        let engine = AsyncEngine::new();
        let busy = "var t0 = Date.now(); while (Date.now() - t0 < 200) {} 1;";
        let mut first = Box::pin(engine.eval(busy));
        // The first poll queues the script.
        assert!(futures::poll!(&mut first).is_pending());
        // Queued behind it, then abandoned before it can start.
        assert!(engine.eval("var ran = true;").now_or_never().is_none());
        assert_eq!(first.await, Ok(OwnedValue::Number(1.0)));
        assert_eq!(
            engine.eval("typeof ran;").await,
            Ok(OwnedValue::String("undefined".to_owned()))
        );
    }

    #[tokio::test]
    async fn test_async_drop_terminates_running_script() {
        let engine = AsyncEngine::new();
        // Start an endless script, then stop waiting for it.
        let abandoned =
            tokio::time::timeout(Duration::from_millis(50), engine.eval("while (true) {}")).await;
        assert!(abandoned.is_err());
        // Dropping must terminate the script and join the thread.
        drop(engine);
    }

    #[test]
    fn test_owned_value_display() {
        assert_eq!(OwnedValue::Undefined.to_string(), "undefined");
        assert_eq!(OwnedValue::Null.to_string(), "null");
        assert_eq!(OwnedValue::Boolean(true).to_string(), "true");
        assert_eq!(OwnedValue::Number(0.1).to_string(), "0.1");
        assert_eq!(OwnedValue::String("s".into()).to_string(), "s");
    }
}

#[cfg(all(test, feature = "parallel"))]
mod parallel_tests {
    use super::*;

    #[test]
    fn test_parallel_executor_new() {
        let executor = ParallelExecutor::new();
        let _ = executor.pool;
    }

    #[test]
    fn test_parallel_executor_default() {
        let executor = ParallelExecutor::default();
        let _ = executor.pool;
    }

    #[test]
    fn test_parallel_executor_with_threads() {
        let executor = ParallelExecutor::with_threads(2);
        let _ = executor.pool;
    }

    #[test]
    fn test_compile_parallel_single() {
        let executor = ParallelExecutor::new();
        let results = executor.compile_parallel(&["let x = 1;"]);
        assert_eq!(results.len(), 1);
        assert!(results[0].is_ok());
    }

    #[test]
    fn test_compile_parallel_multiple() {
        let executor = ParallelExecutor::new();
        let sources = ["let x = 1;", "let y = 2;", "let z = 3;"];
        let results = executor.compile_parallel(&sources);
        assert_eq!(results.len(), 3);
        for result in &results {
            assert!(result.is_ok());
        }
    }

    #[test]
    fn test_compile_parallel_with_error() {
        let executor = ParallelExecutor::new();
        let sources = ["let x = 1;", "var = 2;", "let z = 3;"]; // second has error
        let results = executor.compile_parallel(&sources);
        assert_eq!(results.len(), 3);
        assert!(results[0].is_ok());
        assert!(results[1].is_err());
        assert!(results[2].is_ok());
    }

    #[test]
    fn test_parse_parallel_single() {
        let executor = ParallelExecutor::new();
        let results = executor.parse_parallel(&["let x = 1;"]);
        assert_eq!(results.len(), 1);
        assert!(results[0].is_ok());
    }

    #[test]
    fn test_parse_parallel_multiple() {
        let executor = ParallelExecutor::new();
        let sources = ["1 + 2;", "a * b;", "function f() {}"];
        let results = executor.parse_parallel(&sources);
        assert_eq!(results.len(), 3);
        for result in &results {
            assert!(result.is_ok());
        }
    }

    #[test]
    fn test_parse_parallel_with_error() {
        let executor = ParallelExecutor::new();
        let sources = ["1 + 2;", "let = ;", "3 * 4;"]; // second has error
        let results = executor.parse_parallel(&sources);
        assert_eq!(results.len(), 3);
        assert!(results[0].is_ok());
        assert!(results[1].is_err());
        assert!(results[2].is_ok());
    }
}
