// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Fuzzes the bytecode compiler on every program that parses. Early
//! errors are expected results; a panic, a stack overflow or a hang is a
//! finding.

#![no_main]

use libfuzzer_sys::fuzz_target;
use spacey_satellite::compiler::Compiler;
use spacey_satellite::parser::Parser;

fuzz_target!(|source: &str| {
    if let Ok(program) = Parser::new(source).parse_program() {
        let _ = Compiler::new().compile(&program);
    }
});
