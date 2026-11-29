//! The volume's maps and sets, as ONE BTree type, `BTreeMap<(u64, u64), Val>` (the performance engineer's V3 trim,
//! 22 Nov 2026).
//!
//! A debug kernel carries one copy of alloc's BTree code per distinct (key, value) type, measured at about 67 KiB
//! each. afrifs used seven types (337 KiB of the kernel's +499 KiB); now every map and set shares one. A u64 key k is
//! stored as (k, 0); a value is a block's bytes or a number (`Val`). Each wrapper only ever stores its own variant, and
//! a lookup that met the other would answer "not there" (no panic path). The wrappers keep the call sites' names and
//! shapes (`get`, `insert`, `range`, `iter` giving `&u64`, ...), so the logic in lib.rs is unchanged.

use crate::Blk;
use alloc::collections::btree_map;
use alloc::collections::BTreeMap;
use core::ops::RangeBounds;

type Key = (u64, u64);

pub(crate) enum Val {
    B(Blk),
    N(u64),
}

impl Val {
    fn blk(&self) -> Option<&Blk> {
        match self {
            Val::B(b) => Some(b),
            Val::N(_) => None,
        }
    }
    fn blk_mut(&mut self) -> Option<&mut Blk> {
        match self {
            Val::B(b) => Some(b),
            Val::N(_) => None,
        }
    }
    fn into_blk(self) -> Option<Blk> {
        match self {
            Val::B(b) => Some(b),
            Val::N(_) => None,
        }
    }
    fn num(&self) -> Option<&u64> {
        match self {
            Val::N(n) => Some(n),
            Val::B(_) => None,
        }
    }
    fn into_num(self) -> Option<u64> {
        match self {
            Val::N(n) => Some(n),
            Val::B(_) => None,
        }
    }
}

type Tree = BTreeMap<Key, Val>;

/// A map from u64 to a block's bytes.
pub(crate) struct BlkMap(Tree);

impl BlkMap {
    pub(crate) fn new() -> Self {
        BlkMap(BTreeMap::new())
    }
    pub(crate) fn get(&self, k: &u64) -> Option<&Blk> {
        self.0.get(&(*k, 0)).and_then(Val::blk)
    }
    pub(crate) fn get_mut(&mut self, k: &u64) -> Option<&mut Blk> {
        self.0.get_mut(&(*k, 0)).and_then(Val::blk_mut)
    }
    pub(crate) fn contains_key(&self, k: &u64) -> bool {
        self.0.contains_key(&(*k, 0))
    }
    pub(crate) fn insert(&mut self, k: u64, v: Blk) -> Option<Blk> {
        self.0.insert((k, 0), Val::B(v)).and_then(Val::into_blk)
    }
    pub(crate) fn remove(&mut self, k: &u64) -> Option<Blk> {
        self.0.remove(&(*k, 0)).and_then(Val::into_blk)
    }
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(crate) fn clear(&mut self) {
        self.0.clear()
    }
    /// The keys in order.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &u64> {
        self.0.keys().map(|k| &k.0)
    }
    /// The entries in key order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&u64, &Blk)> {
        self.0.iter().filter_map(|(k, v)| v.blk().map(|b| (&k.0, b)))
    }
}

fn unkey_blk((k, v): (Key, Val)) -> Option<(u64, Blk)> {
    v.into_blk().map(|b| (k.0, b))
}

impl IntoIterator for BlkMap {
    type Item = (u64, Blk);
    type IntoIter = core::iter::FilterMap<btree_map::IntoIter<Key, Val>, fn((Key, Val)) -> Option<(u64, Blk)>>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter().filter_map(unkey_blk as fn((Key, Val)) -> Option<(u64, Blk)>)
    }
}

/// A map from a (u64, u64) pair to a block's bytes (the transaction's dirty data blocks, by inode and block index).
pub(crate) struct PairBlkMap(Tree);

impl PairBlkMap {
    pub(crate) fn new() -> Self {
        PairBlkMap(BTreeMap::new())
    }
    pub(crate) fn get(&self, k: &Key) -> Option<&Blk> {
        self.0.get(k).and_then(Val::blk)
    }
    pub(crate) fn contains_key(&self, k: &Key) -> bool {
        self.0.contains_key(k)
    }
    pub(crate) fn insert(&mut self, k: Key, v: Blk) -> Option<Blk> {
        self.0.insert(k, Val::B(v)).and_then(Val::into_blk)
    }
    pub(crate) fn remove(&mut self, k: &Key) -> Option<Blk> {
        self.0.remove(k).and_then(Val::into_blk)
    }
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(crate) fn keys(&self) -> impl Iterator<Item = &Key> {
        self.0.keys()
    }
    pub(crate) fn range<R: RangeBounds<Key>>(&self, r: R) -> impl Iterator<Item = (&Key, &Blk)> {
        self.0.range(r).filter_map(|(k, v)| v.blk().map(|b| (k, b)))
    }
}

/// A map from a (u64, u64) pair to a u64 (the blocks written early, by inode and block index).
pub(crate) struct PairNumMap(Tree);

impl PairNumMap {
    pub(crate) fn new() -> Self {
        PairNumMap(BTreeMap::new())
    }
    pub(crate) fn get(&self, k: &Key) -> Option<&u64> {
        self.0.get(k).and_then(Val::num)
    }
    pub(crate) fn insert(&mut self, k: Key, v: u64) -> Option<u64> {
        self.0.insert(k, Val::N(v)).and_then(Val::into_num)
    }
    pub(crate) fn remove(&mut self, k: &Key) -> Option<u64> {
        self.0.remove(k).and_then(Val::into_num)
    }
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(crate) fn range<R: RangeBounds<Key>>(&self, r: R) -> impl Iterator<Item = (&Key, &u64)> {
        self.0.range(r).filter_map(|(k, v)| v.num().map(|n| (k, n)))
    }
}

/// A map from u64 to u64.
pub(crate) struct NumMap(Tree);

impl NumMap {
    pub(crate) fn new() -> Self {
        NumMap(BTreeMap::new())
    }
    pub(crate) fn get(&self, k: &u64) -> Option<&u64> {
        self.0.get(&(*k, 0)).and_then(Val::num)
    }
    pub(crate) fn insert(&mut self, k: u64, v: u64) -> Option<u64> {
        self.0.insert((k, 0), Val::N(v)).and_then(Val::into_num)
    }
    pub(crate) fn remove(&mut self, k: &u64) -> Option<u64> {
        self.0.remove(&(*k, 0)).and_then(Val::into_num)
    }
}

/// A set of u64 (every value is N(0)).
pub(crate) struct U64Set(Tree);

impl U64Set {
    pub(crate) fn new() -> Self {
        U64Set(BTreeMap::new())
    }
    /// True when `k` was not in the set yet.
    pub(crate) fn insert(&mut self, k: u64) -> bool {
        self.0.insert((k, 0), Val::N(0)).is_none()
    }
    pub(crate) fn contains(&self, k: &u64) -> bool {
        self.0.contains_key(&(*k, 0))
    }
    /// True when `k` was in the set.
    pub(crate) fn remove(&mut self, k: &u64) -> bool {
        self.0.remove(&(*k, 0)).is_some()
    }
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(crate) fn clear(&mut self) {
        self.0.clear()
    }
    /// The members in order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &u64> {
        self.0.keys().map(|k| &k.0)
    }
}

impl FromIterator<u64> for U64Set {
    fn from_iter<I: IntoIterator<Item = u64>>(it: I) -> Self {
        let mut s = U64Set::new();
        for k in it {
            s.insert(k);
        }
        s
    }
}
