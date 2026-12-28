// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! The function properties of the global object (ES5 15.1.2, 15.1.3).
//!
//! The value properties `NaN`, `Infinity` and `undefined` are defined by
//! `Context::new`.

use crate::machine::builtins::define_method;
use crate::machine::convert::{digits_to_f64, is_str_whitespace};
use crate::machine::realm::Intrinsic;
use crate::machine::{
    CallArgs, Context, ErrorKind, JsResult, JsString, NativeFn, PropertyDescriptor, Value,
};

/// `uriReserved` (ES5 15.1.3).
const URI_RESERVED: &str = ";/?:@&=+$,";
/// The marks of `uriUnescaped` (ES5 15.1.3); the rest is ASCII letters and
/// digits.
const URI_MARKS: &str = "-_.!~*'()";

/// Defines the global functions.
pub(crate) fn install(cx: &mut Context) {
    let global = cx.global();
    let functions: [(&str, u32, NativeFn); 9] = [
        ("eval", 1, eval),
        ("parseInt", 2, parse_int),
        ("parseFloat", 1, parse_float),
        ("isNaN", 1, is_nan),
        ("isFinite", 1, is_finite),
        ("decodeURI", 1, decode_uri),
        ("decodeURIComponent", 1, decode_uri_component),
        ("encodeURI", 1, encode_uri),
        ("encodeURIComponent", 1, encode_uri_component),
    ];
    for (name, arity, f) in functions {
        let function = define_method(cx, global, name, arity, f);
        if name == "eval" {
            cx.realm.set_intrinsic(Intrinsic::Eval, function);
        }
    }
    // `globalThis` (ES2020 18.1.1), which Test262 uses untagged.
    let key = cx.key("globalThis");
    let defined = global.define_own_property(
        key,
        PropertyDescriptor::data(Value::object(global), true, false, true),
        &mut cx.heap,
    );
    debug_assert!(defined, "a fresh global object accepts new properties");
}

/// The origin to give code compiled at runtime (by `eval` or `Function`):
/// the name of the calling script and the line of the call, or `eval` and
/// line 1 when no script is running.
pub(crate) fn caller_origin(cx: &Context) -> (String, u32) {
    cx.vm.frames.last().map_or_else(
        || ("eval".to_owned(), 1),
        |f| (f.code.script.name.clone(), f.line()),
    )
}

/// `eval(x)` (ES5 15.1.2.1) called *indirectly*: a string is compiled and
/// run as global code and its completion value returned; any other value is
/// returned as it is. A parse error is a `SyntaxError`.
///
/// A call by the name `eval` is a direct eval, which the interpreter runs
/// itself (`OpCode::CallEval`) without calling this function. Globals that
/// eval code declares are created like a script's, non-configurable
/// (`eval("var q = 1"); delete q` is false), where ES5 10.5 makes
/// eval-declared bindings deletable.
fn eval(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let x = args.get(0);
    let Some(source) = x.as_string() else {
        return Ok(x);
    };
    // Lone surrogates are kept (see `source_text`).
    let source = crate::lexer::source_text::encode_units(source.code_units());
    let (name, line) = caller_origin(cx);
    cx.evaluate_eval_code(&source, &crate::machine::ScriptOrigin { name: &name, line })
}

/// `parseInt(string, radix)` (ES5 15.1.2.2).
fn parse_int(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    // Copied out before the radix converts, so nothing needs rooting.
    let input = cx.to_string(args.get(0))?.to_rust_string_lossy();
    let radix = cx.to_int32(args.get(1))?;
    Ok(Value::number(parse_int_str(&input, radix)))
}

/// ES5 15.1.2.2 steps 2-16 for `input` and the radix `radix`.
fn parse_int_str(input: &str, radix: i32) -> f64 {
    let s = input.trim_start_matches(is_str_whitespace);
    let (sign, s) = match s.as_bytes().first() {
        Some(b'-') => (-1.0, &s[1..]),
        Some(b'+') => (1.0, &s[1..]),
        _ => (1.0, s),
    };
    let (mut radix, strip_prefix) = match radix {
        0 => (10, true),
        16 => (16, true),
        2..=36 => (radix as u32, false),
        _ => return f64::NAN,
    };
    let mut s = s;
    if strip_prefix && (s.starts_with("0x") || s.starts_with("0X")) {
        s = &s[2..];
        radix = 16;
    }
    let end = s.find(|c: char| !c.is_digit(radix)).unwrap_or(s.len());
    let digits = &s[..end];
    if digits.is_empty() {
        return f64::NAN;
    }
    let value = digits_to_f64(digits, radix);
    sign * value
}

