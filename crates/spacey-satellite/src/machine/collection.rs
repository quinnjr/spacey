//! The storage of the keyed collections (ES2015 23): `Map` and `Set`
//! entries in insertion order, and the ephemeron tables of `WeakMap` and
//! `WeakSet`. The built-ins over them are in
//! [`crate::machine::builtins::collection`].

use std::fmt;
use std::hash::{Hash, Hasher};

use rustc_hash::FxHashMap;

use crate::machine::heap::{Marks, Tracer};
use crate::machine::value::same_value;
use crate::machine::{Gc, Object, ObjectKind, Value};

/// Compaction waits for at least this many deleted entries.
const MIN_COMPACTION: usize = 16;

/// A key of a `Map` or `Set` index, compared by SameValueZero (with `-0`
/// stored as `+0`, SameValue is SameValueZero): strings and BigInts by
/// content, everything else by identity or (numbers) canonical bits.
#[derive(Clone, Copy, Debug)]
struct Key(Value);

impl PartialEq for Key {
    fn eq(&self, other: &Key) -> bool {
        same_value(self.0, other.0)
    }
}

impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        if let Some(s) = self.0.as_string() {
            s.code_units().hash(state);
        } else if let Some(b) = self.0.as_bigint_gc() {
            b.get().hash(state);
        } else {
            self.0.bits().hash(state);
        }
    }
}

/// A key as a `Map` or `Set` stores it: `-0` becomes `+0` (ES2015 23.1.3.9
/// step 6, 23.2.3.1 step 6).
pub(crate) fn normalize_key(key: Value) -> Value {
    // `-0 == 0`, so both zeros match.
    if key.as_number() == Some(0.0) {
        Value::number(0.0)
    } else {
        key
    }
}

/// The entries of a `Map` (a `Set` keeps its values as keys, with
/// `undefined` values).
#[derive(Default, Debug)]
pub(crate) struct MapData {
    /// The entries in insertion order; `None` where one was deleted.
    entries: Vec<Option<(Value, Value)>>,
    /// The position of each live key's entry.
    index: FxHashMap<Key, usize>,
    /// The iterators that have not finished, held weakly, whose positions
    /// move when the entries are compacted.
    iterators: Vec<Gc<Object>>,
}

impl MapData {
    /// The number of live entries.
    pub(crate) fn size(&self) -> usize {
        self.index.len()
    }

    /// The value stored for `key`, if it has an entry.
    pub(crate) fn get(&self, key: Value) -> Option<Value> {
        let &i = self.index.get(&Key(normalize_key(key)))?;
        self.entries[i].map(|(_, v)| v)
    }

    /// Whether `key` has an entry.
    pub(crate) fn has(&self, key: Value) -> bool {
        self.index.contains_key(&Key(normalize_key(key)))
    }

    /// Stores `value` for `key`: in its entry if it has one, otherwise in a
    /// new one at the end.
    pub(crate) fn set(&mut self, key: Value, value: Value) {
        let key = normalize_key(key);
        if let Some(&i) = self.index.get(&Key(key)) {
            self.entries[i] = Some((key, value));
            return;
        }
        self.index.insert(Key(key), self.entries.len());
        self.entries.push(Some((key, value)));
    }

    /// Deletes `key`'s entry; whether it had one.
    pub(crate) fn delete(&mut self, key: Value) -> bool {
        let Some(i) = self.index.remove(&Key(normalize_key(key))) else {
            return false;
        };
        self.entries[i] = None;
        let deleted = self.entries.len() - self.index.len();
        if deleted >= MIN_COMPACTION && deleted > self.index.len() {
            self.compact();
        }
        true
    }

    /// Deletes every entry. An iterator that has not finished sees the
    /// entries added afterwards (ES2015 23.1.3.1).
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.index.clear();
        for &iterator in &self.iterators {
            set_position(iterator, 0);
        }
    }

    /// Removes the deleted entries, moving the positions of the index and
    /// of the unfinished iterators to match.
    fn compact(&mut self) {
        // `before[i]`: how many live entries come before position `i`.
        let mut before = Vec::with_capacity(self.entries.len() + 1);
        let mut live = 0;
        for entry in &self.entries {
            before.push(live);
            live += usize::from(entry.is_some());
        }
        before.push(live);
        self.entries.retain(Option::is_some);
        for (i, entry) in self.entries.iter().enumerate() {
            let (key, _) = entry.expect("only live entries are left");
            self.index.insert(Key(key), i);
        }
        for &iterator in &self.iterators {
            let position = position_of(iterator).min(before.len() - 1);
            set_position(iterator, before[position]);
        }
    }

    /// The first live entry at or after `position`, with its position.
    pub(crate) fn next_entry(&self, position: usize) -> Option<(usize, Value, Value)> {
        self.entries
            .iter()
            .enumerate()
            .skip(position)
            .find_map(|(i, entry)| entry.map(|(k, v)| (i, k, v)))
    }

    /// Records an iterator that has not finished.
    pub(crate) fn add_iterator(&mut self, iterator: Gc<Object>) {
        self.iterators.push(iterator);
    }

    /// The number of unfinished iterators listed.
    #[cfg(test)]
    pub(crate) fn iterator_count(&self) -> usize {
        self.iterators.len()
    }

    /// Forgets an iterator that finished.
    pub(crate) fn remove_iterator(&mut self, iterator: Gc<Object>) {
        self.iterators.retain(|&i| i != iterator);
    }

    pub(crate) fn heap_size(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<Option<(Value, Value)>>()
            + self.index.capacity() * (std::mem::size_of::<(Key, usize)>() + 1)
            + self.iterators.capacity() * std::mem::size_of::<Gc<Object>>()
    }

    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        for (key, value) in self.entries.iter().flatten() {
            tracer.mark_value(*key);
            tracer.mark_value(*value);
        }
    }

    pub(crate) fn has_weak(&self) -> bool {
        !self.iterators.is_empty()
    }

    pub(crate) fn prune_weak(&mut self, marks: &Marks) {
        self.iterators.retain(|&i| marks.is_marked(i));
    }
}

