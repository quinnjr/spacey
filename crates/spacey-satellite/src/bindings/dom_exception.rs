// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The WebIDL `DOMException` interface.
//!
//! [`DOM_EXCEPTION`] declares it: `new DOMException(message = "", name =
//! "Error")`, the `name`, `message` and `code` getters, and the legacy code
//! constants. Its interface prototype object inherits the realm's
//! `Error.prototype`. A `DOMException` records where script was running
//! when it was made, for [`error_info_from_exception`].
//!
//! [`error_info_from_exception`]: crate::bindings::error_info_from_exception

use std::any::TypeId;

use crate::machine::{
    AccessorSpec, Args, Class, ConstantSpec, ConstantValue, ErrorKind, HostObject, HostView,
    JsResult, Local, Obj, Scope, ScriptLocation, ValueType, ViewFn, exact_view,
};

use crate::bindings::error::ErrorInfo;
use crate::bindings::interface::{ConstructorSpec, InterfaceSpec, this_object};
use crate::bindings::reflector::{DomObject, Reflector, reflect_dom_object, with_dom};

static DOM_EXCEPTION_CLASS: Class = Class::new("DOMException");

/// The legacy code of each error name that has one (WebIDL's error names
/// table); any other name has code 0.
const LEGACY_CODES: [(&str, u16); 22] = [
    ("IndexSizeError", 1),
    ("HierarchyRequestError", 3),
    ("WrongDocumentError", 4),
    ("InvalidCharacterError", 5),
    ("NoModificationAllowedError", 7),
    ("NotFoundError", 8),
    ("NotSupportedError", 9),
    ("InUseAttributeError", 10),
    ("InvalidStateError", 11),
    ("SyntaxError", 12),
    ("InvalidModificationError", 13),
    ("NamespaceError", 14),
    ("InvalidAccessError", 15),
    ("TypeMismatchError", 17),
    ("SecurityError", 18),
    ("NetworkError", 19),
    ("AbortError", 20),
    ("URLMismatchError", 21),
    ("QuotaExceededError", 22),
    ("TimeoutError", 23),
    ("InvalidNodeTypeError", 24),
    ("DataCloneError", 25),
];

/// The legacy code of the error name `name`, 0 if it has none.
fn legacy_code(name: &str) -> u16 {
    LEGACY_CODES
        .iter()
        .find(|(n, _)| *n == name)
        .map_or(0, |&(_, code)| code)
}

/// A legacy code constant.
const fn code(name: &'static str, value: u16) -> ConstantSpec {
    ConstantSpec {
        name,
        value: ConstantValue::Number(value as f64),
    }
}

static CONSTANTS: [ConstantSpec; 25] = [
    code("INDEX_SIZE_ERR", 1),
    code("DOMSTRING_SIZE_ERR", 2),
    code("HIERARCHY_REQUEST_ERR", 3),
    code("WRONG_DOCUMENT_ERR", 4),
    code("INVALID_CHARACTER_ERR", 5),
    code("NO_DATA_ALLOWED_ERR", 6),
    code("NO_MODIFICATION_ALLOWED_ERR", 7),
    code("NOT_FOUND_ERR", 8),
    code("NOT_SUPPORTED_ERR", 9),
    code("INUSE_ATTRIBUTE_ERR", 10),
    code("INVALID_STATE_ERR", 11),
    code("SYNTAX_ERR", 12),
    code("INVALID_MODIFICATION_ERR", 13),
    code("NAMESPACE_ERR", 14),
    code("INVALID_ACCESS_ERR", 15),
    code("VALIDATION_ERR", 16),
    code("TYPE_MISMATCH_ERR", 17),
    code("SECURITY_ERR", 18),
    code("NETWORK_ERR", 19),
    code("ABORT_ERR", 20),
    code("URL_MISMATCH_ERR", 21),
    code("QUOTA_EXCEEDED_ERR", 22),
    code("TIMEOUT_ERR", 23),
    code("INVALID_NODE_TYPE_ERR", 24),
    code("DATA_CLONE_ERR", 25),
];

