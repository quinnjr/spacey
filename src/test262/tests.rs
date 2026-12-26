// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tests of the Test262 runner against a small fake checkout.

use super::*;

/// A minimal stand-in for Test262's `assert.js`.
const ASSERT_JS: &str = r#"
function assert(value, message) {
    if (value !== true) { throw new Test262Error(message || "assertion failed"); }
}
assert.sameValue = function (actual, expected, message) {
    if (actual !== expected) {
        throw new Test262Error((message || "") + " expected " + expected + " got " + actual);
    }
};
"#;

/// A minimal stand-in for Test262's `sta.js`.
const STA_JS: &str = r#"
function Test262Error(message) { this.message = message || ""; }
Test262Error.prototype.name = "Test262Error";
Test262Error.prototype.toString = function () { return "Test262Error: " + this.message; };
function $DONOTEVALUATE() { throw "Test262: This statement should not be evaluated."; }
"#;

/// A fake Test262 checkout in a temporary directory, removed on drop.
struct Checkout {
    root: PathBuf,
}

impl Checkout {
    fn new(name: &str) -> Checkout {
        let root =
            std::env::temp_dir().join(format!("spacey-test262-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("harness")).unwrap();
        fs::create_dir_all(root.join("test")).unwrap();
        let checkout = Checkout { root };
        checkout.write("harness/assert.js", ASSERT_JS);
        checkout.write("harness/sta.js", STA_JS);
        checkout.write(
            "harness/double.js",
            "function double(x) { return x * 2; }\n",
        );
        checkout.write("harness/README.md", "not a harness file");
        checkout
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Writes a test with the given frontmatter body and code.
    fn test(&self, relative: &str, frontmatter: &str, code: &str) {
        self.write(
            &format!("test/{relative}"),
            &format!("/*---\n{frontmatter}\n---*/\n{code}\n"),
        );
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn args(&self, extra: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = extra.iter().map(|s| (*s).to_owned()).collect();
        args.push(self.path("test").to_string_lossy().into_owned());
        args
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn options() -> Options {
    Options::parse(&["unused".to_owned()]).unwrap()
}

fn meta(frontmatter: &str) -> Metadata {
    metadata::parse(&format!("/*---\n{frontmatter}\n---*/")).unwrap()
}

/// Runs every test in `checkout` and returns the outcomes by key.
fn run_all(checkout: &Checkout, options: &Options) -> (BTreeMap<String, Outcome>, Report) {
    let root = find_root(&checkout.path("test")).unwrap();
    let harness = Harness::load(&root.join("harness")).unwrap();
    let files = discover(&root.join("test")).unwrap();
    let report = run_tests(&root, &files, &harness, options);
    let outcomes = report
        .results
        .iter()
        .map(|r| (r.key(), r.outcome.clone()))
        .collect();
    (outcomes, report)
}

#[test]
fn test_options_parse_defaults_and_values() {
    let options = Options::parse(&[
        "--es5".into(),
        "-j".into(),
        "3".into(),
        "--timeout".into(),
        "1.5".into(),
        "--failures".into(),
        "out.txt".into(),
        "--expect".into(),
        "known.txt".into(),
        "--quiet".into(),
        "a".into(),
        "b".into(),
    ])
    .unwrap();
    assert!(options.subset == Subset::Es5 && options.quiet);
    assert_eq!(options.jobs, 3);
    assert_eq!(options.timeout, Duration::from_millis(1500));
    assert_eq!(options.failures_out, Some(PathBuf::from("out.txt")));
    assert_eq!(options.expect, Some(PathBuf::from("known.txt")));
    assert_eq!(options.paths, [PathBuf::from("a"), PathBuf::from("b")]);

    let defaults = options_for(&["x"]);
    assert!(defaults.subset == Subset::All && !defaults.quiet);
    assert!(defaults.jobs >= 1);
    assert_eq!(defaults.timeout, Duration::from_secs(10));
}

fn options_for(args: &[&str]) -> Options {
    Options::parse(&args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).unwrap()
}

#[test]
fn test_options_parse_rejects_bad_command_lines() {
    let error = |args: &[&str]| {
        Options::parse(&args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
            .unwrap_err()
            .to_string()
    };
    assert_eq!(error(&[]), "--test262 needs at least one test path");
    assert_eq!(error(&["--es5"]), "--test262 needs at least one test path");
    assert_eq!(error(&["--bogus", "a"]), "unknown test262 option '--bogus'");
    assert_eq!(error(&["a", "-j"]), "-j requires a value");
    assert_eq!(error(&["-j", "0", "a"]), "invalid job count '0'");
    assert_eq!(error(&["--jobs", "x", "a"]), "invalid job count 'x'");
    assert_eq!(error(&["--timeout", "-1", "a"]), "invalid timeout '-1'");
    assert_eq!(error(&["--timeout", "inf", "a"]), "invalid timeout 'inf'");
}

#[test]
fn test_modes_follow_flags() {
    assert_eq!(modes(&meta("")), [Mode::Sloppy, Mode::Strict]);
    assert_eq!(modes(&meta("flags: [onlyStrict]")), [Mode::Strict]);
    assert_eq!(modes(&meta("flags: [noStrict]")), [Mode::Sloppy]);
    assert_eq!(modes(&meta("flags: [raw, noStrict]")), [Mode::Raw]);
    assert_eq!(modes(&meta("flags: [module]")), [Mode::Module]);
    assert_eq!(Mode::Module.to_string(), "module");
    assert_eq!(Mode::Sloppy.to_string(), "sloppy");
    assert_eq!(Mode::Strict.to_string(), "strict");
    assert_eq!(Mode::Raw.to_string(), "raw");
}

#[test]
fn test_skip_reason_filters_unsupported_and_non_es5_tests() {
    assert_eq!(skip_reason(&meta("flags: [module]"), Subset::All), None);
    assert_eq!(skip_reason(&meta("flags: [async]"), Subset::All), None);
    assert_eq!(
        skip_reason(&meta("flags: [CanBlockIsTrue]"), Subset::All),
        Some(SkipReason::CanBlock)
    );
    assert_eq!(skip_reason(&meta("esid: x"), Subset::All), None);
    assert_eq!(
        skip_reason(&meta("esid: x"), Subset::Es5),
        Some(SkipReason::NotEs5)
    );
    assert_eq!(
        skip_reason(&meta("es5id: 1\nfeatures: [Symbol]"), Subset::Es5),
        Some(SkipReason::NotEs5)
    );
    assert_eq!(skip_reason(&meta("es5id: 1"), Subset::Es5), None);
    assert_eq!(SkipReason::NotEs5.to_string(), "not an ES5 test");
    assert_eq!(SkipReason::CanBlock.to_string(), "needs blocking agents");
}

#[test]
fn test_skip_reason_es2015_accepts_only_es2015_features() {
    let es2015 = |yaml: &str| skip_reason(&meta(yaml), Subset::Es2015);
    assert_eq!(es2015("esid: x"), None);
    assert_eq!(es2015("es5id: 1"), None);
    assert_eq!(
        es2015("features: [let, Symbol.iterator, cross-realm]"),
        None
    );
    assert_eq!(es2015("features: [async-functions]"), None);
    assert_eq!(
        es2015("features: [let, exponentiation]"),
        Some(SkipReason::NotEs2015)
    );
    assert_eq!(
        es2015("features: [tail-call-optimization]"),
        Some(SkipReason::NotEs2015)
    );
    assert_eq!(es2015("flags: [module]"), None);
    assert_eq!(
        SkipReason::NotEs2015.to_string(),
        "needs a feature outside ES2015"
    );
}

#[test]
fn test_es2015_features_are_sorted_and_unique() {
    assert!(ES2015_FEATURES.windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn test_options_parse_subset_flags() {
    assert_eq!(options_for(&["--es2015", "x"]).subset, Subset::Es2015);
    assert_eq!(options_for(&["--es5", "--es5", "x"]).subset, Subset::Es5);
    let both = |args: [&str; 3]| {
        Options::parse(&args.map(String::from))
            .unwrap_err()
            .to_string()
    };
    assert_eq!(
        both(["--es5", "--es2015", "x"]),
        "--es5 and --es2015 cannot be combined"
    );
    assert_eq!(
        both(["--es2015", "--es5", "x"]),
        "--es5 and --es2015 cannot be combined"
    );
}

#[test]
fn test_build_source_orders_harness_and_mode() {
    let checkout = Checkout::new("build-source");
    let harness = Harness::load(&checkout.path("harness")).unwrap();
    let meta = meta("includes: [double.js]");

    let sloppy = build_source(&harness, &meta, "TEST", Mode::Sloppy).unwrap();
    assert!(!sloppy.contains("use strict"));
    let assert_at = sloppy.find("assert.sameValue").unwrap();
    let sta_at = sloppy.find("function Test262Error").unwrap();
    let include_at = sloppy.find("function double").unwrap();
    assert!(assert_at < sta_at && sta_at < include_at);
    assert!(!sloppy.contains("$262"), "$262 is installed natively");
    assert!(sloppy.ends_with("TEST"));

    let strict = build_source(&harness, &meta, "TEST", Mode::Strict).unwrap();
    assert!(strict.starts_with("\"use strict\";\n"));
    assert_eq!(
        build_source(&harness, &meta, "TEST", Mode::Raw).unwrap(),
        "TEST"
    );
    // A module test's script is the harness alone.
    let module = build_source(&harness, &meta, "TEST", Mode::Module).unwrap();
    assert!(module.contains("function double") && !module.contains("TEST"));
    assert_eq!(
        build_source(
            &harness,
            &self::meta("flags: [module, raw]"),
            "TEST",
            Mode::Module
        )
        .unwrap(),
        ""
    );

    let missing = build_source(
        &harness,
        &self::meta("includes: [nope.js]"),
        "",
        Mode::Sloppy,
    );
    assert_eq!(missing, Err("missing harness file nope.js".to_owned()));
}

#[test]
fn test_judge_compares_with_negative_expectations() {
    let ok = || Ok(());
    let never = || -> Result<(), Error> { panic!("a parse-phase verdict must not run the test") };
    let syntax = || Err(Error::SyntaxError("s".into()));

    let positive = meta("");
    assert_eq!(judge(&positive, Ok(()), ok), Outcome::Pass);
    assert_eq!(
        judge(&positive, Ok(()), || Err(Error::TypeError("t".into()))),
        Outcome::Fail(Error::TypeError("t".into()).to_string())
    );
    assert_eq!(
        judge(&positive, Ok(()), || Err(Error::Terminated)),
        Outcome::Fail("timed out".into())
    );
    assert_eq!(
        judge(&positive, Err(Error::Terminated), never),
        Outcome::Fail("timed out".into())
    );
    assert!(matches!(
        judge(&positive, syntax(), never),
        Outcome::Fail(m) if m.starts_with("early error: ")
    ));

    // A parse-phase test needs an early error, and is never run.
    let parse = meta("negative:\n  phase: parse\n  type: SyntaxError");
    assert_eq!(judge(&parse, syntax(), never), Outcome::Pass);
    assert_eq!(
        judge(&parse, Ok(()), never),
        Outcome::Fail("expected a parse SyntaxError error, but it parsed".into())
    );
    assert!(matches!(
        judge(&parse, Err(Error::Thrown("Test262Error: evaluated".into())), never),
        Outcome::Fail(m) if m.starts_with("expected SyntaxError, got ")
    ));
    assert_eq!(
        judge(&parse, Err(Error::Terminated), never),
        Outcome::Fail("timed out".into())
    );

    // A runtime-phase test must parse, then throw while running.
    let thrown = meta("negative:\n  phase: runtime\n  type: Test262Error");
    assert_eq!(
        judge(&thrown, Ok(()), || Err(Error::Thrown(
            "Test262Error: x".into()
        ))),
        Outcome::Pass
    );
    let runtime_syntax = meta("negative:\n  phase: runtime\n  type: SyntaxError");
    assert_eq!(judge(&runtime_syntax, Ok(()), syntax), Outcome::Pass);
    assert!(matches!(
        judge(&runtime_syntax, syntax(), never),
        Outcome::Fail(m) if m.starts_with("early error: ")
    ));
    let resolution = meta("negative:\n  phase: resolution\n  type: ReferenceError");
    assert_eq!(
        judge(&resolution, Ok(()), ok),
        Outcome::Fail("expected a resolution ReferenceError error, but it completed".into())
    );
    for (error, name) in [
        (Error::ReferenceError(String::new()), "ReferenceError"),
        (Error::RangeError(String::new()), "RangeError"),
        (Error::InternalError(String::new()), "InternalError"),
        (Error::Io(String::new()), "IoError"),
        (Error::Terminated, "Terminated"),
        (Error::Thrown("plain".into()), "plain"),
    ] {
        assert_eq!(error_name(&error), name);
    }
}

#[test]
fn test_find_root_and_discover() {
    let checkout = Checkout::new("discover");
    checkout.test("b/second.js", "", "");
    checkout.test("a/first.js", "", "");
    checkout.write("test/a/helper_FIXTURE.js", "");
    checkout.write("test/a/notes.txt", "");

    let root = find_root(&checkout.path("test/a")).unwrap();
    assert_eq!(root, checkout.root.canonicalize().unwrap());
    assert_eq!(find_root(Path::new("/definitely/not/here")), None);

    let found = discover(&root.join("test")).unwrap();
    let names: Vec<_> = found
        .iter()
        .map(|p| {
            p.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert_eq!(names, ["test/a/first.js", "test/b/second.js"]);
    assert_eq!(discover(&root.join("test/a/first.js")).unwrap().len(), 1);
}

#[test]
fn test_run_tests_judges_each_mode() {
    let checkout = Checkout::new("run");
    checkout.test("pass.js", "es5id: 1", "assert.sameValue(1 + 1, 2);");
    checkout.test("fail.js", "es5id: 2", "assert.sameValue(1, 2, 'one');");
    checkout.test(
        "strict-this.js",
        "es5id: 3",
        "assert.sameValue((function () { return this; })() === undefined, false);",
    );
    checkout.test(
        "include.js",
        "includes: [double.js]",
        "assert.sameValue(double(2), 4);",
    );
    checkout.test(
        "negative.js",
        "negative:\n  phase: parse\n  type: SyntaxError\nflags: [onlyStrict]",
        "$DONOTEVALUATE();\nwith ({}) {}",
    );
    checkout.test(
        "raw.js",
        "flags: [raw]",
        "if (typeof assert !== 'undefined') { throw 1; }",
    );
    // Module tests run after the harness, importing from their directory.
    checkout.write("test/module_FIXTURE.js", "export var v = 1;\n");
    checkout.test(
        "module.js",
        "flags: [module]",
        "import { v } from './module_FIXTURE.js';\nassert.sameValue(v, 1);\nassert.sameValue(this, undefined);",
    );
    checkout.test(
        "module-resolution.js",
        "negative:\n  phase: resolution\n  type: SyntaxError\nflags: [module]",
        "$DONOTEVALUATE();\nimport { nope } from './module_FIXTURE.js';",
    );
    checkout.test(
        "module-parse.js",
        "negative:\n  phase: parse\n  type: SyntaxError\nflags: [module]",
        "$DONOTEVALUATE();\nvar await;",
    );
    checkout.test("bad.js", "negative:\n  phase: early\n  type: E", "");
    checkout.test("missing-include.js", "includes: [nope.js]", "");
    checkout.test("loop.js", "flags: [noStrict]", "while (true) {}");
    // A harness that does not parse must not satisfy a parse-phase test.
    checkout.write("harness/broken.js", "var = ;\n");
    checkout.test(
        "broken-harness.js",
        "includes: [broken.js]\nnegative:\n  phase: parse\n  type: SyntaxError\nflags: [noStrict]",
        "$DONOTEVALUATE();\nvar = ;",
    );
    // A runtime-phase SyntaxError must come from running, not parsing.
    checkout.test(
        "runtime-syntax.js",
        "negative:\n  phase: runtime\n  type: SyntaxError\nflags: [noStrict]",
        "eval('var = ;');",
    );
    checkout.test(
        "early-runtime.js",
        "negative:\n  phase: runtime\n  type: SyntaxError\nflags: [noStrict]",
        "var = ;",
    );

    let mut options = options();
    options.timeout = Duration::from_millis(200);
    let (outcomes, report) = run_all(&checkout, &options);

    assert_eq!(outcomes["test/pass.js (sloppy)"], Outcome::Pass);
    assert_eq!(outcomes["test/pass.js (strict)"], Outcome::Pass);
    assert!(matches!(&outcomes["test/fail.js (strict)"], Outcome::Fail(m) if m.contains("one")));
    assert_eq!(outcomes["test/strict-this.js (sloppy)"], Outcome::Pass);
    assert!(matches!(
        outcomes["test/strict-this.js (strict)"],
        Outcome::Fail(_)
    ));
    assert_eq!(outcomes["test/include.js (strict)"], Outcome::Pass);
    assert_eq!(outcomes["test/negative.js (strict)"], Outcome::Pass);
    assert!(!outcomes.contains_key("test/negative.js (sloppy)"));
    assert_eq!(outcomes["test/raw.js (raw)"], Outcome::Pass);
    assert!(matches!(&outcomes["test/bad.js (sloppy)"], Outcome::Fail(m)
        if m == "bad frontmatter: unknown negative phase 'early'"));
    assert!(
        matches!(&outcomes["test/missing-include.js (sloppy)"], Outcome::Fail(m)
        if m == "missing harness file nope.js")
    );
    assert_eq!(
        outcomes["test/loop.js (sloppy)"],
        Outcome::Fail("timed out".into())
    );
    assert!(
        matches!(&outcomes["test/broken-harness.js (sloppy)"], Outcome::Fail(m)
        if m.starts_with("the harness does not parse: "))
    );
    assert_eq!(outcomes["test/runtime-syntax.js (sloppy)"], Outcome::Pass);
    assert!(
        matches!(&outcomes["test/early-runtime.js (sloppy)"], Outcome::Fail(m)
        if m.starts_with("early error: "))
    );
    assert_eq!(outcomes["test/module.js (module)"], Outcome::Pass);
    assert_eq!(
        outcomes["test/module-resolution.js (module)"],
        Outcome::Pass
    );
    assert_eq!(outcomes["test/module-parse.js (module)"], Outcome::Pass);
    assert!(report.skipped.is_empty());
    assert_eq!(report.passed(), 11);
    assert_eq!(report.failures().len(), 9);
    let keys: Vec<_> = report.failures().iter().map(|f| f.key()).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);

    let mut es5 = options;
    es5.subset = Subset::Es5;
    let (es5_outcomes, es5_report) = run_all(&checkout, &es5);
    // bad.js fails on its frontmatter before it can be filtered.
    assert_eq!(es5_outcomes.len(), 7);
    assert_eq!(es5_report.skipped[&SkipReason::NotEs5], 11);
}

#[test]
fn test_compare_with_expectations() {
    let checkout = Checkout::new("expectations");
    checkout.write(
        "known.txt",
        "# known failures\n\ntest/a.js (strict)\ntest/b.js (sloppy)\ntest/gone.js (sloppy)\n",
    );
    let expected = read_expectations(&checkout.path("known.txt")).unwrap();
    assert_eq!(expected.len(), 3);
    assert!(read_expectations(&checkout.path("absent.txt")).is_err());

    let result = |id: &str, mode, pass: bool| TestResult {
        id: id.to_owned(),
        mode,
        outcome: if pass {
            Outcome::Pass
        } else {
            Outcome::Fail("x".into())
        },
    };
    let report = Report {
        results: vec![
            result("test/a.js", Mode::Strict, false),
            result("test/b.js", Mode::Sloppy, true),
            result("test/c.js", Mode::Sloppy, false),
            result("test/d.js", Mode::Sloppy, true),
        ],
        skipped: BTreeMap::new(),
    };
    assert_eq!(
        compare(&report, &expected),
        Comparison {
            new_failures: vec!["test/c.js (sloppy)".into()],
            newly_passing: vec!["test/b.js (sloppy)".into()],
        }
    );
}

#[test]
fn test_main_reports_writes_failures_and_honours_expectations() {
    let checkout = Checkout::new("main");
    checkout.test("ok.js", "es5id: 1", "assert(true);");
    checkout.test(
        "bad.js",
        "es5id: 2\nflags: [noStrict]",
        "assert(false, 'nope');",
    );
    let failures = checkout.path("failures.txt");
    let failures_arg = failures.to_string_lossy().into_owned();

    let ok = main(&checkout.args(&["-q", "--failures", &failures_arg])).unwrap();
    assert!(!ok, "a failure fails the run");
    assert_eq!(
        fs::read_to_string(&failures).unwrap(),
        "test/bad.js (sloppy)\n"
    );

    let ok = main(&checkout.args(&["--expect", &failures_arg])).unwrap();
    assert!(ok, "known failures do not fail the run");

    checkout.write("empty.txt", "");
    let empty = checkout.path("empty.txt").to_string_lossy().into_owned();
    assert!(!main(&checkout.args(&["--expect", &empty])).unwrap());

    checkout.test("bad.js", "es5id: 2", "assert(true);");
    let ok =
        main(&checkout.args(&["--expect", &failures_arg, "--failures", &failures_arg])).unwrap();
    assert!(ok);
    assert_eq!(fs::read_to_string(&failures).unwrap(), "# no failures\n");
}

#[test]
fn test_main_rejects_bad_setups() {
    assert_eq!(
        main(&[]).unwrap_err(),
        "--test262 needs at least one test path"
    );
    let outside = main(&["/definitely/not/here".to_owned()]).unwrap_err();
    assert!(
        outside.contains("is not inside a Test262 checkout"),
        "{outside}"
    );

    let checkout = Checkout::new("bad-setups");
    let other = Checkout::new("bad-setups-other");
    let mut args = checkout.args(&[]);
    args.push(other.path("test").to_string_lossy().into_owned());
    let error = main(&args).unwrap_err();
    assert!(error.contains("is outside"), "{error}");

    let mut args = checkout.args(&[]);
    args.push(
        checkout
            .path("test/missing.js")
            .to_string_lossy()
            .into_owned(),
    );
    assert!(main(&args).unwrap_err().contains("missing.js"));

    let expect = checkout.path("absent.txt").to_string_lossy().into_owned();
    assert!(
        main(&checkout.args(&["--expect", &expect]))
            .unwrap_err()
            .contains("absent.txt")
    );
}

#[test]
fn test_set_on_drop_stops_a_waiting_thread_when_the_scope_panics() {
    let done = AtomicBool::new(false);
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(1));
                }
            });
            let _finished = SetOnDrop(&done);
            panic!("a worker failed to spawn");
        });
    }));
    assert!(result.is_err());
    assert!(done.load(Ordering::Relaxed));
}

#[test]
fn test_async_tests_report_through_done() {
    let checkout = Checkout::new("async");
    checkout.write(
        "harness/doneprintHandle.js",
        "function $DONE(error) {\n\
           if (error) { print('Test262:AsyncTestFailure:' + error.name + ': ' + error.message); }\n\
           else { print('Test262:AsyncTestComplete'); }\n\
         }\n",
    );
    checkout.test(
        "done.js",
        "flags: [async]",
        "Promise.resolve(2).then(v => { assert.sameValue(v, 2); }).then($DONE, $DONE);",
    );
    checkout.test(
        "failed.js",
        "flags: [async]",
        "Promise.resolve(1).then(v => { assert.sameValue(v, 2, 'two'); }).then($DONE, $DONE);",
    );
    checkout.test("silent.js", "flags: [async]", "Promise.resolve();");
    checkout.test(
        "twice.js",
        "flags: [async]",
        "$DONE(); $DONE(new Test262Error('again'));",
    );
    let (outcomes, _) = run_all(&checkout, &options());
    assert!(
        matches!(&outcomes["test/twice.js (sloppy)"], Outcome::Fail(m) if m.contains("again")),
        "{:?}",
        outcomes["test/twice.js (sloppy)"]
    );
    assert_eq!(outcomes["test/done.js (sloppy)"], Outcome::Pass);
    assert_eq!(outcomes["test/done.js (strict)"], Outcome::Pass);
    assert!(
        matches!(&outcomes["test/failed.js (sloppy)"], Outcome::Fail(m) if m.contains("two")),
        "{:?}",
        outcomes["test/failed.js (sloppy)"]
    );
    assert!(
        matches!(&outcomes["test/silent.js (sloppy)"], Outcome::Fail(m) if m.contains("$DONE")),
        "{:?}",
        outcomes["test/silent.js (sloppy)"]
    );
}
