// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `RegExp` and `RegExp.prototype` (ES2015 21.2.3-21.2.6), with the
//! `Symbol.match`, `Symbol.replace`, `Symbol.search` and `Symbol.split`
//! methods that `String.prototype.match`, `replace`, `search` and `split`
//! call (21.1.3).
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
//! # Protocol
//!
//! The algorithms read the flags and call `exec` through ordinary property
//! access (RegExpExec, 21.2.5.2.1), so a subclass or an object that only
//! looks like a regexp drives them. When `exec` is still the built-in one
//! and the object a `RegExp`, the match is made directly, without the
//! array `exec` would return; `Symbol.split` does the same when the
//! species constructor is `RegExp` itself.
//!
//! # Later editions
//!
//! Where Test262 and every engine follow a later edition, so does this:
//!
//! - Only a global or sticky regexp writes `lastIndex` in
//!   RegExpBuiltinExec (ES2017); ES2015 reset it on failure for any.
//! - The flag and `source` getters give `undefined` and `(?:)` for
//!   `RegExp.prototype` itself (ES2017).
//! - `Symbol.search` writes `lastIndex` only when it is not already the
//!   value it sets (ES2018).
//! - `String.prototype.match`, `replace`, `search` and `split` look for
//!   the symbol method only on an object argument (ES2021), not on the
//!   prototype of a primitive.

use std::rc::Rc;
use std::sync::{Arc, Weak};

use rustc_hash::FxHashMap;

use crate::compiler::{Constant, FunctionTemplate};
use crate::machine::builtins::array::index_key;
use crate::machine::builtins::{
    define_accessor, define_constructor, define_method, define_species, define_symbol_method,
    get_method, is_regexp, new_string_from_units, range_error, species_constructor, to_integer,
    to_length, type_error,
};
use crate::machine::function::STACK_OVERFLOW;
use crate::machine::realm::Intrinsic;
use crate::machine::regex::{Captures, CompileError, Exec, MatchError, PatternError, Regex};
use crate::machine::{
    CallArgs, Context, ErrorKind, Gc, JsResult, JsString, NativeFn, Object, ObjectKind,
    PropertyDescriptor, PropertyKey, RegExpData, Thrown, Value, WellKnown, same_value,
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

/// Defines `RegExp` and `RegExp.prototype` (ES2015 21.2.4, 21.2.5).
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
    define_species(cx, constructor);
    let proto = cx.realm.intrinsic(Intrinsic::RegExpPrototype);
    let exec_fn = define_method(cx, proto, "exec", 1, exec);
    cx.realm.set_intrinsic(Intrinsic::RegExpProtoExec, exec_fn);
    let methods: [(&str, u32, NativeFn); 3] = [
        ("compile", 2, compile_method),
        ("test", 1, test),
        ("toString", 0, to_string),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
    let accessors: [(&str, NativeFn); 7] = [
        ("flags", flags_getter),
        ("global", global_getter),
        ("ignoreCase", ignore_case_getter),
        ("multiline", multiline_getter),
        ("source", source_getter),
        ("sticky", sticky_getter),
        ("unicode", unicode_getter),
    ];
    for (name, get) in accessors {
        define_accessor(cx, proto, name, Some(get), None);
    }
    let symbol_methods: [(WellKnown, u32, NativeFn); 4] = [
        (WellKnown::Match, 1, symbol_match),
        (WellKnown::Replace, 2, symbol_replace),
        (WellKnown::Search, 1, symbol_search),
        (WellKnown::Split, 2, symbol_split),
    ];
    for (which, arity, f) in symbol_methods {
        define_symbol_method(cx, proto, which, arity, f, true, true);
    }
}

/// Makes `o` a `RegExp` object for `regex` (the end of RegExpInitialize,
/// ES2015 21.2.3.2.2): its matcher is replaced, it gets its own
/// `lastIndex` if it has none (as RegExpAlloc defines it: writable, not
/// enumerable or configurable), and `lastIndex` is set to 0, throwing if
/// that fails. `o` must be rooted.
fn initialize(cx: &mut Context, o: Gc<Object>, regex: Rc<Regex>) -> JsResult<()> {
    *o.kind_mut() = ObjectKind::RegExp(RegExpData { regex });
    let key = cx.key("lastIndex");
    if o.get_own_property(key).is_none() {
        let defined = o.define_own_property(
            key,
            PropertyDescriptor::data(Value::number(0.0), true, false, false),
            &mut cx.heap,
        );
        debug_assert!(defined, "a new RegExp object accepts lastIndex");
        return Ok(());
    }
    set_last_index(cx, o, 0.0)
}

/// A new `RegExp` object for `regex` (a literal's), with
/// %RegExpPrototype% as its prototype.
fn new_regexp(cx: &mut Context, regex: Rc<Regex>) -> Gc<Object> {
    let proto = Some(cx.realm.intrinsic(Intrinsic::RegExpPrototype));
    let o = cx
        .heap
        .alloc(Object::new(proto, ObjectKind::RegExp(RegExpData { regex })));
    let key = cx.key("lastIndex");
    let defined = o.define_own_property(
        key,
        PropertyDescriptor::data(Value::number(0.0), true, false, false),
        &mut cx.heap,
    );
    debug_assert!(defined, "a fresh RegExp accepts lastIndex");
    o
}

/// The compiled pattern of `v` if it is a `RegExp` object.
fn regexp_of(v: Value) -> Option<Rc<Regex>> {
    match &*v.as_object()?.kind() {
        ObjectKind::RegExp(data) => Some(Rc::clone(&data.regex)),
        _ => None,
    }
}

/// The code units of `v` as RegExpInitialize reads a pattern or flags:
/// none for `undefined`, ToString otherwise.
fn units_or_empty(cx: &mut Context, v: Value) -> JsResult<Vec<u16>> {
    if v.is_undefined() {
        return Ok(Vec::new());
    }
    Ok(cx.to_string(v)?.code_units().to_vec())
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

/// `RegExp(pattern, flags)` and `new RegExp(pattern, flags)` (ES2015
/// 21.2.3.1). Called without `new` on a pattern IsRegExp accepts, with no
/// flags and with `RegExp` as its `constructor`, it gives the pattern back.
/// Otherwise the source and flags come from a RegExp object's own
/// (`flags` replacing them when given), from the `source` and `flags` of
/// another IsRegExp object, or from the arguments.
fn regexp_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let (pattern, flags) = (args.get(0), args.get(1));
        let pattern_is_regexp = is_regexp(cx, pattern)?;
        if args.new_target.is_none() && pattern_is_regexp && flags.is_undefined() {
            let key = cx.key("constructor");
            let constructor = cx.get_value(pattern, key)?;
            if constructor == Value::object(args.callee) {
                return Ok(pattern);
            }
        }
        let (p, f) = if let Some(regex) = regexp_of(pattern) {
            let f = if flags.is_undefined() {
                units_of(&regex.flags_string())
            } else {
                cx.to_string(flags)?.code_units().to_vec()
            };
            (regex.source.clone(), f)
        } else if pattern_is_regexp {
            let o = pattern.as_object().expect("IsRegExp accepts only objects");
            let key = cx.key("source");
            let source = cx.get(o, key)?;
            cx.root(source);
            let flags = if flags.is_undefined() {
                let key = cx.key("flags");
                cx.get(o, key)?
            } else {
                flags
            };
            cx.root(flags);
            (units_or_empty(cx, source)?, units_or_empty(cx, flags)?)
        } else {
            (units_or_empty(cx, pattern)?, units_or_empty(cx, flags)?)
        };
        // RegExpAlloc: with `new`, `this` already has the prototype
        // `new.target` gives.
        let o = match (args.new_target, args.this.as_object()) {
            (Some(_), Some(o)) => o,
            _ => {
                let proto = cx.realm.intrinsic(Intrinsic::RegExpPrototype);
                cx.heap
                    .alloc(Object::new(Some(proto), ObjectKind::Ordinary))
            }
        };
        cx.root(Value::object(o));
        let regex = compile_or_throw(cx, &p, &f)?;
        initialize(cx, o, regex)?;
        Ok(Value::object(o))
    })
}

