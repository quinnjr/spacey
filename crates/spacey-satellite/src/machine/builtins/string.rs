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
//! `match` and `search`, and `replace` and `split` with a `RegExp`, hand
//! over to `builtins::regexp`.

use crate::machine::builtins::regexp::{self, get_substitution};
use crate::machine::builtins::{
    define_constructor, define_method, new_string_from_units, range_error, to_integer, type_error,
};
use crate::machine::convert::is_str_whitespace;
use crate::machine::realm::Intrinsic;
use crate::machine::{
    CallArgs, Context, Gc, JsResult, JsString, NativeFn, Object, ObjectKind, Value, WellKnown,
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
    crate::machine::builtins::string_es2015::install(cx, string, proto);
}

/// `String(value)` converts (ES5 15.5.1.1, `""` without an argument);
/// `new String(value)` makes a wrapper (15.5.2.1).
fn string_constructor(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let s = match args.args.first() {
        // `String(symbol)` describes it (ES2015 21.1.1.1 step 2a); `new
        // String(symbol)` throws like any other ToString.
        Some(&v) if args.new_target.is_none() && v.is_symbol() => {
            let symbol = v.as_symbol().expect("a symbol");
            let text = crate::machine::builtins::symbol::descriptive_string(symbol);
            return Ok(cx.new_string(&text));
        }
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
    cx.check_string_length(args.args.len())?;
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
pub(super) fn this_str(cx: &mut Context, args: &CallArgs, method: &str) -> JsResult<Gc<JsString>> {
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
pub(super) fn rooted_string(cx: &mut Context, v: Value) -> JsResult<Gc<JsString>> {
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
pub(super) fn find(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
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
            let next = cx.to_string(v)?;
            cx.check_string_length(units.len() + next.len())?;
            units.extend_from_slice(next.code_units());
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

/// RequireObjectCoercible(`this`) for String method `method`.
fn require_coercible_this(cx: &mut Context, args: &CallArgs, method: &str) -> JsResult<()> {
    if args.this.is_nullish() {
        return Err(type_error(
            cx,
            &format!("String.prototype.{method} called on null or undefined"),
        ));
    }
    Ok(())
}

/// `String.prototype.match(regexp)` (ES2015 21.1.3.11): `regexp`'s
/// `Symbol.match` method if it has one, otherwise that of a new `RegExp`
/// made from it.
fn match_(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        require_coercible_this(cx, args, "match")?;
        let regexp = args.get(0);
        if let Some(v) = regexp::delegate(cx, regexp, WellKnown::Match, args.this, None)? {
            return Ok(v);
        }
        let s = this_str(cx, args, "match")?;
        regexp::create_and_invoke(cx, s, regexp, WellKnown::Match)
    })
}

/// `String.prototype.search(regexp)` (ES2015 21.1.3.15), as `match` with
/// `Symbol.search`.
fn search(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        require_coercible_this(cx, args, "search")?;
        let regexp = args.get(0);
        if let Some(v) = regexp::delegate(cx, regexp, WellKnown::Search, args.this, None)? {
            return Ok(v);
        }
        let s = this_str(cx, args, "search")?;
        regexp::create_and_invoke(cx, s, regexp, WellKnown::Search)
    })
}

/// `String.prototype.replace(searchValue, replaceValue)` (ES2015
/// 21.1.3.14): `searchValue`'s `Symbol.replace` method if it has one;
/// otherwise the first occurrence of its string is replaced by the result
/// of calling `replaceValue(match, position, string)` if it is a
/// function, otherwise by GetSubstitution of `replaceValue` (a string
/// pattern has no captures, so `$n` stays as it is).
fn replace(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        require_coercible_this(cx, args, "replace")?;
        let search_value = args.get(0);
        if let Some(v) = regexp::delegate(
            cx,
            search_value,
            WellKnown::Replace,
            args.this,
            Some(args.get(1)),
        )? {
            return Ok(v);
        }
        let s = this_str(cx, args, "replace")?;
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
                let replacement = cx.to_string(replacement)?;
                cx.check_string_length(result.len() + replacement.len())?;
                result.extend_from_slice(replacement.code_units());
            }
            Some(template) => {
                let limit = cx.max_string_length;
                let matched = &units[position..end];
                if get_substitution(
                    &mut result,
                    matched,
                    units,
                    position,
                    &[],
                    template.code_units(),
                    limit,
                )
                .is_err()
                {
                    return Err(range_error(cx, "Invalid string length"));
                }
            }
        }
        cx.check_string_length(result.len() + (units.len() - end))?;
        result.extend_from_slice(&units[end..]);
        Ok(new_string_from_units(cx, &result))
    })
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

