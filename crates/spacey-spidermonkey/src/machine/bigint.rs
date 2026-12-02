// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! JavaScript BigInt values. A value tag only: no arithmetic yet.

use crate::machine::{Trace, Tracer};

/// A JavaScript BigInt: an arbitrary-precision integer on the heap.
///
/// # Examples
///
/// The example is the unit test `tests::doc_bigint`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BigInt {
    value: num_bigint::BigInt,
}

impl BigInt {
    /// Wraps an arbitrary-precision integer.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_bigint_new`.
    pub fn new(value: num_bigint::BigInt) -> BigInt {
        BigInt { value }
    }

    /// The integer this BigInt holds.
    ///
    /// # Examples
    ///
    /// The example is the unit test `tests::doc_bigint_get`.
    pub fn get(&self) -> &num_bigint::BigInt {
        &self.value
    }
}

impl Trace for BigInt {
    fn trace(&self, _tracer: &mut Tracer) {}

    fn external_bytes(&self) -> usize {
        // The magnitude is a vector of 64-bit digits.
        usize::try_from(self.value.bits().div_ceil(64))
            .unwrap_or(usize::MAX)
            .saturating_mul(8)
    }
}

#[cfg(test)]
mod tests {
    /// Moved from the doc example of `BigInt`.
    #[test]
    fn doc_bigint() {
        use crate::machine::BigInt;

        let b = BigInt::new(42.into());
        assert_eq!(b.get(), &num_bigint::BigInt::from(42));
    }

    /// Moved from the doc example of `BigInt::new`.
    #[test]
    fn doc_bigint_new() {
        use crate::machine::BigInt;

        let b = BigInt::new((-3).into());
        assert_eq!(b.get(), &num_bigint::BigInt::from(-3));
    }

    /// Moved from the doc example of `BigInt::get`.
    #[test]
    fn doc_bigint_get() {
        use crate::machine::BigInt;

        assert_eq!(BigInt::new(0.into()).get(), &num_bigint::BigInt::from(0));
    }
}
