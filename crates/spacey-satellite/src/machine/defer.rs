//! Deferring garbage collection while an embedder's own state is mid-change.
//!
//! An embedder traces the values its host objects hold from
//! [`HostObject::trace`](crate::machine::HostObject::trace) and from its
//! [embedder tracer](crate::machine::Scope::set_embedder_tracer). A host
//! object that keeps them behind a `RefCell` cannot be read while it is
//! mutably borrowed, and a host function that holds such a borrow can still
//! run script, which collects at its safepoints. [`DeferCollection`] holds
//! collection off for that window instead: while one is alive on a thread, no
//! context on that thread collects.

use std::cell::Cell;
use std::marker::PhantomData;

thread_local! {
    /// The number of [`DeferCollection`] guards alive on this thread.
    static DEFERRALS: Cell<usize> = const { Cell::new(0) };
}

/// Holds off garbage collection on this thread for as long as it lives.
///
/// While any guard is alive, no context on the thread collects: not at the
/// interpreter's safepoints, not under [`Context::set_gc_zeal`], not when the
/// heap passes its limit, and not on [`Scope::collect_garbage`]. Collection
/// resumes at the next collection point after the last guard drops. Guards
/// nest.
///
/// Memory is not freed meanwhile, so hold a guard only across the call that
/// needs it. The heap may pass its limit while collection is held off; the
/// limit is enforced again once it resumes.
///
/// A guard belongs to the thread that made it: it is neither `Send` nor
/// `Sync`.
///
/// [`Context::set_gc_zeal`]: crate::machine::Context::set_gc_zeal
/// [`Scope::collect_garbage`]: crate::machine::Scope::collect_garbage
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{Context, DeferCollection};
///
/// let mut cx = Context::new();
/// cx.scope(|s| {
///     let garbage = s.nested(|n| {
///         let o = n.new_object();
///         n.weak(o)
///     });
///     {
///         let _deferred = DeferCollection::new();
///         s.collect_garbage();
///         assert!(!garbage.is_cleared(), "nothing is collected while deferred");
///     }
///     s.collect_garbage();
///     assert!(garbage.is_cleared());
/// });
/// ```
///
/// It stays on its thread:
///
/// ```compile_fail
/// use spacey_satellite::machine::DeferCollection;
///
/// fn send<T: Send>(_: T) {}
/// send(DeferCollection::new());
/// ```
#[derive(Debug)]
#[must_use = "collection is held off only while the guard lives"]
pub struct DeferCollection {
    /// Keeps the guard `!Send` and `!Sync`: the count it holds is this
    /// thread's.
    _thread: PhantomData<*const ()>,
}

impl DeferCollection {
    /// Holds off collection on this thread until the guard drops.
    ///
    /// # Examples
    ///
    /// ```
    /// use spacey_satellite::machine::{DeferCollection, collection_deferred};
    ///
    /// assert!(!collection_deferred());
    /// let outer = DeferCollection::new();
    /// let inner = DeferCollection::new();
    /// drop(outer);
    /// assert!(collection_deferred(), "the inner guard still holds it off");
    /// drop(inner);
    /// assert!(!collection_deferred());
    /// ```
    pub fn new() -> Self {
        DEFERRALS.with(|count| count.set(count.get() + 1));
        DeferCollection {
            _thread: PhantomData,
        }
    }
}

impl Default for DeferCollection {
    fn default() -> Self {
        DeferCollection::new()
    }
}

impl Drop for DeferCollection {
    fn drop(&mut self) {
        DEFERRALS.with(|count| count.set(count.get() - 1));
    }
}

/// Whether a [`DeferCollection`] guard is alive on this thread.
///
/// # Examples
///
/// ```
/// use spacey_satellite::machine::{DeferCollection, collection_deferred};
///
/// assert!(!collection_deferred());
/// let _deferred = DeferCollection::new();
/// assert!(collection_deferred());
/// ```
pub fn collection_deferred() -> bool {
    DEFERRALS.with(|count| count.get() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Context, ScriptOrigin};

    const ORIGIN: ScriptOrigin<'static> = ScriptOrigin {
        name: "defer.js",
        line: 1,
    };

    #[test]
    fn test_default_defers_like_new() {
        assert!(!collection_deferred());
        let deferred = DeferCollection::default();
        assert!(collection_deferred());
        drop(deferred);
        assert!(!collection_deferred());
    }

    #[test]
    fn test_deferral_is_per_thread() {
        let _deferred = DeferCollection::new();
        let other = std::thread::spawn(collection_deferred)
            .join()
            .expect("the thread ran");
        assert!(!other, "another thread's guards do not count");
        assert!(collection_deferred());
    }

    #[test]
    fn test_safepoints_wait_for_the_last_guard() {
        let mut cx = Context::new();
        cx.set_gc_zeal(1);
        cx.scope(|s| {
            let garbage = s.nested(|n| {
                let o = n.new_object();
                n.weak(o)
            });
            {
                let _deferred = DeferCollection::new();
                // Every backward jump is a collection point under zeal 1.
                s.evaluate("for (var i = 0; i < 10; i++) {}", &ORIGIN)
                    .expect("the loop runs");
                assert!(!garbage.is_cleared(), "safepoints wait while deferred");
            }
            s.evaluate("for (var i = 0; i < 10; i++) {}", &ORIGIN)
                .expect("the loop runs");
            assert!(garbage.is_cleared(), "the next safepoint collects");
        });
    }

    #[test]
    fn test_heap_limit_waits_while_deferred() {
        let mut cx = Context::new();
        cx.scope(|s| {
            let deferred = DeferCollection::new();
            s.set_heap_limit(Some(1));
            // Over the limit, but collection is held off: the script is not
            // terminated for running out of memory.
            s.evaluate(
                "var kept = []; for (var i = 0; i < 100; i++) { kept.push({}); }",
                &ORIGIN,
            )
            .expect("the limit waits while deferred");
            drop(deferred);
            s.set_heap_limit(None);
        });
    }
}