/// `String.prototype.split(separator, limit)` (ES2015 21.1.3.17):
/// `separator`'s `Symbol.split` method if it has one, otherwise a split
/// on its string.
fn split(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        require_coercible_this(cx, args, "split")?;
        if let Some(v) = regexp::delegate(
            cx,
            args.get(0),
            WellKnown::Split,
            args.this,
            Some(args.get(1)),
        )? {
            return Ok(v);
        }
        let s = this_str(cx, args, "split")?;
        let limit = args.get(1);
        let lim = if limit.is_undefined() {
            u32::MAX
        } else {
            cx.to_uint32(limit)?
        } as usize;
        let separator = args.get(0);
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

/// How many characters `convert_case` gathers before it looks for a place
/// to convert what it has; bounds its scratch memory.
const CASE_CHUNK: usize = 4096;

/// Whether `convert_case` may convert the text before `next` separately
/// from the text from `next` on, given that `prev` ends the former. The
/// only context-dependent mapping is a final sigma (SpecialCasing), whose
/// context is the nearest cased characters around it skipping
/// case-ignorable ones. Splitting after a character that is neither (an
/// ASCII digit, space or punctuation that is not case-ignorable) or
/// between two cased characters other than `Σ` leaves every sigma's
/// context inside its own piece, so the result is the same.
fn case_split_point(prev: char, next: char) -> bool {
    let stopper = prev.is_ascii_digit()
        || prev.is_ascii_whitespace()
        || (prev.is_ascii_punctuation() && !matches!(prev, '\'' | '.' | ':' | '^' | '`'));
    let cased = |c: char| c != '\u{03A3}' && (c.is_lowercase() || c.is_uppercase());
    stopper || (cased(prev) && cased(next))
}

/// Applies `convert` to every well-formed stretch of `units`, keeping lone
/// surrogates as they are, a chunk at a time (see [`case_split_point`]),
/// and gives up with `Err(())` as soon as the result would be longer than
/// `limit` code units. A case mapping can triple a string's length, so
/// the check runs as the result grows rather than after.
fn convert_case(units: &[u16], convert: fn(&str) -> String, limit: usize) -> Result<Vec<u16>, ()> {
    fn flush(
        out: &mut Vec<u16>,
        run: &mut String,
        convert: fn(&str) -> String,
        limit: usize,
    ) -> Result<(), ()> {
        out.extend(convert(run).encode_utf16());
        run.clear();
        if out.len() > limit { Err(()) } else { Ok(()) }
    }
    let mut out = Vec::with_capacity(units.len().min(limit));
    let mut run = String::new();
    let mut gathered = 0;
    let mut prev = None;
    for decoded in char::decode_utf16(units.iter().copied()) {
        match decoded {
            Ok(c) => {
                if gathered >= CASE_CHUNK && prev.is_some_and(|p| case_split_point(p, c)) {
                    flush(&mut out, &mut run, convert, limit)?;
                    gathered = 0;
                }
                run.push(c);
                gathered += 1;
                prev = Some(c);
            }
            Err(lone) => {
                flush(&mut out, &mut run, convert, limit)?;
                out.push(lone.unpaired_surrogate());
                gathered = 0;
                prev = None;
            }
        }
    }
    flush(&mut out, &mut run, convert, limit)?;
    Ok(out)
}

/// `s` converted by `convert` as a new string, or `RangeError: Invalid
/// string length` if the result would be too long.
fn case_converted(
    cx: &mut Context,
    s: Gc<JsString>,
    convert: fn(&str) -> String,
) -> JsResult<Value> {
    let limit = cx.max_string_length;
    let Ok(units) = convert_case(s.code_units(), convert, limit) else {
        return Err(range_error(cx, "Invalid string length"));
    };
    Ok(Value::string(cx.heap.alloc(JsString::from_vec(units))))
}

/// `String.prototype.toLowerCase()` and `toLocaleLowerCase()` (ES5
/// 15.5.4.16-17): the Unicode default mappings, including SpecialCasing
/// (a final sigma becomes `ς`).
fn to_lower_case(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "toLowerCase")?;
        case_converted(cx, s, str::to_lowercase)
    })
}

