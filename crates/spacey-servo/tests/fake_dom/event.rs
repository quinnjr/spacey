// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `EventTarget` and `Event`: listeners and their dispatch.
//!
//! Only nodes take listeners: each concrete node embeds an
//! [`EventListeners`] list through its [`Node`](crate::node::Node).
//! Dispatch runs on the target alone (no propagation path).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use spacey_servo::{
    CallbackError, CallbackInterface, ConstructorSpec, ConversionResult, DomObject,
    ExceptionHandling, FromJsVal, InterfaceSpec, Reflector, StringificationBehavior, ToJsVal,
    convert, dictionary_object, get_dictionary_member, reflect_dom_object, this_object, with_dom,
};
use spacey_spidermonkey::machine::{
    AccessorSpec, Args, Class, ErrorKind, HostObject, JsResult, Local, MethodSpec, Obj, Scope,
    Tracer,
};

use crate::check_arguments;
use crate::node::{NodeDom, NodeKind, with_node};

// --- Listener lists --------------------------------------------------------

/// One registered listener.
#[derive(Clone, Debug)]
struct Listener {
    /// The event type it listens for.
    type_: String,
    /// The `EventListener` callback.
    callback: CallbackInterface,
    /// Set when the listener is removed, so a dispatch that copied the
    /// list before the removal skips it (the DOM's "removed" flag).
    removed: Rc<Cell<bool>>,
}

/// The event listener list of an event target.
#[derive(Debug, Default)]
pub struct EventListeners {
    list: RefCell<Vec<Listener>>,
}

impl EventListeners {
    /// Reports every listener's callback; call it from the owner's `trace`.
    pub fn trace(&self, tracer: &mut Tracer) {
        for listener in self.list.borrow().iter() {
            listener.callback.trace(tracer);
        }
    }
}

/// The position in `target`'s list of the listener for `type_` whose
/// callback is `object`.
fn find_listener(
    s: &mut Scope<'_>,
    target: Local<'_, Obj>,
    type_: &str,
    object: Local<'_, Obj>,
) -> Option<usize> {
    // Copies of listeners that stay in the list, so all of them are traced.
    let listeners = with_node(s, target, |n| n.listeners.list.borrow().clone()).expect("a node");
    listeners.iter().position(|l| {
        l.type_ == type_ && {
            let held = l.callback.object(s);
            s.strict_equals(held.value(), object.value())
        }
    })
}

/// Adds `callback` for `type_` to `target`'s listeners, unless that pair is
/// already there.
fn add_listener(
    s: &mut Scope<'_>,
    target: Local<'_, Obj>,
    type_: String,
    callback: CallbackInterface,
) {
    let object = callback.object(s);
    if find_listener(s, target, &type_, object).is_some() {
        return;
    }
    let listener = Listener {
        type_,
        callback,
        removed: Rc::new(Cell::new(false)),
    };
    with_node(s, target, |n| n.listeners.list.borrow_mut().push(listener)).expect("a node");
}

/// Removes the listener for `type_` whose callback is `callback`, if any.
fn remove_listener(
    s: &mut Scope<'_>,
    target: Local<'_, Obj>,
    type_: &str,
    callback: &CallbackInterface,
) {
    let object = callback.object(s);
    let Some(index) = find_listener(s, target, type_, object) else {
        return;
    };
    let removed = with_node(s, target, |n| n.listeners.list.borrow_mut().remove(index));
    removed.expect("a node").removed.set(true);
}

// --- Event: Rust side ------------------------------------------------------

static EVENT_CLASS: Class = Class::new("Event");

/// The `EventInit` dictionary.
#[derive(Clone, Copy, Debug, Default)]
pub struct EventInit {
    /// `bubbles`, default `false`.
    pub bubbles: bool,
    /// `cancelable`, default `false`.
    pub cancelable: bool,
}

impl<'s> FromJsVal<'s> for EventInit {
    type Config = ();

    /// Reads the members in lexicographic order, as generated code does.
    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        let dict = match dictionary_object(s, v)? {
            ConversionResult::Success(d) => d,
            ConversionResult::Failure(m) => return Ok(ConversionResult::Failure(m)),
        };
        // A member's failure is the dictionary's, passed up unchanged.
        let bubbles = match get_dictionary_member(s, dict, "bubbles")? {
            Some(m) => match bool::from_js(s, m, ())? {
                ConversionResult::Success(b) => b,
                ConversionResult::Failure(m) => return Ok(ConversionResult::Failure(m)),
            },
            None => false,
        };
        let cancelable = match get_dictionary_member(s, dict, "cancelable")? {
            Some(m) => match bool::from_js(s, m, ())? {
                ConversionResult::Success(b) => b,
                ConversionResult::Failure(m) => return Ok(ConversionResult::Failure(m)),
            },
            None => false,
        };
        Ok(ConversionResult::Success(EventInit {
            bubbles,
            cancelable,
        }))
    }
}

