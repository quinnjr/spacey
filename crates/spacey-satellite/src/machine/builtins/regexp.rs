// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `RegExp`, `RegExp.prototype` (ES5 15.10) and the regular-expression
//! side of `String.prototype.match`, `search`, `replace` and `split`
//! (15.5.4.10-14).
//!
//! The matching itself is `machine::regex`'s. A `RegExp` object keeps its
//! compiled pattern behind an `Rc` (see [`RegExpData`]); natives clone the
//! handle before they run script, so no borrow of the object is held across
//! a call.
//!
//! Regular-expression literals are compiled when their script is (an
//! invalid one is a `SyntaxError` before anything runs, see
//! [`check_literals`]) and give a fresh object each time they are
//! evaluated (ES5 7.8.5). The compiled program is kept with its literal
//! (see [`LiteralTable`]) for as long as the code holding it lives, so a
//! literal is compiled once.
//!
//! # Budgets
//!
//! The compiler and the matcher call [`regexp_step_hook`] as they work.
//! Today the hook only enforces a budget of steps per built-in call (and
//! per pattern compiled), [`DEFAULT_STEP_LIMIT`] by default (see
//! [`Context::set_regexp_step_limit`]), and throws `RangeError: regular
//! expression too complex` past it; that is what stops catastrophic
//! backtracking. The matcher's backtracking stacks have a byte budget,
//! 256 MiB by default (see
//! [`Context::set_regexp_backtrack_limit`]); a match that needs more throws
//! the same `RangeError`.
//!
//! # ES5 choices
//!
//! These follow ES5.1 where later editions differ:
//!
//! - A failed `exec` or `test` sets `lastIndex` to 0 even for a non-global
//!   regexp (15.10.6.2 step 9.a.i), so on a frozen regexp it throws a
//!   `TypeError`.
//! - `lastIndex` is read with ToInteger, not ToLength: a negative one (as
//!   `-1`) fails the match and resets it to 0, where ES2015 would clamp it
//!   to 0 and search.
//! - `RegExp(/a/, "g")` and `new RegExp(/a/, "g")` are `TypeError`s
//!   (15.10.4.1); ES2015 allows new flags.
//! - `source`, `global`, `ignoreCase`, `multiline` and `lastIndex` are own,
//!   non-configurable data properties (15.10.7), so `delete r.source` is
//!   `false`; ES2015 made the first four accessors on the prototype.
//!
//! One rule follows ES2015 instead: a global `match` or `replace` moves
//! `lastIndex` one past every empty match (21.2.5.6 step 8.f.iii.4), where
//! ES5.1's `previousLastIndex` test returned the same empty match twice when
//! one followed a non-empty search (`"abc".match(/$/g)`).

use std::rc::Rc;
use std::sync::{Arc, Weak};

use rustc_hash::FxHashMap;

use crate::compiler::{Constant, FunctionTemplate};
use crate::machine::builtins::{
    define_constructor, define_method, new_string_from_units, range_error, to_integer, type_error,
};
use crate::machine::function::STACK_OVERFLOW;
use crate::machine::realm::Intrinsic;
use crate::machine::regex::{Captures, CompileError, Exec, MatchError, PatternError, Regex};
use crate::machine::{
    CallArgs, Context, ErrorKind, Gc, JsResult, JsString, NativeFn, Object, ObjectKind,
    PropertyDescriptor, RegExpData, Thrown, Value,
};

/// The matcher steps one built-in call may take by default. A step is one
/// instruction or one unit a repetition consumes; an optimised build runs
/// about 500 million a second (measured on `/(a+)+$/`, the worst case for
/// steps per unit of work), so the limit stops only matches that would run
/// for some 20 seconds or more.
pub(crate) const DEFAULT_STEP_LIMIT: u64 = 10_000_000_000;

/// The message of the `RangeError` a too costly match throws.
const TOO_COMPLEX: &str = "regular expression too complex";

/// The fewest entries the literal table holds before it drops the
/// entries of dead code.
const MIN_PRUNE: usize = 64;

/// The fewest bytes [`Context::set_regexp_backtrack_limit`] accepts.
pub(crate) const MIN_BACKTRACK_BYTES: usize = 64 << 10;

/// The compiled programs of regular-expression literals, by the code that
/// holds them: the address of their function template and their constant
/// index. Each entry keeps a weak reference to its template, which both
/// tells whether the template is alive and keeps its address from being
/// reused while the entry exists; entries of dead templates are dropped
/// whenever the table has doubled since the last time.
#[derive(Default)]
pub(crate) struct LiteralTable {
    entries: FxHashMap<(usize, usize), (Weak<FunctionTemplate>, Rc<Regex>)>,
    prune_at: usize,
}

impl LiteralTable {
    fn get(&self, template: &FunctionTemplate, index: usize) -> Option<Rc<Regex>> {
        let key = (std::ptr::from_ref(template) as usize, index);
        let (owner, regex) = self.entries.get(&key)?;
        (owner.strong_count() > 0).then(|| Rc::clone(regex))
    }

    fn insert(&mut self, template: &Arc<FunctionTemplate>, index: usize, regex: Rc<Regex>) {
        if self.entries.len() >= self.prune_at {
            self.entries
                .retain(|_, (owner, _)| owner.strong_count() > 0);
            self.prune_at = (2 * self.entries.len()).max(MIN_PRUNE);
        }
        let key = (Arc::as_ptr(template) as usize, index);
        self.entries.insert(key, (Arc::downgrade(template), regex));
    }

    /// The number of entries, live or not yet pruned.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

impl Context {
    /// Sets the most steps one regular-expression built-in call (or one
    /// pattern compiled) may take before it throws `RangeError: regular
    /// expression too complex`. A step is one matcher instruction or one
    /// unit a repetition consumes; the default, 10 billion, is well over
    /// ten seconds of matching.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// cx.set_regexp_step_limit(10_000);
    /// let origin = ScriptOrigin { name: "re.js", line: 1 };
    /// let script = "/(a+)+b/.test('aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa');";
    /// cx.scope(|s| {
    ///     assert!(s.evaluate(script, &origin).is_err());
    ///     assert!(s.take_exception().is_some());
    /// });
    /// ```
    pub fn set_regexp_step_limit(&mut self, steps: u64) {
        self.regexp_step_limit = steps;
    }

