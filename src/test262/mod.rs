// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A Test262 runner: `spacey --test262 [OPTIONS] <PATH>...`.
//!
//! It runs the tests under each path the way Test262's `INTERPRETING.md`
//! describes: each test in a fresh engine, with `assert.js`, `sta.js` and
//! its `includes` loaded first, once as sloppy code and once as strict code
//! unless its flags say otherwise, checking a negative test's error type.
//! Tests run on one thread per core, and a watchdog interrupts any that run
//! past the timeout.
//!
//! Get a checkout with `scripts/fetch-test262.sh`. With `--es5`, only
//! tests written against ES5 (those with an `es5id` and no `features`) run.
//! With `--es2015`, only tests whose `features` all belong to ES2015 (see
//! [`ES2015_FEATURES`]) run; Test262 tags every feature added after ES2015,
//! so untagged tests are included.
//!
//! The `$262` host object is native (see [`host`]): `evalScript` runs its
//! source as a separate script, `createRealm` makes a new realm with its
//! own `$262`, and `gc` collects. An `async` test also gets
//! `doneprintHandle.js` and a host `print`; after it runs, and its jobs
//! have run, it passes when it printed `Test262:AsyncTestComplete`.
//! A file of known failures (`--expect`) makes the run fail only on new
//! failures and reports the ones that started passing, so the pass rate can
//! be tracked as it improves.

pub mod host;
pub mod metadata;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use spacey_satellite::{Engine, Error, InterruptHandle, file_module_loader};

use metadata::{Metadata, Phase};

/// The stack size of a worker thread; deep-recursion tests need room for
/// the engine's stack budget to trip before the thread overflows.
const WORKER_STACK: usize = 8 << 20;

/// How the runner was asked to run.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    /// Test files or directories, inside one Test262 checkout.
    pub paths: Vec<PathBuf>,
    /// Which tests run.
    pub subset: Subset,
    /// The number of worker threads.
    pub jobs: usize,
    /// How long one test may run before it is interrupted.
    pub timeout: Duration,
    /// Where to write the sorted list of failing tests.
    pub failures_out: Option<PathBuf>,
    /// A file of known failures (one per line, as `--failures` writes it).
    pub expect: Option<PathBuf>,
    /// Do not print each failure.
    pub quiet: bool,
}

/// Why the command line could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError(pub String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

impl Options {
    /// Reads the arguments that follow `--test262`.
    ///
    /// # Errors
    ///
    /// A [`UsageError`] for an unknown option, a missing or malformed option
    /// value, or no paths.
    pub fn parse(args: &[String]) -> Result<Options, UsageError> {
        let mut options = Options {
            paths: Vec::new(),
            subset: Subset::All,
            jobs: thread::available_parallelism().map_or(1, |n| n.get()),
            timeout: Duration::from_secs(10),
            failures_out: None,
            expect: None,
            quiet: false,
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = |name: &str| {
                args.next()
                    .cloned()
                    .ok_or_else(|| UsageError(format!("{name} requires a value")))
            };
            match arg.as_str() {
                "--es5" => options.select(Subset::Es5)?,
                "--es2015" => options.select(Subset::Es2015)?,
                "-q" | "--quiet" => options.quiet = true,
                "-j" | "--jobs" => {
                    let jobs = value(arg)?;
                    options.jobs = match jobs.parse::<usize>() {
                        Ok(n) if n > 0 => n,
                        _ => return Err(UsageError(format!("invalid job count '{jobs}'"))),
                    };
                }
                "--timeout" => {
                    let secs = value(arg)?;
                    options.timeout = match secs.parse::<f64>() {
                        Ok(s) if s > 0.0 && s.is_finite() => Duration::from_secs_f64(s),
                        _ => return Err(UsageError(format!("invalid timeout '{secs}'"))),
                    };
                }
                "--failures" => options.failures_out = Some(PathBuf::from(value(arg)?)),
                "--expect" => options.expect = Some(PathBuf::from(value(arg)?)),
                _ if arg.starts_with('-') => {
                    return Err(UsageError(format!("unknown test262 option '{arg}'")));
                }
                _ => options.paths.push(PathBuf::from(arg)),
            }
        }
        if options.paths.is_empty() {
            return Err(UsageError(
                "--test262 needs at least one test path".to_owned(),
            ));
        }
        Ok(options)
    }

