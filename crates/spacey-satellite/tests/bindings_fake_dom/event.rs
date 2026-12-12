// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `EventTarget` and `Event`: listeners and their dispatch.
//!
//! [`EventTarget`] is the root of the node and window hierarchy: it holds
//! the reflector and, as in Satellite, the [`EventListeners`] list, so nodes and
//! the window take listeners alike. Dispatch runs on the target alone (no
//! propagation path).

use std::any::TypeId;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use spacey_satellite::bindings::{
    CallbackError, CallbackInterface, Castable, ConstructorSpec, ConversionResult, DomObject,
    DomRoot, ExceptionHandling, FromJsVal, HasParent, InterfaceSpec, MutNullableDom, Reflector,
    RootedCallbackInterface, StringificationBehavior, ToJsVal, check_arguments, convert,
    dictionary_object, get_dictionary_member, prototype_from_new_target, reflect_dom_object,
    reflect_dom_object_with_proto,
};
use spacey_satellite::machine::{
    AccessorSpec, Args, Class, HostObject, HostView, JsResult, Local, MethodSpec, Obj, Scope,
    Tracer, ViewFn, exact_view,
};

use crate::document::Document;
use crate::element::Element;
use crate::text::Text;
use crate::window::Window;
use crate::{interface_arg, object_or_null, reflector_value, this_root};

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

    /// The position of the listener for `type_` whose callback is `object`.
    fn find(&self, s: &mut Scope<'_>, type_: &str, object: Local<'_, Obj>) -> Option<usize> {
        // Copies of listeners that stay in the list, so all of them are
        // traced while the comparison runs.
        let listeners = self.list.borrow().clone();
        listeners.iter().position(|l| {
            l.type_ == type_ && {
                let held = l.callback.object(s);
                s.strict_equals(held.value(), object.value())
            }
        })
    }

    /// Adds `callback` for `type_`, unless that pair is already there.
    fn add(&self, s: &mut Scope<'_>, type_: String, callback: CallbackInterface) {
        let object = callback.object(s);
        if self.find(s, &type_, object).is_some() {
            return;
        }
        self.list.borrow_mut().push(Listener {
            type_,
            callback,
            removed: Rc::new(Cell::new(false)),
        });
    }

    /// Removes the listener for `type_` whose callback is `callback`, if
    /// any.
    fn remove(&self, s: &mut Scope<'_>, type_: &str, callback: &CallbackInterface) {
        let object = callback.object(s);
        let Some(index) = self.find(s, type_, object) else {
            return;
        };
        self.list.borrow_mut().remove(index).removed.set(true);
    }

    /// The listeners for `type_`, in order, rooted, each with its
    /// "removed" flag: listeners may add and remove listeners while a
    /// dispatch runs the copy.
    fn matching(
        &self,
        s: &mut Scope<'_>,
        type_: &str,
    ) -> Vec<(RootedCallbackInterface, Rc<Cell<bool>>)> {
        let list = self.list.borrow().clone();
        list.into_iter()
            .filter(|l| l.type_ == type_)
            .map(|l| (l.callback.to_rooted(s), l.removed))
            .collect()
    }
}

// --- EventTarget -----------------------------------------------------------

/// The class of `EventTarget` instances; every node class and the window's
/// descend from it.
pub static EVENT_TARGET_CLASS: Class = Class::new("EventTarget");

/// The `EventTarget` part of every node and of the window: it holds the
/// reflector and the listeners.
pub struct EventTarget {
    reflector: Reflector,
    /// The event listeners.
    listeners: EventListeners,
}

impl EventTarget {
    /// An event target not yet reflected, with no listeners.
    pub fn new_inherited() -> EventTarget {
        EventTarget {
            reflector: Reflector::new(),
            listeners: EventListeners::default(),
        }
    }
}

impl HostObject for EventTarget {
    const CLASS: &'static Class = &EVENT_TARGET_CLASS;

    /// Reports the listeners; each derived type calls it from its own
    /// `trace`.
    fn trace(&self, tracer: &mut Tracer) {
        self.listeners.trace(tracer);
    }
}