/// RegExpCreate(`pattern`, `flags`) (ES2015 21.2.3.2.3): a new `RegExp`
/// object, rooted in the caller's root scope.
fn regexp_create(cx: &mut Context, pattern: Value, flags: Value) -> JsResult<Gc<Object>> {
    let p = units_or_empty(cx, pattern)?;
    let f = units_or_empty(cx, flags)?;
    let regex = compile_or_throw(cx, &p, &f)?;
    let o = new_regexp(cx, regex);
    cx.root(Value::object(o));
    Ok(o)
}

/// `RegExp.prototype.compile(pattern, flags)` (ES2015 Annex B.2.5.1):
/// recompiles `this` in place.
fn compile_method(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let (o, _) = this_regexp(cx, args.this, "compile")?;
        let (pattern, flags) = (args.get(0), args.get(1));
        let (p, f) = if let Some(regex) = regexp_of(pattern) {
            if !flags.is_undefined() {
                return Err(type_error(
                    cx,
                    "Cannot supply flags when constructing one RegExp from another",
                ));
            }
            (regex.source.clone(), units_of(&regex.flags_string()))
        } else {
            (units_or_empty(cx, pattern)?, units_or_empty(cx, flags)?)
        };
        let regex = compile_or_throw(cx, &p, &f)?;
        initialize(cx, o, regex)?;
        Ok(args.this)
    })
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

/// `this` as an object, or a `TypeError` naming `method`.
fn this_object(cx: &mut Context, this: Value, method: &str) -> JsResult<Gc<Object>> {
    this.as_object().ok_or_else(|| {
        type_error(
            cx,
            &format!("RegExp.prototype.{method} called on a non-object"),
        )
    })
}