/// The Rust side of an `Event`.
pub struct Event {
    reflector: Reflector,
    type_: String,
    init: EventInit,
    /// The node it was last dispatched to.
    target: RefCell<Option<NodeDom>>,
    /// The node whose listeners are running; set only during dispatch.
    current_target: RefCell<Option<NodeDom>>,
    default_prevented: Cell<bool>,
}

impl HostObject for Event {
    const CLASS: &'static Class = &EVENT_CLASS;

    fn trace(&self, tracer: &mut Tracer) {
        if let Some(target) = &*self.target.borrow() {
            target.trace(tracer);
        }
        if let Some(target) = &*self.current_target.borrow() {
            target.trace(tracer);
        }
    }
}

impl DomObject for Event {
    const INTERFACE: &'static InterfaceSpec = &EVENT;

    fn reflector(&self) -> &Reflector {
        &self.reflector
    }
}

/// A new `Event` of type `type_`, reflected in the current realm.
pub fn new_event<'s>(
    s: &mut Scope<'s>,
    type_: String,
    init: EventInit,
) -> JsResult<Local<'s, Obj>> {
    let event = Box::new(Event {
        reflector: Reflector::new(),
        type_,
        init,
        target: RefCell::new(None),
        current_target: RefCell::new(None),
        default_prevented: Cell::new(false),
    });
    reflect_dom_object(s, event)
}

/// Runs `f` on the `Event` that `event` reflects.
fn with_event<R>(s: &Scope<'_>, event: Local<'_, Obj>, f: impl FnOnce(&Event) -> R) -> R {
    with_dom::<Event, _>(s, event, f).expect("an Event")
}

/// Dispatches `event` to the node `target`: runs the listeners for its
/// type that are registered when dispatch starts, in order, skipping any
/// removed before its turn. A listener that throws is reported and the
/// rest still run. Answers whether the event was not canceled.
///
/// # Errors
///
/// Stops at a termination, which keeps unwinding.
pub fn dispatch(
    s: &mut Scope<'_>,
    target: Local<'_, Obj>,
    event: Local<'_, Obj>,
) -> JsResult<bool> {
    let node = NodeDom::new(s, target);
    let type_ = with_event(s, event, |e| {
        *e.target.borrow_mut() = Some(node.clone());
        *e.current_target.borrow_mut() = Some(node);
        e.type_.clone()
    });
    // A copy, so listeners may add and remove listeners while it runs. A
    // copied listener is traced until removed, and a removed one is
    // skipped before its callback is touched.
    let listeners: Vec<Listener> = with_node(s, target, |n| {
        let list = n.listeners.list.borrow();
        list.iter().filter(|l| l.type_ == type_).cloned().collect()
    })
    .expect("a node");
    let mut result = Ok(());
    for listener in listeners {
        if listener.removed.get() {
            continue;
        }
        let called = s.nested(|n| {
            let mode = ExceptionHandling::Report;
            let args = [event.value()];
            let r = listener
                .callback
                .call_operation(n, "handleEvent", target.value(), &args, mode);
            r.map(|_| ())
        });
        if let Err(CallbackError::Thrown(thrown)) = called {
            result = Err(thrown);
            break;
        }
    }
    with_event(s, event, |e| e.current_target.borrow_mut().take());
    result?;
    Ok(!with_event(s, event, |e| e.default_prevented.get()))
}

/// Fires a new, plain `Event` of type `type_` at the node `target`, as
/// Servo's event loop does, and answers whether it was not canceled. A
/// termination stops the dispatch; it stays pending on the scope.
pub fn fire(s: &mut Scope<'_>, target: Local<'_, Obj>, type_: &str) -> bool {
    s.nested(|n| {
        let event = new_event(n, type_.to_owned(), EventInit::default()).expect("an Event");
        dispatch(n, target, event)
            .unwrap_or_else(|_| !with_event(n, event, |e| e.default_prevented.get()))
    })
}