impl HostView for EventTarget {
    fn view_of(concrete: TypeId) -> Option<ViewFn<EventTarget>> {
        if concrete == TypeId::of::<Element>() {
            return Some(|v| v.downcast_ref::<Element>().expect("an Element").upcast());
        }
        if concrete == TypeId::of::<Text>() {
            return Some(|v| v.downcast_ref::<Text>().expect("a Text").upcast());
        }
        if concrete == TypeId::of::<Document>() {
            return Some(|v| v.downcast_ref::<Document>().expect("a Document").upcast());
        }
        if concrete == TypeId::of::<Window>() {
            return Some(|v| v.downcast_ref::<Window>().expect("a Window").as_parent());
        }
        exact_view::<EventTarget>(concrete)
    }
}

impl DomObject for EventTarget {
    const INTERFACE: &'static InterfaceSpec = &EVENT_TARGET;

    fn reflector(&self) -> &Reflector {
        &self.reflector
    }
}

impl Castable for EventTarget {}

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

/// The `EventTarget` that is `this` of `member`: a node or the window.
fn this_target<'s>(
    s: &mut Scope<'s>,
    args: &Args<'s>,
    member: &str,
) -> JsResult<DomRoot<EventTarget>> {
    this_root::<EventTarget>(s, args, &EVENT_TARGET, member)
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
        this.listeners.add(s, type_, callback);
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
        this.listeners.remove(s, &type_, &callback);
    }
    Ok(s.undefined())
}

fn dispatch_event<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_target(s, args, "dispatchEvent")?;
    check_arguments(s, args, 1, "EventTarget.dispatchEvent")?;
    let event = interface_arg::<Event>(
        s,
        args.get(0),
        &EVENT,
        "EventTarget.dispatchEvent: Argument 1",
    )?;
    // `this` and `event` are roots: they stay valid however the listeners
    // change the tree, and whatever the collector frees meanwhile.
    let result = dispatch(s, &this, &event)?;
    Ok(result.to_js(s))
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
    /// The target it was last dispatched to.
    target: MutNullableDom<EventTarget>,
    /// The target whose listeners are running; set only during dispatch.
    pub current_target: MutNullableDom<EventTarget>,
    /// Whether a listener canceled it.
    pub default_prevented: Cell<bool>,
}

impl HostObject for Event {
    const CLASS: &'static Class = &EVENT_CLASS;

    fn trace(&self, tracer: &mut Tracer) {
        self.target.trace(tracer);
        self.current_target.trace(tracer);
    }
}

impl HostView for Event {
    fn view_of(concrete: TypeId) -> Option<ViewFn<Event>> {
        exact_view::<Event>(concrete)
    }
}

impl DomObject for Event {
    const INTERFACE: &'static InterfaceSpec = &EVENT;

    fn reflector(&self) -> &Reflector {
        &self.reflector
    }
}

impl Event {
    /// A new `Event` of type `type_`, not yet reflected.
    fn new_boxed(type_: String, init: EventInit) -> Box<Event> {
        Box::new(Event {
            reflector: Reflector::new(),
            type_,
            init,
            target: MutNullableDom::default(),
            current_target: MutNullableDom::default(),
            default_prevented: Cell::new(false),
        })
    }
}

/// A new `Event` of type `type_`, reflected in the current realm.
pub fn new_event(s: &mut Scope<'_>, type_: String, init: EventInit) -> JsResult<DomRoot<Event>> {
    reflect_dom_object(s, Event::new_boxed(type_, init))
}

