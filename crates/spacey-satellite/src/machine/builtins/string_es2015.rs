//! The ES2015 additions to `String` and `String.prototype` (21.1.2,
//! 21.1.3), and the HTML methods of Annex B.2.3.

use crate::machine::builtins::string::{find, rooted_string, this_str};
use crate::machine::builtins::{
    define_method, is_regexp, new_string_from_units, range_error, to_integer, to_length, type_error,
};
use crate::machine::unicode::{NormalizationForm, normalize};
use crate::machine::{CallArgs, Context, Gc, JsResult, NativeFn, Object, PropertyKey, Value};

/// Defines the ES2015 functions of `String` and methods of its prototype.
pub(crate) fn install(cx: &mut Context, string: Gc<Object>, proto: Gc<Object>) {
    define_method(cx, string, "fromCodePoint", 1, from_code_point);
    define_method(cx, string, "raw", 1, raw);
    let methods: [(&str, u32, NativeFn); 19] = [
        ("codePointAt", 1, code_point_at),
        ("endsWith", 1, ends_with),
        ("includes", 1, includes),
        ("normalize", 0, normalize_method),
        ("repeat", 1, repeat),
        ("startsWith", 1, starts_with),
        // Annex B.2.3.
        ("anchor", 1, anchor),
        ("big", 0, big),
        ("blink", 0, blink),
        ("bold", 0, bold),
        ("fixed", 0, fixed),
        ("fontcolor", 1, fontcolor),
        ("fontsize", 1, fontsize),
        ("italics", 0, italics),
        ("link", 1, link),
        ("small", 0, small),
        ("strike", 0, strike),
        ("sub", 0, sub),
        ("sup", 0, sup),
    ];
    for (name, arity, f) in methods {
        define_method(cx, proto, name, arity, f);
    }
}

/// Appends code point `c` to `units` in UTF-16.
fn push_code_point(units: &mut Vec<u16>, c: u32) {
    if c < 0x1_0000 {
        units.push(c as u16);
    } else {
        let c = c - 0x1_0000;
        units.push(0xD800 + (c >> 10) as u16);
        units.push(0xDC00 + (c & 0x3FF) as u16);
    }
}

/// `String.fromCodePoint(...codePoints)` (ES2015 21.1.2.2).
fn from_code_point(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let mut units = Vec::with_capacity(args.args.len());
    for &v in args.args {
        let n = cx.to_number(v)?;
        if n.trunc() != n || !(0.0..=1_114_111.0).contains(&n) {
            let message = format!(
                "Invalid code point {}",
                crate::machine::convert::number_to_string(n)
            );
            return Err(range_error(cx, &message));
        }
        push_code_point(&mut units, n as u32);
        cx.check_string_length(units.len())?;
    }
    Ok(new_string_from_units(cx, &units))
}

/// `String.raw(callSite, ...substitutions)` (ES2015 21.1.2.4): the raw
/// strings of a template, with the substitutions between them.
fn raw(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let cooked = cx.to_object(args.get(0))?;
    cx.root(Value::object(cooked));
    let key = cx.key("raw");
    let raw = cx.get(cooked, key)?;
    let raw = cx.to_object(raw)?;
    cx.root(Value::object(raw));
    let key = cx.key("length");
    let length = cx.get(raw, key)?;
    let length = to_length(cx, length)? as u64;
    let substitutions = args.args.get(1..).unwrap_or(&[]);
    let mut units = Vec::new();
    let mut next = 0u64;
    while next < length {
        let key = index_key(cx, next);
        let segment = cx.get(raw, key)?;
        let segment = rooted_string(cx, segment)?;
        units.extend_from_slice(segment.code_units());
        cx.check_string_length(units.len())?;
        if next + 1 == length {
            break;
        }
        if let Some(&substitution) = substitutions.get(next as usize) {
            let substitution = rooted_string(cx, substitution)?;
            units.extend_from_slice(substitution.code_units());
            cx.check_string_length(units.len())?;
        }
        next += 1;
    }
    Ok(new_string_from_units(cx, &units))
}