/// A flag getter of `RegExp.prototype` (ES2015 21.2.5.4 and the like):
/// the flag of a `RegExp`, `undefined` for %RegExpPrototype% itself (the
/// web-compatibility rule of ES2017 that Test262 checks), and a `TypeError`
/// for any other object.
fn flag_getter(
    cx: &mut Context,
    args: &CallArgs,
    name: &str,
    flag: fn(&Regex) -> bool,
) -> JsResult<Value> {
    let o = this_object(cx, args.this, name)?;
    if let Some(regex) = regexp_of(args.this) {
        return Ok(Value::boolean(flag(&regex)));
    }
    if o == cx.realm.intrinsic(Intrinsic::RegExpPrototype) {
        return Ok(Value::UNDEFINED);
    }
    Err(type_error(
        cx,
        &format!("RegExp.prototype.{name} getter called on an object that is not a RegExp"),
    ))
}

fn global_getter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    flag_getter(cx, args, "global", |r| r.global)
}

fn ignore_case_getter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    flag_getter(cx, args, "ignoreCase", |r| r.ignore_case)
}

fn multiline_getter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    flag_getter(cx, args, "multiline", |r| r.multiline)
}

fn sticky_getter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    flag_getter(cx, args, "sticky", |r| r.sticky)
}

fn unicode_getter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    flag_getter(cx, args, "unicode", |r| r.unicode)
}

/// `get RegExp.prototype.source` (ES2015 21.2.5.10): the escaped pattern,
/// `(?:)` for %RegExpPrototype%.
fn source_getter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = this_object(cx, args.this, "source")?;
    if let Some(regex) = regexp_of(args.this) {
        return Ok(new_string_from_units(cx, &regex.source));
    }
    if o == cx.realm.intrinsic(Intrinsic::RegExpPrototype) {
        return Ok(cx.new_string("(?:)"));
    }
    Err(type_error(
        cx,
        "RegExp.prototype.source getter called on an object that is not a RegExp",
    ))
}

/// `get RegExp.prototype.flags` (ES2015 21.2.5.3): the flags read from
/// any object's `global`, `ignoreCase`, `multiline`, `unicode` and
/// `sticky`.
fn flags_getter(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let o = this_object(cx, args.this, "flags")?;
    let mut flags = String::new();
    for (name, c) in [
        ("global", 'g'),
        ("ignoreCase", 'i'),
        ("multiline", 'm'),
        ("unicode", 'u'),
        ("sticky", 'y'),
    ] {
        if get_flag(cx, o, name)? {
            flags.push(c);
        }
    }
    Ok(cx.new_string(&flags))
}

/// ToBoolean(Get(`o`, `name`)).
fn get_flag(cx: &mut Context, o: Gc<Object>, name: &str) -> JsResult<bool> {
    let key = cx.key(name);
    let v = cx.get(o, key)?;
    Ok(cx.to_boolean(v))
}

/// Set(`r`, "lastIndex", `value`, true).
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

/// ToLength(Get(`r`, "lastIndex")).
fn get_last_index(cx: &mut Context, r: Gc<Object>) -> JsResult<u64> {
    let key = cx.key("lastIndex");
    let v = cx.get(r, key)?;
    to_length(cx, v)
}

/// AdvanceStringIndex (ES2015 21.2.5.2.3): the index after the code unit
/// at `index`, or after the surrogate pair there when `unicode`.
pub(crate) fn advance_string_index(units: &[u16], index: u64, unicode: bool) -> u64 {
    let i = index as usize;
    if unicode
        && i + 1 < units.len()
        && (0xD800..=0xDBFF).contains(&units[i])
        && (0xDC00..=0xDFFF).contains(&units[i + 1])
    {
        index + 2
    } else {
        index + 1
    }
}