/// Dispatches `event` to `target` (a node or the window): runs the listeners for its
/// type that are registered when dispatch starts, in order, skipping any
/// removed before its turn. A listener that throws is reported and the
/// rest still run. Answers whether the event was not canceled.
///
/// # Errors
///
/// Stops at a termination, which keeps unwinding.
pub fn dispatch(s: &mut Scope<'_>, target: &EventTarget, event: &Event) -> JsResult<bool> {
    event.target.set(Some(target));
    event.current_target.set(Some(target));
    let listeners = target.listeners.matching(s, &event.type_);
    let this = reflector_value(s, target);
    let mut result = Ok(());
    for (callback, removed) in listeners {
        if removed.get() {
            continue;
        }
        let called = s.nested(|n| {
            let mode = ExceptionHandling::Report;
            let args = [reflector_value(n, event)];
            let r = callback.call_operation(n, "handleEvent", this, &args, mode);
            r.map(|_| ())
        });
        if let Err(CallbackError::Thrown(thrown)) = called {
            result = Err(thrown);
            break;
        }
    }
    event.current_target.set(None);
    result?;
    Ok(!event.default_prevented.get())
}

/// Fires a new, plain `Event` of type `type_` at `target`, as
/// Satellite's event loop does, and answers whether it was not canceled. A
/// termination stops the dispatch; it stays pending on the scope.
pub fn fire(s: &mut Scope<'_>, target: &EventTarget, type_: &str) -> bool {
    s.nested(|n| {
        let event = new_event(n, type_.to_owned(), EventInit::default()).expect("an Event");
        dispatch(n, target, &event).unwrap_or_else(|_| !event.default_prevented.get())
    })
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

/// `new Event(type, eventInitDict)`. The prototype comes from
/// `new.target`, as WebIDL's constructor steps take it.
fn construct<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    check_arguments(s, args, 1, "Event.constructor")?;
    let type_: String = convert(
        s,
        args.get(0),
        StringificationBehavior::Default,
        "Event.constructor: Argument 1",
    )?;
    let init: EventInit = convert(s, args.get(1), (), "Event.constructor: Argument 2")?;
    let new_target = args
        .new_target()
        .expect("the interface object refuses a call without `new`");
    let proto = prototype_from_new_target(s, new_target, &EVENT)?;
    let event = reflect_dom_object_with_proto(s, Event::new_boxed(type_, init), proto)?;
    Ok(reflector_value(s, &*event))
}

fn get_type<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Event>(s, args, &EVENT, "type")?;
    Ok(this.type_.clone().to_js(s))
}

fn get_bubbles<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Event>(s, args, &EVENT, "bubbles")?;
    Ok(this.init.bubbles.to_js(s))
}

fn get_cancelable<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Event>(s, args, &EVENT, "cancelable")?;
    Ok(this.init.cancelable.to_js(s))
}

fn get_target<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Event>(s, args, &EVENT, "target")?;
    let result = this.target.get();
    Ok(object_or_null(s, result))
}

fn get_current_target<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Event>(s, args, &EVENT, "currentTarget")?;
    let result = this.current_target.get();
    Ok(object_or_null(s, result))
}

fn get_default_prevented<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Event>(s, args, &EVENT, "defaultPrevented")?;
    Ok(this.default_prevented.get().to_js(s))
}