/// The property key of index `i`, which past `u32::MAX - 1` is a string.
fn index_key(cx: &mut Context, i: u64) -> PropertyKey {
    match u32::try_from(i) {
        Ok(i) if i != u32::MAX => PropertyKey::Index(i),
        _ => cx.key(&i.to_string()),
    }
}

/// `String.prototype.codePointAt(pos)` (ES2015 21.1.3.3).
fn code_point_at(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let s = this_str(cx, args, "codePointAt")?;
    let pos = to_integer(cx, args.get(0))?;
    let units = s.code_units();
    if pos < 0.0 || pos >= units.len() as f64 {
        return Ok(Value::UNDEFINED);
    }
    let i = pos as usize;
    let first = units[i];
    if (0xD800..0xDC00).contains(&first)
        && let Some(&second) = units.get(i + 1)
        && (0xDC00..0xE000).contains(&second)
    {
        let c = 0x1_0000 + ((u32::from(first) - 0xD800) << 10) + (u32::from(second) - 0xDC00);
        return Ok(Value::number(f64::from(c)));
    }
    Ok(Value::number(f64::from(first)))
}

/// The search string of `includes`, `startsWith` and `endsWith`, which may
/// not be a RegExp (ES2015 21.1.3.7 step 4-6).
fn search_string(
    cx: &mut Context,
    v: Value,
    method: &str,
) -> JsResult<Gc<crate::machine::JsString>> {
    if is_regexp(cx, v)? {
        let message =
            format!("First argument to String.prototype.{method} must not be a regular expression");
        return Err(type_error(cx, &message));
    }
    rooted_string(cx, v)
}

/// ToInteger(`v`) clamped to `0..=len`, or `default` for `undefined`.
fn position(cx: &mut Context, v: Value, len: usize, default: usize) -> JsResult<usize> {
    if v.is_undefined() {
        return Ok(default);
    }
    Ok(to_integer(cx, v)?.clamp(0.0, len as f64) as usize)
}

/// `String.prototype.includes(searchString, position)` (ES2015 21.1.3.7).
fn includes(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let s = this_str(cx, args, "includes")?;
    let search = search_string(cx, args.get(0), "includes")?;
    let start = position(cx, args.get(1), s.code_units().len(), 0)?;
    Ok(Value::boolean(
        find(s.code_units(), search.code_units(), start).is_some(),
    ))
}

/// `String.prototype.startsWith(searchString, position)` (ES2015
/// 21.1.3.18).
fn starts_with(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let s = this_str(cx, args, "startsWith")?;
    let search = search_string(cx, args.get(0), "startsWith")?;
    let units = s.code_units();
    let start = position(cx, args.get(1), units.len(), 0)?;
    Ok(Value::boolean(
        units[start..].starts_with(search.code_units()),
    ))
}

/// `String.prototype.endsWith(searchString, endPosition)` (ES2015 21.1.3.6).
fn ends_with(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let s = this_str(cx, args, "endsWith")?;
    let search = search_string(cx, args.get(0), "endsWith")?;
    let units = s.code_units();
    let end = position(cx, args.get(1), units.len(), units.len())?;
    Ok(Value::boolean(units[..end].ends_with(search.code_units())))
}

/// `String.prototype.repeat(count)` (ES2015 21.1.3.13).
fn repeat(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let s = this_str(cx, args, "repeat")?;
    let n = to_integer(cx, args.get(0))?;
    if n < 0.0 || n.is_infinite() {
        return Err(range_error(cx, "Invalid count value"));
    }
    let units = s.code_units();
    if n == 0.0 || units.is_empty() {
        return Ok(new_string_from_units(cx, &[]));
    }
    let total = (units.len() as f64) * n;
    if total > cx.max_string_length as f64 {
        return Err(range_error(cx, "Invalid string length"));
    }
    let repeated = units.repeat(n as usize);
    Ok(new_string_from_units(cx, &repeated))
}

