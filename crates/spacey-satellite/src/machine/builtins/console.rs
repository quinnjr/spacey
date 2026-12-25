// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `console`: the host object web pages log through (not part of ES5).
//!
//! `console.log`, `info`, `warn`, `error` and `debug` join their arguments
//! with spaces into one message and hand it to the context's sink (see
//! [`Context::set_console_sink`]); without a sink, `log`, `info` and
//! `debug` write to stdout and `warn` and `error` to stderr, with the
//! prefixes the old engine used. `console.trace`, `dir` and `table` log as
//! `log` does (no stack trace, no table), and the global `print` (the
//! shell function of SpiderMonkey and V8) is `console.log` too.
//! `console.assert(condition, ...data)` logs `Assertion failed` (followed
//! by `: ` and the data, if any) at the `Error` level when `condition` is
//! falsy. `console.clear` clears a terminal when there is no sink and does
//! nothing otherwise; `group`, `groupCollapsed`, `groupEnd`, `time`,
//! `timeEnd` and `count` do nothing.
//!
//! A string argument is used as it is; any other value goes through a
//! display conversion that runs no script and cannot throw: it reads data
//! properties only (an accessor shows as `[Getter/Setter]`), marks cycles
//! `[Circular]` and stops descending after a few levels.

use std::io::Write;

use crate::machine::builtins::date::iso_string;
use crate::machine::builtins::define_method;
use crate::machine::convert::number_to_string;
use crate::machine::{
    CallArgs, Context, Gc, JsResult, NativeFn, Object, ObjectKind, PropertyKey, Value,
};

/// The severity of a `console` message: the method that logged it.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::ConsoleLevel;
///
/// assert_ne!(ConsoleLevel::Log, ConsoleLevel::Error);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsoleLevel {
    /// `console.log`.
    Log,
    /// `console.info`.
    Info,
    /// `console.warn`.
    Warn,
    /// `console.error`.
    Error,
    /// `console.debug`.
    Debug,
}

/// A `console` sink: receives each message with its level (see
/// [`Context::set_console_sink`]).
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{ConsoleLevel, ConsoleSink};
///
/// let sink: ConsoleSink = Box::new(|_level: ConsoleLevel, _text: &str| {});
/// # drop(sink);
/// ```
pub type ConsoleSink = Box<dyn FnMut(ConsoleLevel, &str)>;

/// The logging methods and their levels, in slot order.
const LEVELS: [(&str, ConsoleLevel); 8] = [
    ("log", ConsoleLevel::Log),
    ("info", ConsoleLevel::Info),
    ("warn", ConsoleLevel::Warn),
    ("error", ConsoleLevel::Error),
    ("debug", ConsoleLevel::Debug),
    ("trace", ConsoleLevel::Log),
    ("dir", ConsoleLevel::Log),
    ("table", ConsoleLevel::Log),
];

/// The methods that do nothing.
const NO_OPS: [&str; 6] = [
    "group",
    "groupCollapsed",
    "groupEnd",
    "time",
    "timeEnd",
    "count",
];

/// How deep the display conversion looks into nested objects.
const MAX_DEPTH: usize = 2;

/// How many elements or properties of one object are shown.
const MAX_ENTRIES: usize = 100;

impl Context {
    /// Sets where `console` messages go: `sink` is called once per message
    /// with the level and the formatted text. `None` restores the default,
    /// which writes to stdout (`log`, `info`, `debug`) or stderr (`warn`,
    /// `error`).
    ///
    /// The text is the arguments' display forms joined by spaces; format
    /// specifiers are not interpreted, so `console.log("%d", 1)` gives
    /// `%d 1`.
    ///
    /// The sink runs while the context is mutably borrowed, so it cannot
    /// call back into the engine; it should only record or forward the
    /// text. The garbage collector does not trace it, so it must not hold
    /// `Gc` handles or values. A panic in the sink is not caught: it
    /// unwinds out of the `console` call and the script running it, out of
    /// [`Scope::evaluate`](crate::machine::Scope::evaluate) (or whichever
    /// call ran the script) to the
    /// embedder, and the context may be left in the middle of that call,
    /// so it should be dropped rather than used again.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::cell::RefCell;
    /// use std::rc::Rc;
    /// use spacey_satellite::machine::{ConsoleLevel, Context, ScriptOrigin};
    ///
    /// let mut cx = Context::new();
    /// let seen = Rc::new(RefCell::new(Vec::new()));
    /// let sink = Rc::clone(&seen);
    /// cx.set_console_sink(Some(Box::new(move |level, text: &str| {
    ///     sink.borrow_mut().push((level, text.to_owned()));
    /// })));
    /// let origin = ScriptOrigin { name: "a.js", line: 1 };
    /// cx.scope(|s| s.evaluate("console.warn('low', 2);", &origin).map(|_| ())).unwrap();
    /// assert_eq!(*seen.borrow(), [(ConsoleLevel::Warn, "low 2".to_owned())]);
    /// ```
    pub fn set_console_sink(&mut self, sink: Option<ConsoleSink>) {
        self.console_sink = sink;
    }
}