    /// Records the `--es5` or `--es2015` choice; the two exclude each other.
    fn select(&mut self, subset: Subset) -> Result<(), UsageError> {
        if self.subset != Subset::All && self.subset != subset {
            return Err(UsageError(
                "--es5 and --es2015 cannot be combined".to_owned(),
            ));
        }
        self.subset = subset;
        Ok(())
    }
}

/// Which tests of the checkout a run includes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subset {
    /// Every test the runner can run.
    All,
    /// Tests written against ES5: an `es5id` and no `features` (`--es5`).
    Es5,
    /// Tests whose `features` are all in [`ES2015_FEATURES`] (`--es2015`).
    Es2015,
}

/// The Test262 feature tags `--es2015` accepts, sorted: the ES2015
/// language features and built-ins, plus `async-functions` (ES2017, part of
/// the ES2015 target in `docs/specs/2026-12-12-es2015-design.md`) and
/// `cross-realm` (a host capability `$262.createRealm` provides).
pub const ES2015_FEATURES: &[&str] = &[
    "ArrayBuffer",
    "DataView",
    "DataView.prototype.getFloat32",
    "DataView.prototype.getFloat64",
    "DataView.prototype.getInt16",
    "DataView.prototype.getInt32",
    "DataView.prototype.getInt8",
    "DataView.prototype.getUint16",
    "DataView.prototype.getUint32",
    "DataView.prototype.setUint8",
    "Float32Array",
    "Float64Array",
    "Int16Array",
    "Int32Array",
    "Int8Array",
    "Map",
    "Object.is",
    "Promise",
    "Proxy",
    "Reflect",
    "Reflect.construct",
    "Reflect.set",
    "Reflect.setPrototypeOf",
    "Set",
    "String.fromCodePoint",
    "String.prototype.endsWith",
    "String.prototype.includes",
    "Symbol",
    "Symbol.hasInstance",
    "Symbol.isConcatSpreadable",
    "Symbol.iterator",
    "Symbol.match",
    "Symbol.replace",
    "Symbol.search",
    "Symbol.species",
    "Symbol.split",
    "Symbol.toPrimitive",
    "Symbol.toStringTag",
    "Symbol.unscopables",
    "TypedArray",
    "Uint16Array",
    "Uint32Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "WeakMap",
    "WeakSet",
    "__proto__",
    "arrow-function",
    "async-functions",
    "class",
    "computed-property-names",
    "const",
    "cross-realm",
    "default-parameters",
    "destructuring-assignment",
    "destructuring-binding",
    "for-of",
    "generators",
    "let",
    "new.target",
    "rest-parameters",
    "super",
    "template",
];

/// The mode a test runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Mode {
    /// Sloppy (non-strict) code.
    Sloppy,
    /// Code under a `"use strict";` directive.
    Strict,
    /// The test source alone, with no harness (the `raw` flag).
    Raw,
    /// Module code (the `module` flag): the harness runs as a script, then
    /// the test as a module, its imports loaded from its directory.
    Module,
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Mode::Sloppy => "sloppy",
            Mode::Strict => "strict",
            Mode::Raw => "raw",
            Mode::Module => "module",
        })
    }
}

/// How one run of a test ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail(String),
}

/// Why a test was not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkipReason {
    /// `--es5` and the test is not an ES5 test.
    NotEs5,
    /// `--es2015` and the test needs a feature outside ES2015.
    NotEs2015,
    /// The test needs shared memory and blocking agents.
    CanBlock,
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SkipReason::NotEs5 => "not an ES5 test",
            SkipReason::NotEs2015 => "needs a feature outside ES2015",
            SkipReason::CanBlock => "needs blocking agents",
        })
    }
}