    /// Sets the most bytes the backtracking stacks of one match may take
    /// (256 MiB by default); a match that needs more throws `RangeError:
    /// regular expression too complex`. A backtracking point takes 20
    /// bytes, an undone capture or counter 8. Values below 64 KiB are
    /// raised to 64 KiB, which leaves room for any ordinary small pattern
    /// (some three thousand nested choices or loop iterations).
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// cx.set_regexp_backtrack_limit(0); // raised to 64 KiB
    /// let origin = ScriptOrigin { name: "re.js", line: 1 };
    /// let small = "/(a|b)(c)/.test('bc');";
    /// let script = "/^(?:ab)*$/.test(new Array(10001).join('ab'));";
    /// cx.scope(|s| {
    ///     let v = s.evaluate(small, &origin).unwrap();
    ///     assert_eq!(s.as_boolean(v), Some(true));
    ///     assert!(s.evaluate(script, &origin).is_err());
    ///     assert!(s.take_exception().is_some());
    /// });
    ///
    /// cx.set_regexp_backtrack_limit(1 << 20);
    /// cx.scope(|s| {
    ///     let v = s.evaluate(script, &origin).unwrap();
    ///     assert_eq!(s.as_boolean(v), Some(true));
    /// });
    /// ```
    pub fn set_regexp_backtrack_limit(&mut self, bytes: usize) {
        self.regexp_backtrack_limit = bytes.max(MIN_BACKTRACK_BYTES);
    }
}

/// The step hook of the matcher: called with the number of steps `steps`
/// the matcher took since the last call (at least every
/// `regex::TICK_INTERVAL` steps, and when a match attempt ends), with
/// `used` the steps the current built-in call has taken so far.
///
/// Contract: returning `Err(Thrown)` stops the matcher, and the built-in
/// propagates that `Thrown` as it is, so the hook must leave the exception
/// it wants pending (or put the context in the terminating state). Today it
/// throws `RangeError: regular expression too complex` once `used` passes
/// `Context::regexp_step_limit`, and polls for interrupts (see
/// `machine::interrupt`), so a long match or compilation can be
/// terminated.
pub(crate) fn regexp_step_hook(cx: &mut Context, used: &mut u64, steps: u64) -> JsResult<()> {
    cx.check_interrupt()?;
    *used = used.saturating_add(steps);
    if *used > cx.regexp_step_limit {
        return Err(range_error(cx, TOO_COMPLEX));
    }
    Ok(())
}

/// Runs `f` on a matcher for `regex` over `input` that has
/// [`regexp_step_hook`] as its hook and the context's backtracking budget.
fn run<T>(
    cx: &mut Context,
    used: &mut u64,
    regex: &Regex,
    input: &[u16],
    f: impl FnOnce(&mut Exec<'_>) -> Result<T, MatchError>,
) -> JsResult<T> {
    let max_bytes = cx.regexp_backtrack_limit;
    let mut stopped: Option<Thrown> = None;
    let mut hook = |steps| match regexp_step_hook(cx, used, steps) {
        Ok(()) => true,
        Err(thrown) => {
            stopped = Some(thrown);
            false
        }
    };
    let result = f(&mut regex.exec(input, max_bytes, &mut hook));
    match result {
        Ok(v) => Ok(v),
        Err(MatchError::Stopped) => Err(stopped.expect("the hook threw")),
        Err(MatchError::TooComplex) => Err(range_error(cx, TOO_COMPLEX)),
    }
}

/// Compiles `pattern` with `flags`, with [`regexp_step_hook`] as the
/// compiler's hook: `Err` when the hook threw, `Ok(Err(_))` for an invalid
/// pattern.
fn compile(
    cx: &mut Context,
    pattern: &[u16],
    flags: &[u16],
) -> JsResult<Result<Regex, PatternError>> {
    let mut used = 0;
    let mut stopped: Option<Thrown> = None;
    let budget = cx.vm.stack_budget;
    let result = Regex::compile(pattern, flags, budget, &mut |steps| match regexp_step_hook(
        cx, &mut used, steps,
    ) {
        Ok(()) => true,
        Err(thrown) => {
            stopped = Some(thrown);
            false
        }
    });
    match result {
        Ok(regex) => Ok(Ok(regex)),
        Err(CompileError::Syntax(e)) => Ok(Err(e)),
        Err(CompileError::Stopped) => Err(stopped.expect("the hook threw")),
        // Out of stack, as when a call nests too deep.
        Err(CompileError::StackExhausted) => Err(range_error(cx, STACK_OVERFLOW)),
    }
}

/// [`compile`], with an invalid pattern thrown as a `SyntaxError`.
fn compile_or_throw(cx: &mut Context, pattern: &[u16], flags: &[u16]) -> JsResult<Rc<Regex>> {
    match compile(cx, pattern, flags)? {
        Ok(regex) => Ok(Rc::new(regex)),
        Err(e) => Err(cx.throw_error(ErrorKind::Syntax, &e.0)),
    }
}

/// Defines `RegExp` and the methods and properties of `RegExp.prototype`.
pub(crate) fn install(cx: &mut Context) {
    let constructor = define_constructor(
        cx,
        "RegExp",
        2,
        regexp_constructor,
        &[],
        Intrinsic::RegExpPrototype,
        Intrinsic::RegExp,
    );
    crate::machine::builtins::define_species(cx, constructor);
    let proto = cx.realm.intrinsic(Intrinsic::RegExpPrototype);
    let regex = regexp_of(Value::object(proto)).expect("RegExp.prototype is a RegExp");
    define_regexp_properties(cx, proto, &regex);
    let methods: [(&str, u32, NativeFn); 3] = [
        ("exec", 1, exec),
        ("test", 1, test),
        ("toString", 0, to_string),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
}

/// The own properties of a `RegExp` object (ES5 15.10.7): `source`,
/// `global`, `ignoreCase` and `multiline` are read-only, `lastIndex` is
/// writable and starts at 0; none is enumerable or configurable.
fn define_regexp_properties(cx: &mut Context, o: Gc<Object>, regex: &Regex) {
    let source = new_string_from_units(cx, &regex.source);
    for (name, value, writable) in [
        ("source", source, false),
        ("global", Value::boolean(regex.global), false),
        ("ignoreCase", Value::boolean(regex.ignore_case), false),
        ("multiline", Value::boolean(regex.multiline), false),
        ("lastIndex", Value::number(0.0), true),
    ] {
        let key = cx.key(name);
        let defined =
            o.define_own_property(key, PropertyDescriptor::data(value, writable, false, false));
        debug_assert!(defined, "a fresh RegExp accepts its properties");
    }
}

/// A new `RegExp` object for `regex`.
fn new_regexp(cx: &mut Context, regex: Rc<Regex>) -> Gc<Object> {
    let proto = Some(cx.realm.intrinsic(Intrinsic::RegExpPrototype));
    let o = cx.heap.alloc(Object::new(
        proto,
        ObjectKind::RegExp(RegExpData {
            regex: Rc::clone(&regex),
        }),
    ));
    define_regexp_properties(cx, o, &regex);
    o
}

/// The compiled pattern of `v` if it is a `RegExp` object.
fn regexp_of(v: Value) -> Option<Rc<Regex>> {
    match &*v.as_object()?.kind() {
        ObjectKind::RegExp(data) => Some(Rc::clone(&data.regex)),
        _ => None,
    }
}

fn units_of(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// The `/pattern/flags` of constant `index` of `template`.
fn literal_parts(template: &FunctionTemplate, index: usize) -> (&str, &str) {
    match &template.code.constants[index] {
        Constant::RegExp { pattern, flags } => (pattern, flags),
        _ => unreachable!("the constant is a regular-expression literal"),
    }
}

/// The compiled program of the literal at constant `index` of `template`,
/// from the context's [`LiteralTable`] or compiled and recorded there:
/// `Err` when the step hook threw, `Ok(Err(message))` for an invalid
/// literal.
fn compile_literal(
    cx: &mut Context,
    template: &Arc<FunctionTemplate>,
    index: usize,
) -> JsResult<Result<Rc<Regex>, String>> {
    if let Some(regex) = cx.regexp_literals.get(template, index) {
        return Ok(Ok(regex));
    }
    let (pattern, flags) = literal_parts(template, index);
    // The pattern is source text, which may encode lone surrogates.
    let pattern = crate::lexer::source_text::decode_units(pattern);
    let regex = match compile(cx, &pattern, &units_of(flags))? {
        Ok(regex) => Rc::new(regex),
        Err(e) => return Ok(Err(e.0)),
    };
    cx.regexp_literals
        .insert(template, index, Rc::clone(&regex));
    Ok(Ok(regex))
}

/// Compiles every regular-expression literal of `template` and of the
/// functions nested in it, so that an invalid one is reported before the
/// script runs (ES5 7.8.5: the error is an early error), and records the
/// programs for [`regexp_from_literal`]. `Ok(Err(message))` carries the
/// message of the `SyntaxError` for the first invalid literal; `Err` means
/// the step hook threw while compiling.
pub(crate) fn check_literals(
    cx: &mut Context,
    template: &Arc<FunctionTemplate>,
) -> JsResult<Result<(), String>> {
    let mut pending = vec![template];
    while let Some(t) = pending.pop() {
        for (index, constant) in t.code.constants.iter().enumerate() {
            match constant {
                Constant::RegExp { .. } => {
                    if let Err(message) = compile_literal(cx, t, index)? {
                        return Ok(Err(message));
                    }
                }
                Constant::Function(f) => pending.push(f),
                _ => {}
            }
        }
    }
    Ok(Ok(()))
}

/// Evaluates the literal at constant `index` of `template`: a new
/// `RegExp` object each time, sharing the program compiled once.
///
/// # Errors
///
/// A `SyntaxError` for an invalid pattern or flags (normally caught by
/// [`check_literals`] first).
pub(crate) fn regexp_from_literal(
    cx: &mut Context,
    template: &Arc<FunctionTemplate>,
    index: usize,
) -> JsResult<Value> {
    match compile_literal(cx, template, index)? {
        Ok(regex) => Ok(Value::object(new_regexp(cx, regex))),
        Err(message) => Err(cx.throw_error(ErrorKind::Syntax, &message)),
    }
}

/// `RegExp(pattern, flags)` (ES5 15.10.3.1) gives back a `RegExp` pattern
/// when `flags` is undefined; otherwise, and for `new RegExp(pattern,
/// flags)` (15.10.4.1), a new object.
fn regexp_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (pattern, flags) = (args.get(0), args.get(1));
    if let Some(regex) = regexp_of(pattern) {
        if !flags.is_undefined() {
            return Err(type_error(
                cx,
                "Cannot supply flags when constructing one RegExp from another",
            ));
        }
        if args.new_target.is_none() {
            return Ok(pattern);
        }
        return Ok(Value::object(new_regexp(cx, regex)));
    }
    let p = if pattern.is_undefined() {
        Vec::new()
    } else {
        cx.to_string(pattern)?.code_units().to_vec()
    };
    let f = if flags.is_undefined() {
        Vec::new()
    } else {
        cx.to_string(flags)?.code_units().to_vec()
    };
    let regex = compile_or_throw(cx, &p, &f)?;
    Ok(Value::object(new_regexp(cx, regex)))
}

/// The `RegExp` object `this` is and its pattern; a `TypeError` otherwise.
fn this_regexp(cx: &mut Context, this: Value, method: &str) -> JsResult<(Gc<Object>, Rc<Regex>)> {
    match (this.as_object(), regexp_of(this)) {
        (Some(o), Some(regex)) => Ok((o, regex)),
        _ => Err(type_error(
            cx,
            &format!("RegExp.prototype.{method} called on an object that is not a RegExp"),
        )),
    }
}

/// `[[Put]]` of `lastIndex` on `r` with `Throw` true.
fn set_last_index(cx: &mut Context, r: Gc<Object>, value: f64) -> JsResult<()> {
    let key = cx.key("lastIndex");
    if cx.set(r, key, Value::number(value))? {
        Ok(())
    } else {
        Err(type_error(
            cx,
            "Cannot assign to read only property 'lastIndex'",
        ))
    }
}

/// ToInteger(`r.lastIndex`).
fn get_last_index(cx: &mut Context, r: Gc<Object>) -> JsResult<f64> {
    let key = cx.key("lastIndex");
    let v = cx.get(r, key)?;
    to_integer(cx, v)
}

/// The matching part of `RegExp.prototype.exec` (ES5 15.10.6.2 steps
/// 4-11): reads `lastIndex` (a global regexp searches from it), sets it to
/// the end of the match for a global regexp and to 0 on failure. `s` must
/// be rooted; `used` counts the matcher's steps for this built-in call.
fn builtin_exec(
    cx: &mut Context,
    r: Gc<Object>,
    regex: &Regex,
    s: Gc<JsString>,
    used: &mut u64,
) -> JsResult<Option<Captures>> {
    let i = get_last_index(cx, r)?;
    let i = if regex.global { i } else { 0.0 };
    if i < 0.0 || i > s.len() as f64 {
        set_last_index(cx, r, 0.0)?;
        return Ok(None);
    }
    let units = s.code_units();
    match run(cx, used, regex, units, |exec| exec.search(i as usize))? {
        None => {
            set_last_index(cx, r, 0.0)?;
            Ok(None)
        }
        Some(caps) => {
            if regex.global {
                let (_, end) = caps[0].expect("a match has a whole-match range");
                set_last_index(cx, r, end as f64)?;
            }
            Ok(Some(caps))
        }
    }
}

/// The value of capture `c` of `s`: its text, or `undefined`.
fn capture_value(cx: &mut Context, s: Gc<JsString>, c: Option<(usize, usize)>) -> Value {
    match c {
        Some((start, end)) => new_string_from_units(cx, &s.code_units()[start..end]),
        None => Value::UNDEFINED,
    }
}

/// The array `exec` returns (ES5 15.10.6.2 steps 12-20): the match and its
/// captures, with `index` and `input`.
fn exec_result(cx: &mut Context, s: Gc<JsString>, caps: &Captures) -> Value {
    // Allocation never collects, so the elements need no rooting.
    let elements: Vec<Value> = caps.iter().map(|&c| capture_value(cx, s, c)).collect();
    let array = cx.new_array(&elements);
    let (start, _) = caps[0].expect("a match has a whole-match range");
    for (name, value) in [
        ("index", Value::number(start as f64)),
        ("input", Value::string(s)),
    ] {
        let key = cx.key(name);
        let defined =
            array.define_own_property(key, PropertyDescriptor::data(value, true, true, true));
        debug_assert!(defined, "a fresh array accepts new properties");
    }
    Value::object(array)
}

/// ToString(`v`), rooted in the caller's root scope.
fn rooted_string(cx: &mut Context, v: Value) -> JsResult<Gc<JsString>> {
    let s = cx.to_string(v)?;
    cx.root(Value::string(s));
    Ok(s)
}

/// `RegExp.prototype.exec(string)` (ES5 15.10.6.2).
fn exec(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let (r, regex) = this_regexp(cx, args.this, "exec")?;
        let s = rooted_string(cx, args.get(0))?;
        Ok(match builtin_exec(cx, r, &regex, s, &mut 0)? {
            Some(caps) => exec_result(cx, s, &caps),
            None => Value::NULL,
        })
    })
}

/// `RegExp.prototype.test(string)` (ES5 15.10.6.3).
fn test(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let (r, regex) = this_regexp(cx, args.this, "test")?;
        let s = rooted_string(cx, args.get(0))?;
        let found = builtin_exec(cx, r, &regex, s, &mut 0)?;
        Ok(Value::boolean(found.is_some()))
    })
}