/// RegExpBuiltinExec (ES2015 21.2.5.2.2, with the ES2017 rule that only a
/// global or sticky regexp writes `lastIndex`): a global or sticky regexp
/// matches from ToLength(`lastIndex`) (a sticky one only there) and moves
/// `lastIndex` to the end of the match, or to 0 when there is none; any
/// other matches from 0. `r` must be a `RegExp` object and `s` rooted;
/// `used` counts the matcher's steps for this built-in call. The pattern
/// is read after `lastIndex`, whose `valueOf` may recompile it (Annex B
/// `compile`).
fn builtin_exec(
    cx: &mut Context,
    r: Gc<Object>,
    s: Gc<JsString>,
    used: &mut u64,
) -> JsResult<Option<Captures>> {
    let last_index = get_last_index(cx, r)?;
    let regex = regexp_of(Value::object(r)).expect("builtin_exec is given a RegExp");
    let regex = &*regex;
    let writes = regex.global || regex.sticky;
    let from = if writes { last_index } else { 0 };
    if from > s.len() as u64 {
        if writes {
            set_last_index(cx, r, 0.0)?;
        }
        return Ok(None);
    }
    let units = s.code_units();
    let from = from as usize;
    let found = if regex.sticky {
        run(cx, used, regex, units, |exec| exec.match_at(from))?
    } else {
        run(cx, used, regex, units, |exec| exec.search(from))?
    };
    match found {
        None => {
            if writes {
                set_last_index(cx, r, 0.0)?;
            }
            Ok(None)
        }
        Some(caps) => {
            if writes {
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

/// The array `exec` returns (ES2015 21.2.5.2.2 steps 19-29): the match and
/// its captures, with `index` and `input`.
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
        let defined = array.define_own_property(
            key,
            PropertyDescriptor::data(value, true, true, true),
            &mut cx.heap,
        );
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

/// What RegExpExec found: the captures of the built-in `exec`, which no
/// array was made for, or the object a script `exec` returned (rooted).
enum Found {
    Native(Captures),
    Object(Gc<Object>),
}

/// RegExpExec (ES2015 21.2.5.2.1): calls `r.exec` if it is callable and
/// checks that it returns an object or `null`; otherwise `r` must be a
/// `RegExp`, matched by RegExpBuiltinExec. When `r.exec` is the built-in
/// one and `r` a `RegExp`, the match is made directly, without its array.
/// A result object is rooted in the caller's root scope.
fn regexp_exec(
    cx: &mut Context,
    r: Gc<Object>,
    s: Gc<JsString>,
    used: &mut u64,
) -> JsResult<Option<Found>> {
    let key = cx.key("exec");
    let exec = cx.get(r, key)?;
    let builtin = exec.as_object() == Some(cx.realm.intrinsic(Intrinsic::RegExpProtoExec));
    if builtin && regexp_of(Value::object(r)).is_some() {
        return Ok(builtin_exec(cx, r, s, used)?.map(Found::Native));
    }
    if cx.is_callable(exec) {
        let result = cx.call(exec, Value::object(r), &[Value::string(s)])?;
        if result.is_null() {
            return Ok(None);
        }
        let Some(o) = result.as_object() else {
            return Err(type_error(cx, "exec result must be an object or null"));
        };
        cx.root(result);
        return Ok(Some(Found::Object(o)));
    }
    if regexp_of(Value::object(r)).is_none() {
        return Err(type_error(
            cx,
            "RegExp exec method called on an object that is not a RegExp",
        ));
    }
    Ok(builtin_exec(cx, r, s, used)?.map(Found::Native))
}

/// ToString(Get(`result`, "0")): the matched text of a RegExpExec result.
fn matched_units(cx: &mut Context, found: &Found, s: Gc<JsString>) -> JsResult<Vec<u16>> {
    match found {
        Found::Native(caps) => {
            let (start, end) = caps[0].expect("a match has a whole-match range");
            Ok(s.code_units()[start..end].to_vec())
        }
        Found::Object(o) => {
            let v = cx.get(*o, PropertyKey::Index(0))?;
            Ok(cx.to_string(v)?.code_units().to_vec())
        }
    }
}

/// The parts of a match `@@replace` reads (ES2015 21.2.5.8 step 16): the
/// matched text, its position (clamped to the string) and the captures.
struct MatchParts {
    matched: Vec<u16>,
    position: usize,
    captures: Vec<Option<Vec<u16>>>,
}

/// The [`MatchParts`] of `found`, read in the order of 21.2.5.8 step 16:
/// `length`, `0`, `index`, then each capture.
fn match_parts(cx: &mut Context, found: &Found, s: Gc<JsString>) -> JsResult<MatchParts> {
    let o = match found {
        Found::Native(caps) => {
            let units = s.code_units();
            let (start, end) = caps[0].expect("a match has a whole-match range");
            return Ok(MatchParts {
                matched: units[start..end].to_vec(),
                position: start,
                captures: caps[1..]
                    .iter()
                    .map(|c| c.map(|(a, b)| units[a..b].to_vec()))
                    .collect(),
            });
        }
        Found::Object(o) => *o,
    };
    let key = cx.key("length");
    let length = cx.get(o, key)?;
    let count = to_length(cx, length)?.saturating_sub(1);
    let matched = matched_units(cx, found, s)?;
    let key = cx.key("index");
    let index = cx.get(o, key)?;
    let position = to_integer(cx, index)?.clamp(0.0, s.len() as f64) as usize;
    let mut captures = Vec::new();
    for n in 1..=count {
        cx.check_interrupt()?;
        let key = index_key(cx, n);
        let v = cx.get(o, key)?;
        captures.push(if v.is_undefined() {
            None
        } else {
            Some(cx.to_string(v)?.code_units().to_vec())
        });
    }
    Ok(MatchParts {
        matched,
        position,
        captures,
    })
}

/// `RegExp.prototype.exec(string)` (ES2015 21.2.5.2).
fn exec(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let (r, _) = this_regexp(cx, args.this, "exec")?;
        let s = rooted_string(cx, args.get(0))?;
        Ok(match builtin_exec(cx, r, s, &mut 0)? {
            Some(caps) => exec_result(cx, s, &caps),
            None => Value::NULL,
        })
    })
}

/// `RegExp.prototype.test(S)` (ES2015 21.2.5.13): whether RegExpExec
/// finds a match.
fn test(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let r = this_object(cx, args.this, "test")?;
        let s = rooted_string(cx, args.get(0))?;
        let found = regexp_exec(cx, r, s, &mut 0)?;
        Ok(Value::boolean(found.is_some()))
    })
}

