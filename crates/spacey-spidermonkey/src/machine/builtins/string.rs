// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! `String` and `String.prototype` (ES5 15.5).
//!
//! Strings are sequences of UTF-16 code units, and every method here works
//! on code units: indices, lengths, searches and case conversion keep lone
//! surrogates as they are. The methods take any `this` that is not
//! `undefined` or `null` and convert it with ToString (a primitive string
//! is used as it is, so calling a method on one makes no wrapper).
//!
//! The regular-expression methods belong to Task 12: `match` and `search`
//! throw an `InternalError` for now, and `replace` and `split` handle only
//! string patterns (a `RegExp` argument throws the same error). Look for
//! [`regexp_seam`].

use crate::machine::builtins::{
    define_constructor, define_method, new_string_from_units, to_integer, type_error,
};
use crate::machine::convert::is_str_whitespace;
use crate::machine::realm::Intrinsic;
use crate::machine::{
    CallArgs, Context, Gc, JsResult, JsString, NativeFn, Object, ObjectKind, Thrown, Value,
};

/// Defines `String`, `String.fromCharCode` and the methods of
/// `String.prototype`.
pub(crate) fn install(cx: &mut Context) {
    let string = define_constructor(
        cx,
        "String",
        1,
        string_constructor,
        &[],
        Intrinsic::StringPrototype,
        Intrinsic::String,
    );
    define_method(cx, string, "fromCharCode", 1, from_char_code);
    let proto = cx.realm.intrinsic(Intrinsic::StringPrototype);
    let methods: [(&str, u32, NativeFn); 20] = [
        ("toString", 0, to_string),
        ("valueOf", 0, value_of),
        ("charAt", 1, char_at),
        ("charCodeAt", 1, char_code_at),
        ("concat", 1, concat),
        ("indexOf", 1, index_of),
        ("lastIndexOf", 1, last_index_of),
        ("localeCompare", 1, locale_compare),
        ("match", 1, match_),
        ("replace", 2, replace),
        ("search", 1, search),
        ("slice", 2, slice),
        ("split", 2, split),
        ("substring", 2, substring),
        // ES5 Annex B.2.3.
        ("substr", 2, substr),
        ("toLowerCase", 0, to_lower_case),
        ("toLocaleLowerCase", 0, to_lower_case),
        ("toUpperCase", 0, to_upper_case),
        ("toLocaleUpperCase", 0, to_upper_case),
        ("trim", 0, trim),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
}

/// `String(value)` converts (ES5 15.5.1.1, `""` without an argument);
/// `new String(value)` makes a wrapper (15.5.2.1).
fn string_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let s = match args.args.first() {
        Some(&v) => cx.to_string(v)?,
        None => cx.intern(""),
    };
    if args.new_target.is_none() {
        return Ok(Value::string(s));
    }
    let proto = Some(cx.realm.intrinsic(Intrinsic::StringPrototype));
    let wrapper = cx.heap.alloc(Object::new(proto, ObjectKind::String(s)));
    Ok(Value::object(wrapper))
}

/// `String.fromCharCode(...codes)` (ES5 15.5.3.2): one code unit per
/// argument, by ToUint16.
fn from_char_code(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let mut units = Vec::with_capacity(args.args.len());
    for &v in args.args {
        units.push(cx.to_uint32(v)? as u16);
    }
    Ok(new_string_from_units(cx, &units))
}

/// The string `this` is or wraps; anything else is a `TypeError` (ES5
/// 15.5.4.2-3).
fn this_string_value(cx: &mut Context, this: Value, method: &str) -> JsResult<Value> {
    if this.is_string() {
        return Ok(this);
    }
    if let Some(o) = this.as_object()
        && let ObjectKind::String(s) = *o.kind()
    {
        return Ok(Value::string(s));
    }
    Err(type_error(
        cx,
        &format!("String.prototype.{method} requires that 'this' be a String"),
    ))
}

/// `String.prototype.toString()` (ES5 15.5.4.2).
fn to_string(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    this_string_value(cx, args.this, "toString")
}