/// `RegExp.prototype.toString()` (ES5 15.10.6.4): `/source/flags`.
fn to_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let (_, regex) = this_regexp(cx, args.this, "toString")?;
    let mut units = vec![u16::from(b'/')];
    units.extend_from_slice(&regex.source);
    units.push(u16::from(b'/'));
    units.extend(regex.flags_string().encode_utf16());
    Ok(new_string_from_units(cx, &units))
}

/// The `RegExp` `v` is, or a new one made as by `new RegExp(v)` (ES5
/// 15.5.4.10 step 3), rooted in the caller's root scope.
fn to_regexp(cx: &mut Context, v: Value) -> JsResult<(Gc<Object>, Rc<Regex>)> {
    if let (Some(o), Some(regex)) = (v.as_object(), regexp_of(v)) {
        return Ok((o, regex));
    }
    let pattern = if v.is_undefined() {
        Vec::new()
    } else {
        cx.to_string(v)?.code_units().to_vec()
    };
    let regex = compile_or_throw(cx, &pattern, &[])?;
    let o = new_regexp(cx, Rc::clone(&regex));
    cx.root(Value::object(o));
    Ok((o, regex))
}

/// Every match of the global `r` in `s`, found the way
/// `String.prototype.match` finds them (ES5 15.5.4.10 step 8): `lastIndex`
/// starts at 0, each `exec` moves it, an empty match moves it one past its
/// end (as ES2015 21.2.5.6 does: ES5.1's `previousLastIndex` test let an
/// empty match found after a non-empty search be found twice), and the
/// final failed `exec` leaves it at 0.
fn global_matches(
    cx: &mut Context,
    r: Gc<Object>,
    regex: &Regex,
    s: Gc<JsString>,
    used: &mut u64,
) -> JsResult<Vec<Captures>> {
    set_last_index(cx, r, 0.0)?;
    let mut matches = Vec::new();
    while let Some(caps) = builtin_exec(cx, r, regex, s, used)? {
        let (start, end) = caps[0].expect("a match has a whole-match range");
        if start == end {
            set_last_index(cx, r, end as f64 + 1.0)?;
        }
        matches.push(caps);
    }
    Ok(matches)
}