/// Defines the `console` object and its methods.
pub(crate) fn install(cx: &mut Context) {
    let console = cx.new_object();
    for (i, (name, _)) in LEVELS.iter().enumerate() {
        let f = cx.new_native_method(name, 0, console_message, &[Value::number(i as f64)]);
        super::define_hidden(cx, console, name, Value::object(f));
    }
    let assert: NativeFn = console_assert;
    define_method(cx, console, "assert", 0, assert);
    let clear: NativeFn = console_clear;
    define_method(cx, console, "clear", 0, clear);
    for name in NO_OPS {
        let nothing: NativeFn = console_nothing;
        define_method(cx, console, name, 0, nothing);
    }
    let global = cx.global();
    super::define_hidden(cx, global, "console", Value::object(console));
    let print = cx.new_native_method("print", 0, console_message, &[Value::number(0.0)]);
    super::define_hidden(cx, global, "print", Value::object(print));
}

/// `console.log(...)` and its siblings; slot 0 is the index of the level
/// in [`LEVELS`].
fn console_message(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let level = LEVELS[args.slot(0).as_number().unwrap_or(0.0) as usize].1;
    let message = join_display(cx, args.args);
    emit(cx, level, &message);
    Ok(Value::UNDEFINED)
}

/// `console.assert(condition, ...data)`: logs at the `Error` level when
/// `condition` is falsy.
fn console_assert(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    if cx.to_boolean(args.get(0)) {
        return Ok(Value::UNDEFINED);
    }
    let data = args.args.get(1..).unwrap_or_default();
    let message = if data.is_empty() {
        "Assertion failed".to_owned()
    } else {
        format!("Assertion failed: {}", join_display(cx, data))
    };
    emit(cx, ConsoleLevel::Error, &message);
    Ok(Value::UNDEFINED)
}

/// The `console` methods that do nothing.
fn console_nothing(_cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
    Ok(Value::UNDEFINED)
}

/// The display forms of `values` joined by spaces.
fn join_display(cx: &mut Context, values: &[Value]) -> String {
    let mut parts = Vec::with_capacity(values.len());
    for &v in values {
        parts.push(display(cx, v, 0, &mut Vec::new()));
    }
    parts.join(" ")
}

/// Hands `message` to the sink, or writes it out without one.
fn emit(cx: &mut Context, level: ConsoleLevel, message: &str) {
    match cx.console_sink.as_mut() {
        Some(sink) => sink(level, message),
        None => {
            let _ = match level {
                ConsoleLevel::Warn | ConsoleLevel::Error => {
                    write_default(level, message, &mut std::io::stderr())
                }
                _ => write_default(level, message, &mut std::io::stdout()),
            };
        }
    }
}

/// Writes `message` the way the old engine did: `warn`, `info` and
/// `debug` messages are prefixed with their level.
fn write_default(level: ConsoleLevel, message: &str, out: &mut dyn Write) -> std::io::Result<()> {
    let prefix = match level {
        ConsoleLevel::Log | ConsoleLevel::Error => "",
        ConsoleLevel::Warn => "Warning: ",
        ConsoleLevel::Info => "Info: ",
        ConsoleLevel::Debug => "Debug: ",
    };
    writeln!(out, "{prefix}{message}")
}