/// The position of a `Map` or `Set` iterator.
fn position_of(iterator: Gc<Object>) -> usize {
    match &*iterator.kind() {
        ObjectKind::CollectionIterator(data) => data.position,
        _ => unreachable!("only collection iterators are listed"),
    }
}

/// Moves a `Map` or `Set` iterator to `position`.
fn set_position(iterator: Gc<Object>, position: usize) {
    if let ObjectKind::CollectionIterator(data) = &mut *iterator.kind_mut() {
        data.position = position;
    }
}

/// What a collection iterator yields (ES2015 23.1.5.1 kind).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IterationKind {
    Keys,
    Values,
    Entries,
}

/// A `Map` or `Set` iterator (ES2015 23.1.5, 23.2.5).
#[derive(Debug)]
pub(crate) struct CollectionIteratorData {
    /// The collection, until the iterator finishes.
    pub(crate) collection: Option<Gc<Object>>,
    /// The position of the next entry to look at.
    pub(crate) position: usize,
    pub(crate) kind: IterationKind,
    /// Whether it iterates a `Set` (whose iterators have their own
    /// prototype and `next`).
    pub(crate) set: bool,
}

/// The entries of a `WeakMap` or `WeakSet`: ephemerons keyed by the
/// object's identity, whose values live only while their keys do. A
/// `WeakSet` keeps `undefined` values.
#[derive(Default)]
pub(crate) struct WeakMapData {
    entries: FxHashMap<usize, (Gc<Object>, Value)>,
}

impl fmt::Debug for WeakMapData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakMapData")
            .field("entries", &self.entries.len())
            .finish()
    }
}

impl WeakMapData {
    /// The number of entries, including any whose key is unreachable but
    /// not yet collected.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn get(&self, key: Gc<Object>) -> Option<Value> {
        self.entries.get(&key.addr()).map(|&(_, v)| v)
    }

    pub(crate) fn has(&self, key: Gc<Object>) -> bool {
        self.entries.contains_key(&key.addr())
    }

    pub(crate) fn set(&mut self, key: Gc<Object>, value: Value) {
        self.entries.insert(key.addr(), (key, value));
    }

    pub(crate) fn delete(&mut self, key: Gc<Object>) -> bool {
        self.entries.remove(&key.addr()).is_some()
    }

    pub(crate) fn heap_size(&self) -> usize {
        self.entries.capacity() * (std::mem::size_of::<(usize, (Gc<Object>, Value))>() + 1)
    }

    pub(crate) fn has_weak(&self) -> bool {
        !self.entries.is_empty()
    }

    /// Marks the values whose keys are marked.
    pub(crate) fn trace_weak(&self, tracer: &mut Tracer) {
        for &(key, value) in self.entries.values() {
            if tracer.is_marked(key) {
                tracer.mark_value(value);
            }
        }
    }

    /// Drops the entries whose keys die. Their addresses are free for new
    /// objects only after the sweep, so no stale entry can match one.
    pub(crate) fn prune_weak(&mut self, marks: &Marks) {
        self.entries.retain(|_, &mut (key, _)| marks.is_marked(key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Heap, JsString};

    #[test]
    fn test_map_data_keys_compare_by_same_value_zero() {
        let mut heap = Heap::new();
        let a = Value::string(heap.alloc(JsString::from_str("k")));
        let b = Value::string(heap.alloc(JsString::from_str("k")));
        let mut map = MapData::default();
        map.set(a, Value::number(1.0));
        map.set(b, Value::number(2.0));
        map.set(Value::number(-0.0), Value::number(3.0));
        map.set(Value::number(f64::NAN), Value::number(4.0));
        assert_eq!(map.size(), 3);
        assert_eq!(map.get(a).and_then(Value::as_number), Some(2.0));
        assert_eq!(
            map.get(Value::number(0.0)).and_then(Value::as_number),
            Some(3.0)
        );
        assert!(map.has(Value::number(-f64::NAN)));
        assert!(map.delete(Value::number(0.0)));
        assert!(!map.delete(Value::number(0.0)));
        assert_eq!(map.size(), 2);
    }

    #[test]
    fn test_map_data_compacts_keeping_order() {
        let mut map = MapData::default();
        for i in 0..40 {
            map.set(Value::number(f64::from(i)), Value::number(f64::from(i)));
        }
        for i in 0..30 {
            assert!(map.delete(Value::number(f64::from(i))));
        }
        // Compacted once the deleted entries outnumbered the live ones.
        assert!(map.entries.len() < 40);
        let keys: Vec<f64> =
            std::iter::successors(map.next_entry(0), |&(i, _, _)| map.next_entry(i + 1))
                .filter_map(|(_, k, _)| k.as_number())
                .collect();
        assert_eq!(keys, (30..40).map(f64::from).collect::<Vec<_>>());
        assert_eq!(
            map.get(Value::number(35.0)).and_then(Value::as_number),
            Some(35.0)
        );
    }
}
