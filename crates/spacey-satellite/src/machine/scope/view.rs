// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2025 Joseph R. Quinn

//! Views of a host value as one of its base types.
//!
//! A host object owns a value of one concrete Rust type, but code that
//! works with a base interface wants to borrow it as the base's type. A
//! [`ViewFn`] is that borrow, written without `unsafe`: it takes the
//! concrete value as `&dyn Any` and returns the base's part of it. A type
//! that can be viewed this way implements [`HostView`], which picks the
//! view for each concrete type it is a base of; [`exact_view`] is the view
//! of a type as itself.
//!
//! # Examples
//!
//! ```
//! use std::any::{Any, TypeId};
//!
//! use spacey_satellite::machine::{HostView, ViewFn, exact_view};
//!
//! struct Node {
//!     id: u32,
//! }
//! struct Element {
//!     node: Node,
//! }
//!
//! impl HostView for Node {
//!     fn view_of(concrete: TypeId) -> Option<ViewFn<Node>> {
//!         if concrete == TypeId::of::<Element>() {
//!             return Some(|v| &v.downcast_ref::<Element>().expect("an Element").node);
//!         }
//!         exact_view::<Node>(concrete)
//!     }
//! }
//!
//! let e = Element { node: Node { id: 7 } };
//! let view = Node::view_of(TypeId::of::<Element>()).unwrap();
//! assert_eq!(view(&e as &dyn Any).id, 7);
//! ```

use std::any::{Any, TypeId};

/// A borrow of a concrete host value, given as `&dyn Any`, as a `T`: the
/// value itself or the part of it that is its `T` base. It is only called
/// with a value of the concrete type it was chosen for, and may panic on
/// any other.
///
/// # Examples
///
/// ```
/// use std::any::Any;
///
/// use spacey_satellite::machine::ViewFn;
///
/// struct Pair(u8, u16);
/// let second: ViewFn<u16> = |v| &v.downcast_ref::<Pair>().expect("a Pair").1;
/// assert_eq!(*second(&Pair(1, 2) as &dyn Any), 2);
/// ```
pub type ViewFn<T> = for<'a> fn(&'a dyn Any) -> &'a T;

/// A type a host value can be viewed as: the value's own type or one of
/// its bases.
///
/// # Examples
///
/// ```
/// use std::any::{Any, TypeId};
///
/// use spacey_satellite::machine::{HostView, ViewFn, exact_view};
///
/// struct Window {
///     url: &'static str,
/// }
/// impl HostView for Window {
///     fn view_of(concrete: TypeId) -> Option<ViewFn<Window>> {
///         exact_view::<Window>(concrete)
///     }
/// }
///
/// let view = Window::view_of(TypeId::of::<Window>()).unwrap();
/// let w = Window { url: "about:blank" };
/// assert_eq!(view(&w as &dyn Any).url, "about:blank");
/// assert!(Window::view_of(TypeId::of::<u8>()).is_none());
/// ```
pub trait HostView: 'static {
    /// The view of a value whose concrete type is `concrete` as `Self`,
    /// or `None` if `concrete` is neither `Self` nor derived from it.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::any::TypeId;
    ///
    /// use spacey_satellite::machine::{HostView, ViewFn, exact_view};
    ///
    /// struct Plain;
    /// impl HostView for Plain {
    ///     fn view_of(concrete: TypeId) -> Option<ViewFn<Plain>> {
    ///         exact_view::<Plain>(concrete)
    ///     }
    /// }
    ///
    /// assert!(Plain::view_of(TypeId::of::<Plain>()).is_some());
    /// assert!(Plain::view_of(TypeId::of::<String>()).is_none());
    /// ```
    fn view_of(concrete: TypeId) -> Option<ViewFn<Self>>;
}

/// The view of a `T` as itself: `Some` when `concrete` is `T`'s
/// `TypeId`, `None` otherwise.
///
/// # Examples
///
/// ```
/// use std::any::{Any, TypeId};
///
/// use spacey_satellite::machine::exact_view;
///
/// let view = exact_view::<u8>(TypeId::of::<u8>()).unwrap();
/// assert_eq!(*view(&5u8 as &dyn Any), 5);
/// assert!(exact_view::<u8>(TypeId::of::<u16>()).is_none());
/// ```
pub fn exact_view<T: Any>(concrete: TypeId) -> Option<ViewFn<T>> {
    (concrete == TypeId::of::<T>()).then_some(view_exact::<T> as ViewFn<T>)
}

/// `value` as the `T` it is.
fn view_exact<T: Any>(value: &dyn Any) -> &T {
    value
        .downcast_ref::<T>()
        .expect("a view is called with a value of the type it was chosen for")
}

#[cfg(test)]
mod tests {
    use std::any::{Any, TypeId};

    use super::*;

    #[test]
    fn test_exact_view_matches_only_its_type() {
        let view = exact_view::<u8>(TypeId::of::<u8>()).expect("a view of the exact type");
        let five: &dyn Any = &5u8;
        assert_eq!(*view(five), 5);
        assert!(exact_view::<u8>(TypeId::of::<u16>()).is_none());
    }

    #[test]
    #[should_panic(expected = "a view is called with a value of the type it was chosen for")]
    fn test_exact_view_called_with_other_type_panics() {
        let view = exact_view::<u8>(TypeId::of::<u8>()).expect("a view of the exact type");
        let other: &dyn Any = &5u16;
        view(other);
    }
}