/// One run of one test, named by its path in the checkout and its mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestResult {
    pub id: String,
    pub mode: Mode,
    pub outcome: Outcome,
}

impl TestResult {
    /// The name the failure lists use: `path (mode)`.
    pub fn key(&self) -> String {
        format!("{} ({})", self.id, self.mode)
    }
}

/// Everything a run produced.
#[derive(Debug, Default)]
pub struct Report {
    pub results: Vec<TestResult>,
    pub skipped: BTreeMap<SkipReason, usize>,
}

impl Report {
    /// The number of runs that passed.
    pub fn passed(&self) -> usize {
        self.results
            .iter()
            .filter(|r| r.outcome == Outcome::Pass)
            .count()
    }

    /// The failing runs, sorted by key.
    pub fn failures(&self) -> Vec<&TestResult> {
        let mut failures: Vec<_> = self
            .results
            .iter()
            .filter(|r| r.outcome != Outcome::Pass)
            .collect();
        failures.sort_by_key(|r| r.key());
        failures
    }
}

/// The Test262 harness files, read once and shared by every worker.
#[derive(Debug)]
pub struct Harness {
    files: HashMap<String, String>,
}

impl Harness {
    /// Reads every `.js` file in `dir`.
    ///
    /// # Errors
    ///
    /// An I/O error when `dir` cannot be listed or a file cannot be read.
    pub fn load(dir: &Path) -> io::Result<Harness> {
        let mut files = HashMap::new();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "js") {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                files.insert(name, fs::read_to_string(&path)?);
            }
        }
        Ok(Harness { files })
    }

    /// The harness file `name`.
    fn get(&self, name: &str) -> Result<&str, String> {
        self.files
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| format!("missing harness file {name}"))
    }
}

/// The root of the Test262 checkout holding `path`: the nearest ancestor
/// with a `harness/assert.js`.
pub fn find_root(path: &Path) -> Option<PathBuf> {
    let path = path.canonicalize().ok()?;
    path.ancestors()
        .find(|dir| dir.join("harness").join("assert.js").is_file())
        .map(Path::to_path_buf)
}

/// Every test file under `path`, sorted. Fixture files (`*_FIXTURE.js`)
/// are support files of other tests, not tests.
///
/// # Errors
///
/// An I/O error when a directory cannot be listed.
pub fn discover(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![path.to_path_buf()];
    while let Some(next) = pending.pop() {
        if next.is_dir() {
            for entry in fs::read_dir(&next)? {
                pending.push(entry?.path());
            }
        } else if is_test_file(&next) {
            found.push(next);
        }
    }
    found.sort();
    Ok(found)
}

/// Whether `path` is a test rather than a fixture or another file.
fn is_test_file(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.ends_with(".js") && !name.ends_with("_FIXTURE.js")
}

/// Why a test is skipped, or `None` to run it.
pub fn skip_reason(meta: &Metadata, subset: Subset) -> Option<SkipReason> {
    if meta.has_flag("CanBlockIsTrue") {
        return Some(SkipReason::CanBlock);
    }
    match subset {
        Subset::All => None,
        Subset::Es5 if meta.es5id.is_none() || !meta.features.is_empty() => {
            Some(SkipReason::NotEs5)
        }
        Subset::Es5 => None,
        Subset::Es2015
            if meta
                .features
                .iter()
                .any(|f| ES2015_FEATURES.binary_search(&f.as_str()).is_err()) =>
        {
            Some(SkipReason::NotEs2015)
        }
        Subset::Es2015 => None,
    }
}