/// `console.clear()`: clears a terminal when no sink is set.
fn console_clear(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
    if cx.console_sink.is_none() {
        let mut out = std::io::stdout();
        let _ = write!(out, "\x1B[2J\x1B[H").and_then(|()| out.flush());
    }
    Ok(Value::UNDEFINED)
}

/// The data value of `o`'s own property `key`, or `None` when it is
/// missing or an accessor.
fn own_data(o: Gc<Object>, key: PropertyKey) -> Option<Value> {
    o.get_own_property(key).and_then(|d| d.value)
}

/// The data value of `name` on `o` or its prototype chain, stopping at
/// the first property found (an accessor gives `None`).
fn inherited_data(cx: &mut Context, o: Gc<Object>, name: &str) -> Option<Value> {
    let key = cx.key(name);
    let mut current = Some(o);
    let mut hops = 0;
    while let Some(obj) = current {
        if let Some(d) = obj.get_own_property(key) {
            return d.value;
        }
        hops += 1;
        if hops > 1000 {
            return None;
        }
        current = obj.prototype();
    }
    None
}

/// A number as `console` shows it: as ToString does, but `-0` for -0.
fn show_number(n: f64) -> String {
    if n == 0.0 && n.is_sign_negative() {
        "-0".to_owned()
    } else {
        number_to_string(n)
    }
}

fn lossy(v: Value) -> Option<String> {
    v.as_string().map(|s| s.to_rust_string_lossy())
}