/// `String.prototype.valueOf()` (ES5 15.5.4.3).
fn value_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    this_string_value(cx, args.this, "valueOf")
}

/// CheckObjectCoercible(`this`) then ToString(`this`), rooted in the
/// caller's root scope (a converted object gives a fresh string that only
/// the method holds while its arguments convert).
fn this_str(cx: &mut Context, args: &CallArgs, method: &str) -> JsResult<Gc<JsString>> {
    if args.this.is_nullish() {
        return Err(type_error(
            cx,
            &format!("String.prototype.{method} called on null or undefined"),
        ));
    }
    let s = cx.to_string(args.this)?;
    cx.root(Value::string(s));
    Ok(s)
}

/// ToString(`v`), rooted in the caller's root scope.
fn rooted_string(cx: &mut Context, v: Value) -> JsResult<Gc<JsString>> {
    let s = cx.to_string(v)?;
    cx.root(Value::string(s));
    Ok(s)
}

/// ToInteger(`v`) clamped to `0..=len`, or `default` when `v` is
/// `undefined`.
fn clamped_position(cx: &mut Context, v: Value, len: usize, default: usize) -> JsResult<usize> {
    if v.is_undefined() {
        return Ok(default);
    }
    let n = to_integer(cx, v)?;
    Ok(n.clamp(0.0, len as f64) as usize)
}

/// A relative position (`slice`): negative counts from the end, then
/// clamped to `0..=len`; `default` when `v` is `undefined`.
fn relative_position(cx: &mut Context, v: Value, len: usize, default: usize) -> JsResult<usize> {
    if v.is_undefined() {
        return Ok(default);
    }
    let n = to_integer(cx, v)?;
    let len = len as f64;
    Ok(if n < 0.0 {
        (len + n).max(0.0)
    } else {
        n.min(len)
    } as usize)
}

/// The first index at least `from` where `needle` occurs in `haystack`.
fn find(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    (from..=haystack.len() - needle.len()).find(|&i| &haystack[i..i + needle.len()] == needle)
}

/// The last index at most `from` where `needle` occurs in `haystack`.
fn rfind(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    let last = from.min(haystack.len() - needle.len());
    (0..=last)
        .rev()
        .find(|&i| &haystack[i..i + needle.len()] == needle)
}

/// `String.prototype.charAt(pos)` (ES5 15.5.4.4).
fn char_at(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "charAt")?;
        let pos = to_integer(cx, args.get(0))?;
        let unit = (pos >= 0.0)
            .then(|| s.code_units().get(pos as usize))
            .flatten();
        Ok(match unit {
            Some(&u) => Value::string(cx.intern_units(&[u])),
            None => Value::string(cx.intern("")),
        })
    })
}

/// `String.prototype.charCodeAt(pos)` (ES5 15.5.4.5).
fn char_code_at(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "charCodeAt")?;
        let pos = to_integer(cx, args.get(0))?;
        let unit = (pos >= 0.0)
            .then(|| s.code_units().get(pos as usize))
            .flatten();
        Ok(Value::number(unit.map_or(f64::NAN, |&u| f64::from(u))))
    })
}

/// `String.prototype.concat(...strings)` (ES5 15.5.4.6).
fn concat(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "concat")?;
        let mut units = s.code_units().to_vec();
        for &v in args.args {
            units.extend_from_slice(cx.to_string(v)?.code_units());
        }
        Ok(new_string_from_units(cx, &units))
    })
}

/// `String.prototype.indexOf(searchString, position)` (ES5 15.5.4.7).
fn index_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "indexOf")?;
        let search = rooted_string(cx, args.get(0))?;
        let start = clamped_position(cx, args.get(1), s.len(), 0)?;
        let found = find(s.code_units(), search.code_units(), start);
        Ok(Value::number(found.map_or(-1.0, |i| i as f64)))
    })
}

/// `String.prototype.lastIndexOf(searchString, position)` (ES5 15.5.4.8):
/// a NaN position searches from the end.
fn last_index_of(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "lastIndexOf")?;
        let search = rooted_string(cx, args.get(0))?;
        let pos = cx.to_number(args.get(1))?;
        let start = if pos.is_nan() {
            s.len()
        } else {
            pos.trunc().clamp(0.0, s.len() as f64) as usize
        };
        let found = rfind(s.code_units(), search.code_units(), start);
        Ok(Value::number(found.map_or(-1.0, |i| i as f64)))
    })
}

