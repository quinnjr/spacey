// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Engine benchmarks. Each one evaluates a fixed script through
//! [`Engine::eval`] on a fresh engine, so the numbers include parsing,
//! compilation, execution and any collections the script triggers.
//! `host_root_round_trip` measures rooting a host value, reading it and
//! dropping the root.

use std::any::TypeId;
use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use spacey_satellite::Engine;
use spacey_satellite::machine::{Class, Context, HostObject, HostView, ViewFn, exact_view};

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

static COUNTER: Class = Class::new("Counter");

struct Counter {
    n: u32,
}

impl HostObject for Counter {
    const CLASS: &'static Class = &COUNTER;
}

impl HostView for Counter {
    fn view_of(concrete: TypeId) -> Option<ViewFn<Counter>> {
        exact_view::<Counter>(concrete)
    }
}

/// Roots a host object, reads its value and drops the root, 10 000 times.
fn bench_host_root(c: &mut Criterion) {
    let mut cx = Context::new();
    c.bench_function("host_root_round_trip", |b| {
        b.iter(|| {
            cx.scope(|s| {
                let o = s.new_host_object(None, Box::new(Counter { n: 1 }));
                let mut sum = 0u32;
                for _ in 0..10_000 {
                    let root = s.host_root::<Counter>(black_box(o)).expect("a Counter");
                    sum += black_box(&root).n;
                }
                black_box(sum)
            })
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
    bench_host_root(c);
}

criterion_group!(benches, engine);
criterion_main!(benches);