// --- Event: conversions ----------------------------------------------------

/// A converted `Event` argument.
#[derive(Clone, Copy, Debug)]
pub struct EventRoot<'s>(pub Local<'s, Obj>);

impl<'s> FromJsVal<'s> for EventRoot<'s> {
    type Config = ();

    fn from_js(s: &mut Scope<'s>, v: Local<'s>, (): ()) -> JsResult<ConversionResult<Self>> {
        Ok(match s.to_object_local(v) {
            Some(obj) if s.is_instance(obj, &EVENT_CLASS) => {
                ConversionResult::Success(EventRoot(obj))
            }
            _ => ConversionResult::Failure("Value does not implement interface Event.".into()),
        })
    }
}

// --- Event: bindings -------------------------------------------------------

static EVENT_ATTRIBUTES: [AccessorSpec; 6] = [
    getter("type", get_type),
    getter("bubbles", get_bubbles),
    getter("cancelable", get_cancelable),
    getter("target", get_target),
    getter("currentTarget", get_current_target),
    getter("defaultPrevented", get_default_prevented),
];

static EVENT_METHODS: [MethodSpec; 1] = [MethodSpec {
    name: "preventDefault",
    arity: 0,
    call: prevent_default,
    enumerable: true,
}];

/// The `Event` interface.
pub static EVENT: InterfaceSpec = InterfaceSpec {
    methods: &EVENT_METHODS,
    attributes: &EVENT_ATTRIBUTES,
    constructor: Some(ConstructorSpec {
        call: construct,
        arity: 1,
    }),
    ..InterfaceSpec::new("Event", &EVENT_CLASS)
};

/// A read-only, enumerable attribute.
const fn getter(
    name: &'static str,
    get: for<'s> fn(&mut Scope<'s>, &Args<'s>) -> JsResult<Local<'s>>,
) -> AccessorSpec {
    AccessorSpec {
        name,
        get: Some(get),
        set: None,
        enumerable: true,
    }
}

/// `new Event(type, eventInitDict)`.
fn construct<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    check_arguments(s, args, 1, "Event.constructor")?;
    let type_: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Event.constructor: Argument 1",
    )?;
    let init: EventInit = convert(s, args.get(1), (), "Event.constructor: Argument 2")?;
    Ok(new_event(s, type_, init)?.value())
}

/// The event that is `this` of `member`.
fn this_event<'s>(s: &mut Scope<'s>, args: &Args<'s>, member: &str) -> JsResult<Local<'s, Obj>> {
    this_object(s, args, &EVENT, member)
}

/// A nullable node member's value.
fn node_or_null<'s>(s: &mut Scope<'s>, node: Option<NodeDom>) -> Local<'s> {
    match node {
        Some(n) => n.root(s).value(),
        None => s.null(),
    }
}

fn get_type<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_event(s, args, "type")?;
    let result = with_event(s, this, |e| e.type_.clone());
    Ok(result.to_js(s))
}

fn get_bubbles<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_event(s, args, "bubbles")?;
    let result = with_event(s, this, |e| e.init.bubbles);
    Ok(result.to_js(s))
}

fn get_cancelable<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_event(s, args, "cancelable")?;
    let result = with_event(s, this, |e| e.init.cancelable);
    Ok(result.to_js(s))
}

fn get_target<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_event(s, args, "target")?;
    let result = with_event(s, this, |e| e.target.borrow().clone());
    Ok(node_or_null(s, result))
}

fn get_current_target<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_event(s, args, "currentTarget")?;
    let result = with_event(s, this, |e| e.current_target.borrow().clone());
    Ok(node_or_null(s, result))
}

fn get_default_prevented<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_event(s, args, "defaultPrevented")?;
    let result = with_event(s, this, |e| e.default_prevented.get());
    Ok(result.to_js(s))
}

fn prevent_default<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_event(s, args, "preventDefault")?;
    with_event(s, this, |e| {
        if e.init.cancelable {
            e.default_prevented.set(true);
        }
    });
    Ok(s.undefined())
}

// --- EventTarget -----------------------------------------------------------

/// The class of `EventTarget` instances; every node class descends from it.
pub static EVENT_TARGET_CLASS: Class = Class::new("EventTarget");

static EVENT_TARGET_METHODS: [MethodSpec; 3] = [
    MethodSpec {
        name: "addEventListener",
        arity: 2,
        call: add_event_listener,
        enumerable: true,
    },
    MethodSpec {
        name: "removeEventListener",
        arity: 2,
        call: remove_event_listener,
        enumerable: true,
    },
    MethodSpec {
        name: "dispatchEvent",
        arity: 1,
        call: dispatch_event,
        enumerable: true,
    },
];