/// `String.prototype.toUpperCase()` and `toLocaleUpperCase()` (ES5
/// 15.5.4.18-19): the Unicode default mappings, including SpecialCasing
/// (`ß` becomes `SS`).
fn to_upper_case(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    cx.root_scope(|cx| {
        let s = this_str(cx, args, "toUpperCase")?;
        case_converted(cx, s, str::to_uppercase)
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
    use super::{CASE_CHUNK, convert_case};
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

    /// Runs `src` in a context whose strings may have at most 1000 code
    /// units, returning its result or the thrown error as text.
    fn limited(src: &str) -> Result<String, String> {
        let mut cx = crate::machine::Context::new();
        cx.max_string_length = 1000;
        crate::machine::interp::tests::eval_in(&mut cx, src)
    }

    /// Whether `src` throws `RangeError: Invalid string length` under
    /// [`limited`], while `ok_src` (the same at a smaller size) does not.
    fn throws_length_error(src: &str, ok_src: &str) {
        assert_eq!(
            limited(src),
            Err("RangeError: Invalid string length".to_string()),
            "{src}"
        );
        assert!(limited(ok_src).is_ok(), "{ok_src}: {:?}", limited(ok_src));
    }

    #[test]
    fn test_doubling_string_throws_catchable_range_error_at_max_length() {
        let mut cx = crate::machine::Context::new();
        let src = "var s = 'x'; var caught; \
                   try { while (true) s += s; } catch (e) { caught = e instanceof RangeError; } \
                   s = ''; caught;";
        let start = std::time::Instant::now();
        assert_eq!(
            crate::machine::interp::tests::eval_in(&mut cx, src),
            Ok("true".into())
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(30));
        cx.collect_garbage();
        assert_eq!(
            crate::machine::interp::tests::eval_in(&mut cx, "1 + 1;"),
            Ok("2".into())
        );
        assert!(cx.heap_bytes() < 16 << 20, "the huge strings were freed");
    }

    #[test]
    fn test_string_length_limit_on_addition() {
        throws_length_error(
            "var s = 'x'; for (var i = 0; i < 10; i++) s += s;",
            "var s = 'x'; for (var i = 0; i < 9; i++) s += s;",
        );
        assert_eq!(
            limited("var s = 'x'; try { while (true) s += s; } catch (e) {} s.length;"),
            Ok("512".into())
        );
    }

    #[test]
    fn test_string_length_limit_on_concat() {
        throws_length_error(
            "var s = new Array(401).join('x'); s.concat(s, s);",
            "var s = new Array(301).join('x'); s.concat(s, s);",
        );
    }

    #[test]
    fn test_string_length_limit_on_string_replace() {
        let s = "var s = new Array(41).join('x');";
        throws_length_error(
            &format!("{s} s.replace(s, new Array(31).join('$&'));"),
            &format!("{s} s.replace(s, new Array(21).join('$&'));"),
        );
        throws_length_error(
            &format!("{s} s.replace('x', function () {{ return new Array(1001).join('y'); }});"),
            &format!("{s} s.replace('x', function () {{ return new Array(901).join('y'); }});"),
        );
    }

    #[test]
    fn test_string_length_limit_on_regexp_replace() {
        let s = "var s = new Array(41).join('x');";
        throws_length_error(
            &format!("{s} s.replace(/x/g, 'abcdefghijklmnopqrstuvwxyz');"),
            &format!("{s} s.replace(/x/g, 'abcdefghijklmnopqrstuvw');"),
        );
        throws_length_error(
            &format!(
                "{s} s.replace(/x/g, function () {{ return 'abcdefghijklmnopqrstuvwxyz'; }});"
            ),
            &format!("{s} s.replace(/x/g, function () {{ return 'abcdefghijklmnopqrstuvw'; }});"),
        );
    }

    #[test]
    fn test_string_length_limit_on_join_and_array_to_string() {
        throws_length_error("new Array(1002).join();", "new Array(1001).join();");
        throws_length_error(
            "var a = []; for (var i = 0; i < 300; i++) a.push('abcd'); String(a);",
            "var a = []; for (var i = 0; i < 200; i++) a.push('abcd'); String(a);",
        );
    }

    #[test]
    fn test_string_length_limit_on_from_char_code() {
        throws_length_error(
            "var a = []; for (var i = 0; i < 1001; i++) a.push(65); String.fromCharCode.apply(null, a);",
            "var a = []; for (var i = 0; i < 1000; i++) a.push(65); String.fromCharCode.apply(null, a);",
        );
    }

    #[test]
    fn test_string_length_limit_on_case_conversion() {
        // `ß` upper-cases to `SS`, doubling the length.
        let s = "var s = new Array(601).join('\\u00df');";
        throws_length_error(
            &format!("{s} s.toUpperCase();"),
            &format!("{s} s.toLowerCase();"),
        );
    }

    /// Input characters handed to `counting_upper`.
    static CONVERTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn counting_upper(s: &str) -> String {
        CONVERTED.fetch_add(s.chars().count(), std::sync::atomic::Ordering::Relaxed);
        s.to_uppercase()
    }

    #[test]
    fn test_case_conversion_stops_once_over_the_limit() {
        // `ΐ` upper-cases to three units. With a limit of 1000 the
        // conversion must give up after its first chunk, not convert (and
        // hold) the whole million-character string first.
        let units: Vec<u16> = "\u{0390}".repeat(1_000_000).encode_utf16().collect();
        CONVERTED.store(0, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(convert_case(&units, counting_upper, 1000), Err(()));
        let converted = CONVERTED.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            converted < units.len() / 100,
            "converted {converted} characters"
        );
        // And script sees the RangeError.
        let s = "var s = new Array(400).join('\\u0390');";
        throws_length_error(
            &format!("{s} s.toUpperCase();"),
            &format!("{s} s.toLowerCase();"),
        );
    }

    #[test]
    fn test_chunked_case_conversion_matches_whole_string_conversion() {
        // Final sigmas next to every kind of chunk boundary: cased letters,
        // case-ignorable marks and punctuation, spaces and digits.
        let pieces = [
            "\u{0391}\u{03A3}",
            "\u{03A3}",
            " ",
            "\u{0391}\u{03A3}\u{0301}",
            "1",
            "\u{0391}'\u{03A3}",
            ".",
            "\u{03B1}",
            "\u{0390}",
            "\u{00DF}",
            "Ab",
            "\u{03A3}\u{03A3}",
            ":",
            "\u{0301}",
        ];
        for stride in 1..pieces.len() {
            let mut text = String::new();
            let mut i = 0;
            while text.chars().count() < 3 * CASE_CHUNK {
                text.push_str(pieces[i % pieces.len()]);
                i += stride;
            }
            let units: Vec<u16> = text.encode_utf16().collect();
            for convert in [str::to_lowercase, str::to_uppercase] {
                let expected: Vec<u16> = convert(&text).encode_utf16().collect();
                assert_eq!(convert_case(&units, convert, usize::MAX), Ok(expected));
            }
        }
    }

    #[test]
    fn test_string_length_limit_on_uri_encoding() {
        // Each `é` becomes `%C3%A9`, six units.
        throws_length_error(
            "encodeURIComponent(new Array(201).join('\\u00e9'));",
            "encodeURIComponent(new Array(151).join('\\u00e9'));",
        );
    }

    #[test]
    fn test_string_length_limit_on_error_to_string() {
        throws_length_error(
            "var e = new Error(new Array(600).join('m')); e.name = new Array(600).join('n'); String(e);",
            "var e = new Error(new Array(400).join('m')); e.name = new Array(400).join('n'); String(e);",
        );
    }

    #[test]
    fn test_string_length_limit_on_function_constructor() {
        throws_length_error(
            "Function('a', new Array(1000).join(' '));",
            "Function('a', new Array(900).join(' '));",
        );
    }
}