/// The modes `meta` asks the test to run in.
pub fn modes(meta: &Metadata) -> Vec<Mode> {
    if meta.has_flag("module") {
        vec![Mode::Module]
    } else if meta.has_flag("raw") {
        vec![Mode::Raw]
    } else if meta.has_flag("onlyStrict") {
        vec![Mode::Strict]
    } else if meta.has_flag("noStrict") {
        vec![Mode::Sloppy]
    } else {
        vec![Mode::Sloppy, Mode::Strict]
    }
}

/// The script to run for a test: the harness and the test's includes,
/// then the test itself (`$262` is installed natively, see [`host`]); strict mode puts a `"use strict";`
/// directive first so all of it is strict. For a module test it is the
/// harness alone: the test runs after it, as a module.
///
/// # Errors
///
/// The name of a harness file the test includes that does not exist.
pub fn build_source(
    harness: &Harness,
    meta: &Metadata,
    test: &str,
    mode: Mode,
) -> Result<String, String> {
    if mode == Mode::Raw {
        return Ok(test.to_owned());
    }
    if mode == Mode::Module && meta.has_flag("raw") {
        return Ok(String::new());
    }
    let mut source = String::new();
    if mode == Mode::Strict {
        source.push_str("\"use strict\";\n");
    }
    for name in ["assert.js", "sta.js"] {
        source.push_str(harness.get(name)?);
        source.push('\n');
    }
    if meta.has_flag("async") {
        source.push_str(harness.get("doneprintHandle.js")?);
        source.push('\n');
    }
    for name in &meta.includes {
        source.push_str(harness.get(name)?);
        source.push('\n');
    }
    if mode != Mode::Module {
        source.push_str(test);
    }
    Ok(source)
}

/// The name of the error an evaluation ended with.
fn error_name(error: &Error) -> String {
    match error {
        Error::SyntaxError(_) => "SyntaxError".to_owned(),
        Error::TypeError(_) => "TypeError".to_owned(),
        Error::ReferenceError(_) => "ReferenceError".to_owned(),
        Error::RangeError(_) => "RangeError".to_owned(),
        Error::InternalError(_) => "InternalError".to_owned(),
        Error::Io(_) => "IoError".to_owned(),
        Error::Thrown(text) => text.split(':').next().unwrap_or(text).trim().to_owned(),
        Error::Terminated => "Terminated".to_owned(),
        Error::UnhandledRejection(_) => "UnhandledRejection".to_owned(),
    }
}

/// Judges a test against what it expects: `early` is how checking its
/// source for early errors ended (see [`Engine::check`]), and `run` runs it.
/// A parse-phase negative test must fail that check, and passes without
/// running; any other test must pass it, and is judged by how its run ends.
pub fn judge(
    meta: &Metadata,
    early: Result<(), Error>,
    run: impl FnOnce() -> Result<(), Error>,
) -> Outcome {
    let parse_negative = meta
        .negative
        .as_ref()
        .is_some_and(|negative| negative.phase == Phase::Parse);
    match early {
        Err(Error::Terminated) => return Outcome::Fail("timed out".to_owned()),
        Err(e) if !parse_negative => {
            return Outcome::Fail(format!("early error: {e}"));
        }
        Ok(()) if parse_negative => {
            let negative = meta.negative.as_ref().expect("checked above");
            return Outcome::Fail(format!(
                "expected a parse {} error, but it parsed",
                negative.error_type
            ));
        }
        Err(e) => return judge_error(meta, e),
        Ok(()) => {}
    }
    match (&meta.negative, run()) {
        (None, Ok(())) => Outcome::Pass,
        (None, Err(Error::Terminated)) | (Some(_), Err(Error::Terminated)) => {
            Outcome::Fail("timed out".to_owned())
        }
        (None, Err(e)) => Outcome::Fail(e.to_string()),
        (Some(negative), Ok(())) => Outcome::Fail(format!(
            "expected a {} {} error, but it completed",
            phase_name(negative.phase),
            negative.error_type
        )),
        (Some(_), Err(e)) => judge_error(meta, e),
    }
}