/// The text `console` shows for `v`; `depth` is how deep inside other
/// objects it is and `seen` the objects being shown around it.
fn display(cx: &mut Context, v: Value, depth: usize, seen: &mut Vec<Gc<Object>>) -> String {
    if let Some(s) = lossy(v) {
        return if depth == 0 { s } else { format!("\"{s}\"") };
    }
    if let Some(symbol) = v.as_symbol() {
        return crate::machine::builtins::symbol::descriptive_string(symbol);
    }
    if let Some(n) = v.as_number() {
        return show_number(n);
    }
    let Some(o) = v.as_object() else {
        // undefined, null, booleans and BigInts convert without script.
        return cx.to_rust_string(v).unwrap_or_default();
    };
    if seen.contains(&o) {
        return "[Circular]".to_owned();
    }
    if Context::is_module_namespace(o) {
        return display_namespace(cx, o, depth, seen);
    }
    enum Shape {
        Array,
        Plain,
        Text(String),
    }
    let shape = match &*o.kind() {
        ObjectKind::Array => Shape::Array,
        ObjectKind::Function(_) => Shape::Text(String::new()),
        ObjectKind::Error(_) => Shape::Text(String::new()),
        ObjectKind::Boolean(b) => Shape::Text(format!("[Boolean: {b}]")),
        ObjectKind::Number(n) => Shape::Text(format!("[Number: {}]", show_number(*n))),
        ObjectKind::String(s) => Shape::Text(format!("[String: \"{}\"]", s.to_rust_string_lossy())),
        ObjectKind::Symbol(s) => Shape::Text(format!(
            "[Symbol: {}]",
            crate::machine::builtins::symbol::descriptive_string(*s)
        )),
        ObjectKind::Date(t) => Shape::Text(iso_string(*t).unwrap_or_else(|| "Invalid Date".into())),
        ObjectKind::RegExp(r) => Shape::Text(format!(
            "/{}/{}",
            String::from_utf16_lossy(&r.regex.source),
            r.regex.flags_string()
        )),
        ObjectKind::Ordinary
        | ObjectKind::Arguments(_)
        | ObjectKind::Host(_)
        | ObjectKind::Math
        | ObjectKind::Json
        | ObjectKind::Global(_)
        | ObjectKind::ArrayIterator(_)
        | ObjectKind::StringIterator(_)
        | ObjectKind::Generator(_)
        | ObjectKind::Map(_)
        | ObjectKind::Set(_)
        | ObjectKind::WeakMap(_)
        | ObjectKind::WeakSet(_)
        | ObjectKind::CollectionIterator(_)
        | ObjectKind::Promise(_)
        | ObjectKind::PromiseRecord(_)
        | ObjectKind::ModuleRecord(_) => Shape::Plain,
        // Shown without running a trap.
        ObjectKind::Proxy(_) => Shape::Text("Proxy {}".to_owned()),
        ObjectKind::ArrayBuffer(data) => Shape::Text(format!(
            "ArrayBuffer {{ byteLength: {} }}",
            data.heap_size()
        )),
        ObjectKind::DataView(data) => {
            Shape::Text(format!("DataView {{ byteLength: {} }}", data.byte_length))
        }
        ObjectKind::TypedArray(data) => {
            let data = **data;
            let len = data.live_length();
            let mut items: Vec<String> = (0..len.min(MAX_ENTRIES))
                .map(|i| show_number(data.get(i).as_number().unwrap_or(f64::NAN)))
                .collect();
            if len > MAX_ENTRIES {
                items.push(format!("... {} more items", len - MAX_ENTRIES));
            }
            Shape::Text(format!(
                "{}({len}) [{}]",
                data.element.name(),
                items.join(", ")
            ))
        }
    };
    match shape {
        Shape::Text(text) if !text.is_empty() => text,
        Shape::Text(_) if cx.is_callable(v) => {
            let name = inherited_data(cx, o, "name")
                .and_then(lossy)
                .unwrap_or_default();
            if name.is_empty() {
                "[Function (anonymous)]".to_owned()
            } else {
                format!("[Function: {name}]")
            }
        }
        Shape::Text(_) => {
            let name = inherited_data(cx, o, "name")
                .and_then(lossy)
                .unwrap_or_else(|| "Error".into());
            let message = inherited_data(cx, o, "message")
                .and_then(lossy)
                .unwrap_or_default();
            if message.is_empty() {
                name
            } else {
                format!("{name}: {message}")
            }
        }
        Shape::Array if depth > MAX_DEPTH => "[Array]".to_owned(),
        Shape::Plain if depth > MAX_DEPTH => "[Object]".to_owned(),
        Shape::Array => {
            seen.push(o);
            let length_key = cx.key("length");
            let len = own_data(o, length_key)
                .and_then(Value::as_number)
                .unwrap_or(0.0) as u64;
            let mut items = Vec::new();
            for i in 0..len.min(MAX_ENTRIES as u64) {
                items.push(match o.get_own_property(PropertyKey::Index(i as u32)) {
                    None => "<empty>".to_owned(),
                    Some(d) => match d.value {
                        Some(item) => display(cx, item, depth + 1, seen),
                        None => "[Getter/Setter]".to_owned(),
                    },
                });
            }
            if len > MAX_ENTRIES as u64 {
                items.push(format!("... {} more", len - MAX_ENTRIES as u64));
            }
            seen.pop();
            format!("[{}]", items.join(", "))
        }
        Shape::Plain => {
            seen.push(o);
            let mut items = Vec::new();
            let keys = o.own_keys();
            let mut shown = 0;
            for key in keys {
                let Some(d) = o.get_own_property(key) else {
                    continue;
                };
                let name = match key {
                    PropertyKey::String(s) => s.to_rust_string_lossy(),
                    PropertyKey::Index(i) => i.to_string(),
                    PropertyKey::Symbol(_) => continue,
                };
                if d.enumerable != Some(true) {
                    continue;
                }
                if shown == MAX_ENTRIES {
                    items.push("...".to_owned());
                    break;
                }
                shown += 1;
                let text = match d.value {
                    Some(item) => display(cx, item, depth + 1, seen),
                    None => "[Getter/Setter]".to_owned(),
                };
                items.push(format!("{name}: {text}"));
            }
            seen.pop();
            if items.is_empty() {
                "{}".to_owned()
            } else {
                format!("{{{}}}", items.join(", "))
            }
        }
    }
}