/// The `EventTarget` interface.
pub static EVENT_TARGET: InterfaceSpec = InterfaceSpec {
    methods: &EVENT_TARGET_METHODS,
    ..InterfaceSpec::new("EventTarget", &EVENT_TARGET_CLASS)
};

/// The node that is `this` of `member`. The fake DOM keeps listener lists
/// on nodes only, so another `EventTarget` (the `Window`) is refused.
fn this_target<'s>(s: &mut Scope<'s>, args: &Args<'s>, member: &str) -> JsResult<Local<'s, Obj>> {
    let this = this_object(s, args, &EVENT_TARGET, member)?;
    if NodeKind::of(s, this).is_none() {
        let message =
            format!("'{member}' called on an object that does not implement interface Node.");
        return Err(s.throw_error(ErrorKind::Type, &message));
    }
    Ok(this)
}

fn add_event_listener<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_target(s, args, "addEventListener")?;
    check_arguments(s, args, 2, "EventTarget.addEventListener")?;
    let type_: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "EventTarget.addEventListener: Argument 1",
    )?;
    let callback: Option<CallbackInterface> = convert(
        s,
        args.get(1),
        (),
        "EventTarget.addEventListener: Argument 2",
    )?;
    if let Some(callback) = callback {
        add_listener(s, this, type_, callback);
    }
    Ok(s.undefined())
}

fn remove_event_listener<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_target(s, args, "removeEventListener")?;
    check_arguments(s, args, 2, "EventTarget.removeEventListener")?;
    let type_: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "EventTarget.removeEventListener: Argument 1",
    )?;
    let callback: Option<CallbackInterface> = convert(
        s,
        args.get(1),
        (),
        "EventTarget.removeEventListener: Argument 2",
    )?;
    if let Some(callback) = callback {
        remove_listener(s, this, &type_, &callback);
    }
    Ok(s.undefined())
}

