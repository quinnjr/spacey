// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Engine benchmarks. Each one evaluates a fixed script through
//! [`Engine::eval`] on a fresh engine, so the numbers include parsing,
//! compilation, execution and any collections the script triggers.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use spacey_spidermonkey::Engine;

const OBJECTS: &str = "var o; for (var i = 0; i < 100000; i++) { o = { a: i, b: i + 1 }; } o.a";

const STRINGS: &str = "var s = ''; for (var i = 0; i < 20000; i++) { s = s + 'x' + i; } s.length";

const ARRAYS: &str = "var a = []; for (var i = 0; i < 100000; i++) { a.push(i); } a.length";

const FIB: &str = "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); } fib(22)";

const PROPERTY: &str = "var o = { p: 0 }; for (var i = 0; i < 200000; i++) { o.p = o.p + 1; } o.p";

const REGEX: &str = "var s = ''; for (var i = 0; i < 1000; i++) { s += 'abcdefghi '; } \
                     /(\\w+) z|needle$/.test(s + 'needle')";

fn bench_script(c: &mut Criterion, id: &str, script: &str) {
    c.bench_function(id, |b| {
        b.iter(|| {
            let mut engine = Engine::new();
            black_box(
                engine
                    .eval(black_box(script))
                    .expect("benchmark script runs"),
            )
        });
    });
}

fn engine(c: &mut Criterion) {
    bench_script(c, "alloc/objects", OBJECTS);
    bench_script(c, "alloc/strings", STRINGS);
    bench_script(c, "alloc/arrays", ARRAYS);
    bench_script(c, "call/fib", FIB);
    bench_script(c, "property/access", PROPERTY);
    bench_script(c, "regex/match", REGEX);
}

criterion_group!(benches, engine);
criterion_main!(benches);
