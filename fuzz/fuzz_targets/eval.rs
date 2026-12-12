// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Fuzzes the whole engine through `Engine::eval`. Any JavaScript error is
//! an expected result; a panic, a stack overflow or a hang is a finding.
//!
//! Script is bounded so that endless loops and runaway allocation end
//! cleanly instead of timing the fuzzer out: an interrupt handler that
//! re-arms itself runs at every safepoint (back edges, calls, built-in
//! loops) and terminates the script once its fuel is spent, and a heap
//! limit ends scripts that allocate too much. Console output is discarded.

#![no_main]

use std::cell::Cell;
use std::rc::Rc;

use libfuzzer_sys::fuzz_target;
use spacey_satellite::Engine;

/// Safepoints a script may pass before it is terminated.
const FUEL: u32 = 20_000;

/// Heap a script may use on top of a fresh engine's.
const HEAP_ALLOWANCE: usize = 16 << 20;

fuzz_target!(|source: &str| {
    let mut engine = Engine::new();
    let cx = engine.context();
    cx.set_console_sink(Some(Box::new(|_, _| {})));

    let handle = cx.interrupt_handle();
    let rearm = handle.clone();
    let fuel = Rc::new(Cell::new(FUEL));
    cx.set_interrupt_handler(Some(Box::new(move |_| {
        let left = fuel.get();
        if left == 0 {
            return false;
        }
        fuel.set(left - 1);
        rearm.request();
        true
    })));
    handle.request();

    engine.scope(|s| {
        let limit = s.heap_bytes() + HEAP_ALLOWANCE;
        s.set_heap_limit(Some(limit));
    });

    let _ = engine.eval(source);
});