/// `String.prototype.localeCompare(that)` (ES5 15.5.4.9): the host has no
/// locale collation, so strings compare by code units, giving -1, 0 or 1.
fn locale_compare(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "localeCompare")?;
        let that = rooted_string(cx, args.get(0))?;
        let order = s.code_units().cmp(that.code_units()) as i8;
        Ok(Value::number(f64::from(order)))
    })
}

/// The seam for Task 12: what the regular-expression methods do until
/// `RegExp` exists.
fn regexp_seam(cx: &mut Context, method: &str) -> Thrown {
    cx.throw_named_error(
        "InternalError",
        &format!("String.prototype.{method} with a RegExp is not implemented yet (Task 12)"),
    )
}

/// Whether `v` is a `RegExp` object, which Task 12 handles.
fn is_regexp(v: Value) -> bool {
    v.as_object()
        .is_some_and(|o| matches!(*o.kind(), ObjectKind::RegExp(_)))
}

/// `String.prototype.match(regexp)` (ES5 15.5.4.10): Task 12.
fn match_(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
    Err(regexp_seam(cx, "match"))
}

/// `String.prototype.search(regexp)` (ES5 15.5.4.12): Task 12.
fn search(cx: &mut Context, _args: &CallArgs) -> JsResult<Value> {
    Err(regexp_seam(cx, "search"))
}

/// `String.prototype.replace(searchValue, replaceValue)` (ES5 15.5.4.11)
/// for a string `searchValue`: the first occurrence is replaced by the
/// result of calling `replaceValue(match, position, string)` if it is a
/// function, otherwise by `replaceValue` with `$$`, `$&`, `` $` `` and `$'`
/// substituted (a string pattern has no captures, so `$n` stays as it is).
fn replace(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "replace")?;
        if is_regexp(args.get(0)) {
            return Err(regexp_seam(cx, "replace"));
        }
        let search = rooted_string(cx, args.get(0))?;
        let replace_value = args.get(1);
        let template = if cx.is_callable(replace_value) {
            None
        } else {
            Some(rooted_string(cx, replace_value)?)
        };
        let units = s.code_units();
        let Some(position) = find(units, search.code_units(), 0) else {
            return Ok(Value::string(s));
        };
        let end = position + search.len();
        let mut result = units[..position].to_vec();
        match template {
            None => {
                let matched = new_string_from_units(cx, &units[position..end]);
                let call_args = [matched, Value::number(position as f64), Value::string(s)];
                let replacement = cx.call(replace_value, Value::UNDEFINED, &call_args)?;
                result.extend_from_slice(cx.to_string(replacement)?.code_units());
            }
            Some(template) => {
                expand_replacement(&mut result, template.code_units(), units, position, end);
            }
        }
        result.extend_from_slice(&units[end..]);
        Ok(new_string_from_units(cx, &result))
    })
}

/// Appends `template` to `out`, substituting `$$`, `$&` (the match
/// `subject[start..end]`), `` $` `` (before it) and `$'` (after it).
fn expand_replacement(
    out: &mut Vec<u16>,
    template: &[u16],
    subject: &[u16],
    start: usize,
    end: usize,
) {
    const DOLLAR: u16 = b'$' as u16;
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
                out.extend_from_slice(piece);
                i += 2;
                continue;
            }
        }
        out.push(unit);
        i += 1;
    }
}

/// `String.prototype.slice(start, end)` (ES5 15.5.4.13).
fn slice(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "slice")?;
        let len = s.len();
        let from = relative_position(cx, args.get(0), len, 0)?;
        let to = relative_position(cx, args.get(1), len, len)?;
        let units = if from < to {
            &s.code_units()[from..to]
        } else {
            &[]
        };
        Ok(new_string_from_units(cx, units))
    })
}