static ATTRIBUTES: [AccessorSpec; 3] = [
    AccessorSpec {
        name: "name",
        get: Some(get_name),
        set: None,
        enumerable: true,
    },
    AccessorSpec {
        name: "message",
        get: Some(get_message),
        set: None,
        enumerable: true,
    },
    AccessorSpec {
        name: "code",
        get: Some(get_code),
        set: None,
        enumerable: true,
    },
];

/// The WebIDL `DOMException` interface. Expose it on a global with
/// [`resolve_global_interface`](crate::bindings::resolve_global_interface).
///
/// # Examples
///
/// ```
/// use spacey_satellite::bindings::{DOM_EXCEPTION, interface_object};
/// use spacey_satellite::machine::{Context, ScriptOrigin};
///
/// let mut cx = Context::new();
/// let origin = ScriptOrigin { name: "a.js", line: 1 };
/// cx.scope(|s| {
///     let ctor = interface_object(s, &DOM_EXCEPTION).unwrap();
///     let global = s.global_object();
///     s.set(global, "DOMException", ctor).unwrap();
///     let src = "var e = new DOMException('gone', 'NotFoundError'); \
///                e.code === DOMException.NOT_FOUND_ERR && e instanceof Error;";
///     let v = s.evaluate(src, &origin).unwrap();
///     assert_eq!(s.as_boolean(v), Some(true));
/// });
/// ```
pub static DOM_EXCEPTION: InterfaceSpec = InterfaceSpec {
    attributes: &ATTRIBUTES,
    constants: &CONSTANTS,
    constructor: Some(ConstructorSpec {
        call: construct,
        arity: 0,
    }),
    prototype_parent: Some(error_prototype),
    ..InterfaceSpec::new("DOMException", &DOM_EXCEPTION_CLASS)
};

/// The Rust side of a `DOMException`.
struct DomException {
    reflector: Reflector,
    name: String,
    message: String,
    /// Where script was running when the exception was made.
    location: Option<ScriptLocation>,
}

impl HostObject for DomException {
    const CLASS: &'static Class = &DOM_EXCEPTION_CLASS;
}

impl HostView for DomException {
    fn view_of(concrete: TypeId) -> Option<ViewFn<DomException>> {
        exact_view::<DomException>(concrete)
    }
}

impl DomObject for DomException {
    const INTERFACE: &'static InterfaceSpec = &DOM_EXCEPTION;

    fn reflector(&self) -> &Reflector {
        &self.reflector
    }
}

/// Makes a `DOMException` named `name` with `message` in the current realm,
/// recording the current script location.
///
/// # Errors
///
/// Propagates an exception thrown while creating the interface objects.
pub(crate) fn new_dom_exception<'s>(
    s: &mut Scope<'s>,
    name: String,
    message: String,
) -> JsResult<Local<'s, Obj>> {
    let location = s.script_location();
    let exception = DomException {
        reflector: Reflector::new(),
        name,
        message,
        location,
    };
    Ok(reflect_dom_object(s, Box::new(exception))?
        .reflector()
        .get_jsobject(s))
}

/// The error info of `obj` if it is a `DOMException`: `"{name}: {message}"`
/// (just one of them when the other is empty, as for a native error) and
/// where it was made (an empty filename and line 0 if no script was
/// running).
pub(crate) fn dom_exception_info(s: &Scope<'_>, obj: Local<'_, Obj>) -> Option<ErrorInfo> {
    with_dom::<DomException, _>(s, obj, |e| {
        let (filename, lineno) = e
            .location
            .as_ref()
            .map_or((String::new(), 0), |l| (l.origin.clone(), l.line));
        ErrorInfo {
            message: match (e.name.is_empty(), e.message.is_empty()) {
                (true, _) => e.message.clone(),
                (false, true) => e.name.clone(),
                (false, false) => format!("{}: {}", e.name, e.message),
            },
            filename,
            lineno,
        }
    })
}