/// `RegExp.prototype.toString()` (ES2015 21.2.5.14): `/source/flags`, from
/// the `source` and `flags` of any object.
fn to_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let r = this_object(cx, args.this, "toString")?;
        let key = cx.key("source");
        let source = cx.get(r, key)?;
        let source = rooted_string(cx, source)?;
        let key = cx.key("flags");
        let flags = cx.get(r, key)?;
        let flags = rooted_string(cx, flags)?;
        let mut units = vec![u16::from(b'/')];
        units.extend_from_slice(source.code_units());
        units.push(u16::from(b'/'));
        units.extend_from_slice(flags.code_units());
        cx.check_string_length(units.len())?;
        Ok(new_string_from_units(cx, &units))
    })
}

/// Moves `lastIndex` of `rx` past an empty match (ES2015 21.2.5.6 step
/// 8.f.iii.4): AdvanceStringIndex of ToLength(`lastIndex`).
fn advance_after_empty(
    cx: &mut Context,
    rx: Gc<Object>,
    s: Gc<JsString>,
    unicode: bool,
) -> JsResult<()> {
    let this_index = get_last_index(cx, rx)?;
    let next = advance_string_index(s.code_units(), this_index, unicode);
    set_last_index(cx, rx, next as f64)
}

/// `RegExp.prototype[Symbol.match](string)` (ES2015 21.2.5.6).
fn symbol_match(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let rx = this_object(cx, args.this, "[Symbol.match]")?;
        let s = rooted_string(cx, args.get(0))?;
        let mut used = 0;
        if !get_flag(cx, rx, "global")? {
            return Ok(match regexp_exec(cx, rx, s, &mut used)? {
                None => Value::NULL,
                Some(Found::Native(caps)) => exec_result(cx, s, &caps),
                Some(Found::Object(o)) => Value::object(o),
            });
        }
        let unicode = get_flag(cx, rx, "unicode")?;
        set_last_index(cx, rx, 0.0)?;
        let mut matches = Vec::new();
        while let Some(found) = regexp_exec(cx, rx, s, &mut used)? {
            let matched = matched_units(cx, &found, s)?;
            if matched.is_empty() {
                advance_after_empty(cx, rx, s, unicode)?;
            }
            let v = new_string_from_units(cx, &matched);
            cx.root(v);
            matches.push(v);
        }
        if matches.is_empty() {
            return Ok(Value::NULL);
        }
        Ok(Value::object(cx.new_array(&matches)))
    })
}

/// `RegExp.prototype[Symbol.replace](string, replaceValue)` (ES2015
/// 21.2.5.8): every match is found first (only the first unless the
/// regexp is global), then each is replaced, in order, by
/// `replaceValue(matched, p1, ..., pn, position, string)` if it is a
/// function, otherwise by GetSubstitution of it. A match that starts
/// before the end of the previous one is dropped.
fn symbol_replace(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let rx = this_object(cx, args.this, "[Symbol.replace]")?;
        let s = rooted_string(cx, args.get(0))?;
        let replace_value = args.get(1);
        let template = if cx.is_callable(replace_value) {
            None
        } else {
            Some(rooted_string(cx, replace_value)?)
        };
        let global = get_flag(cx, rx, "global")?;
        let mut unicode = false;
        if global {
            unicode = get_flag(cx, rx, "unicode")?;
            set_last_index(cx, rx, 0.0)?;
        }
        let mut used = 0;
        let mut results = Vec::new();
        while let Some(found) = regexp_exec(cx, rx, s, &mut used)? {
            if !global {
                results.push(found);
                break;
            }
            if matched_units(cx, &found, s)?.is_empty() {
                advance_after_empty(cx, rx, s, unicode)?;
            }
            results.push(found);
        }
        let units = s.code_units();
        let limit = cx.max_string_length;
        let mut out = Vec::with_capacity(units.len());
        let mut next = 0;
        for found in &results {
            let parts = match_parts(cx, found, s)?;
            let replacement = match template {
                Some(_) => None,
                None => {
                    // Allocation never collects; the call roots its
                    // arguments.
                    let mut call_args = vec![new_string_from_units(cx, &parts.matched)];
                    for c in &parts.captures {
                        call_args.push(match c {
                            Some(c) => new_string_from_units(cx, c),
                            None => Value::UNDEFINED,
                        });
                    }
                    call_args.push(Value::number(parts.position as f64));
                    call_args.push(Value::string(s));
                    let v = cx.call(replace_value, Value::UNDEFINED, &call_args)?;
                    Some(cx.to_string(v)?.code_units().to_vec())
                }
            };
            if parts.position < next {
                continue;
            }
            cx.check_string_length(out.len() + (parts.position - next))?;
            out.extend_from_slice(&units[next..parts.position]);
            let fits = match (replacement, template) {
                (Some(r), _) => {
                    let fits = out.len() + r.len() <= limit;
                    out.extend_from_slice(&r);
                    fits
                }
                (None, Some(template)) => {
                    let captures: Vec<Option<&[u16]>> =
                        parts.captures.iter().map(Option::as_deref).collect();
                    get_substitution(
                        &mut out,
                        &parts.matched,
                        units,
                        parts.position,
                        &captures,
                        template.code_units(),
                        limit,
                    )
                    .is_ok()
                }
                (None, None) => unreachable!("a replacement or a template"),
            };
            if !fits {
                return Err(range_error(cx, "Invalid string length"));
            }
            next = parts.position + parts.matched.len();
        }
        if next < units.len() {
            cx.check_string_length(out.len() + (units.len() - next))?;
            out.extend_from_slice(&units[next..]);
        }
        Ok(new_string_from_units(cx, &out))
    })
}