/// `String.prototype.substring(start, end)` (ES5 15.5.4.15).
fn substring(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "substring")?;
        let len = s.len();
        let start = clamped_position(cx, args.get(0), len, 0)?;
        let end = clamped_position(cx, args.get(1), len, len)?;
        let (from, to) = (start.min(end), start.max(end));
        Ok(new_string_from_units(cx, &s.code_units()[from..to]))
    })
}

/// `String.prototype.substr(start, length)` (ES5 Annex B.2.3).
fn substr(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "substr")?;
        let len = s.len();
        let start = relative_position(cx, args.get(0), len, 0)?;
        let count = if args.get(1).is_undefined() {
            f64::INFINITY
        } else {
            to_integer(cx, args.get(1))?
        };
        let count = count.clamp(0.0, (len - start) as f64) as usize;
        Ok(new_string_from_units(
            cx,
            &s.code_units()[start..start + count],
        ))
    })
}

/// `String.prototype.split(separator, limit)` (ES5 15.5.4.14) for a string
/// separator (or none).
fn split(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "split")?;
        let limit = args.get(1);
        let lim = if limit.is_undefined() {
            u32::MAX
        } else {
            cx.to_uint32(limit)?
        } as usize;
        let separator = args.get(0);
        if is_regexp(separator) {
            return Err(regexp_seam(cx, "split"));
        }
        let r = rooted_string(cx, separator)?;
        if lim == 0 {
            return Ok(Value::object(cx.new_array(&[])));
        }
        if separator.is_undefined() {
            return Ok(Value::object(cx.new_array(&[Value::string(s)])));
        }
        let (units, sep) = (s.code_units(), r.code_units());
        if units.is_empty() {
            let parts = if sep.is_empty() {
                vec![]
            } else {
                vec![Value::string(s)]
            };
            return Ok(Value::object(cx.new_array(&parts)));
        }
        // Allocation never collects, so the parts need no rooting.
        let mut parts = Vec::new();
        let (mut p, mut q) = (0, 0);
        while q != units.len() {
            let matches = q + sep.len() <= units.len() && &units[q..q + sep.len()] == sep;
            let e = q + sep.len();
            if !matches || e == p {
                q += 1;
                continue;
            }
            parts.push(new_string_from_units(cx, &units[p..q]));
            if parts.len() == lim {
                return Ok(Value::object(cx.new_array(&parts)));
            }
            p = e;
            q = p;
        }
        parts.push(new_string_from_units(cx, &units[p..]));
        Ok(Value::object(cx.new_array(&parts)))
    })
}

/// Applies `convert` to every well-formed stretch of `units`, keeping lone
/// surrogates as they are.
fn convert_case(units: &[u16], convert: fn(&str) -> String) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut run = String::new();
    for decoded in char::decode_utf16(units.iter().copied()) {
        match decoded {
            Ok(c) => run.push(c),
            Err(lone) => {
                out.extend(convert(&run).encode_utf16());
                run.clear();
                out.push(lone.unpaired_surrogate());
            }
        }
    }
    out.extend(convert(&run).encode_utf16());
    out
}

/// `String.prototype.toLowerCase()` and `toLocaleLowerCase()` (ES5
/// 15.5.4.16-17): the Unicode default mappings, including SpecialCasing
/// (a final sigma becomes `ς`).
fn to_lower_case(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "toLowerCase")?;
        let units = convert_case(s.code_units(), str::to_lowercase);
        Ok(new_string_from_units(cx, &units))
    })
}

/// `String.prototype.toUpperCase()` and `toLocaleUpperCase()` (ES5
/// 15.5.4.18-19): the Unicode default mappings, including SpecialCasing
/// (`ß` becomes `SS`).
fn to_upper_case(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "toUpperCase")?;
        let units = convert_case(s.code_units(), str::to_uppercase);
        Ok(new_string_from_units(cx, &units))
    })
}