/// The realm's intrinsic `%Error.prototype%`: the `[[Prototype]]` of the
/// interface prototype object.
fn error_prototype<'s>(s: &mut Scope<'s>) -> Local<'s, Obj> {
    s.error_prototype(ErrorKind::Error)
}

/// `new DOMException(message = "", name = "Error")`.
fn construct<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let message = string_or(s, args.get(0), "")?;
    let name = string_or(s, args.get(1), "Error")?;
    Ok(new_dom_exception(s, name, message)?.value())
}

/// An optional `DOMString` argument: `default` when it is `undefined`.
fn string_or(s: &mut Scope<'_>, v: Local<'_>, default: &str) -> JsResult<String> {
    if s.type_of(v) == ValueType::Undefined {
        Ok(default.to_owned())
    } else {
        s.to_rust_string(v)
    }
}

/// Runs `f` on the `DOMException` that is `this` of the `member` getter.
fn with_this<'s, R>(
    s: &mut Scope<'s>,
    args: &Args<'s>,
    member: &str,
    f: impl FnOnce(&DomException) -> R,
) -> JsResult<R> {
    let obj = this_object(s, args, &DOM_EXCEPTION, member)?;
    Ok(with_dom(s, obj, f).expect("a DOMException instance owns a DomException"))
}

/// The `name` getter.
fn get_name<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let name = with_this(s, args, "name", |e| e.name.clone())?;
    Ok(s.string(&name).value())
}

/// The `message` getter.
fn get_message<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let message = with_this(s, args, "message", |e| e.message.clone())?;
    Ok(s.string(&message).value())
}