/// A module namespace, shown from its bindings: its exports are not
/// properties `display` could read.
fn display_namespace(
    cx: &mut Context,
    ns: Gc<Object>,
    depth: usize,
    seen: &mut Vec<Gc<Object>>,
) -> String {
    if depth > MAX_DEPTH {
        return "[Module]".to_owned();
    }
    seen.push(ns);
    let mut items = Vec::new();
    for (key, value) in crate::machine::module::namespace_entries(cx, ns) {
        if items.len() == MAX_ENTRIES {
            items.push("...".to_owned());
            break;
        }
        let name = match key {
            PropertyKey::String(s) => s.to_rust_string_lossy(),
            PropertyKey::Index(i) => i.to_string(),
            PropertyKey::Symbol(_) => continue,
        };
        let text = if value == Value::UNINITIALIZED {
            "<uninitialized>".to_owned()
        } else {
            display(cx, value, depth + 1, seen)
        };
        items.push(format!("{name}: {text}"));
    }
    seen.pop();
    format!("[Module] {{{}}}", items.join(", "))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::machine::interp::tests::{eval_in, ok};

    type Log = Rc<RefCell<Vec<(ConsoleLevel, String)>>>;

    fn context_with_sink() -> (Context, Log) {
        let mut cx = Context::new();
        let log: Log = Rc::default();
        let sink = Rc::clone(&log);
        cx.set_console_sink(Some(Box::new(move |level, text: &str| {
            sink.borrow_mut().push((level, text.to_owned()));
        })));
        (cx, log)
    }

    fn logged(src: &str) -> Vec<String> {
        let (mut cx, log) = context_with_sink();
        eval_in(&mut cx, src).unwrap_or_else(|e| panic!("{src:?} threw {e}"));
        log.borrow().iter().map(|(_, t)| t.clone()).collect()
    }

    #[test]
    fn test_console_sink_receives_messages() {
        let (mut cx, log) = context_with_sink();
        eval_in(&mut cx, "console.log(\"a\", 1); console.error(\"b\");").unwrap();
        assert_eq!(
            *log.borrow(),
            [
                (ConsoleLevel::Log, "a 1".to_owned()),
                (ConsoleLevel::Error, "b".to_owned())
            ]
        );
    }

    #[test]
    fn test_console_levels_and_results() {
        let (mut cx, log) = context_with_sink();
        let src = "console.log() + console.info(1) + console.warn(2) + console.error(3) +
                   console.debug(4) + console.clear();";
        assert_eq!(eval_in(&mut cx, src), Ok("NaN".to_owned()));
        let levels: Vec<_> = log.borrow().iter().map(|(l, _)| *l).collect();
        assert_eq!(
            levels,
            [
                ConsoleLevel::Log,
                ConsoleLevel::Info,
                ConsoleLevel::Warn,
                ConsoleLevel::Error,
                ConsoleLevel::Debug
            ]
        );
        assert_eq!(log.borrow()[0].1, "");
        assert_eq!(ok("typeof console.log + console.log.length;"), "function0");
        assert_eq!(
            ok("Object.prototype.propertyIsEnumerable.call(this, \"console\");"),
            "false"
        );
    }

    #[test]
    fn test_console_formats_values_without_running_script() {
        assert_eq!(
            logged("console.log(1.5, true, null, undefined, \"s\", -0, 0);"),
            ["1.5 true null undefined s -0 0"]
        );
        assert_eq!(
            logged("console.log([1, \"a\", [2, [3, [4, [5]]]], , {}]);"),
            ["[1, \"a\", [2, [3, [Array]]], <empty>, {}]"]
        );
        assert_eq!(
            logged("console.log({a: 1, b: {c: \"x\"}});"),
            ["{a: 1, b: {c: \"x\"}}"]
        );
        assert_eq!(
            logged("console.log(function f() {}, function () {}, Math.max);"),
            ["[Function: f] [Function (anonymous)] [Function: max]"]
        );
        assert_eq!(
            logged("console.log(new TypeError(\"bad\"), new Error());"),
            ["TypeError: bad Error"]
        );
        assert_eq!(
            logged("console.log(new Number(1), new String(\"s\"), new Boolean(false));"),
            ["[Number: 1] [String: \"s\"] [Boolean: false]"]
        );
        // A long typed array shows its first elements.
        let long = logged("console.log(new Uint8Array(1000));");
        assert!(long[0].starts_with("Uint8Array(1000) [0, 0, "), "{long:?}");
        assert!(long[0].ends_with(", 0, ... 900 more items]"), "{long:?}");
        assert_eq!(
            logged("console.log(new Date(0), new Date(NaN), /a\\/b/gi);"),
            ["1970-01-01T00:00:00.000Z Invalid Date /a\\/b/gi"]
        );
        // Neither throwing conversions nor getters run; cycles are marked.
        assert_eq!(
            logged(
                "var o = {toString: function () { throw 1; }}; o.self = o;
                 Object.defineProperty(o, \"g\", {get: function () { throw 2; }, enumerable: true});
                 var a = [o]; a.push(a);
                 console.log(o, a);"
            ),
            [
                "{toString: [Function: toString], self: [Circular], g: [Getter/Setter]} \
              [{toString: [Function: toString], self: [Circular], g: [Getter/Setter]}, [Circular]]"
            ]
        );
        let mut cx = Context::new();
        let symbol = Value::symbol(cx.heap.alloc(crate::machine::Symbol::default()));
        assert_eq!(display(&mut cx, symbol, 0, &mut Vec::new()), "Symbol()");
        assert_eq!(
            logged("var a = []; a.length = 101; console.log(a.length);"),
            ["101"]
        );
        let long = logged("var a = []; a.length = 102; console.log(a);");
        assert!(long[0].ends_with("<empty>, ... 2 more]"), "{}", long[0]);
    }

    #[test]
    fn test_console_extra_methods_and_print() {
        let (mut cx, log) = context_with_sink();
        let src = "console.trace(\"t\"); console.dir({a: 1}); console.table([1]);
                   print(\"p\", -0); console.log(\"%d%%\", 5, new Number(-0));
                   console.assert(1, \"no\"); console.assert(0, \"yes\", 2);
                   console.assert(\"\"); console.group(\"g\"); console.groupCollapsed();
                   console.groupEnd(); console.time(); console.timeEnd(); console.count();";
        assert_eq!(eval_in(&mut cx, src), Ok("undefined".to_owned()));
        assert_eq!(
            *log.borrow(),
            [
                (ConsoleLevel::Log, "t".to_owned()),
                (ConsoleLevel::Log, "{a: 1}".to_owned()),
                (ConsoleLevel::Log, "[1]".to_owned()),
                (ConsoleLevel::Log, "p -0".to_owned()),
                (ConsoleLevel::Log, "%d%% 5 [Number: -0]".to_owned()),
                (ConsoleLevel::Error, "Assertion failed: yes 2".to_owned()),
                (ConsoleLevel::Error, "Assertion failed".to_owned()),
            ]
        );
        assert_eq!(
            ok("typeof print + typeof console.assert + typeof console.count;"),
            "functionfunctionfunction"
        );
        assert_eq!(
            ok("Object.prototype.propertyIsEnumerable.call(this, \"print\");"),
            "false"
        );
    }

    #[test]
    fn test_console_default_output_has_old_prefixes() {
        let mut out = Vec::new();
        for level in [
            ConsoleLevel::Log,
            ConsoleLevel::Info,
            ConsoleLevel::Warn,
            ConsoleLevel::Error,
            ConsoleLevel::Debug,
        ] {
            write_default(level, "m", &mut out).unwrap();
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "m\nInfo: m\nWarning: m\nm\nDebug: m\n"
        );
    }

    #[test]
    fn test_console_shows_module_namespaces() {
        use crate::machine::{LoadedModule, ScriptOrigin};
        let (mut cx, log) = context_with_sink();
        let lib = "import * as self from 'lib'; console.log(self); export let a = 1; export let b;";
        cx.set_module_loader(Box::new(move |_referrer, specifier| {
            Ok(LoadedModule {
                name: specifier.to_owned(),
                source: lib.to_owned(),
            })
        }));
        let origin = ScriptOrigin {
            name: "main.js",
            line: 1,
        };
        let main = "import * as ns from 'lib'; console.log(ns); console.log({ ns });";
        cx.evaluate_module(main, &origin).unwrap();
        let lines: Vec<String> = log.borrow().iter().map(|(_, text)| text.clone()).collect();
        assert_eq!(
            lines,
            [
                "[Module] {a: <uninitialized>, b: <uninitialized>}",
                "[Module] {a: 1, b: undefined}",
                "{ns: [Module] {a: 1, b: undefined}}",
            ]
        );
    }
}