/// `String.prototype.match(regexp)` (ES5 15.5.4.10) on the rooted string
/// `s`.
pub(crate) fn string_match(cx: &mut Context, s: Gc<JsString>, regexp: Value) -> JsResult<Value> {
    let (r, regex) = to_regexp(cx, regexp)?;
    let mut used = 0;
    if !regex.global {
        return Ok(match builtin_exec(cx, r, &regex, s, &mut used)? {
            Some(caps) => exec_result(cx, s, &caps),
            None => Value::NULL,
        });
    }
    let matches = global_matches(cx, r, &regex, s, &mut used)?;
    if matches.is_empty() {
        return Ok(Value::NULL);
    }
    let elements: Vec<Value> = matches
        .iter()
        .map(|caps| capture_value(cx, s, caps[0]))
        .collect();
    Ok(Value::object(cx.new_array(&elements)))
}

/// `String.prototype.search(regexp)` (ES5 15.5.4.12) on the rooted string
/// `s`: the index of the first match from the start, whatever `lastIndex`
/// and `global` say; `lastIndex` is left alone.
pub(crate) fn string_search(cx: &mut Context, s: Gc<JsString>, regexp: Value) -> JsResult<Value> {
    let (_, regex) = to_regexp(cx, regexp)?;
    let units = s.code_units();
    let found = run(cx, &mut 0, &regex, units, |exec| exec.search(0))?;
    Ok(Value::number(found.map_or(-1.0, |caps| {
        caps[0].expect("a match has a whole-match range").0 as f64
    })))
}

/// `String.prototype.replace(searchValue, replaceValue)` (ES5 15.5.4.11)
/// for the `RegExp` `r` on the rooted string `s`: the first match, or every
/// match of a global `r` (with `lastIndex` as `match` leaves it), replaced
/// by `replaceValue(match, p1, ..., pm, offset, string)` if it is a
/// function, otherwise by `replaceValue` expanded by
/// [`expand_replacement`].
pub(crate) fn string_replace(
    cx: &mut Context,
    s: Gc<JsString>,
    r: Gc<Object>,
    replace_value: Value,
) -> JsResult<Value> {
    let regex = regexp_of(Value::object(r)).expect("the caller checked for a RegExp");
    let template = if cx.is_callable(replace_value) {
        None
    } else {
        Some(rooted_string(cx, replace_value)?)
    };
    let mut used = 0;
    let matches = if regex.global {
        global_matches(cx, r, &regex, s, &mut used)?
    } else {
        builtin_exec(cx, r, &regex, s, &mut used)?
            .into_iter()
            .collect()
    };
    let units = s.code_units();
    let mut result = Vec::with_capacity(units.len());
    let mut last = 0;
    let limit = cx.max_string_length;
    for caps in &matches {
        let (start, end) = caps[0].expect("a match has a whole-match range");
        cx.check_string_length(result.len() + (start - last))?;
        result.extend_from_slice(&units[last..start]);
        match template {
            Some(template) => {
                if expand_replacement(&mut result, template.code_units(), units, caps, limit)
                    .is_err()
                {
                    return Err(range_error(cx, "Invalid string length"));
                }
            }
            None => {
                // Allocation never collects; the call roots its arguments.
                let mut call_args: Vec<Value> =
                    caps.iter().map(|&c| capture_value(cx, s, c)).collect();
                call_args.push(Value::number(start as f64));
                call_args.push(Value::string(s));
                let replacement = cx.call(replace_value, Value::UNDEFINED, &call_args)?;
                let replacement = cx.to_string(replacement)?;
                cx.check_string_length(result.len() + replacement.len())?;
                result.extend_from_slice(replacement.code_units());
            }
        }
        last = end;
    }
    cx.check_string_length(result.len() + (units.len() - last))?;
    result.extend_from_slice(&units[last..]);
    Ok(new_string_from_units(cx, &result))
}