/// GetSubstitution (ES2015 21.1.3.14.1): appends `template` to `out` with
/// `$$`, `$&` (`matched`), `` $` `` (the part of `subject` before
/// `position`), `$'` (after the match) and `$n`/`$nn` for the `captures`
/// 1-99 that exist (empty when the capture did not take part) substituted.
/// A `$` that starts no pattern is kept, and so is `$nn` naming a capture
/// that does not exist (but `$n` with its first digit is tried before
/// giving up). `Err(())` when `out` would grow past `limit` code units;
/// `out` is then left part-built.
pub(crate) fn get_substitution(
    out: &mut Vec<u16>,
    matched: &[u16],
    subject: &[u16],
    position: usize,
    captures: &[Option<&[u16]>],
    template: &[u16],
    limit: usize,
) -> Result<(), ()> {
    const DOLLAR: u16 = b'$' as u16;
    let tail = (position + matched.len()).min(subject.len());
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
    let m = captures.len();
    let push_capture = |out: &mut Vec<u16>, n: usize| match captures[n - 1] {
        Some(c) => push(out, c),
        None => Ok(()),
    };
    let mut i = 0;
    while i < template.len() {
        let unit = template[i];
        if unit == DOLLAR && i + 1 < template.len() {
            let piece: Option<&[u16]> = match template[i + 1] {
                u if u == DOLLAR => Some(&[DOLLAR]),
                u if u == u16::from(b'&') => Some(matched),
                u if u == u16::from(b'`') => Some(&subject[..position.min(subject.len())]),
                u if u == u16::from(b'\'') => Some(&subject[tail..]),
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
                    if (1..=m).contains(&nn) {
                        push_capture(out, nn)?;
                        i += 3;
                        continue;
                    }
                }
                if (1..=m).contains(&d1) {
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

/// `RegExp.prototype[Symbol.search](string)` (ES2015 21.2.5.9, writing
/// `lastIndex` only when it changes, as ES2018 does): the index of the
/// first match from the start, with `lastIndex` restored afterwards.
fn symbol_search(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let rx = this_object(cx, args.this, "[Symbol.search]")?;
        let s = rooted_string(cx, args.get(0))?;
        let key = cx.key("lastIndex");
        let previous = cx.get(rx, key)?;
        cx.root(previous);
        if !same_value(previous, Value::number(0.0)) {
            set_last_index(cx, rx, 0.0)?;
        }
        let found = regexp_exec(cx, rx, s, &mut 0)?;
        let key = cx.key("lastIndex");
        let current = cx.get(rx, key)?;
        if !same_value(current, previous) {
            let key = cx.key("lastIndex");
            if !cx.set(rx, key, previous)? {
                return Err(type_error(
                    cx,
                    "Cannot assign to read only property 'lastIndex'",
                ));
            }
        }
        Ok(match found {
            None => Value::number(-1.0),
            Some(Found::Native(caps)) => {
                Value::number(caps[0].expect("a match has a whole-match range").0 as f64)
            }
            Some(Found::Object(o)) => {
                let key = cx.key("index");
                cx.get(o, key)?
            }
        })
    })
}

/// `RegExp.prototype[Symbol.split](string, limit)` (ES2015 21.2.5.11):
/// the splitter is a new sticky regexp made by the species constructor of
/// `this` from it and its flags, matched at each position. When it is a
/// plain `RegExp` with the built-in `exec`, matching runs directly.
fn symbol_split(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let rx = this_object(cx, args.this, "[Symbol.split]")?;
        let s = rooted_string(cx, args.get(0))?;
        let default = cx.realm.intrinsic(Intrinsic::RegExp);
        let c = species_constructor(cx, rx, default)?;
        cx.root(c);
        let key = cx.key("flags");
        let flags = cx.get(rx, key)?;
        let flags = rooted_string(cx, flags)?;
        let unicode = flags.code_units().contains(&u16::from(b'u'));
        let new_flags = if flags.code_units().contains(&u16::from(b'y')) {
            Value::string(flags)
        } else {
            let mut units = flags.code_units().to_vec();
            units.push(u16::from(b'y'));
            new_string_from_units(cx, &units)
        };
        cx.root(new_flags);
        let splitter = cx.construct(c, &[Value::object(rx), new_flags])?;
        cx.root(splitter);
        let splitter = splitter
            .as_object()
            .expect("a constructor returns an object");
        let limit = args.get(1);
        let lim = if limit.is_undefined() {
            u32::MAX
        } else {
            cx.to_uint32(limit)?
        } as usize;
        if lim == 0 {
            return Ok(Value::object(cx.new_array(&[])));
        }
        let mut used = 0;
        let key = cx.key("exec");
        let exec = cx.get(splitter, key)?;
        if c == Value::object(default)
            && exec.as_object() == Some(cx.realm.intrinsic(Intrinsic::RegExpProtoExec))
            && let Some(regex) = regexp_of(Value::object(splitter))
        {
            let units = s.code_units();
            let pieces = run(cx, &mut used, &regex, units, |exec| {
                split_pieces(exec, units, lim, unicode)
            })?;
            // Allocation never collects, so the parts need no rooting.
            let parts: Vec<Value> = pieces
                .into_iter()
                .map(|p| capture_value(cx, s, p))
                .collect();
            return Ok(Value::object(cx.new_array(&parts)));
        }
        generic_split(cx, splitter, s, lim, unicode, &mut used)
    })
}