/// `String.prototype.normalize(form)` (ES2015 21.1.3.12).
fn normalize_method(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
    let s = this_str(cx, args, "normalize")?;
    let form = args.get(0);
    let form = if form.is_undefined() {
        NormalizationForm::Nfc
    } else {
        let name = cx.to_string(form)?.to_rust_string_lossy();
        match name.as_str() {
            "NFC" => NormalizationForm::Nfc,
            "NFD" => NormalizationForm::Nfd,
            "NFKC" => NormalizationForm::Nfkc,
            "NFKD" => NormalizationForm::Nfkd,
            _ => {
                return Err(range_error(
                    cx,
                    "The normalization form should be one of NFC, NFD, NFKC, NFKD",
                ));
            }
        }
    };
    let normalized = normalize(s.code_units(), form);
    Ok(new_string_from_units(cx, &normalized))
}

/// CreateHTML (Annex B.2.3.2.1): `<tag attribute="value">S</tag>`, the
/// value's `"` written as `&quot;`.
fn create_html(
    cx: &mut Context,
    args: &CallArgs,
    method: &str,
    tag: &str,
    attribute: Option<&str>,
) -> JsResult<Value> {
    let s = this_str(cx, args, method)?;
    let mut units: Vec<u16> = format!("<{tag}").encode_utf16().collect();
    if let Some(attribute) = attribute {
        let value = rooted_string(cx, args.get(0))?;
        units.extend(format!(" {attribute}=\"").encode_utf16());
        for &u in value.code_units() {
            if u == u16::from(b'"') {
                units.extend("&quot;".encode_utf16());
            } else {
                units.push(u);
            }
        }
        units.push(u16::from(b'"'));
    }
    units.push(u16::from(b'>'));
    units.extend_from_slice(s.code_units());
    units.extend(format!("</{tag}>").encode_utf16());
    cx.check_string_length(units.len())?;
    Ok(new_string_from_units(cx, &units))
}

/// Defines the HTML methods of Annex B.2.3, each a call of [`create_html`].
macro_rules! html_methods {
    ($($(#[$doc:meta])* $name:ident => ($method:literal, $tag:literal, $attribute:expr);)*) => {$(
        $(#[$doc])*
        fn $name(cx: &mut Context, args: &CallArgs) -> JsResult<Value> {
            create_html(cx, args, $method, $tag, $attribute)
        }
    )*};
}

html_methods! {
    /// `String.prototype.anchor(name)` (Annex B.2.3.2).
    anchor => ("anchor", "a", Some("name"));
    /// `String.prototype.big()` (Annex B.2.3.3).
    big => ("big", "big", None);
    /// `String.prototype.blink()` (Annex B.2.3.4).
    blink => ("blink", "blink", None);
    /// `String.prototype.bold()` (Annex B.2.3.5).
    bold => ("bold", "b", None);
    /// `String.prototype.fixed()` (Annex B.2.3.6).
    fixed => ("fixed", "tt", None);
    /// `String.prototype.fontcolor(color)` (Annex B.2.3.7).
    fontcolor => ("fontcolor", "font", Some("color"));
    /// `String.prototype.fontsize(size)` (Annex B.2.3.8).
    fontsize => ("fontsize", "font", Some("size"));
    /// `String.prototype.italics()` (Annex B.2.3.9).
    italics => ("italics", "i", None);
    /// `String.prototype.link(url)` (Annex B.2.3.10).
    link => ("link", "a", Some("href"));
    /// `String.prototype.small()` (Annex B.2.3.11).
    small => ("small", "small", None);
    /// `String.prototype.strike()` (Annex B.2.3.12).
    strike => ("strike", "strike", None);
    /// `String.prototype.sub()` (Annex B.2.3.13).
    sub => ("sub", "sub", None);
    /// `String.prototype.sup()` (Annex B.2.3.14).
    sup => ("sup", "sup", None);
}