/// Appends `template` to `out` with the replacement patterns of ES5
/// 15.5.4.11 Table 22 substituted: `$$`, `$&` (the match), `` $` `` (the
/// part of `subject` before it), `$'` (after it), and `$n`/`$nn` for
/// captures 1-99 that exist (empty when the capture did not take part).
/// `caps[0]` is the match. A `$` that starts no pattern is kept, and so is
/// `$nn` naming a capture that does not exist (but `$n` with its first
/// digit is tried before giving up). `Err(())` when `out` would grow past
/// `limit` code units; `out` is then left part-built.
pub(crate) fn expand_replacement(
    out: &mut Vec<u16>,
    template: &[u16],
    subject: &[u16],
    caps: &[Option<(usize, usize)>],
    limit: usize,
) -> Result<(), ()> {
    const DOLLAR: u16 = b'$' as u16;
    let (start, end) = caps[0].expect("a match has a whole-match range");
    let digit = |u: Option<&u16>| {
        u.filter(|&&u| (0x30..=0x39).contains(&u))
            .map(|&u| usize::from(u - 0x30))
    };
    let push = |out: &mut Vec<u16>, piece: &[u16]| {
        if out.len() + piece.len() > limit {
            return Err(());
        }
        out.extend_from_slice(piece);
        Ok(())
    };
    let push_capture = |out: &mut Vec<u16>, n: usize| match caps[n] {
        Some((s, e)) => push(out, &subject[s..e]),
        None => Ok(()),
    };
    let mut i = 0;
    while i < template.len() {
        let unit = template[i];
        if unit == DOLLAR && i + 1 < template.len() {
            let piece: Option<&[u16]> = match template[i + 1] {
                u if u == DOLLAR => Some(&[DOLLAR]),
                u if u == u16::from(b'&') => Some(&subject[start..end]),
                u if u == u16::from(b'`') => Some(&subject[..start]),
                u if u == u16::from(b'\'') => Some(&subject[end..]),
                _ => None,
            };
            if let Some(piece) = piece {
                push(out, piece)?;
                i += 2;
                continue;
            }
            if let Some(d1) = digit(template.get(i + 1)) {
                if let Some(d2) = digit(template.get(i + 2)) {
                    let nn = d1 * 10 + d2;
                    if (1..caps.len()).contains(&nn) {
                        push_capture(out, nn)?;
                        i += 3;
                        continue;
                    }
                }
                if (1..caps.len()).contains(&d1) {
                    push_capture(out, d1)?;
                    i += 2;
                    continue;
                }
            }
        }
        push(out, &[unit])?;
        i += 1;
    }
    Ok(())
}

/// `String.prototype.split(separator, limit)` (ES5 15.5.4.14) for the
/// `RegExp` separator `r` on the rooted string `s`, at most `lim` parts:
/// the pattern is matched at each position (SplitMatch), an empty match at
/// the start of a part does not split, and captures are spliced in.
pub(crate) fn string_split(
    cx: &mut Context,
    s: Gc<JsString>,
    r: Gc<Object>,
    lim: usize,
) -> JsResult<Value> {
    let regex = regexp_of(Value::object(r)).expect("the caller checked for a RegExp");
    if lim == 0 {
        return Ok(Value::object(cx.new_array(&[])));
    }
    let units = s.code_units();
    let pieces = run(cx, &mut 0, &regex, units, |exec| {
        split_pieces(exec, units.len(), lim)
    })?;
    // Allocation never collects, so the parts need no rooting.
    let parts: Vec<Value> = pieces
        .into_iter()
        .map(|p| capture_value(cx, s, p))
        .collect();
    Ok(Value::object(cx.new_array(&parts)))
}

