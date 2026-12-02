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
/// ```
/// use spacey_spidermonkey::machine::{BigInt, Heap, Value};
///
/// let mut heap = Heap::new();
/// let b = heap.alloc(BigInt::new(42.into()));
/// assert_eq!(b.get(), &num_bigint::BigInt::from(42));
/// assert!(Value::bigint(b).is_bigint());
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct BigInt {
    value: num_bigint::BigInt,
}

impl BigInt {
    /// Wraps an arbitrary-precision integer.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::BigInt;
    ///
    /// let b = BigInt::new((-3).into());
    /// assert_eq!(b.get(), &num_bigint::BigInt::from(-3));
    /// ```
    pub fn new(value: num_bigint::BigInt) -> BigInt {
        BigInt { value }
    }

    /// The integer this BigInt holds.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_spidermonkey::machine::BigInt;
    ///
    /// assert_eq!(BigInt::new(0.into()).get(), &num_bigint::BigInt::from(0));
    /// ```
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