fn prevent_default<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let this = this_root::<Event>(s, args, &EVENT, "preventDefault")?;
    if this.init.cancelable {
        this.default_prevented.set(true);
    }
    Ok(s.undefined())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use spacey_satellite::bindings::{Castable, DomObject, DomRoot};
    use spacey_satellite::machine::{Args, JsResult, Local, MethodSpec, Scope, Thrown};

    use super::{Event, dispatch, fire};
    use crate::node::Node;
    use crate::window::Window;
    use crate::{assert_script, collect, element, in_window, new_window, run, run_fresh};

    /// The global variable `name`, a `T`, rooted.
    fn global_root<T: DomObject>(s: &mut Scope<'_>, name: &str) -> DomRoot<T> {
        let global = s.global_object();
        let v = s.get(global, name).unwrap();
        let obj = s.to_object_local(v).unwrap();
        DomRoot::<T>::from_local(s, obj).unwrap()
    }

    /// `gc()`: collects garbage from inside script.
    fn collect_from_script<'s>(s: &mut Scope<'s>, _args: &Args<'s>) -> JsResult<Local<'s>> {
        s.collect_garbage();
        Ok(s.undefined())
    }

    static GC: [MethodSpec; 1] = [MethodSpec {
        name: "gc",
        arity: 0,
        call: collect_from_script,
        enumerable: false,
    }];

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
            let e = global_root::<Node>(s, "e");
            assert!(fire(s, e.upcast(), "click"));
            assert!(fire(s, e.upcast(), "other"));
            assert_eq!(run(s, "got;"), "clicktruetruetrue");
        });
    }

    #[test]
    fn test_window_listeners() {
        assert_script(
            "var log = []; var f = function (ev) { \
             log.push((this === window) + ev.type + (ev.currentTarget === window)); }; \
             window.addEventListener('load', f); window.addEventListener('load', f); \
             var ev = new Event('load'); var ok = window.dispatchEvent(ev); \
             window.removeEventListener('load', f); window.dispatchEvent(new Event('load')); \
             ok && ev.target === window && ev.currentTarget === null \
             && log.join() === 'trueloadtrue';",
        );
        let (mut cx, realm) = new_window();
        in_window(&mut cx, &realm, |s| {
            let src = "var n = 0; window.addEventListener('ping', function () { n++; }); 0;";
            assert_eq!(run(s, src), "0");
            let window = global_root::<Window>(s, "window");
            assert!(fire(s, window.upcast(), "ping"));
            s.collect_garbage();
            assert!(fire(s, window.upcast(), "ping"));
            assert_eq!(run(s, "n;"), "2");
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
            [
                "Error: boom",
                "TypeError: Property 'handleEvent' is not callable."
            ]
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
            let e = global_root::<Node>(s, "e");
            let ev = global_root::<Event>(s, "ev");
            interrupt.request();
            assert_eq!(dispatch(s, e.upcast(), &ev), Err(Thrown));
            assert!(s.is_terminating());
            assert!(!s.has_pending_exception());
            assert!(ev.current_target.get().is_none());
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
            let e = global_root::<Node>(s, "e");
            interrupt.request();
            assert!(fire(s, e.upcast(), "x"));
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
            let p = global_root::<Node>(s, "p");
            let e = p.children().remove(0);
            drop(p);
            assert!(fire(s, e.upcast(), "x"));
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
    fn test_node_methods_hold_roots_across_script() {
        let (mut cx, realm) = new_window();
        // Read before the script runs: a forced collection may free an
        // element while it does.
        let before = element::drops();
        in_window(&mut cx, &realm, |s| {
            let global = s.global_object();
            s.define_methods(global, &GC).unwrap();
            // The first listener removes the target from the tree, drops
            // `p` and collects while `dispatchEvent` still runs on the
            // target; the second collects again and reads the event's
            // targets. The target stays reachable during dispatch (as the
            // listeners' `this` and as `ev.target`), but its old parent is
            // then reachable from nothing: the test proves that dispatch,
            // `removeChild` and the tree accessors survive collections in
            // mid-call (the parent freed under them), and that the roots
            // the bindings hold do not leak: once script lets go, both
            // elements are freed.
            let src = "var ev = new Event('x'); var log = []; \
                       (function () { var p = document.createElement('p'); \
                       p.appendChild(document.createElement('i')); \
                       p.firstChild.addEventListener('x', function () { \
                       p.removeChild(this); p = null; gc(); log.push('removed'); }); \
                       p.firstChild.addEventListener('x', function (v) { gc(); \
                       log.push(v.currentTarget.tagName + (v.target === this) \
                       + (this.parentNode === null)); }); \
                       window.go = function () { return p.firstChild.dispatchEvent(ev); }; \
                       })(); 0;";
            assert_eq!(run(s, src), "0");
            assert_eq!(run(s, "go() && log.join();"), "removed,Itruetrue");
            assert_eq!(
                run(s, "ev.currentTarget === null && ev.target.tagName;"),
                "I"
            );
            assert_eq!(run(s, "ev = null; go = null; 0;"), "0");
        });
        collect(&mut cx);
        // Both the target and its old parent are gone.
        assert_eq!(element::drops(), before + 2);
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