/// The ranges of the parts of the `size` units `exec` matches over, split
/// by its regexp (`None` for a capture that did not take part), at most
/// `lim` of them.
fn split_pieces(exec: &mut Exec<'_>, size: usize, lim: usize) -> Result<Captures, MatchError> {
    if size == 0 {
        let matched = exec.match_at(0)?.is_some();
        return Ok(if matched { vec![] } else { vec![Some((0, 0))] });
    }
    let mut parts = Vec::new();
    let (mut p, mut q) = (0, 0);
    while q != size {
        let Some(caps) = exec.match_at(q)? else {
            q += 1;
            continue;
        };
        let (_, e) = caps[0].expect("a match has a whole-match range");
        if e == p {
            q += 1;
            continue;
        }
        parts.push(Some((p, q)));
        if parts.len() == lim {
            return Ok(parts);
        }
        p = e;
        for &c in &caps[1..] {
            parts.push(c);
            if parts.len() == lim {
                return Ok(parts);
            }
        }
        q = p;
    }
    parts.push(Some((p, size)));
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::{DEFAULT_STEP_LIMIT, MIN_BACKTRACK_BYTES};
    use crate::machine::interp::tests::{eval, eval_in, ok, ok_gc};
    use crate::machine::{Context, ScriptOrigin};

    fn error_name(src: &str) -> String {
        let e = eval(src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    fn error_name_in(cx: &mut Context, src: &str) -> String {
        let e = eval_in(cx, src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    #[test]
    fn test_regexp_constructor_and_properties() {
        assert_eq!(ok("new RegExp(\"test\").source;"), "test");
        assert_eq!(ok("new RegExp().source;"), "(?:)");
        assert_eq!(ok("new RegExp(undefined).source;"), "(?:)");
        assert_eq!(ok("new RegExp(\"a/b\").source;"), "a\\/b");
        assert_eq!(ok("new RegExp(null).source;"), "null");
        assert_eq!(ok("String(new RegExp(\"test\", \"gi\"));"), "/test/gi");
        assert_eq!(ok("String(new RegExp(\"a\", \"mgi\"));"), "/a/gim");
        assert_eq!(
            ok("var r = /x/gi; [r.global, r.ignoreCase, r.multiline, r.lastIndex].join();"),
            "true,true,false,0"
        );
        assert_eq!(ok("var r = /x/m; r.multiline;"), "true");
        assert_eq!(error_name("new RegExp(\"test\", \"x\");"), "SyntaxError");
        assert_eq!(error_name("new RegExp(\"test\", \"gg\");"), "SyntaxError");
        assert_eq!(error_name("new RegExp(\"(\");"), "SyntaxError");
        assert_eq!(error_name("RegExp(\"[\");"), "SyntaxError");
        assert_eq!(
            ok("try { new RegExp(\"a**\"); } catch (e) { e instanceof SyntaxError; }"),
            "true"
        );
        // Called as a function with a RegExp and no flags: the same object.
        assert_eq!(ok("var r = /a/g; RegExp(r) === r;"), "true");
        assert_eq!(ok("var r = /a/g; new RegExp(r) === r;"), "false");
        assert_eq!(ok("var r = /a/g; String(new RegExp(r));"), "/a/g");
        assert_eq!(ok("var r = /a/g; RegExp(r, undefined) === r;"), "true");
        assert_eq!(error_name("RegExp(/a/, \"g\");"), "TypeError");
        assert_eq!(error_name("new RegExp(/a/, \"g\");"), "TypeError");
        assert_eq!(ok("String(RegExp(\"a\", \"g\"));"), "/a/g");
        assert_eq!(ok("RegExp.length;"), "2");
        assert_eq!(
            ok("Object.prototype.toString.call(/a/);"),
            "[object RegExp]"
        );
        assert_eq!(
            ok("Object.prototype.toString.call(RegExp.prototype);"),
            "[object RegExp]"
        );
        assert_eq!(ok("String(RegExp.prototype);"), "/(?:)/");
        assert_eq!(ok("/a/.constructor === RegExp;"), "true");
        assert_eq!(ok("/a/ instanceof RegExp;"), "true");
        assert_eq!(ok("typeof /a/;"), "object");
        // ES5 15.10.7 attributes.
        let src = "var r = /a/g; var out = [];
            [\"source\", \"global\", \"ignoreCase\", \"multiline\", \"lastIndex\"].forEach(function (k) {
                var d = Object.getOwnPropertyDescriptor(r, k);
                out.push(k + \":\" + d.writable + d.enumerable + d.configurable);
            }); out.join();";
        assert_eq!(
            ok(src),
            "source:falsefalsefalse,global:falsefalsefalse,ignoreCase:falsefalsefalse,\
             multiline:falsefalsefalse,lastIndex:truefalsefalse"
        );
        assert_eq!(ok("var r = /a/; r.source = \"b\"; r.source;"), "a");
        assert_eq!(ok("var r = /a/; r.lastIndex = 3; r.lastIndex;"), "3");
        assert_eq!(ok("Object.keys(/a/).length;"), "0");
        assert_eq!(
            error_name("RegExp.prototype.toString.call({});"),
            "TypeError"
        );
    }

    #[test]
    fn test_regexp_literals_are_fresh_and_checked_early() {
        assert_eq!(
            ok(
                "function f() { return /a/g; } var a = f(), b = f(); a.lastIndex = 2;
                [a === b, b.lastIndex].join();"
            ),
            "false,0"
        );
        // An invalid literal stops the whole script before it runs.
        let mut cx = Context::new();
        let origin = ScriptOrigin {
            name: "a.js",
            line: 1,
        };
        assert!(
            cx.evaluate("var ran = 1; function f() { return /(/; }", &origin)
                .is_err()
        );
        cx.take_exception();
        assert_eq!(eval_in(&mut cx, "typeof ran;"), Ok("undefined".to_owned()));
        assert_eq!(error_name("/a/x;"), "SyntaxError");
        assert_eq!(error_name("/a/gg;"), "SyntaxError");
        assert_eq!(
            ok("try { eval(\"/+/\"); } catch (e) { e.name; }"),
            "SyntaxError"
        );
        // Many distinct literals keep working past the cache size.
        assert_eq!(
            ok(
                "var n = 0; for (var i = 0; i < 300; i++) n += eval(\"/a\" + i + \"/\").test(\"a\" + i) ? 1 : 0; n;"
            ),
            "300"
        );
    }

    #[test]
    fn test_regexp_exec_and_test() {
        assert_eq!(ok("/hello/.test(\"hello world\");"), "true");
        assert_eq!(ok("/xyz/.test(\"hello world\");"), "false");
        assert_eq!(ok("/HELLO/i.test(\"hello world\");"), "true");
        assert_eq!(ok("/world/.exec(\"hello world\")[0];"), "world");
        assert_eq!(ok("/xyz/.exec(\"hello world\");"), "null");
        assert_eq!(
            ok("var m = /(\\d+)-(x)?(\\d+)/.exec(\"ab12-34\");
                [m.length, m[0], m[1], m[2], m[3], m.index, m.input].join();"),
            "4,12-34,12,,34,2,ab12-34"
        );
        assert_eq!(
            ok("var m = /(a)(b)?/.exec(\"a\"); typeof m[2] + (2 in m);"),
            "undefinedtrue"
        );
        assert_eq!(ok("Array.isArray(/a/.exec(\"a\"));"), "true");
        assert_eq!(
            ok(
                "var d = Object.getOwnPropertyDescriptor(/a/.exec(\"a\"), \"index\");
                d.writable + \",\" + d.enumerable + \",\" + d.configurable;"
            ),
            "true,true,true"
        );
        assert_eq!(ok("/undefined/.test();"), "true");
        assert_eq!(ok("/1/.test(1);"), "true");
        assert_eq!(
            error_name("RegExp.prototype.exec.call({}, \"a\");"),
            "TypeError"
        );
        assert_eq!(
            error_name("RegExp.prototype.test.call(\"a\", \"a\");"),
            "TypeError"
        );
    }

    #[test]
    fn test_regexp_last_index_rules() {
        // Global: exec starts at lastIndex and moves it; failure resets it.
        assert_eq!(
            ok("var r = /a/g, s = \"aXa\", out = [];
                out.push(r.exec(s).index, r.lastIndex);
                out.push(r.exec(s).index, r.lastIndex);
                out.push(r.exec(s), r.lastIndex);
                out.join();"),
            "0,1,2,3,,0"
        );
        assert_eq!(
            ok("var r = /a/g; r.lastIndex = 5; [r.test(\"aa\"), r.lastIndex].join();"),
            "false,0"
        );
        assert_eq!(
            ok("var r = /a/g; r.lastIndex = -1; [r.test(\"aa\"), r.lastIndex].join();"),
            "false,0"
        );
        assert_eq!(
            ok("var r = /a/g; r.lastIndex = \"1.7\"; [r.exec(\"aa\").index, r.lastIndex].join();"),
            "1,2"
        );
        // Non-global: lastIndex is read (ToInteger) but ignored, and left
        // alone on success; ES5.1 still resets it on failure.
        assert_eq!(
            ok(
                "var n = 0, r = /a/; r.lastIndex = {valueOf: function () { n++; return 1; }};
                [r.exec(\"ab\").index, n, typeof r.lastIndex].join();"
            ),
            "0,1,object"
        );
        assert_eq!(
            ok("var r = /a/; r.lastIndex = 3; r.test(\"b\"); r.lastIndex;"),
            "0"
        );
        // A read-only lastIndex makes the update throw.
        assert_eq!(
            error_name(
                "var r = /a/g; Object.defineProperty(r, \"lastIndex\", {writable: false}); r.exec(\"a\");"
            ),
            "TypeError"
        );
        // Empty global matches.
        assert_eq!(
            ok("var r = /x*/g; [r.exec(\"ab\").index, r.lastIndex].join();"),
            "0,0"
        );
    }

    #[test]
    fn test_regexp_es5_semantics_through_script() {
        assert_eq!(ok("/(a)\\1/.test(\"aa\");"), "true");
        assert_eq!(ok("/a+?/.exec(\"aaa\")[0];"), "a");
        assert_eq!(ok("/a(?=b)/.exec(\"acab\").index;"), "2");
        assert_eq!(ok("/a(?!b)/.exec(\"abac\").index;"), "2");
        assert_eq!(ok("/\\bb/.test(\"a b\");"), "true");
        assert_eq!(ok("/\\u0041\\x42\\cJ/.test(\"AB\\n\");"), "true");
        assert_eq!(ok("/^b/m.test(\"a\\nb\");"), "true");
        assert_eq!(ok("/^b/.test(\"a\\nb\");"), "false");
        assert_eq!(ok("/[\\s\\S]{3}/.exec(\"a\\nbc\")[0].length;"), "3");
        // Positions are UTF-16 code units, lone surrogates included.
        assert_eq!(ok("/b/.exec(\"\\ud83d\\ude00b\").index;"), "2");
        assert_eq!(ok("/\\ud800/.exec(\"a\\ud800\").index;"), "1");
        assert_eq!(ok("/./.exec(\"\\ude00x\")[0].charCodeAt(0);"), "56832");
        assert_eq!(
            ok("new RegExp(\"\\ud800+\").exec(\"\\ud800\\ud800\")[0].length;"),
            "2"
        );
    }

    #[test]
    fn test_regexp_catastrophic_backtracking_is_stopped() {
        let mut cx = Context::new();
        cx.regexp_step_limit = 2_000_000;
        let src = "try { /(a+)+$/.test(\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!\"); \"done\"; }
                   catch (e) { e instanceof RangeError ? e.message : \"other\"; }";
        assert_eq!(
            eval_in(&mut cx, src),
            Ok("regular expression too complex".to_owned())
        );
        // The budget is per built-in call, also across many matches.
        let src = "try { \"aaaaaaaaaaaaaaaaaaaaaa!\".replace(/(a+)+$/g, \"\"); \"done\"; }
                   catch (e) { e.message; }";
        assert_eq!(
            eval_in(&mut cx, src),
            Ok("regular expression too complex".to_owned())
        );
        let src = "try { \"aaaaaaaaaaaaaaaaaaaaaaaaaaaa!\".split(/(a+)+$/); \"done\"; }
                   catch (e) { e.message; }";
        assert_eq!(
            eval_in(&mut cx, src),
            Ok("regular expression too complex".to_owned())
        );
        // Ordinary work stays within it, and the context goes on working.
        assert_eq!(
            eval_in(&mut cx, "/(a+)+$/.test(\"aaaa\");"),
            Ok("true".to_owned())
        );
        // Deeply nested and huge counted patterns compile or fail cleanly.
        let deep = format!(
            "new RegExp(\"{}a{}\").test(\"a\");",
            "(".repeat(100),
            ")".repeat(100)
        );
        assert_eq!(eval_in(&mut cx, &deep), Ok("true".to_owned()));
        let too_deep = format!(
            "try {{ new RegExp(\"{}\"); }} catch (e) {{ e.name; }}",
            "(".repeat(5000)
        );
        assert_eq!(eval_in(&mut cx, &too_deep), Ok("SyntaxError".to_owned()));
        assert_eq!(
            eval_in(&mut cx, "/((a{1000}){1000}){1000}/.test(\"aaa\");"),
            Ok("false".to_owned())
        );
        let src =
            "try { /(?:a|b)*c/.test(new Array(3000000).join(\"a\")); } catch (e) { e.message; }";
        assert_eq!(
            eval_in(&mut cx, src),
            Ok("regular expression too complex".to_owned())
        );
    }

    #[test]
    fn test_global_empty_matches_are_found_once() {
        assert_eq!(
            ok("\"1234567\".replace(/\\B(?=(\\d{3})+(?!\\d))/g, \",\");"),
            "1,234,567"
        );
        assert_eq!(ok("\"l1\\nl2\".replace(/^/gm, \"  \");"), "  l1\n  l2");
        assert_eq!(
            ok("var m = \"abc\".match(/$/g); m.length + \":\" + m[0];"),
            "1:"
        );
        assert_eq!(ok("\"aXbX\".replace(/(?=X)/g, \"|\");"), "a|Xb|X");
        assert_eq!(ok("\"abc\".replace(/x*/g, \"-\");"), "-a-b-c-");
        assert_eq!(
            ok("var r = /a*/g; \"baa\".match(r).join(\",\") + \"|\" + r.lastIndex;"),
            ",aa,|0"
        );
    }

    #[test]
    fn test_regexp_literals_compile_once_per_template() {
        let mut cx = Context::new();
        let src = "function f(i) { return /a+/g; }
                   var seen = [], ok = true;
                   for (var i = 0; i < 1000; i++) {
                       var r = f(i); r.lastIndex = i;
                       for (var j = 0; j < seen.length; j++) { if (seen[j] === r) ok = false; }
                       if (seen.length < 5) seen.push(r);
                   }
                   ok && f(0).lastIndex === 0 && seen[0].lastIndex === 0 && seen[4].lastIndex === 4;";
        assert_eq!(eval_in(&mut cx, src).unwrap(), "true");
        assert_eq!(cx.regexp_literals.len(), 1);
        let first = {
            let (owner, regex) = cx.regexp_literals.entries.values().next().unwrap();
            assert!(owner.strong_count() > 0);
            Rc::clone(regex)
        };
        eval_in(&mut cx, "f(1).test(\"aa\");").unwrap();
        let again = cx
            .regexp_literals
            .entries
            .values()
            .next()
            .unwrap()
            .1
            .clone();
        assert!(Rc::ptr_eq(&first, &again));
        // Many distinct literals, each compiled once; dead scripts' entries
        // are dropped as the table grows.
        let many: String = (0..1000).map(|i| format!("/p{i}/;")).collect();
        for _ in 0..3 {
            eval_in(&mut cx, &many).unwrap();
        }
        assert!(
            cx.regexp_literals.len() <= 4 * 1001,
            "{}",
            cx.regexp_literals.len()
        );
        assert!(cx.regexp_literals.len() >= 1001);
    }

    #[test]
    fn test_regexp_backtrack_limit_has_a_floor() {
        let mut cx = Context::new();
        cx.set_regexp_backtrack_limit(0);
        assert_eq!(cx.regexp_backtrack_limit, MIN_BACKTRACK_BYTES);
        let src = "/(a|b)(c)(?:d|e)*/.exec(\"bcde\").join();";
        assert_eq!(eval_in(&mut cx, src).unwrap(), "bcde,b,c");
        cx.set_regexp_backtrack_limit(1);
        assert_eq!(eval_in(&mut cx, src).unwrap(), "bcde,b,c");
    }

    #[test]
    fn test_regexp_compile_counts_against_the_step_limit() {
        let mut cx = Context::new();
        cx.set_regexp_step_limit(1000);
        let pattern = "[a-z]x".repeat(2000);
        let src = format!("new RegExp(\"{pattern}\", \"i\");");
        assert_eq!(error_name_in(&mut cx, &src), "RangeError");
        let src = format!("/{pattern}/i;");
        assert_eq!(error_name_in(&mut cx, &src), "RangeError");
        cx.set_regexp_step_limit(DEFAULT_STEP_LIMIT);
        let src = format!(
            "new RegExp(\"{pattern}\", \"i\").test(\"{}\");",
            "Ax".repeat(2000)
        );
        assert_eq!(eval_in(&mut cx, &src).unwrap(), "true");
    }

    #[test]
    fn test_regexp_backtrack_limit_throws_range_error() {
        let mut cx = Context::new();
        cx.set_regexp_backtrack_limit(1000);
        let src = "/(?:ab)*$/.test(new Array(10000).join(\"ab\"));";
        assert_eq!(error_name_in(&mut cx, src), "RangeError");
    }

    #[test]
    fn test_string_match_with_regexp() {
        assert_eq!(ok("\"hello world\".match(/world/)[0];"), "world");
        assert_eq!(ok("\"hello world\".match(/xyz/);"), "null");
        assert_eq!(
            ok("\"hello hello hello\".match(/hello/g).join(\"|\");"),
            "hello|hello|hello"
        );
        assert_eq!(ok("\"a1b22\".match(/\\d+/g).join();"), "1,22");
        assert_eq!(ok("\"abc\".match(/x*/g).length;"), "4");
        assert_eq!(ok("\"abc\".match(/x/g);"), "null");
        assert_eq!(
            ok("var r = /a/g; r.lastIndex = 2; \"aaa\".match(r).length + \",\" + r.lastIndex;"),
            "3,0"
        );
        assert_eq!(
            ok("var m = \"x12\".match(/(\\d)(\\d)/); [m.index, m[2]].join();"),
            "1,2"
        );
        // A non-RegExp argument is made into one.
        assert_eq!(ok("\"a.c\".match(\".\")[0];"), "a");
        assert_eq!(ok("\"abc\".match()[0];"), "");
        assert_eq!(ok("\"null\".match(null)[0];"), "null");
        assert_eq!(error_name("\"a\".match(\"(\");"), "SyntaxError");
    }

    #[test]
    fn test_string_search_with_regexp() {
        assert_eq!(ok("\"hello world\".search(/world/);"), "6");
        assert_eq!(ok("\"hello world\".search(/xyz/);"), "-1");
        assert_eq!(ok("\"abc\".search(\"c\");"), "2");
        assert_eq!(
            ok("var r = /b/g; r.lastIndex = 2; [\"abcb\".search(r), r.lastIndex].join();"),
            "1,2"
        );
    }

    #[test]
    fn test_string_replace_with_regexp() {
        assert_eq!(
            ok("\"hello world\".replace(/world/, \"universe\");"),
            "hello universe"
        );
        assert_eq!(
            ok("\"hello hello hello\".replace(/hello/g, \"hi\");"),
            "hi hi hi"
        );
        assert_eq!(
            ok("\"hello world\".replace(/world/, \"$&!\");"),
            "hello world!"
        );
        assert_eq!(
            ok("\"abc\".replace(/b/, \"[$`|$'|$$|$&]\");"),
            "a[a|c|$|b]c"
        );
        assert_eq!(
            ok("\"john smith\".replace(/(\\w+)\\s(\\w+)/, \"$2, $1\");"),
            "smith, john"
        );
        assert_eq!(ok("\"abc\".replace(/(b)/, \"$01$1$0$2$\");"), "abb$0$2$c");
        assert_eq!(ok("\"abc\".replace(/(b)(x)?/, \"[$2]\");"), "a[]c");
        // `$nn` naming a missing capture falls back to `$n`.
        assert_eq!(ok("\"abc\".replace(/(b)/, \"$10\");"), "ab0c");
        let twelve =
            "\"abcdefghijkl\".replace(/(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)(k)(l)/, \"$12-$11-$10\");";
        assert_eq!(ok(twelve), "l-k-j");
        assert_eq!(ok("\"aaa\".replace(/a*?/g, \"-\");"), "-a-a-a-");
        assert_eq!(ok("\"abc\".replace(/x*/g, \"-\");"), "-a-b-c-");
        assert_eq!(
            ok("\"AbC\".replace(/[a-z]/gi, function (m) { return m + m; });"),
            "AAbbCC"
        );
        assert_eq!(
            ok(
                "\"a1b2\".replace(/([a-z])(\\d)(x)?/g, function (m, p1, p2, p3, offset, s) {
                    return [m, p1, p2, typeof p3, offset, s].join(\":\") + \";\";
                });"
            ),
            "a1:a:1:undefined:0:a1b2;b2:b:2:undefined:2:a1b2;"
        );
        assert_eq!(
            ok("var r = /a/g; r.lastIndex = 9; \"aa\".replace(r, \"b\") + r.lastIndex;"),
            "bb0"
        );
        assert_eq!(
            ok("var r = /x/; r.lastIndex = 9; \"aa\".replace(r, \"b\") + r.lastIndex;"),
            "aa0"
        );
        assert_eq!(
            ok("var r = /a/; r.lastIndex = 9; \"aa\".replace(r, \"b\") + r.lastIndex;"),
            "ba9"
        );
        // String patterns keep working, with `$n` literal.
        assert_eq!(ok("\"abc\".replace(\"b\", \"$1$\");"), "a$1$c");
        assert_eq!(
            eval("\"x\".replace(/x/, function () { throw 7; });"),
            Err("7".to_owned())
        );
    }

    #[test]
    fn test_string_split_with_regexp() {
        assert_eq!(ok("\"a1b22c\".split(/\\d+/).join(\"|\");"), "a|b|c");
        assert_eq!(ok("\"abc\".split(/(?:)/).join(\"|\");"), "a|b|c");
        assert_eq!(ok("\"abc\".split(/b*/).join(\"|\");"), "a|c");
        assert_eq!(ok("\"a1b2c\".split(/(\\d)/).join(\"|\");"), "a|1|b|2|c");
        assert_eq!(ok("\"a1b\".split(/(\\d)(x)?/).length;"), "4");
        assert_eq!(ok("typeof \"a1b\".split(/(\\d)(x)?/)[2];"), "undefined");
        assert_eq!(ok("\"a1b2c\".split(/(\\d)/, 2).join(\"|\");"), "a|1");
        assert_eq!(ok("\"a1b2c\".split(/(\\d)/, 0).length;"), "0");
        assert_eq!(ok("\"\".split(/x/).length;"), "1");
        assert_eq!(ok("\"\".split(/(?:)/).length;"), "0");
        assert_eq!(ok("\"ab\".split(/$/).join(\"|\");"), "ab");
        assert_eq!(
            ok("\"A<B>bold</B>and<CODE>coded</CODE>\".split(/<(\\/)?([^<>]+)>/).length;"),
            "13"
        );
        assert_eq!(
            ok("var r = /,/g; r.lastIndex = 1; \"a,b\".split(r).join() + r.lastIndex;"),
            "a,b1"
        );
    }

    #[test]
    fn test_regexp_natives_keep_values_alive() {
        // The subject string is only held by the native while the replacer
        // collects and allocates.
        let src = "var o = {toString: function () { return [\"x\", \"ay\"].join(\"\"); }};
                   String.prototype.replace.call(o, /a/g, function (m) {
                       gc();
                       for (var i = 0, j = []; i < 1000; i++) j.push([\"z\", i].join(\"\"));
                       return m.toUpperCase();
                   });";
        assert_eq!(ok_gc(src), "xAy");
        // lastIndex conversion collects while exec holds the subject.
        let src = "var r = /b/; var s = [\"a\", \"b\"].join(\"\");
                   r.lastIndex = {valueOf: function () { gc(); return 0; }};
                   var m = r.exec([\"a\", \"b\"].join(\"\")); gc(); m.input + m[0] + m.index;";
        assert_eq!(ok_gc(src), "abb1");
        // A RegExp made from a string argument survives a collection the
        // argument's own conversion triggers.
        let src = "\"aXb\".replace({toString: function () { gc(); return \"X\"; }}, \"-\");";
        assert_eq!(ok_gc(src), "a-b");
        let src = "var arg = {toString: function () { gc(); return \"[a-z]\"; }};
                   \"1b\".match(arg)[0] + \"1b\".search(arg);";
        assert_eq!(ok_gc(src), "b1");
    }

    #[test]
    fn test_compile_out_of_stack_throws_a_range_error() {
        let mut cx = Context::new();
        let _scope = crate::stack_budget::StackScope::enter();
        cx.vm.stack_budget = 0;
        let pattern: Vec<u16> = "(a)".encode_utf16().collect();
        assert!(super::compile(&mut cx, &pattern, &[]).is_err());
        let thrown = cx.take_exception().expect("a pending exception");
        let thrown = thrown.as_object().expect("an error object");
        let (name, message) = (cx.key("name"), cx.key("message"));
        let name = cx.get(thrown, name).unwrap();
        let message = cx.get(thrown, message).unwrap();
        let text = |v: crate::machine::Value| v.as_string().unwrap().to_rust_string_lossy();
        assert_eq!(text(name), "RangeError");
        assert_eq!(text(message), super::STACK_OVERFLOW);
    }
}