fn dispatch_event<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_target(s, args, "dispatchEvent")?;
    check_arguments(s, args, 1, "EventTarget.dispatchEvent")?;
    let event: EventRoot<'s> =
        convert(s, args.get(0), (), "EventTarget.dispatchEvent: Argument 1")?;
    let result = dispatch(s, this, event.0)?;
    Ok(result.to_js(s))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use spacey_spidermonkey::machine::{Local, Obj, Scope, Thrown};

    use super::{dispatch, fire, with_event};
    use crate::{assert_script, collect, element, in_window, new_window, run, run_fresh};

    /// The global variable `name`, an object.
    fn global_object<'s>(s: &mut Scope<'s>, name: &str) -> Local<'s, Obj> {
        let global = s.global_object();
        let v = s.get(global, name).unwrap();
        s.to_object_local(v).unwrap()
    }

    #[test]
    fn test_event_constructor_and_attributes() {
        assert_script(
            "var ev = new Event('x'); \
             ev.type === 'x' && ev.bubbles === false && ev.cancelable === false \
             && ev.target === null && ev.currentTarget === null \
             && ev.defaultPrevented === false && ev instanceof Event \
             && new Event('y', {bubbles: true}).bubbles === true \
             && new Event('y', null).cancelable === false;",
        );
        assert_eq!(
            run_fresh("new Event();"),
            "throws TypeError: Not enough arguments to Event.constructor."
        );
        assert_eq!(
            run_fresh("new Event('x', 1);"),
            "throws TypeError: Event.constructor: Argument 2: Value is not an object."
        );
    }

    #[test]
    fn test_listener_called_from_rust() {
        let (mut cx, realm) = new_window();
        in_window(&mut cx, &realm, |s| {
            let src = "var e = document.createElement('div'); \
                       e.addEventListener('click', function (ev) { \
                       window.got = ev.type + (ev.currentTarget === e) + (ev.target === e) \
                       + (this === e); }); 0;";
            assert_eq!(run(s, src), "0");
            let e = global_object(s, "e");
            assert!(fire(s, e, "click"));
            assert!(fire(s, e, "other"));
            assert_eq!(run(s, "got;"), "clicktruetruetrue");
        });
    }

    #[test]
    fn test_dispatch_sets_and_clears_targets() {
        assert_script(
            "var e = document.createElement('div'); var ev = new Event('x'); var during; \
             e.addEventListener('x', function (v) { during = v.currentTarget; }); \
             e.dispatchEvent(ev) === true && during === e && ev.currentTarget === null \
             && ev.target === e;",
        );
    }

    #[test]
    fn test_handle_event_object() {
        assert_script(
            "var e = document.createElement('div'); var got; \
             var o = {handleEvent: function (ev) { got = (this === o) + ev.type; }}; \
             e.addEventListener('x', o); e.dispatchEvent(new Event('x')); got === 'truex';",
        );
    }

    #[test]
    fn test_duplicate_listener_ignored() {
        assert_script(
            "var e = document.createElement('div'); var n = 0; \
             var f = function () { n++; }; \
             e.addEventListener('x', f); e.addEventListener('x', f); \
             e.addEventListener('y', f); e.addEventListener('x', null); \
             e.dispatchEvent(new Event('x')); var once = n === 1; \
             e.removeEventListener('x', f); e.removeEventListener('x', f); \
             e.removeEventListener('x', null); e.dispatchEvent(new Event('x')); \
             e.dispatchEvent(new Event('y')); once && n === 2;",
        );
    }

    #[test]
    fn test_listener_removed_during_dispatch() {
        assert_script(
            "var e = document.createElement('div'); var log = []; \
             var three = function () { log.push(3); }; \
             var two = function () { log.push(2); }; \
             e.addEventListener('x', function () { log.push(1); \
             e.removeEventListener('x', two); e.addEventListener('x', three); }); \
             e.addEventListener('x', two); \
             e.dispatchEvent(new Event('x')); var first = log.join(); log = []; \
             e.dispatchEvent(new Event('x')); \
             first === '1' && log.join() === '1,3';",
        );
    }

    #[test]
    fn test_listener_throws_reports_and_continues() {
        let (mut cx, realm) = new_window();
        let log = Rc::new(RefCell::new(Vec::new()));
        in_window(&mut cx, &realm, |s| {
            let sink = Rc::clone(&log);
            s.set_uncaught_error_hook(Some(Box::new(move |r| {
                sink.borrow_mut().push(format!("{}: {}", r.name, r.message));
            })));
            let src = "var e = document.createElement('div'); var got = false; \
                       e.addEventListener('x', function () { throw new Error('boom'); }); \
                       e.addEventListener('x', {handleEvent: 1}); \
                       e.addEventListener('x', function () { got = true; }); \
                       e.dispatchEvent(new Event('x')) && got;";
            assert_eq!(run(s, src), "true");
        });
        assert_eq!(
            *log.borrow(),
            ["Error: boom", "TypeError: 'handleEvent' is not callable."]
        );
    }

    /// Defines `e` (a div), `ev` (an `Event` of type `x`) and `ran`, with a
    /// first `x` listener that loops and a second that sets `ran`.
    const LOOPING_LISTENER: &str = "var e = document.createElement('div'); \
        var ev = new Event('x'); var ran = false; \
        e.addEventListener('x', function () { for (;;) {} }); \
        e.addEventListener('x', function () { ran = true; }); 0;";

    #[test]
    fn test_termination_in_listener_stops_dispatch() {
        let (mut cx, realm) = new_window();
        // No interrupt handler is set, so the request terminates the script.
        let interrupt = cx.interrupt_handle();
        in_window(&mut cx, &realm, |s| {
            assert_eq!(run(s, LOOPING_LISTENER), "0");
            let (e, ev) = (global_object(s, "e"), global_object(s, "ev"));
            interrupt.request();
            assert_eq!(dispatch(s, e, ev), Err(Thrown));
            assert!(s.is_terminating());
            assert!(!s.has_pending_exception());
            assert!(with_event(s, ev, |v| v.current_target.borrow().is_none()));
            // The next outermost call resets the termination.
            let src = "ran === false && ev.currentTarget === null && ev.target === e;";
            assert_eq!(run(s, src), "true");
        });
    }

    #[test]
    fn test_termination_in_listener_stops_fire() {
        let (mut cx, realm) = new_window();
        let interrupt = cx.interrupt_handle();
        in_window(&mut cx, &realm, |s| {
            assert_eq!(run(s, LOOPING_LISTENER), "0");
            let e = global_object(s, "e");
            interrupt.request();
            assert!(fire(s, e, "x"));
            assert!(s.is_terminating());
            assert!(!s.has_pending_exception());
            assert_eq!(run(s, "ran;"), "false");
        });
    }

    #[test]
    fn test_target_removed_during_dispatch() {
        let (mut cx, realm) = new_window();
        in_window(&mut cx, &realm, |s| {
            let src = "(function () { var p = document.createElement('p'); \
                       var e = document.createElement('i'); p.appendChild(e); \
                       e.addEventListener('x', function () { p.removeChild(this); }); \
                       e.addEventListener('x', function (ev) { \
                       window.got = ev.target.parentNode === null; }); \
                       window.p = p; })(); 0;";
            assert_eq!(run(s, src), "0");
            let p = global_object(s, "p");
            let e = s.get(p, "firstChild").unwrap();
            let e = s.to_object_local(e).unwrap();
            assert!(fire(s, e, "x"));
            assert_eq!(run(s, "got && p.firstChild === null;"), "true");
        });
    }

    #[test]
    fn test_prevent_default() {
        assert_script(
            "var e = document.createElement('div'); var log = []; var init = {}; \
             Object.defineProperty(init, 'cancelable', {get: function () { \
             log.push('cancelable'); return true; }}); \
             Object.defineProperty(init, 'bubbles', {get: function () { \
             log.push('bubbles'); return false; }}); \
             var ev = new Event('x', init); \
             e.addEventListener('x', function (v) { v.preventDefault(); }); \
             var plain = new Event('x'); \
             e.dispatchEvent(ev) === false && ev.defaultPrevented && ev.cancelable \
             && log.join() === 'bubbles,cancelable' \
             && e.dispatchEvent(plain) === true && !plain.defaultPrevented;",
        );
    }

    #[test]
    fn test_listener_cycle_is_collected() {
        let (mut cx, realm) = new_window();
        // Read before the script runs: a forced collection may free the
        // element while it does.
        let before = element::drops();
        in_window(&mut cx, &realm, |s| {
            let src = "(function () { var d = document.createElement('div'); \
                       d.addEventListener('x', function () { return d; }); })(); 0;";
            assert_eq!(run(s, src), "0");
        });
        collect(&mut cx);
        assert_eq!(element::drops(), before + 1);
    }

    #[test]
    fn test_listener_keeps_closure_target_alive_while_node_reachable() {
        let (mut cx, realm) = new_window();
        in_window(&mut cx, &realm, |s| {
            let src = "(function () { var t = document.createElement('b'); \
                       var d = document.createElement('div'); \
                       document.documentElement.appendChild(d); \
                       d.addEventListener('x', function () { window.got = t.tagName; }); \
                       })(); 0;";
            assert_eq!(run(s, src), "0");
        });
        let before = element::drops();
        collect(&mut cx);
        assert_eq!(element::drops(), before);
        in_window(&mut cx, &realm, |s| {
            let src = "document.documentElement.lastChild.dispatchEvent(new Event('x')); got;";
            assert_eq!(run(s, src), "B");
        });
    }

    #[test]
    fn test_event_target_argument_checks() {
        assert_eq!(
            run_fresh("document.addEventListener('x');"),
            "throws TypeError: Not enough arguments to EventTarget.addEventListener."
        );
        assert_eq!(
            run_fresh("document.removeEventListener('x');"),
            "throws TypeError: Not enough arguments to EventTarget.removeEventListener."
        );
        assert_eq!(
            run_fresh("document.dispatchEvent();"),
            "throws TypeError: Not enough arguments to EventTarget.dispatchEvent."
        );
        assert_eq!(
            run_fresh("document.dispatchEvent({});"),
            "throws TypeError: EventTarget.dispatchEvent: Argument 1: Value does not implement \
             interface Event."
        );
        assert_eq!(
            run_fresh("document.addEventListener('x', 1);"),
            "throws TypeError: EventTarget.addEventListener: Argument 2: Value is not an object."
        );
        assert_eq!(
            run_fresh("window.addEventListener('x', function () {});"),
            "throws TypeError: 'addEventListener' called on an object that does not implement \
             interface Node."
        );
        assert_eq!(
            run_fresh("Event.prototype.preventDefault.call({});"),
            "throws TypeError: 'preventDefault' called on an object that does not implement \
             interface Event."
        );
        assert_eq!(
            run_fresh("EventTarget.prototype.dispatchEvent.call({}, new Event('x'));"),
            "throws TypeError: 'dispatchEvent' called on an object that does not implement \
             interface EventTarget."
        );
    }
}