/// The loop of 21.2.5.11 steps 24-25 over a splitter with a script
/// `exec`: parts are rooted in the caller's root scope as they are made.
fn generic_split(
    cx: &mut Context,
    splitter: Gc<Object>,
    s: Gc<JsString>,
    lim: usize,
    unicode: bool,
    used: &mut u64,
) -> JsResult<Value> {
    let size = s.len();
    let mut parts: Vec<Value> = Vec::new();
    let push = |cx: &mut Context, parts: &mut Vec<Value>, v: Value| {
        cx.root(v);
        parts.push(v);
        parts.len() == lim
    };
    if size == 0 {
        if regexp_exec(cx, splitter, s, used)?.is_none() {
            push(cx, &mut parts, Value::string(s));
        }
        return Ok(Value::object(cx.new_array(&parts)));
    }
    let (mut p, mut q) = (0usize, 0usize);
    while q < size {
        cx.check_interrupt()?;
        set_last_index(cx, splitter, q as f64)?;
        let Some(z) = regexp_exec(cx, splitter, s, used)? else {
            q = advance_string_index(s.code_units(), q as u64, unicode) as usize;
            continue;
        };
        let e = (get_last_index(cx, splitter)? as usize).min(size);
        if e == p {
            q = advance_string_index(s.code_units(), q as u64, unicode) as usize;
            continue;
        }
        let part = new_string_from_units(cx, &s.code_units()[p..q]);
        if push(cx, &mut parts, part) {
            return Ok(Value::object(cx.new_array(&parts)));
        }
        p = e;
        match z {
            Found::Native(caps) => {
                for &c in &caps[1..] {
                    let v = capture_value(cx, s, c);
                    if push(cx, &mut parts, v) {
                        return Ok(Value::object(cx.new_array(&parts)));
                    }
                }
            }
            Found::Object(o) => {
                let key = cx.key("length");
                let length = cx.get(o, key)?;
                let count = to_length(cx, length)?.saturating_sub(1);
                for i in 1..=count {
                    cx.check_interrupt()?;
                    let key = index_key(cx, i);
                    let v = cx.get(o, key)?;
                    if push(cx, &mut parts, v) {
                        return Ok(Value::object(cx.new_array(&parts)));
                    }
                }
            }
        }
        q = p;
    }
    let part = new_string_from_units(cx, &s.code_units()[p..size]);
    push(cx, &mut parts, part);
    Ok(Value::object(cx.new_array(&parts)))
}