/// The `code` getter.
fn get_code<'s>(s: &mut Scope<'s>, args: &Args<'s>) -> JsResult<Local<'s>> {
    let code = with_this(s, args, "code", |e| legacy_code(&e.name))?;
    Ok(s.number(f64::from(code)))
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::machine::{
        Class, Context, HostObject, JsResult, Key, Local, Obj, Scope, ScriptOrigin,
    };

    use super::*;
    use crate::bindings::interface::{resolve_all_global_interfaces, resolve_global_interface};

    pub(crate) const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "dom_exception.js",
        line: 1,
    };

    static INTERFACES: [&crate::bindings::interface::InterfaceSpec; 1] = [&DOM_EXCEPTION];

    fn global_get<'s>(
        s: &mut Scope<'s>,
        global: Local<'s, Obj>,
        key: Key<'s>,
        _receiver: Local<'s>,
    ) -> JsResult<Option<Local<'s>>> {
        resolve_global_interface(s, global, key, &INTERFACES)?;
        Ok(None)
    }

    fn global_has<'s>(
        s: &mut Scope<'s>,
        global: Local<'s, Obj>,
        key: Key<'s>,
    ) -> JsResult<Option<bool>> {
        resolve_global_interface(s, global, key, &INTERFACES)?;
        Ok(None)
    }

    fn global_own_keys<'s>(
        s: &mut Scope<'s>,
        global: Local<'s, Obj>,
        _keys: &mut Vec<Key<'s>>,
    ) -> JsResult<()> {
        resolve_all_global_interfaces(s, global, &INTERFACES)
    }

    static GLOBAL_CLASS: Class = Class {
        get: Some(global_get),
        has: Some(global_has),
        own_keys: Some(global_own_keys),
        ..Class::new("TestGlobal")
    };

    /// The Rust side of the test global, which exposes `DOMException`.
    struct TestGlobal;
    impl HostObject for TestGlobal {
        const CLASS: &'static Class = &GLOBAL_CLASS;
    }

    /// Runs `f` in a new realm whose global exposes `DOMException`.
    pub(crate) fn in_test_realm<R>(
        cx: &mut Context,
        f: impl for<'n> FnOnce(&mut Scope<'n>) -> R,
    ) -> R {
        cx.scope(|s| {
            let realm = s.create_realm_with_global(Box::new(TestGlobal));
            s.enter_realm(&realm, f)
        })
    }

    /// Runs `src` in `s` and gives its completion as a Rust string.
    pub(crate) fn eval(s: &mut Scope<'_>, src: &str) -> String {
        let Ok(v) = s.evaluate(src, &ORIGIN) else {
            let e = s.take_exception().expect("an exception");
            panic!("{src:?} threw {}", s.display(e));
        };
        s.to_rust_string(v).unwrap()
    }

    /// Runs `src` in a fresh test realm and asserts it completes `true`.
    fn assert_script(src: &str) {
        let mut cx = Context::new();
        let got = in_test_realm(&mut cx, |s| eval(s, src));
        assert_eq!(got, "true", "{src}");
    }

    #[test]
    fn test_dom_exception_code_from_name() {
        assert_script("new DOMException('m', 'NotFoundError').code === 8;");
    }

    #[test]
    fn test_dom_exception_legacy_constant() {
        assert_script(
            "DOMException.NOT_FOUND_ERR === 8 && DOMException.prototype.NOT_FOUND_ERR === 8;",
        );
    }

    #[test]
    fn test_dom_exception_defaults() {
        assert_script(
            "var e = new DOMException(); e.name === 'Error' && e.message === '' && e.code === 0;",
        );
    }

    #[test]
    fn test_dom_exception_name_without_legacy_code_has_code_zero() {
        assert_script("new DOMException('m', 'NotAllowedError').code === 0;");
    }

    #[test]
    fn test_dom_exception_converts_arguments_to_strings() {
        assert_script(
            "var e = new DOMException(5, { toString: function () { return 'SyntaxError'; } }); \
             e.message === '5' && e.name === 'SyntaxError' && e.code === 12;",
        );
    }

    #[test]
    fn test_dom_exception_inherits_error_prototype() {
        assert_script(
            "new DOMException('m') instanceof Error \
             && Object.getPrototypeOf(DOMException.prototype) === Error.prototype \
             && Object.prototype.toString.call(new DOMException()) === '[object DOMException]';",
        );
    }

    #[test]
    fn test_dom_exception_members_are_prototype_getters() {
        assert_script(
            "var p = DOMException.prototype; \
             ['name', 'message', 'code'].every(function (k) { \
                 var d = Object.getOwnPropertyDescriptor(p, k); \
                 return typeof d.get === 'function' && d.set === undefined; \
             }) && !new DOMException().hasOwnProperty('name');",
        );
    }

    #[test]
    fn test_dom_exception_getter_rejects_other_objects() {
        assert_script(
            "var g = Object.getOwnPropertyDescriptor(DOMException.prototype, 'code').get; \
             try { g.call({}); false; } catch (e) { e instanceof TypeError; }",
        );
    }

    #[test]
    fn test_dom_exception_ignores_reassigned_error() {
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            // `DOMException` is not touched before `Error` is replaced.
            eval(
                s,
                "var OriginalError = Error; Error = function () {}; true;",
            );
            let _ = crate::bindings::error::throw_dom_error(
                s,
                crate::bindings::error::DomError::NotFound,
            );
            let e = s.take_exception().unwrap();
            let global = s.global_object();
            s.set(global, "thrown", e).unwrap();
            let got = eval(
                s,
                "thrown instanceof DOMException && thrown.name === 'NotFoundError' \
                 && thrown instanceof OriginalError \
                 && new DOMException() instanceof OriginalError \
                 && !(new DOMException() instanceof Error) \
                 && Object.getPrototypeOf(DOMException.prototype) === OriginalError.prototype;",
            );
            assert_eq!(got, "true");
        });
    }

    #[test]
    fn test_dom_exception_prototype_uses_own_realm_error() {
        let mut cx = Context::new();
        let first = in_test_realm(&mut cx, |s| {
            let proto = crate::bindings::interface::interface_prototype(s, &DOM_EXCEPTION).unwrap();
            let parent = s.prototype_of(proto).unwrap().unwrap();
            s.global(parent)
        });
        in_test_realm(&mut cx, |s| {
            let first = s.local(&first);
            assert_eq!(
                eval(
                    s,
                    "Object.getPrototypeOf(DOMException.prototype) === Error.prototype;"
                ),
                "true"
            );
            let proto = crate::bindings::interface::interface_prototype(s, &DOM_EXCEPTION).unwrap();
            let parent = s.prototype_of(proto).unwrap().unwrap();
            assert!(!s.strict_equals(first.value(), parent.value()));
        });
    }

    #[test]
    fn test_dom_exception_requires_new() {
        assert_script("try { DOMException(); false; } catch (e) { e instanceof TypeError; }");
    }

    #[test]
    fn test_dom_exception_every_legacy_constant() {
        let expected = [
            ("INDEX_SIZE_ERR", 1),
            ("DOMSTRING_SIZE_ERR", 2),
            ("HIERARCHY_REQUEST_ERR", 3),
            ("WRONG_DOCUMENT_ERR", 4),
            ("INVALID_CHARACTER_ERR", 5),
            ("NO_DATA_ALLOWED_ERR", 6),
            ("NO_MODIFICATION_ALLOWED_ERR", 7),
            ("NOT_FOUND_ERR", 8),
            ("NOT_SUPPORTED_ERR", 9),
            ("INUSE_ATTRIBUTE_ERR", 10),
            ("INVALID_STATE_ERR", 11),
            ("SYNTAX_ERR", 12),
            ("INVALID_MODIFICATION_ERR", 13),
            ("NAMESPACE_ERR", 14),
            ("INVALID_ACCESS_ERR", 15),
            ("VALIDATION_ERR", 16),
            ("TYPE_MISMATCH_ERR", 17),
            ("SECURITY_ERR", 18),
            ("NETWORK_ERR", 19),
            ("ABORT_ERR", 20),
            ("URL_MISMATCH_ERR", 21),
            ("QUOTA_EXCEEDED_ERR", 22),
            ("TIMEOUT_ERR", 23),
            ("INVALID_NODE_TYPE_ERR", 24),
            ("DATA_CLONE_ERR", 25),
        ];
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            for (name, code) in expected {
                assert_eq!(eval(s, &format!("DOMException.{name};")), code.to_string());
            }
        });
    }

    #[test]
    fn test_dom_exception_code_for_every_named_error() {
        let expected = [
            ("IndexSizeError", 1),
            ("HierarchyRequestError", 3),
            ("WrongDocumentError", 4),
            ("InvalidCharacterError", 5),
            ("NoModificationAllowedError", 7),
            ("NotFoundError", 8),
            ("NotSupportedError", 9),
            ("InUseAttributeError", 10),
            ("InvalidStateError", 11),
            ("SyntaxError", 12),
            ("InvalidModificationError", 13),
            ("NamespaceError", 14),
            ("InvalidAccessError", 15),
            ("TypeMismatchError", 17),
            ("SecurityError", 18),
            ("NetworkError", 19),
            ("AbortError", 20),
            ("URLMismatchError", 21),
            ("QuotaExceededError", 22),
            ("TimeoutError", 23),
            ("InvalidNodeTypeError", 24),
            ("DataCloneError", 25),
            ("EncodingError", 0),
        ];
        let mut cx = Context::new();
        in_test_realm(&mut cx, |s| {
            for (name, code) in expected {
                let src = format!("new DOMException('', '{name}').code;");
                assert_eq!(eval(s, &src), code.to_string(), "{name}");
            }
        });
    }
}