/// Judges the error `e` a negative test ended with.
fn judge_error(meta: &Metadata, e: Error) -> Outcome {
    let negative = meta.negative.as_ref().expect("a negative test");
    if error_name(&e) == negative.error_type {
        Outcome::Pass
    } else {
        Outcome::Fail(format!("expected {}, got {}", negative.error_type, e))
    }
}

/// The frontmatter spelling of `phase`.
fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Parse => "parse",
        Phase::Resolution => "resolution",
        Phase::Runtime => "runtime",
    }
}

/// The test a worker is running, for the watchdog.
type Slot = Mutex<Option<(Instant, InterruptHandle)>>;

/// A test that runs as a module: its source, and the canonical path that
/// names it, against which its imports are loaded.
struct ModuleTest<'a> {
    source: &'a str,
    name: &'a str,
}

/// Checks and judges `source`, whose first `prelude` bytes are the harness,
/// in a fresh engine, publishing its interrupt handle in `slot` meanwhile.
/// For a module test, `source` is the harness alone and `module` the test.
/// A parse-phase negative test fails when the harness itself does not
/// parse, which would satisfy it. A panic in the engine becomes a failure
/// rather than ending the run.
fn evaluate(
    meta: &Metadata,
    source: &str,
    prelude: usize,
    module: Option<&ModuleTest<'_>>,
    slot: &Slot,
) -> Outcome {
    let ran = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut engine = Engine::new();
        let printed = engine.context().scope(|s| {
            host::install(s);
            host::install_print(s)
        });
        let handle = engine.context().interrupt_handle();
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), handle));
        let parse_negative = meta
            .negative
            .as_ref()
            .is_some_and(|negative| negative.phase == Phase::Parse);
        let harness = if parse_negative {
            engine.check(&source[..prelude])
        } else {
            Ok(())
        };
        let outcome = match harness {
            Err(e) => Outcome::Fail(format!("the harness does not parse: {e}")),
            Ok(()) => {
                let early = match module {
                    Some(module) => engine.check_module(module.source),
                    None => engine.check(source),
                };
                judge(meta, early, || {
                    // `eval` runs the jobs too, so an asynchronous test has
                    // finished, or never will, when it returns.
                    engine.eval(source)?;
                    if let Some(module) = module {
                        engine.set_module_loader(file_module_loader());
                        engine.eval_module(module.source, module.name)?;
                    }
                    if !meta.has_flag("async") {
                        return Ok(());
                    }
                    let line = engine.scope(|s| host::printed_line(s, &printed));
                    match line.as_deref() {
                        Some(host::ASYNC_COMPLETE) => Ok(()),
                        Some(line) if line.starts_with(host::ASYNC_FAILURE) => {
                            Err(Error::Thrown(line[host::ASYNC_FAILURE.len()..].to_owned()))
                        }
                        _ => Err(Error::Thrown(
                            "Test262Error: the asynchronous test did not call $DONE".to_owned(),
                        )),
                    }
                })
            }
        };
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        outcome
    }));
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    ran.unwrap_or_else(|payload| {
        let message = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".to_owned());
        Outcome::Fail(Error::InternalError(format!("engine panicked: {message}")).to_string())
    })
}

/// What one test file contributed to the report.
enum FileResult {
    Ran(Vec<TestResult>),
    Skipped(SkipReason),
}

