// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Fuzzes the lexer: scans arbitrary source to its end. Scanning never
//! fails (bad input becomes error tokens), so only a panic or a hang is a
//! finding.

#![no_main]

use libfuzzer_sys::fuzz_target;
use spacey_satellite::lexer::{Scanner, TokenKind};

fuzz_target!(|source: &str| {
    let mut scanner = Scanner::new(source);
    // Every token consumes input, so the end comes within this many tokens;
    // more means the scanner stopped advancing.
    for _ in 0..=source.len() {
        if scanner.next_token().kind == TokenKind::Eof {
            return;
        }
    }
    panic!("the scanner did not reach the end of the source");
});