/// `String.prototype.trim()` (ES5 15.5.4.20): removes WhiteSpace and
/// LineTerminator code units from both ends.
fn trim(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "trim")?;
        let is_space = |u: &u16| char::from_u32(u32::from(*u)).is_some_and(is_str_whitespace);
        let units = s.code_units();
        let start = units
            .iter()
            .position(|u| !is_space(u))
            .unwrap_or(units.len());
        let end = units
            .iter()
            .rposition(|u| !is_space(u))
            .map_or(start, |i| i + 1);
        Ok(new_string_from_units(cx, &units[start..end]))
    })
}

#[cfg(test)]
mod tests {
    use crate::machine::interp::tests::{eval, ok, ok_gc};

    fn error_name(src: &str) -> String {
        let e = eval(src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    #[test]
    fn test_string_constructor() {
        assert_eq!(ok("String(42);"), "42");
        assert_eq!(ok("String();"), "");
        assert_eq!(ok("String(null) + String(undefined);"), "nullundefined");
        assert_eq!(ok("String(new RangeError(\"r\"));"), "RangeError: r");
        assert_eq!(ok("String([1, [2, 3]]);"), "1,2,3");
        assert_eq!(ok("typeof String(1);"), "string");
        assert_eq!(ok("typeof new String(\"a\");"), "object");
        assert_eq!(ok("new String(\"ab\").length;"), "2");
        assert_eq!(ok("new String().length;"), "0");
        assert_eq!(ok("new String(\"x\") + \"y\";"), "xy");
        assert_eq!(
            ok("Object.getPrototypeOf(new String(\"\")) === String.prototype;"),
            "true"
        );
        assert_eq!(ok("String.length;"), "1");
        assert_eq!(ok("\"abc\".constructor === String;"), "true");
        assert_eq!(ok("String.prototype.length;"), "0");
        assert_eq!(
            ok("Object.prototype.toString.call(String.prototype);"),
            "[object String]"
        );
    }

    #[test]
    fn test_string_wrapper_has_exotic_index_properties() {
        assert_eq!(
            ok("Object.getOwnPropertyNames(new String(\"ab\")).join();"),
            "0,1,length"
        );
        assert_eq!(ok("Object.keys(new String(\"ab\")).join();"), "0,1");
        assert_eq!(ok("new String(\"ab\")[1];"), "b");
        assert_eq!(ok("new String(\"ab\").hasOwnProperty(\"1\");"), "true");
        assert_eq!(ok("new String(\"ab\").hasOwnProperty(\"2\");"), "false");
        assert_eq!(ok("\"ab\".hasOwnProperty(\"0\");"), "true");
        assert_eq!(ok("\"ab\".hasOwnProperty(\"length\");"), "true");
        assert_eq!(ok("\"ab\".propertyIsEnumerable(\"0\");"), "true");
        assert_eq!(ok("1 in new String(\"ab\");"), "true");
        assert_eq!(
            ok(
                "var d = Object.getOwnPropertyDescriptor(new String(\"ab\"), \"0\");
                d.value + d.writable + d.enumerable + d.configurable;"
            ),
            "afalsetruefalse"
        );
        assert_eq!(
            ok(
                "var d = Object.getOwnPropertyDescriptor(new String(\"ab\"), \"length\");
                d.value + \",\" + d.writable + d.enumerable + d.configurable;"
            ),
            "2,falsefalsefalse"
        );
        assert_eq!(ok("var s = new String(\"ab\"); delete s[0];"), "false");
        assert_eq!(ok("var s = new String(\"ab\"); delete s.length;"), "false");
        assert_eq!(ok("var s = new String(\"ab\"); s[0] = \"x\"; s[0];"), "a");
        assert_eq!(
            ok("var s = new String(\"ab\"); s.length = 5; s.length;"),
            "2"
        );
        assert_eq!(
            error_name(
                "(function () { \"use strict\"; var s = new String(\"ab\"); s[1] = 0; })();"
            ),
            "TypeError"
        );
        // Indices past the end are ordinary properties.
        assert_eq!(
            ok("var s = new String(\"ab\"); s[5] = 1; s[5] + \",\" + s.length;"),
            "1,2"
        );
        assert_eq!(
            ok("var s = new String(\"ab\"); s.x = 1; s[3] = 2;
                Object.getOwnPropertyNames(s).join();"),
            "0,1,3,length,x"
        );
        // Redefining with the same attributes is allowed; anything else not.
        assert_eq!(
            ok(
                "var s = new String(\"ab\"); Object.defineProperty(s, \"0\", {value: \"a\"}); s[0];"
            ),
            "a"
        );
        assert_eq!(
            error_name("Object.defineProperty(new String(\"ab\"), \"0\", {value: \"x\"});"),
            "TypeError"
        );
        assert_eq!(
            error_name("Object.defineProperty(new String(\"ab\"), \"1\", {enumerable: false});"),
            "TypeError"
        );
        assert_eq!(
            error_name("Object.defineProperty(new String(\"ab\"), \"length\", {value: 3});"),
            "TypeError"
        );
        assert_eq!(
            ok("Object.isFrozen(Object.freeze(new String(\"ab\")));"),
            "true"
        );
    }

    #[test]
    fn test_string_for_in_visits_indices() {
        assert_eq!(
            ok("var k = []; for (var i in new String(\"ab\")) k.push(i); k.join();"),
            "0,1"
        );
        assert_eq!(
            ok("var k = []; for (var i in \"ab\") k.push(i); k.join();"),
            "0,1"
        );
    }

    #[test]
    fn test_string_from_char_code() {
        assert_eq!(ok("String.fromCharCode(72, 101, 108, 108, 111);"), "Hello");
        assert_eq!(ok("String.fromCharCode();"), "");
        assert_eq!(ok("String.fromCharCode(65.9, 0x10042);"), "AB");
        assert_eq!(ok("String.fromCharCode(0xD800).length;"), "1");
        assert_eq!(ok("String.fromCharCode(0xD800).charCodeAt(0);"), "55296");
        assert_eq!(ok("String.fromCharCode.length;"), "1");
    }

    #[test]
    fn test_string_to_string_and_value_of() {
        assert_eq!(ok("\"abc\".toString();"), "abc");
        assert_eq!(ok("new String(\"x\").valueOf();"), "x");
        assert_eq!(ok("typeof new String(\"x\").valueOf();"), "string");
        assert_eq!(ok("String.prototype.toString();"), "");
        assert_eq!(
            error_name("String.prototype.toString.call(1);"),
            "TypeError"
        );
        assert_eq!(
            error_name("String.prototype.valueOf.call({});"),
            "TypeError"
        );
    }

    #[test]
    fn test_string_char_at_and_char_code_at() {
        assert_eq!(ok("\"hello\".charAt(1);"), "e");
        assert_eq!(ok("\"hello\".charAt(10);"), "");
        assert_eq!(ok("\"hello\".charAt(-1);"), "");
        assert_eq!(ok("\"hello\".charAt();"), "h");
        assert_eq!(ok("\"A\".charCodeAt(0);"), "65");
        assert_eq!(ok("\"abc\".charCodeAt(1);"), "98");
        assert_eq!(ok("\"abc\".charCodeAt(5);"), "NaN");
        assert_eq!(ok("\"a\u{1F600}\".length;"), "3");
        assert_eq!(ok("\"a\u{1F600}\".charCodeAt(1);"), "55357");
        assert_eq!(ok("\"a\u{1F600}\".charCodeAt(2);"), "56832");
        assert_eq!(ok("String.prototype.charAt.call(123, 1);"), "2");
        assert_eq!(
            error_name("String.prototype.charAt.call(null, 0);"),
            "TypeError"
        );
        assert_eq!(
            error_name("String.prototype.trim.call(undefined);"),
            "TypeError"
        );
    }

    #[test]
    fn test_string_methods_on_primitives_get_primitive_this() {
        assert_eq!(
            ok(
                "String.prototype.me = function () { \"use strict\"; return typeof this; };
                \"x\".me();"
            ),
            "string"
        );
        assert_eq!(
            ok("String.prototype.me = function () { return typeof this; }; \"x\".me();"),
            "object"
        );
        assert_eq!(
            ok("Object.defineProperty(Number.prototype, \"me\",
                    {get: function () { \"use strict\"; return typeof this; }});
                (5).me;"),
            "number"
        );
    }

    #[test]
    fn test_string_concat_index_of_last_index_of() {
        assert_eq!(ok("\"hello\".concat(\" \", \"world\");"), "hello world");
        assert_eq!(ok("\"a\".concat(1, null);"), "a1null");
        assert_eq!(ok("\"hello world\".indexOf(\"world\");"), "6");
        assert_eq!(ok("\"hello\".indexOf(\"world\");"), "-1");
        assert_eq!(ok("\"aaa\".indexOf(\"a\", 1);"), "1");
        assert_eq!(ok("\"abc\".indexOf(\"\", 10);"), "3");
        assert_eq!(ok("\"abc\".indexOf(\"c\", -5);"), "2");
        assert_eq!(ok("\"undefined\".indexOf();"), "0");
        assert_eq!(ok("\"hello hello\".lastIndexOf(\"hello\");"), "6");
        assert_eq!(ok("\"hello hello\".lastIndexOf(\"hello\", 5);"), "0");
        assert_eq!(ok("\"abc\".lastIndexOf(\"\", 1);"), "1");
        assert_eq!(ok("\"abc\".lastIndexOf(\"c\", NaN);"), "2");
        assert_eq!(ok("\"abc\".lastIndexOf(\"x\");"), "-1");
        assert_eq!(ok("\"abc\".lastIndexOf(\"a\", -5);"), "0");
    }

    #[test]
    fn test_string_slice_substring_substr() {
        assert_eq!(ok("\"hello\".slice(1, 4);"), "ell");
        assert_eq!(ok("\"hello\".slice(-3);"), "llo");
        assert_eq!(ok("\"hello\".slice(3, 1);"), "");
        assert_eq!(ok("\"hello\".slice();"), "hello");
        assert_eq!(ok("\"hello\".slice(0, -1);"), "hell");
        assert_eq!(ok("\"hello\".substring(1, 4);"), "ell");
        assert_eq!(ok("\"hello\".substring(4, 1);"), "ell");
        assert_eq!(ok("\"hello\".substring(-1, 2);"), "he");
        assert_eq!(ok("\"hello\".substring(NaN);"), "hello");
        assert_eq!(ok("\"hello\".substring(2, 100);"), "llo");
        assert_eq!(ok("\"hello\".substr(1, 3);"), "ell");
        assert_eq!(ok("\"hello\".substr(-3, 2);"), "ll");
        assert_eq!(ok("\"hello\".substr(1);"), "ello");
        assert_eq!(ok("\"hello\".substr(1, -1);"), "");
        // Code units: half of a surrogate pair survives.
        assert_eq!(ok("\"a\u{1F600}\".slice(1, 2).charCodeAt(0);"), "55357");
    }

    #[test]
    fn test_string_case_conversion() {
        assert_eq!(ok("\"HELLO\".toLowerCase();"), "hello");
        assert_eq!(ok("\"hello\".toUpperCase();"), "HELLO");
        assert_eq!(ok("\"stra\u{df}e\".toUpperCase();"), "STRASSE");
        assert_eq!(ok("\"\u{391}\u{3a3}\".toLowerCase();"), "\u{3b1}\u{3c2}");
        assert_eq!(ok("\"Abc\".toLocaleLowerCase();"), "abc");
        assert_eq!(ok("\"Abc\".toLocaleUpperCase();"), "ABC");
        assert_eq!(
            ok(
                "var s = \"a\\ud800b\".toUpperCase(); s.length + \",\" + s.charCodeAt(1) + s.charAt(2);"
            ),
            "3,55296B"
        );
    }

    #[test]
    fn test_string_trim() {
        assert_eq!(ok("\"  hello  \".trim();"), "hello");
        assert_eq!(
            ok("\"\\u00a0\\ufeff\\n\\t x y \\u2028\\u3000\\r\\v\\f\".trim();"),
            "x y"
        );
        assert_eq!(ok("\"\".trim();"), "");
        assert_eq!(ok("\"   \".trim().length;"), "0");
    }

    #[test]
    fn test_string_split_with_string_separator() {
        assert_eq!(ok("\"a,b,c\".split(\",\").join(\"|\");"), "a|b|c");
        assert_eq!(ok("\"a,b,c\".split(\",\").length;"), "3");
        assert_eq!(ok("var r = \"a,b,c\".split(); r.length + r[0];"), "1a,b,c");
        assert_eq!(ok("\"abc\".split(\"\").join(\"|\");"), "a|b|c");
        assert_eq!(ok("\"a,b,c\".split(\",\", 2).join(\"|\");"), "a|b");
        assert_eq!(ok("\"a,b,c\".split(\",\", -1).length;"), "3");
        assert_eq!(
            ok("var r = \"\".split(\",\"); r.length + \":\" + r[0];"),
            "1:"
        );
        assert_eq!(ok("\"\".split(\"\").length;"), "0");
        assert_eq!(ok("\"ab\".split(\"\", 0).length;"), "0");
        assert_eq!(ok("\"ab\".split(undefined, 0).length;"), "0");
        assert_eq!(ok("\"a,,b,\".split(\",\").length;"), "4");
        assert_eq!(ok("\"a--b--c\".split(\"--\").join();"), "a,b,c");
        assert_eq!(ok("\"\u{1F600}\".split(\"\").length;"), "2");
        assert_eq!(ok("Array.isArray(\"a\".split(\",\"));"), "true");
    }

    #[test]
    fn test_string_replace_with_string_pattern() {
        assert_eq!(ok("\"aXbX\".replace(\"X\", \"-\");"), "a-bX");
        assert_eq!(
            ok("\"abc\".replace(\"b\", \"[$&|$`|$'|$$]\");"),
            "a[b|a|c|$]c"
        );
        assert_eq!(ok("\"abc\".replace(\"b\", \"$1$\");"), "a$1$c");
        assert_eq!(
            ok("\"abc\".replace(\"b\", function (m, p, s) { return m + p + s; });"),
            "ab1abcc"
        );
        assert_eq!(ok("\"abc\".replace(\"x\", \"y\");"), "abc");
        assert_eq!(ok("\"abc\".replace(\"\", \"-\");"), "-abc");
        assert_eq!(ok("\"a1\".replace(1, 2);"), "a2");
        assert_eq!(ok("\"abc\".replace(\"b\", function () {});"), "aundefinedc");
    }

    #[test]
    fn test_string_locale_compare() {
        assert_eq!(ok("\"a\".localeCompare(\"b\");"), "-1");
        assert_eq!(ok("\"a\".localeCompare(\"a\");"), "0");
        assert_eq!(ok("\"b\".localeCompare(\"a\");"), "1");
        assert_eq!(ok("\"a\".localeCompare(\"ab\");"), "-1");
    }

    #[test]
    fn test_string_regexp_methods_are_a_seam_for_task_12() {
        assert_eq!(error_name("\"abc\".match(\"b\");"), "InternalError");
        assert_eq!(error_name("\"abc\".search(\"b\");"), "InternalError");
        assert_eq!(ok("typeof String.prototype.match;"), "function");
    }

    #[test]
    fn test_string_methods_keep_converted_this_alive() {
        // `this` converts to a fresh string that only the native holds while
        // the replacer collects.
        let src = "var o = {toString: function () { return [\"a\", \"bc\"].join(\"\"); }};
                   String.prototype.replace.call(o, \"b\", function () {
                       gc();
                       for (var i = 0, j = []; i < 1000; i++) j.push(\"zzz\" + i);
                       return \"X\";
                   });";
        assert_eq!(ok_gc(src), "aXc");
        // Here only the native holds the converted `this` while the
        // argument converts.
        let src = "var o = {toString: function () { return [\"a\", \"bc\"].join(\"\"); }};
                   var arg = {toString: function () {
                       gc();
                       for (var i = 0, j = []; i < 1000; i++) j.push([\"zz\", i].join(\"\"));
                       return \"c\";
                   }};
                   String.prototype.indexOf.call(o, arg) + String.prototype.concat.call(o, arg);";
        assert_eq!(ok_gc(src), "2abcc");
    }
}
