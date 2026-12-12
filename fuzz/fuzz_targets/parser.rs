// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Fuzzes the parser, as JavaScript and as TypeScript. A syntax error is
//! an expected result; a panic, a stack overflow or a hang is a finding.

#![no_main]

use libfuzzer_sys::fuzz_target;
use spacey_satellite::parser::Parser;

fuzz_target!(|source: &str| {
    let _ = Parser::new(source).parse_program();
    let _ = Parser::new_typescript(source).parse_program();
});