/// Reads, classifies and runs one test file in each of its modes.
fn run_file(
    root: &Path,
    path: &Path,
    harness: &Harness,
    subset: Subset,
    slot: &Slot,
) -> FileResult {
    let id = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    let fail = |mode, message: String| {
        FileResult::Ran(vec![TestResult {
            id: id.clone(),
            mode,
            outcome: Outcome::Fail(message),
        }])
    };
    let test = match fs::read_to_string(path) {
        Ok(test) => test,
        Err(e) => return fail(Mode::Sloppy, format!("cannot read the test: {e}")),
    };
    let meta = match metadata::parse(&test) {
        Ok(meta) => meta,
        Err(e) => return fail(Mode::Sloppy, format!("bad frontmatter: {e}")),
    };
    if let Some(reason) = skip_reason(&meta, subset) {
        return FileResult::Skipped(reason);
    }
    let results = modes(&meta)
        .into_iter()
        .map(|mode| {
            let outcome = match build_source(harness, &meta, &test, mode) {
                Ok(source) if mode == Mode::Module => match fs::canonicalize(path) {
                    Ok(name) => {
                        let name = name.display().to_string();
                        let module = ModuleTest {
                            source: &test,
                            name: &name,
                        };
                        evaluate(&meta, &source, source.len(), Some(&module), slot)
                    }
                    Err(e) => Outcome::Fail(format!("cannot resolve the test's path: {e}")),
                },
                Ok(source) => {
                    let prelude = source.len() - test.len();
                    evaluate(&meta, &source, prelude, None, slot)
                }
                Err(e) => Outcome::Fail(e),
            };
            TestResult {
                id: id.clone(),
                mode,
                outcome,
            }
        })
        .collect();
    FileResult::Ran(results)
}

thread_local! {
    /// Whether this thread is a runner worker, whose engine panics are
    /// reported as failures instead of printed.
    static IN_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Installs, once, a panic hook that stays quiet on worker threads and
/// defers to the previous hook everywhere else.
fn silence_worker_panics() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !IN_WORKER.get() {
                previous(info);
            }
        }));
    });
}

/// Sets its flag when dropped, so that the watchdog stops however
/// [`run_tests`] leaves its thread scope, even by a panic.
struct SetOnDrop<'a>(&'a AtomicBool);

impl Drop for SetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Runs `files` (inside the checkout at `root`) on `options.jobs` threads.
pub fn run_tests(root: &Path, files: &[PathBuf], harness: &Harness, options: &Options) -> Report {
    let next = AtomicUsize::new(0);
    let done = AtomicBool::new(false);
    let jobs = options.jobs.clamp(1, files.len().max(1));
    let slots: Vec<Slot> = (0..jobs).map(|_| Mutex::new(None)).collect();
    let report = Mutex::new(Report::default());

    silence_worker_panics();

    thread::scope(|scope| {
        let watchdog = scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                for slot in &slots {
                    let slot = slot.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some((started, handle)) = slot.as_ref()
                        && started.elapsed() > options.timeout
                    {
                        handle.request();
                    }
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
        // A worker that panics or fails to spawn unwinds out of the scope
        // closure; the watchdog must stop then too, or the scope never ends.
        let finished = SetOnDrop(&done);

        let workers: Vec<_> = slots
            .iter()
            .map(|slot| {
                let (next, report) = (&next, &report);
                thread::Builder::new()
                    .stack_size(WORKER_STACK)
                    .spawn_scoped(scope, move || {
                        IN_WORKER.set(true);
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(path) = files.get(i) else {
                                break;
                            };
                            let result = run_file(root, path, harness, options.subset, slot);
                            let mut report = report.lock().unwrap_or_else(|e| e.into_inner());
                            match result {
                                FileResult::Ran(results) => report.results.extend(results),
                                FileResult::Skipped(reason) => {
                                    *report.skipped.entry(reason).or_default() += 1;
                                }
                            }
                        }
                    })
                    .expect("spawning a test262 worker thread")
            })
            .collect();
        for worker in workers {
            if let Err(payload) = worker.join() {
                panic::resume_unwind(payload);
            }
        }
        drop(finished);
        if let Err(payload) = watchdog.join() {
            panic::resume_unwind(payload);
        }
    });

    report.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// Reads a known-failures file: one `path (mode)` per line, ignoring blank
/// lines and `#` comments.
///
/// # Errors
///
/// An I/O error when the file cannot be read.
pub fn read_expectations(path: &Path) -> io::Result<BTreeSet<String>> {
    Ok(fs::read_to_string(path)?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect())
}

/// How a run compares with its known failures.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Comparison {
    /// Failures not in the known-failures list.
    pub new_failures: Vec<String>,
    /// Known failures that passed in this run.
    pub newly_passing: Vec<String>,
}