/// The ranges of the parts of `units`, split by the regexp `exec` runs
/// (`None` for a capture that did not take part), at most `lim` of them:
/// the pattern is matched at each position, an empty match at the start
/// of a part does not split, and captures are spliced in. Positions move
/// by AdvanceStringIndex.
fn split_pieces(
    exec: &mut Exec<'_>,
    units: &[u16],
    lim: usize,
    unicode: bool,
) -> Result<Captures, MatchError> {
    let size = units.len();
    if size == 0 {
        let matched = exec.match_at(0)?.is_some();
        return Ok(if matched { vec![] } else { vec![Some((0, 0))] });
    }
    let mut parts = Vec::new();
    let (mut p, mut q) = (0, 0);
    while q < size {
        let Some(caps) = exec.match_at(q)? else {
            q = advance_string_index(units, q as u64, unicode) as usize;
            continue;
        };
        let (_, e) = caps[0].expect("a match has a whole-match range");
        let e = e.min(size);
        if e == p {
            q = advance_string_index(units, q as u64, unicode) as usize;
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

/// `String.prototype.match`, `search`, `replace` and `split` (ES2015
/// 21.1.3.11, 15, 14, 17): calls the `symbol` method of `value` with
/// `this_value` and `rest` when `value` is an object (ES2021; ES2015 also
/// looked on the prototypes of primitives) and has one; `None` otherwise.
pub(crate) fn delegate(
    cx: &mut Context,
    value: Value,
    symbol: WellKnown,
    this_value: Value,
    rest: Option<Value>,
) -> JsResult<Option<Value>> {
    if !value.is_object() {
        return Ok(None);
    }
    let key = PropertyKey::Symbol(cx.well_known(symbol));
    let method = get_method(cx, value, key)?;
    if method.is_undefined() {
        return Ok(None);
    }
    let result = match rest {
        Some(rest) => cx.call(method, value, &[this_value, rest])?,
        None => cx.call(method, value, &[this_value])?,
    };
    Ok(Some(result))
}

/// The rest of `String.prototype.match` and `search` (ES2015 21.1.3.11
/// steps 4-6, 21.1.3.15 steps 4-6): a new `RegExp` from `regexp`, whose
/// `symbol` method is invoked on the rooted string `s`.
pub(crate) fn create_and_invoke(
    cx: &mut Context,
    s: Gc<JsString>,
    regexp: Value,
    symbol: WellKnown,
) -> JsResult<Value> {
    let rx = regexp_create(cx, regexp, Value::UNDEFINED)?;
    let key = PropertyKey::Symbol(cx.well_known(symbol));
    let method = cx.get(rx, key)?;
    cx.call(method, Value::object(rx), &[Value::string(s)])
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
        // ES2015: new flags replace a RegExp pattern's.
        assert_eq!(ok("String(RegExp(/a/i, \"g\"));"), "/a/g");
        assert_eq!(ok("String(new RegExp(/a/i, \"gy\"));"), "/a/gy");
        assert_eq!(ok("var r = /a/g; RegExp(r, \"g\") === r;"), "false");
        assert_eq!(ok("String(RegExp(\"a\", \"g\"));"), "/a/g");
        assert_eq!(ok("RegExp.length;"), "2");
        assert_eq!(
            ok("Object.prototype.toString.call(/a/);"),
            "[object RegExp]"
        );
        // ES2015 21.2.5: the prototype is an ordinary object.
        assert_eq!(
            ok("Object.prototype.toString.call(RegExp.prototype);"),
            "[object Object]"
        );
        assert_eq!(ok("String(RegExp.prototype);"), "/(?:)/");
        assert_eq!(ok("/a/.constructor === RegExp;"), "true");
        assert_eq!(ok("/a/ instanceof RegExp;"), "true");
        assert_eq!(ok("typeof /a/;"), "object");
        // ES2015 21.2.6: lastIndex is the only own property; the rest are
        // accessors on the prototype.
        assert_eq!(ok("Object.getOwnPropertyNames(/a/g).join();"), "lastIndex");
        let src = "var d = Object.getOwnPropertyDescriptor(/a/, \"lastIndex\");
            [d.writable, d.enumerable, d.configurable].join();";
        assert_eq!(ok(src), "true,false,false");
        let src = "var out = [];
            [\"flags\", \"global\", \"ignoreCase\", \"multiline\", \"source\", \"sticky\", \"unicode\"]
              .forEach(function (k) {
                var d = Object.getOwnPropertyDescriptor(RegExp.prototype, k);
                out.push(typeof d.get + typeof d.set + d.enumerable + d.configurable);
            }); out.join();";
        assert_eq!(ok(src), ["functionundefinedfalsetrue"; 7].join(","));
        assert_eq!(ok("var r = /a/; r.source = \"b\"; r.source;"), "a");
        assert_eq!(ok("var r = /a/; r.lastIndex = 3; r.lastIndex;"), "3");
        assert_eq!(ok("Object.keys(/a/).length;"), "0");
        // toString is generic over `source` and `flags`.
        assert_eq!(
            ok("RegExp.prototype.toString.call({source: 'x', flags: 'q'});"),
            "/x/q"
        );
        assert_eq!(
            error_name("RegExp.prototype.toString.call(1);"),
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
        // ES2015: lastIndex goes through ToLength, so -1 is 0.
        assert_eq!(
            ok("var r = /a/g; r.lastIndex = -1; [r.test(\"aa\"), r.lastIndex].join();"),
            "true,1"
        );
        assert_eq!(
            ok("var r = /a/g; r.lastIndex = \"1.7\"; [r.exec(\"aa\").index, r.lastIndex].join();"),
            "1,2"
        );
        // Non-global: lastIndex is read (ToLength) but ignored, and left
        // alone, on failure too (ES2017 RegExpBuiltinExec).
        assert_eq!(
            ok(
                "var n = 0, r = /a/; r.lastIndex = {valueOf: function () { n++; return 1; }};
                [r.exec(\"ab\").index, n, typeof r.lastIndex].join();"
            ),
            "0,1,object"
        );
        assert_eq!(
            ok("var r = /a/; r.lastIndex = 3; r.test(\"b\"); r.lastIndex;"),
            "3"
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
            "aa9"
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