/// `parseFloat(string)` (ES5 15.1.2.3): the longest prefix (after white
/// space) that is a StrDecimalLiteral.
fn parse_float(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let input = cx.to_string(args.get(0))?.to_rust_string_lossy();
    Ok(Value::number(parse_float_str(&input)))
}

/// ES5 15.1.2.3 steps 2-4 for `input`.
fn parse_float_str(input: &str) -> f64 {
    let s = input.trim_start_matches(is_str_whitespace);
    let b = s.as_bytes();
    let digits_at = |i: usize| {
        b[i.min(b.len())..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count()
    };
    let mut i = usize::from(matches!(b.first(), Some(b'+' | b'-')));
    if s[i..].starts_with("Infinity") {
        return if b[0] == b'-' {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let int_digits = digits_at(i);
    i += int_digits;
    let mut frac_digits = 0;
    if b.get(i) == Some(&b'.') {
        frac_digits = digits_at(i + 1);
        if int_digits + frac_digits > 0 {
            i += 1 + frac_digits;
        }
    }
    if int_digits + frac_digits == 0 {
        return f64::NAN;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        let exponent_digits = digits_at(i + 1 + sign);
        if exponent_digits > 0 {
            i += 1 + sign + exponent_digits;
        }
    }
    s[..i].parse::<f64>().unwrap_or(f64::NAN)
}

/// `isNaN(number)` (ES5 15.1.2.4).
fn is_nan(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::boolean(cx.to_number(args.get(0))?.is_nan()))
}

/// `isFinite(number)` (ES5 15.1.2.5).
fn is_finite(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    Ok(Value::boolean(cx.to_number(args.get(0))?.is_finite()))
}

/// Whether `unit` is in `uriUnescaped` (ES5 15.1.3).
fn is_uri_unescaped(unit: u16) -> bool {
    u8::try_from(unit).is_ok_and(|b| b.is_ascii_alphanumeric() || URI_MARKS.as_bytes().contains(&b))
}

/// Whether `unit` is in `uriReserved` or is `#`: what `encodeURI` leaves and
/// `decodeURI` keeps escaped.
fn is_uri_reserved_or_hash(unit: u16) -> bool {
    u8::try_from(unit).is_ok_and(|b| b == b'#' || URI_RESERVED.as_bytes().contains(&b))
}

/// `encodeURI(uri)` (ES5 15.1.3.3).
fn encode_uri(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    encode(cx, args.get(0), |u| {
        is_uri_unescaped(u) || is_uri_reserved_or_hash(u)
    })
}

/// `encodeURIComponent(uriComponent)` (ES5 15.1.3.4).
fn encode_uri_component(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    encode(cx, args.get(0), is_uri_unescaped)
}

/// `decodeURI(encodedURI)` (ES5 15.1.3.1).
fn decode_uri(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    decode(cx, args.get(0), is_uri_reserved_or_hash)
}

/// `decodeURIComponent(encodedURIComponent)` (ES5 15.1.3.2).
fn decode_uri_component(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    decode(cx, args.get(0), |_| false)
}

fn uri_error(cx: &mut Context, message: &str) -> crate::machine::Thrown {
    cx.throw_error(ErrorKind::Uri, message)
}

/// Encode (ES5 15.1.3): ToString(`v`), with every code unit outside
/// `unescaped` replaced by the `%XX` escapes of its UTF-8 bytes. A lone
/// surrogate is a `URIError`.
fn encode(cx: &mut Context, v: Value, unescaped: impl Fn(u16) -> bool) -> JsResult<Value> {
    let units = cx.to_string(v)?.code_units().to_vec();
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let mut k = 0;
    while k < units.len() {
        let c = units[k];
        k += 1;
        if unescaped(c) {
            out.push(c);
            continue;
        }
        let code_point = match c {
            0xDC00..=0xDFFF => return Err(uri_error(cx, "URI malformed")),
            0xD800..=0xDBFF => match units.get(k) {
                Some(&low @ 0xDC00..=0xDFFF) => {
                    k += 1;
                    0x10000 + ((u32::from(c) - 0xD800) << 10) + (u32::from(low) - 0xDC00)
                }
                _ => return Err(uri_error(cx, "URI malformed")),
            },
            _ => u32::from(c),
        };
        let ch = char::from_u32(code_point).expect("not a surrogate");
        let mut bytes = [0; 4];
        let bytes = ch.encode_utf8(&mut bytes).as_bytes();
        // Each escaped unit becomes up to 12 units; check as `out` grows.
        cx.check_string_length(out.len() + 3 * bytes.len() + (units.len() - k))?;
        for &byte in bytes {
            out.extend(format!("%{byte:02X}").encode_utf16());
        }
    }
    Ok(Value::string(cx.heap.alloc(JsString::from_units(&out))))
}

/// The byte the escape `%XX` at `units[k..k + 3]` denotes.
fn escaped_byte(units: &[u16], k: usize) -> Option<u8> {
    let escape = units.get(k..k + 3)?;
    if escape[0] != u16::from(b'%') {
        return None;
    }
    let hex = |u: u16| char::from_u32(u32::from(u)).and_then(|c| c.to_digit(16));
    Some((hex(escape[1])? * 16 + hex(escape[2])?) as u8)
}

/// Decode (ES5 15.1.3): ToString(`v`), with every `%XX` escape sequence of
/// a UTF-8 character replaced by the character, except a character in
/// `reserved`, whose escape is kept. A malformed escape or invalid UTF-8
/// (overlong forms and surrogates included) is a `URIError`.
fn decode(cx: &mut Context, v: Value, reserved: impl Fn(u16) -> bool) -> JsResult<Value> {
    let units = cx.to_string(v)?.code_units().to_vec();
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let mut k = 0;
    while k < units.len() {
        if units[k] != u16::from(b'%') {
            out.push(units[k]);
            k += 1;
            continue;
        }
        let start = k;
        let Some(first) = escaped_byte(&units, k) else {
            return Err(uri_error(cx, "URI malformed"));
        };
        k += 3;
        if first < 0x80 {
            if reserved(u16::from(first)) {
                out.extend_from_slice(&units[start..k]);
            } else {
                out.push(u16::from(first));
            }
            continue;
        }
        let n = first.leading_ones() as usize;
        if !(2..=4).contains(&n) {
            return Err(uri_error(cx, "URI malformed"));
        }
        let mut octets = vec![first];
        for _ in 1..n {
            match escaped_byte(&units, k) {
                Some(byte) if byte & 0xC0 == 0x80 => octets.push(byte),
                _ => return Err(uri_error(cx, "URI malformed")),
            }
            k += 3;
        }
        // Rejects overlong forms, surrogates and code points past U+10FFFF.
        let Ok(decoded) = std::str::from_utf8(&octets) else {
            return Err(uri_error(cx, "URI malformed"));
        };
        out.extend(decoded.encode_utf16());
    }
    Ok(Value::string(cx.heap.alloc(JsString::from_units(&out))))
}

#[cfg(test)]
mod tests {
    use crate::machine::interp::tests::{eval, eval_in, ok};
    use crate::machine::{Context, JsString, Value};

    fn error_name(src: &str) -> String {
        let e = eval(src).expect_err(src);
        e.split(':').next().unwrap_or_default().to_owned()
    }

    #[test]
    fn test_parse_int_decimal_hex_and_radix() {
        assert_eq!(ok("parseInt(\"42\");"), "42");
        assert_eq!(ok("parseInt(\"-42\");"), "-42");
        assert_eq!(ok("parseInt(\"  42  \");"), "42");
        assert_eq!(ok("parseInt(\"0xFF\");"), "255");
        assert_eq!(ok("parseInt(\"0x10\");"), "16");
        assert_eq!(ok("parseInt(\"0x1f\");"), "31");
        assert_eq!(ok("parseInt(\"1010\", 2);"), "10");
        assert_eq!(ok("parseInt(\"ff\", 16);"), "255");
        assert_eq!(ok("parseInt(\"0xff\", 16);"), "255");
        assert_eq!(ok("parseInt(\"abc\");"), "NaN");
    }

    #[test]
    fn test_parse_int_edge_cases() {
        // No octal for a leading zero; `0x` only for radix 16 or 0.
        assert_eq!(ok("parseInt(\"010\");"), "10");
        assert_eq!(ok("parseInt(\"0x10\", 10);"), "0");
        assert_eq!(ok("parseInt(\"0x\");"), "NaN");
        assert_eq!(ok("parseInt(\"12px\");"), "12");
        assert_eq!(ok("parseInt(\"z\", 36);"), "35");
        assert_eq!(ok("parseInt(\"Z\", 36);"), "35");
        assert_eq!(ok("parseInt(\"2\", 2);"), "NaN");
        assert_eq!(ok("parseInt(\"1\", 1);"), "NaN");
        assert_eq!(ok("parseInt(\"1\", 37);"), "NaN");
        assert_eq!(ok("parseInt(\"11\", 0);"), "11");
        assert_eq!(ok("parseInt(\"11\", 4294967298);"), "3");
        assert_eq!(ok("parseInt(\"\");"), "NaN");
        assert_eq!(ok("parseInt(\"-\");"), "NaN");
        assert_eq!(ok("parseInt(\"+7\");"), "7");
        assert_eq!(ok("1 / parseInt(\"-0\");"), "-Infinity");
        assert_eq!(ok("parseInt(\"\u{a0}\\n 5\");"), "5");
        assert_eq!(ok("parseInt(15.99);"), "15");
        assert_eq!(
            ok("parseInt(\"123456789012345678901234567890\");"),
            "1.2345678901234568e+29"
        );
        assert_eq!(ok("parseInt(\"Infinity\");"), "NaN");
        assert_eq!(ok("parseInt.length;"), "2");
    }

    #[test]
    fn test_parse_int_rounds_power_of_two_radices_exactly() {
        assert_eq!(
            ok("parseInt(\"6dfbdb0ae0755281220\", 16);"),
            "3.246149144187069e+22"
        );
        assert_eq!(
            ok("parseInt(\"0x6dfbdb0ae0755281220\");"),
            "3.246149144187069e+22"
        );
        // 2^53 + 1 rounds to even (down); 2^53 + 3 rounds to even (up).
        assert_eq!(ok("parseInt(\"20000000000001\", 16);"), "9007199254740992");
        assert_eq!(ok("parseInt(\"20000000000003\", 16);"), "9007199254740996");
        assert_eq!(ok("parseInt(\"0000000ff\", 16);"), "255");
        assert_eq!(ok("parseInt(\"vv\", 32);"), "1023");
        assert_eq!(ok("parseInt(\"777\", 8) + parseInt(\"33\", 4);"), "526");
        assert_eq!(
            ok("parseInt(\"12345678901234567890123\");"),
            "1.2345678901234568e+22"
        );
        let huge = format!("parseInt(\"{}\", 16);", "f".repeat(300));
        assert_eq!(ok(&huge), "Infinity");
    }

    #[test]
    fn test_parse_float() {
        assert_eq!(ok("parseFloat(\"3.14\");"), "3.14");
        assert_eq!(ok("parseFloat(\"1e10\");"), "10000000000");
        assert_eq!(ok("parseFloat(\"Infinity\");"), "Infinity");
        assert_eq!(ok("parseFloat(\"-Infinityx\");"), "-Infinity");
        assert_eq!(ok("parseFloat(\"3.5e2x\");"), "350");
        assert_eq!(ok("parseFloat(\"  .5\");"), "0.5");
        assert_eq!(ok("parseFloat(\"5.\");"), "5");
        assert_eq!(ok("parseFloat(\"1e\");"), "1");
        assert_eq!(ok("parseFloat(\"1e+\");"), "1");
        assert_eq!(ok("parseFloat(\"-.5e-1\");"), "-0.05");
        assert_eq!(ok("parseFloat(\"0x10\");"), "0");
        assert_eq!(ok("parseFloat(\".\");"), "NaN");
        assert_eq!(ok("parseFloat(\"abc\");"), "NaN");
        assert_eq!(ok("1 / parseFloat(\"-0\");"), "-Infinity");
        assert_eq!(ok("parseFloat.length;"), "1");
    }

    #[test]
    fn test_is_nan_and_is_finite() {
        assert_eq!(ok("isNaN(NaN);"), "true");
        assert_eq!(ok("isNaN(42);"), "false");
        assert_eq!(ok("isNaN(\"hello\");"), "true");
        assert_eq!(ok("isNaN(\"12\");"), "false");
        assert_eq!(ok("isNaN();"), "true");
        assert_eq!(ok("isFinite(42);"), "true");
        assert_eq!(ok("isFinite(Infinity);"), "false");
        assert_eq!(ok("isFinite(-Infinity);"), "false");
        assert_eq!(ok("isFinite(NaN);"), "false");
        assert_eq!(ok("isFinite(\"7\");"), "true");
        assert_eq!(ok("isNaN.length + isFinite.length;"), "2");
        // Conversion runs valueOf.
        assert_eq!(ok("isNaN({valueOf: function () { return 1; }});"), "false");
    }

    #[test]
    fn test_encode_uri_component_and_encode_uri() {
        assert_eq!(ok("encodeURIComponent(\"hello world\");"), "hello%20world");
        assert_eq!(ok("encodeURIComponent(\"foo=bar\");"), "foo%3Dbar");
        assert_eq!(
            ok("encodeURIComponent(\";/?:@&=+$,#-_.!~*'()aZ09\");"),
            "%3B%2F%3F%3A%40%26%3D%2B%24%2C%23-_.!~*'()aZ09"
        );
        assert_eq!(
            ok("encodeURI(\";/?:@&=+$,#-_.!~*'() x\");"),
            ";/?:@&=+$,#-_.!~*'()%20x"
        );
        // UTF-8 of two-, three- and four-byte characters.
        assert_eq!(ok("encodeURIComponent(\"\u{e9}\");"), "%C3%A9");
        assert_eq!(ok("encodeURIComponent(\"\u{20ac}\");"), "%E2%82%AC");
        assert_eq!(ok("encodeURIComponent(\"\u{1f600}\");"), "%F0%9F%98%80");
        assert_eq!(ok("encodeURI(\"\\0\");"), "%00");
        assert_eq!(ok("encodeURI.length + encodeURIComponent.length;"), "2");
    }

    #[test]
    fn test_encode_lone_surrogates_throw_uri_error() {
        // Script cannot write a lone surrogate yet, so the strings are
        // made here.
        let mut cx = Context::new();
        for (name, units) in [
            ("high", &[0xD800][..]),
            ("low", &[0xDC00][..]),
            ("unpaired", &[0xD800, 0x78][..]),
            ("reversed", &[0xDC00, 0xD800][..]),
        ] {
            let s = Value::string(cx.heap.alloc(JsString::from_units(units)));
            let key = cx.key(name);
            cx.set(cx.global(), key, s).unwrap();
        }
        for src in [
            "encodeURIComponent(high);",
            "encodeURI(low);",
            "encodeURI(unpaired);",
            "encodeURIComponent(reversed);",
        ] {
            let e = eval_in(&mut cx, src).expect_err(src);
            assert!(e.starts_with("URIError"), "{src}: {e}");
        }
        assert_eq!(
            eval_in(
                &mut cx,
                "try { encodeURI(high); } catch (e) { e instanceof URIError; }"
            ),
            Ok("true".to_owned())
        );
    }

    #[test]
    fn test_decode_uri_component_and_decode_uri() {
        assert_eq!(ok("decodeURIComponent(\"hello%20world\");"), "hello world");
        assert_eq!(ok("decodeURIComponent(\"%3B%2f%3F\");"), ";/?");
        // decodeURI keeps escapes of reserved characters and `#`.
        assert_eq!(ok("decodeURI(\"%3B%2F%23%20\");"), "%3B%2F%23 ");
        assert_eq!(ok("decodeURI(\"%41\");"), "A");
        assert_eq!(ok("decodeURIComponent(\"%C3%A9\") === \"\u{e9}\";"), "true");
        assert_eq!(
            ok("decodeURIComponent(\"%E2%82%AC\") === \"\u{20ac}\";"),
            "true"
        );
        assert_eq!(
            ok("decodeURIComponent(\"%F0%9F%98%80\") === \"\u{1f600}\";"),
            "true"
        );
        assert_eq!(ok("decodeURI(\"abc\");"), "abc");
        let round = "var s = \"a b\u{e9}\u{1f600}/?\"; \
                     decodeURIComponent(encodeURIComponent(s)) === s && \
                     decodeURI(encodeURI(s)) === s;";
        assert_eq!(ok(round), "true");
        assert_eq!(ok("decodeURI.length + decodeURIComponent.length;"), "2");
    }

    #[test]
    fn test_decode_malformed_escapes_throw_uri_error() {
        for src in [
            "decodeURIComponent(\"%\");",
            "decodeURIComponent(\"%2\");",
            "decodeURIComponent(\"%zz\");",
            "decodeURIComponent(\"%80\");",
            "decodeURIComponent(\"%C3\");",
            "decodeURIComponent(\"%C3%41\");",
            "decodeURIComponent(\"%C3A9\");",
            "decodeURIComponent(\"%C0%80\");",
            "decodeURIComponent(\"%ED%A0%80\");",
            "decodeURIComponent(\"%F8%80%80%80%80\");",
            "decodeURIComponent(\"%F4%90%80%80\");",
            "decodeURI(\"%E2%82\");",
        ] {
            assert_eq!(error_name(src), "URIError", "{src}");
        }
    }

    #[test]
    fn test_global_value_properties_kept() {
        assert_eq!(
            ok("typeof NaN + typeof Infinity + typeof undefined;"),
            "numbernumberundefined"
        );
        assert_eq!(ok("NaN = 1; isNaN(NaN);"), "true");
    }

    #[test]
    fn test_global_functions_are_hidden_methods() {
        let mut cx = Context::new();
        for name in [
            "parseInt",
            "parseFloat",
            "isNaN",
            "isFinite",
            "encodeURI",
            "decodeURI",
            "encodeURIComponent",
            "decodeURIComponent",
            "eval",
        ] {
            let key = cx.key(name);
            let desc = cx.global().get_own_property(key).expect(name);
            assert_eq!(
                (desc.writable, desc.enumerable, desc.configurable),
                (Some(true), Some(false), Some(true)),
                "{name}"
            );
        }
        assert_eq!(
            eval_in(
                &mut cx,
                "var s = \"\"; for (var k in this) { s += k + \",\"; } s;"
            ),
            Ok("s,k,".to_owned())
        );
    }

    #[test]
    fn test_indirect_eval_runs_global_code() {
        assert_eq!(ok("eval(\"1 + 2\");"), "3");
        assert_eq!(ok("eval(5);"), "5");
        assert_eq!(ok("var o = {}; eval(o) === o;"), "true");
        assert_eq!(ok("eval();"), "undefined");
        assert_eq!(ok("eval(\"var made = 4;\"); made;"), "4");
        assert_eq!(ok("eval(\"function g() { return 7; }\"); g();"), "7");
        assert_eq!(ok("eval.length;"), "1");
        // Eval-declared vars and functions are deletable (ES2015 18.2.1.2).
        assert_eq!(ok("eval(\"var q = 1\"); delete q;"), "true");
        assert_eq!(ok("eval(\"function q() {}\"); delete q;"), "true");
        assert_eq!(ok("var q; eval(\"var q = 1\"); delete q;"), "false");
        assert_eq!(ok("var c = true; c?.5:1;"), "0.5");
        // Called by that name inside a function, eval is direct and sees
        // the function's scope.
        assert_eq!(
            ok("var x = \"global\"; function f() { var x = \"local\"; return eval(\"x\"); } f();"),
            "local"
        );
        assert_eq!(ok("var e = eval; e(\"this\") === this;"), "true");
    }

    #[test]
    fn test_eval_called_from_rust_reports_eval_origin() {
        let mut cx = Context::new();
        let key = cx.key("eval");
        let eval = cx.get(cx.global(), key).unwrap();
        let src = cx.new_string("1;\nnew Error(\"e\");");
        let e = cx.call(eval, Value::UNDEFINED, &[src]).unwrap();
        let report = cx.error_report(e);
        assert_eq!((report.origin.as_str(), report.line), ("eval", 2));
    }

    #[test]
    fn test_eval_errors_are_catchable() {
        assert_eq!(error_name("eval(\"var = ;\");"), "SyntaxError");
        assert_eq!(
            ok("try { eval(\"}\"); } catch (e) { e instanceof SyntaxError; }"),
            "true"
        );
        assert_eq!(ok("try { eval(\"throw 3\"); } catch (e) { e; }"), "3");
        assert_eq!(
            ok("try { eval(\"nope\"); } catch (e) { e.name; }"),
            "ReferenceError"
        );
    }
}