/// Compares `report` with the `expected` failures. Only tests this run
/// executed count as newly passing, so a run over part of the suite can use
/// the list for the whole suite.
pub fn compare(report: &Report, expected: &BTreeSet<String>) -> Comparison {
    let mut comparison = Comparison::default();
    for result in &report.results {
        let key = result.key();
        match (&result.outcome, expected.contains(&key)) {
            (Outcome::Pass, true) => comparison.newly_passing.push(key),
            (Outcome::Fail(_), false) => comparison.new_failures.push(key),
            _ => {}
        }
    }
    comparison.new_failures.sort();
    comparison.newly_passing.sort();
    comparison
}

/// Runs the command line `args` (everything after `--test262`) and returns
/// whether the run succeeded: no failures, or none beyond `--expect`.
///
/// # Errors
///
/// A message for a bad command line, a path outside a Test262 checkout,
/// or a file that cannot be read or written.
pub fn main(args: &[String]) -> Result<bool, String> {
    let options = Options::parse(args).map_err(|e| e.to_string())?;
    let root = find_root(&options.paths[0]).ok_or_else(|| {
        format!(
            "{} is not inside a Test262 checkout (run scripts/fetch-test262.sh)",
            options.paths[0].display()
        )
    })?;
    let harness = Harness::load(&root.join("harness"))
        .map_err(|e| format!("cannot read the Test262 harness: {e}"))?;

    let mut files = Vec::new();
    for path in &options.paths {
        let path = path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if !path.starts_with(&root) {
            return Err(format!("{} is outside {}", path.display(), root.display()));
        }
        files.extend(discover(&path).map_err(|e| format!("{}: {e}", path.display()))?);
    }
    files.sort();
    files.dedup();

    let started = Instant::now();
    let report = run_tests(&root, &files, &harness, &options);
    let failures = report.failures();

    if !options.quiet {
        for failure in &failures {
            if let Outcome::Fail(message) = &failure.outcome {
                println!("FAIL {}: {}", failure.key(), message);
            }
        }
    }

    let total = report.results.len();
    let passed = report.passed();
    let rate = if total == 0 {
        100.0
    } else {
        passed as f64 * 100.0 / total as f64
    };
    println!();
    println!(
        "Test262: {passed}/{total} passed ({rate:.2}%), {} failed",
        failures.len()
    );
    for (reason, count) in &report.skipped {
        println!("  skipped {count} files: {reason}");
    }
    println!(
        "  took {:.1}s on {} threads",
        started.elapsed().as_secs_f64(),
        options.jobs
    );

    if let Some(out) = &options.failures_out {
        let mut text: String = failures.iter().map(|f| f.key() + "\n").collect();
        if text.is_empty() {
            text.push_str("# no failures\n");
        }
        fs::write(out, text).map_err(|e| format!("{}: {e}", out.display()))?;
    }

    let Some(expect) = &options.expect else {
        return Ok(failures.is_empty());
    };
    let expected = read_expectations(expect).map_err(|e| format!("{}: {e}", expect.display()))?;
    let comparison = compare(&report, &expected);
    for key in &comparison.new_failures {
        println!("NEW FAILURE {key}");
    }
    for key in &comparison.newly_passing {
        println!("NOW PASSING {key} (remove it from {})", expect.display());
    }
    println!(
        "  {} new failures, {} known failures now passing",
        comparison.new_failures.len(),
        comparison.newly_passing.len()
    );
    Ok(comparison.new_failures.is_empty())
}

#[cfg(test)]
mod tests;
