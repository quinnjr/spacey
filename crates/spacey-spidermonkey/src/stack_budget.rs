// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Stack budgets for the engine's recursive code.
//!
//! The parser, the compiler and the interpreter's re-entry from Rust all
//! recurse once per nesting level of their input. Instead of guessing a
//! nesting limit, they measure the Rust stack they use: the outermost engine
//! entry on a thread records the address of one of its locals (a
//! [`StackScope`]), and every recursive entry point compares the address of
//! one of its own locals against it. When the distance exceeds the caller's
//! budget, the entry point fails cleanly (a `SyntaxError` from the parser
//! and the compiler, a `RangeError` from the interpreter) instead of letting
//! the thread overflow its stack.
//!
//! A budget counts only the stack used below the outermost entry, so it must
//! leave room for what the embedder already used above it and for the code
//! that runs between two checks (and for drop glue). [`DEFAULT_STACK_BUDGET`]
//! suits a thread with a 2 MiB stack.

use std::cell::Cell;

/// The default stack budget in bytes, chosen so that hostile nesting fails
/// cleanly on a thread with a 2 MiB stack even in a debug build.
///
/// # Examples
///
/// ```
/// use spacey_spidermonkey::stack_budget::DEFAULT_STACK_BUDGET;
///
/// assert!(DEFAULT_STACK_BUDGET < 2 << 20);
/// ```
pub const DEFAULT_STACK_BUDGET: usize = 1 << 20;

thread_local! {
    /// The stack address of the outermost active [`StackScope`], or 0.
    static BASE: Cell<usize> = const { Cell::new(0) };
}

/// The address of a local of a fresh frame: the current stack position.
#[inline(never)]
fn stack_address() -> usize {
    let marker = 0u8;
    std::hint::black_box(std::ptr::from_ref(&marker)).addr()
}

/// Marks an engine entry. The outermost scope on a thread records the
/// stack position that budgets are measured from; nested scopes do nothing.
/// Keep it in a local of the entry function, so that scopes end in reverse
/// order.
pub(crate) struct StackScope {
    owner: bool,
}

impl StackScope {
    pub(crate) fn enter() -> StackScope {
        let owner = BASE.with(|base| {
            if base.get() == 0 {
                base.set(stack_address());
                true
            } else {
                false
            }
        });
        StackScope { owner }
    }
}

impl Drop for StackScope {
    fn drop(&mut self) {
        if self.owner {
            BASE.with(|base| base.set(0));
        }
    }
}

/// The stack used below the outermost active [`StackScope`]; 0 when none
/// is active.
pub(crate) fn stack_used() -> usize {
    let base = BASE.with(Cell::get);
    if base == 0 {
        0
    } else {
        base.abs_diff(stack_address())
    }
}

/// Whether more than `budget` bytes of stack are in use below the outermost
/// active [`StackScope`].
pub(crate) fn exceeds(budget: usize) -> bool {
    stack_used() > budget
}

#[cfg(test)]
mod tests {
    use super::*;

    #[inline(never)]
    fn recurse(n: usize) -> usize {
        let pad = std::hint::black_box([0u8; 256]);
        if n == 0 {
            stack_used()
        } else {
            recurse(n - 1) + usize::from(pad[0])
        }
    }

    #[test]
    fn test_stack_used_grows_with_recursion_inside_scope() {
        assert_eq!(stack_used(), 0, "no scope is active");
        let scope = StackScope::enter();
        let shallow = recurse(1);
        let deep = recurse(100);
        assert!(deep > shallow + 100 * 256, "{shallow} {deep}");
        assert!(!exceeds(deep * 2));
        {
            let nested = StackScope::enter();
            assert!(!nested.owner);
            assert!(stack_used() > 0);
        }
        assert!(stack_used() > 0, "the nested scope keeps the base");
        drop(scope);
        assert_eq!(stack_used(), 0);
        assert!(!exceeds(0));
    }
}
