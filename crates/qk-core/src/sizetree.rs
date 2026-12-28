//! Incremental folder-size accounting. IO is confined to read_level/save/load.

mod persist;

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::dirsize::DirSize;

/// One directory's immediate files and same-device subdirectories.
#[derive(Debug)]
pub struct LevelRead {
    pub mtime: Option<SystemTime>,
    pub own_bytes: u64,
    pub subdirs: Vec<PathBuf>,
    pub unreadable: bool,
}

/// Reads a single level, never following entry symlinks or crossing devices.
/// The requested root itself may be a symlink, as with the original walk.
pub fn read_level(dir: &Path, device: u64) -> LevelRead {
    let metadata = std::fs::metadata(dir);
    let mut level = LevelRead {
        mtime: metadata.as_ref().ok().and_then(|md| md.modified().ok()),
        own_bytes: 0,
        subdirs: Vec::new(),
        unreadable: metadata.is_err(),
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => {
            level.unreadable = true;
            return level;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                level.unreadable = true;
                continue;
            }
        };
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                level.unreadable = true;
                continue;
            }
        };
        // file_type uses d_type where available and stats unknown types. A
        // directory still needs stat: d_type does not contain st_dev.
        if !kind.is_file() && !kind.is_dir() {
            continue;
        }
        match entry.metadata() {
            Ok(md) if md.is_dir() && md.dev() == device => level.subdirs.push(entry.path()),
            Ok(md) if md.is_file() => level.own_bytes = level.own_bytes.saturating_add(md.len()),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => level.unreadable = true,
        }
    }
    level
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Unread = 0,
    Read = 1,
    Stale = 2,
    Unverified = 3,
}

impl State {
    fn from_bits(bits: u8) -> Self {
        match bits & 0b11 {
            0 => Self::Unread,
            1 => Self::Read,
            2 => Self::Stale,
            _ => Self::Unverified,
        }
    }
}

const SLAB_SHIFT: usize = 14;
const SLAB_SIZE: usize = 1 << SLAB_SHIFT;
const SLAB_MASK: usize = SLAB_SIZE - 1;

const NAME_CHUNK_SHIFT: usize = 16;
const NAME_CHUNK_SIZE: usize = 1 << NAME_CHUNK_SHIFT;
const NAME_CHUNK_MASK: usize = NAME_CHUNK_SIZE - 1;
const NAME_OFF_MASK: u32 = 0x0FFF_FFFF;
const NAME_LEN_OVERFLOW: u8 = u8::MAX;

const INDEX_MASK: u32 = 0x00FF_FFFF;
const INDEX_NONE: u32 = 0x00FF_FFFF;
const INDEX_FREE: u32 = 0x00FF_FFFE;
const MAX_NODE_ID: u32 = INDEX_FREE - 1;

const CAPPED_OVERFLOW: u32 = 0x0FFF;
const WIDE_THRESHOLD: usize = 32;

const MTIME_NONE: i64 = i64::MIN;
const MTIME_EXT: i64 = i64::MIN + 1;
const MTIME_MIN_INLINE: i64 = i64::MIN + 2;

const FLAG_STATE_MASK: u8 = 0b0000_0011;
const FLAG_INCLUDED: u8 = 1 << 2;
const FLAG_UNREADABLE: u8 = 1 << 3;
const FLAG_VERIFY_READ: u8 = 1 << 4;
const FLAG_TOTAL_VALID: u8 = 1 << 5;
const FLAG_WIDE: u8 = 1 << 6;
const FLAG_SMALL_PENDING: u8 = 1 << 7;

/// Compact fixed-size node (40 bytes) stored inside chunked 16K-node slabs.
///
/// Layout of the four packed 32-bit words (`w0..w3`):
/// - `w0`: `parent:24` (`INDEX_NONE` = root, `INDEX_FREE` = free slot) | `flags:8`
/// - `w1`: `first_child:24` | `name_len:8` (`255` = stored in `long_names`)
/// - `w2`: `next_sibling:24` | `capped_lo:8`
/// - `w3`: `name_off:28` | `capped_hi:4` (`capped = 4095` = stored in `wide_capped`)
#[repr(C)]
struct CompactNode {
    own_bytes: u64,
    child_bytes: u64,
    mtime_ns: i64,
    w0: Cell<u32>,
    w1: u32,
    w2: u32,
    w3: u32,
}

const _: () = assert!(std::mem::size_of::<CompactNode>() == 40);

impl CompactNode {
    fn new(parent: Option<u32>, name_off: u32, name_len: u8, included: bool) -> Self {
        let p = parent.unwrap_or(INDEX_NONE);
        debug_assert!(p <= INDEX_NONE);
        let flags = (State::Unread as u8) | if included { FLAG_INCLUDED } else { 0 };
        Self {
            own_bytes: 0,
            child_bytes: 0,
            mtime_ns: MTIME_NONE,
            w0: Cell::new((p & INDEX_MASK) | (u32::from(flags) << 24)),
            w1: (INDEX_NONE & INDEX_MASK) | (u32::from(name_len) << 24),
            w2: INDEX_NONE & INDEX_MASK,
            w3: name_off & NAME_OFF_MASK,
        }
    }

    fn is_live(&self) -> bool {
        (self.w0.get() & INDEX_MASK) != INDEX_FREE
    }

    fn mark_free(&self) {
        self.w0.set(INDEX_FREE);
    }

    fn parent(&self) -> Option<u32> {
        let p = self.w0.get() & INDEX_MASK;
        (p != INDEX_NONE && p != INDEX_FREE).then_some(p)
    }

    fn flags(&self) -> u8 {
        (self.w0.get() >> 24) as u8
    }

    fn set_flags_bits(&self, flags: u8) {
        let cur = self.w0.get() & INDEX_MASK;
        self.w0.set(cur | (u32::from(flags) << 24));
    }

    fn state(&self) -> State {
        State::from_bits(self.flags() & FLAG_STATE_MASK)
    }

    fn set_state(&self, state: State) {
        let flags = (self.flags() & !FLAG_STATE_MASK) | (state as u8);
        self.set_flags_bits(flags);
    }

    fn flag(&self, mask: u8) -> bool {
        self.flags() & mask != 0
    }

    fn set_flag(&self, mask: u8, on: bool) {
        let flags = if on { self.flags() | mask } else { self.flags() & !mask };
        self.set_flags_bits(flags);
    }

    fn included(&self) -> bool {
        self.flag(FLAG_INCLUDED)
    }

    fn set_included(&self, on: bool) {
        self.set_flag(FLAG_INCLUDED, on);
    }

    fn unreadable(&self) -> bool {
        self.flag(FLAG_UNREADABLE)
    }

    fn set_unreadable(&self, on: bool) {
        self.set_flag(FLAG_UNREADABLE, on);
    }

    fn verification_read(&self) -> bool {
        self.flag(FLAG_VERIFY_READ)
    }

    fn set_verification_read(&self, on: bool) {
        self.set_flag(FLAG_VERIFY_READ, on);
    }

    #[cfg(test)]
    fn total_valid(&self) -> bool {
        self.flag(FLAG_TOTAL_VALID)
    }

    fn set_total_valid(&self, on: bool) {
        self.set_flag(FLAG_TOTAL_VALID, on);
    }

    fn wide(&self) -> bool {
        self.flag(FLAG_WIDE)
    }

    fn set_wide(&self, on: bool) {
        self.set_flag(FLAG_WIDE, on);
    }

    fn small_pending(&self) -> bool {
        self.flag(FLAG_SMALL_PENDING)
    }

    fn set_small_pending(&self, on: bool) {
        self.set_flag(FLAG_SMALL_PENDING, on);
    }

    fn first_child(&self) -> Option<u32> {
        let c = self.w1 & INDEX_MASK;
        (c != INDEX_NONE).then_some(c)
    }

    fn set_first_child(&mut self, child: Option<u32>) {
        let c = child.unwrap_or(INDEX_NONE);
        debug_assert!(c <= INDEX_NONE);
        self.w1 = (self.w1 & !INDEX_MASK) | (c & INDEX_MASK);
    }

    fn name_len(&self) -> u8 {
        (self.w1 >> 24) as u8
    }

    fn next_sibling(&self) -> Option<u32> {
        let s = self.w2 & INDEX_MASK;
        (s != INDEX_NONE).then_some(s)
    }

    fn set_next_sibling(&mut self, sib: Option<u32>) {
        let s = sib.unwrap_or(INDEX_NONE);
        debug_assert!(s <= INDEX_NONE);
        self.w2 = (self.w2 & !INDEX_MASK) | (s & INDEX_MASK);
    }

    fn name_off(&self) -> u32 {
        self.w3 & NAME_OFF_MASK
    }

    fn capped_inline(&self) -> u32 {
        let lo = self.w2 >> 24;
        let hi = self.w3 >> 28;
        lo | (hi << 8)
    }

    fn set_capped_inline(&mut self, value: u32) {
        debug_assert!(value <= CAPPED_OVERFLOW);
        let lo = value & 0xFF;
        let hi = (value >> 8) & 0x0F;
        self.w2 = (self.w2 & INDEX_MASK) | (lo << 24);
        self.w3 = (self.w3 & NAME_OFF_MASK) | (hi << 28);
    }
}

#[derive(Default)]
struct NamePool {
    chunks: Vec<Vec<u8>>,
    live_bytes: usize,
}

impl NamePool {
    fn push(&mut self, bytes: &[u8]) -> Option<u32> {
        if bytes.len() > NAME_CHUNK_SIZE {
            return None;
        }
        let need_new = self
            .chunks
            .last()
            .is_none_or(|chunk| chunk.len() + bytes.len() > NAME_CHUNK_SIZE);
        if need_new {
            self.chunks.push(Vec::with_capacity(NAME_CHUNK_SIZE));
        }
        let chunk_idx = self.chunks.len() - 1;
        let chunk = &mut self.chunks[chunk_idx];
        let in_chunk = chunk.len();
        let combined = (chunk_idx << NAME_CHUNK_SHIFT) | in_chunk;
        let off = u32::try_from(combined).ok().filter(|&v| v <= NAME_OFF_MASK)?;
        chunk.extend_from_slice(bytes);
        self.live_bytes += bytes.len();
        Some(off)
    }

    fn slice(&self, off: u32, len: usize) -> &[u8] {
        let chunk_idx = (off as usize) >> NAME_CHUNK_SHIFT;
        let in_chunk = (off as usize) & NAME_CHUNK_MASK;
        &self.chunks[chunk_idx][in_chunk..in_chunk + len]
    }

    fn total_bytes(&self) -> usize {
        self.chunks.iter().map(Vec::len).sum()
    }

    fn dead_bytes(&self) -> usize {
        self.total_bytes().saturating_sub(self.live_bytes)
    }

    fn release(&mut self, len: usize) {
        self.live_bytes = self.live_bytes.saturating_sub(len);
    }
}

#[derive(Clone, Copy)]
struct Summary {
    bytes: u64,
    capped: bool,
    pending: bool,
}

#[cfg(test)]
struct TestNodeView {
    state: State,
    total: Cell<Option<DirSize>>,
}

/// An arena with explicit save/load IO. Paths use a parent index and packed Unix
/// name bytes; freed slots are reused, so repeated refreshes do not grow forever.
#[derive(Default)]
pub struct SizeTree {
    slabs: Vec<Vec<CompactNode>>,
    free: Vec<u32>,
    roots: Vec<u32>,
    names: NamePool,
    long_names: HashMap<u32, Box<[u8]>>,
    ext_mtime: HashMap<u32, SystemTime>,
    frozen_totals: HashMap<u32, DirSize>,
    wide_children: HashMap<u32, Vec<u32>>,
    wide_pending: HashMap<u32, BTreeSet<u32>>,
    wide_capped: HashMap<u32, u32>,
    wide_child_bytes: HashMap<u32, u128>,
    #[cfg(test)]
    visits: Cell<usize>,
}

enum PendingCursor<'a> {
    Small(Option<u32>),
    Wide(std::collections::btree_set::Iter<'a, u32>),
}

impl SizeTree {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces this level, retaining already measured children by name.
    pub fn apply(&mut self, dir: &Path, read: LevelRead) {
        let id = self.ensure(dir);
        let before = self.summary(id);
        let existing = self.take_children(id);
        let mut old: HashMap<OsString, u32> = existing
            .into_iter()
            .map(|child| (OsString::from_vec(self.name_bytes(child).to_vec()), child))
            .collect();
        let mut children = Vec::new();
        let mut seen = HashSet::new();
        for path in read.subdirs {
            // Only direct children belong to a LevelRead; reject malformed
            // records and duplicates instead of creating cycles or double sums.
            if path.parent() != Some(dir) {
                continue;
            }
            let Some(name) = path.file_name() else {
                continue;
            };
            if !seen.insert(name.to_os_string()) {
                continue;
            }
            let child = old
                .remove(name)
                .unwrap_or_else(|| self.allocate(Some(id), name.as_bytes(), true));
            self.slot_mut(child).set_included(true);
            children.push(child);
        }
        for removed in old.into_values() {
            if self.slot(removed).included() {
                self.remove_subtree(removed);
            } else {
                // A separately requested link/mount is not owned by this read.
                children.push(removed);
            }
        }
        children.sort_unstable_by(|&a, &b| self.name_bytes(a).cmp(self.name_bytes(b)));
        let mut child_bytes: u128 = 0;
        let mut capped_children: u32 = 0;
        let mut pending_list = Vec::new();
        for &child in &children {
            if !self.slot(child).included() {
                continue;
            }
            let summary = self.summary(child);
            child_bytes += u128::from(summary.bytes);
            capped_children += u32::from(summary.capped);
            if summary.pending {
                pending_list.push(child);
            }
        }
        self.install_children(id, children, &pending_list);
        self.set_child_bytes(id, child_bytes);
        self.set_capped_children(id, capped_children);
        self.set_mtime(id, read.mtime);
        let node = self.slot_mut(id);
        node.own_bytes = read.own_bytes;
        node.set_unreadable(read.unreadable);
        node.set_state(State::Read);
        node.set_verification_read(false);
        node.set_total_valid(false);
        self.frozen_totals.remove(&id);
        self.propagate(id, before, true);
    }

    /// Pending levels give a lower bound. Stale levels retain their last total
    /// until apply supplies a replacement, including its previous capped flag.
    pub fn get(&self, dir: &Path) -> Option<DirSize> {
        self.find(dir).map(|id| self.total(id))
    }

    /// `path` is the changed entry, even if it has since been deleted. Directory
    /// identity comes from the arena; this method never stats the filesystem.
    pub fn invalidate(&mut self, path: &Path) {
        let own = self.find(path);
        let parent = path.parent().and_then(|parent| self.find(parent));
        // Preserve a directory and its containing folder before either changes.
        // Ancestor aggregates still receive deltas while Stale displays its last
        // value, until that particular level is reapplied.
        for id in [parent, own].into_iter().flatten() {
            let before = self.summary(id);
            self.mark_stale(id);
            self.propagate(id, before, false);
        }
    }

    /// Last stamp of a known level, including a known but unreadable level
    /// whose metadata returned no stamp. This accessor never touches disk.
    pub fn level_mtime(&self, dir: &Path) -> Option<Option<SystemTime>> {
        self.find(dir).map(|id| self.get_mtime(id))
    }

    /// Pending saved levels require stat before read_dir, including levels
    /// adopted later from an independently measured subtree.
    pub fn is_unverified(&self, dir: &Path) -> bool {
        self.find(dir)
            .is_some_and(|id| self.slot(id).state() == State::Unverified)
    }

    /// Mtime validation already identifies the changed directory itself. Unlike
    /// entry invalidation, it must not force a reread of its unchanged parent.
    pub fn invalidate_level(&mut self, dir: &Path) {
        let Some(id) = self.find(dir) else { return };
        let before = self.summary(id);
        self.mark_stale(id);
        self.propagate(id, before, false);
    }

    /// Called only after the worker has checked this level's saved mtime.
    /// Unchanged complete levels need no read_dir; incomplete snapshots do.
    pub fn verify_level(&mut self, dir: &Path) {
        let Some(id) = self.find(dir) else { return };
        if self.slot(id).state() != State::Unverified {
            return;
        }
        if self.slot(id).verification_read() {
            self.invalidate_level(dir);
        } else {
            let before = self.summary(id);
            self.frozen_totals.remove(&id);
            let node = self.slot_mut(id);
            node.set_state(State::Read);
            node.set_total_valid(false);
            self.propagate(id, before, true);
        }
    }

    /// Drops the whole subtree. A known parent must rediscover the forgotten
    /// entry before it can claim an exact total again.
    pub fn forget(&mut self, dir: &Path) {
        let Some(id) = self.find(dir) else { return };
        if let Some(parent) = self.slot(id).parent() {
            let before = self.summary(parent);
            let child = self.summary(id);
            let included = self.slot(id).included();
            self.mark_stale(parent);
            self.detach_child(parent, id);
            if included {
                let next_bytes = self.get_child_bytes(parent) - u128::from(child.bytes);
                self.set_child_bytes(parent, next_bytes);
                let next_capped = self.get_capped_children(parent) - u32::from(child.capped);
                self.set_capped_children(parent, next_capped);
                self.remove_pending_child(parent, id);
            }
            self.propagate(parent, before, false);
        } else {
            self.roots.retain(|&root| root != id);
        }
        self.remove_subtree(id);
    }

    /// Visits each requested subtree in priority order, breadth first within
    /// that subtree. Unknown roots themselves need a first read.
    pub fn next_reads(&self, roots: &[PathBuf], max: usize) -> Vec<PathBuf> {
        let mut reads = Vec::new();
        let mut visited = HashSet::new();
        let mut unknown = HashSet::new();
        if max == 0 {
            return reads;
        }
        for root in roots {
            let Some(id) = self.find(root) else {
                if unknown.insert(root) {
                    reads.push(root.clone());
                    if reads.len() == max {
                        return reads;
                    }
                }
                continue;
            };
            let mut current = Some(id);
            let mut queue: VecDeque<PendingCursor<'_>> = VecDeque::new();
            while let Some(id) = current {
                if visited.insert(id) {
                    let node = self.slot(id);
                    if node.state() != State::Read {
                        reads.push(self.path(id));
                        if reads.len() == max {
                            return reads;
                        }
                    }
                    if node.wide() {
                        if let Some(pending) = self.wide_pending.get(&id) {
                            queue.push_back(PendingCursor::Wide(pending.iter()));
                        }
                    } else if node.small_pending() {
                        queue.push_back(PendingCursor::Small(node.first_child()));
                    }
                }
                current = loop {
                    let Some(front) = queue.front_mut() else {
                        break None;
                    };
                    let next = match front {
                        PendingCursor::Wide(iter) => iter.next().copied(),
                        PendingCursor::Small(cursor) => {
                            let mut found = None;
                            while let Some(cid) = *cursor {
                                let child = self.slot(cid);
                                *cursor = child.next_sibling();
                                if child.included() && self.is_pending_subtree(cid) {
                                    found = Some(cid);
                                    break;
                                }
                            }
                            found
                        }
                    };
                    if let Some(next) = next {
                        break Some(next);
                    }
                    queue.pop_front();
                };
            }
        }
        reads
    }

    /// Returns every included directory, including unread children, for mtime
    /// validation by the caller. No filesystem access occurs here.
    pub fn dirs_under(&self, root: &Path) -> Vec<(PathBuf, Option<SystemTime>)> {
        let Some(id) = self.find(root) else {
            return Vec::new();
        };
        let mut dirs = Vec::new();
        let mut queue = VecDeque::from([id]);
        while let Some(id) = queue.pop_front() {
            dirs.push((self.path(id), self.get_mtime(id)));
            self.for_each_child(id, |child| {
                if self.slot(child).included() {
                    queue.push_back(child);
                }
            });
        }
        dirs
    }

    fn slot_len(&self) -> usize {
        self.slabs.iter().map(Vec::len).sum()
    }

    fn slot(&self, id: u32) -> &CompactNode {
        #[cfg(test)]
        self.visits.set(self.visits.get() + 1);
        let idx = id as usize;
        let node = &self.slabs[idx >> SLAB_SHIFT][idx & SLAB_MASK];
        debug_assert!(node.is_live(), "live arena node");
        node
    }

    fn slot_mut(&mut self, id: u32) -> &mut CompactNode {
        let idx = id as usize;
        let node = &mut self.slabs[idx >> SLAB_SHIFT][idx & SLAB_MASK];
        debug_assert!(node.is_live(), "live arena node");
        node
    }

    #[cfg(test)]
    fn node(&self, id: u32) -> TestNodeView {
        let node = self.slot(id);
        let cached = if matches!(node.state(), State::Stale | State::Unverified) {
            self.frozen_totals.get(&id).copied()
        } else if node.total_valid() {
            Some(self.compute_total(id))
        } else {
            None
        };
        TestNodeView {
            state: node.state(),
            total: Cell::new(cached),
        }
    }

    fn allocate(&mut self, parent: Option<u32>, name: &[u8], included: bool) -> u32 {
        let id = if let Some(id) = self.free.pop() {
            id
        } else {
            let total = self.slot_len();
            assert!(total <= MAX_NODE_ID as usize, "SizeTree node limit exceeded");
            if self.slabs.last().is_none_or(|slab| slab.len() == SLAB_SIZE) {
                self.slabs.push(Vec::with_capacity(SLAB_SIZE));
            }
            self.slabs
                .last_mut()
                .unwrap()
                .push(CompactNode::new(parent, 0, 0, included));
            total as u32
        };
        let (name_off, name_len) = self.alloc_name_entry(id, name);
        let idx = id as usize;
        self.slabs[idx >> SLAB_SHIFT][idx & SLAB_MASK] =
            CompactNode::new(parent, name_off, name_len, included);
        id
    }

    fn alloc_name_entry(&mut self, id: u32, name: &[u8]) -> (u32, u8) {
        match u8::try_from(name.len()) {
            Ok(len) if len < NAME_LEN_OVERFLOW => match self.names.push(name) {
                Some(off) => (off, len),
                None => {
                    self.long_names.insert(id, name.to_vec().into_boxed_slice());
                    (0, NAME_LEN_OVERFLOW)
                }
            },
            _ => {
                self.long_names.insert(id, name.to_vec().into_boxed_slice());
                (0, NAME_LEN_OVERFLOW)
            }
        }
    }

    fn name_bytes(&self, id: u32) -> &[u8] {
        let node = self.slot(id);
        let len = node.name_len();
        if len == NAME_LEN_OVERFLOW {
            &self.long_names[&id]
        } else {
            self.names.slice(node.name_off(), len as usize)
        }
    }

    fn get_mtime(&self, id: u32) -> Option<SystemTime> {
        match self.slot(id).mtime_ns {
            MTIME_NONE => None,
            MTIME_EXT => self.ext_mtime.get(&id).copied(),
            ns if ns >= 0 => {
                let u = ns as u64;
                Some(SystemTime::UNIX_EPOCH + Duration::new(u / 1_000_000_000, (u % 1_000_000_000) as u32))
            }
            ns => {
                let u = ns.unsigned_abs();
                Some(SystemTime::UNIX_EPOCH - Duration::new(u / 1_000_000_000, (u % 1_000_000_000) as u32))
            }
        }
    }

    fn set_mtime(&mut self, id: u32, mtime: Option<SystemTime>) {
        let Some(time) = mtime else {
            self.ext_mtime.remove(&id);
            self.slot_mut(id).mtime_ns = MTIME_NONE;
            return;
        };
        let ns: i128 = match time.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(d) => i128::from(d.as_secs()) * 1_000_000_000 + i128::from(d.subsec_nanos()),
            Err(err) => {
                let d = err.duration();
                -(i128::from(d.as_secs()) * 1_000_000_000 + i128::from(d.subsec_nanos()))
            }
        };
        if ns >= i128::from(MTIME_MIN_INLINE) && ns <= i128::from(i64::MAX) {
            self.ext_mtime.remove(&id);
            self.slot_mut(id).mtime_ns = ns as i64;
        } else {
            self.ext_mtime.insert(id, time);
            self.slot_mut(id).mtime_ns = MTIME_EXT;
        }
    }

    fn get_child_bytes(&self, id: u32) -> u128 {
        self.wide_child_bytes
            .get(&id)
            .copied()
            .unwrap_or_else(|| u128::from(self.slot(id).child_bytes))
    }

    fn set_child_bytes(&mut self, id: u32, bytes: u128) {
        if let Ok(small) = u64::try_from(bytes) {
            self.wide_child_bytes.remove(&id);
            self.slot_mut(id).child_bytes = small;
        } else {
            self.slot_mut(id).child_bytes = u64::MAX;
            self.wide_child_bytes.insert(id, bytes);
        }
    }

    fn get_capped_children(&self, id: u32) -> u32 {
        let inline = self.slot(id).capped_inline();
        if inline == CAPPED_OVERFLOW {
            self.wide_capped.get(&id).copied().unwrap_or(CAPPED_OVERFLOW)
        } else {
            inline
        }
    }

    fn set_capped_children(&mut self, id: u32, count: u32) {
        if count < CAPPED_OVERFLOW {
            self.wide_capped.remove(&id);
            self.slot_mut(id).set_capped_inline(count);
        } else {
            self.slot_mut(id).set_capped_inline(CAPPED_OVERFLOW);
            self.wide_capped.insert(id, count);
        }
    }

    fn for_each_child(&self, id: u32, mut f: impl FnMut(u32)) {
        if self.slot(id).wide() {
            if let Some(children) = self.wide_children.get(&id) {
                for &child in children {
                    f(child);
                }
            }
        } else {
            let mut cur = self.slot(id).first_child();
            while let Some(child) = cur {
                f(child);
                cur = self.slot(child).next_sibling();
            }
        }
    }

    fn find_child(&self, parent: u32, name: &[u8]) -> Option<u32> {
        if self.slot(parent).wide() {
            let children = self.wide_children.get(&parent)?;
            let idx = children
                .binary_search_by(|&child| self.name_bytes(child).cmp(name))
                .ok()?;
            return Some(children[idx]);
        }
        let mut cur = self.slot(parent).first_child();
        while let Some(child) = cur {
            match self.name_bytes(child).cmp(name) {
                std::cmp::Ordering::Less => cur = self.slot(child).next_sibling(),
                std::cmp::Ordering::Equal => return Some(child),
                std::cmp::Ordering::Greater => return None,
            }
        }
        None
    }

    fn insert_child_sorted(&mut self, parent: u32, child: u32) {
        if self.slot(parent).wide() {
            let name = self.name_bytes(child).to_vec();
            let pos = {
                let children = self.wide_children.get(&parent).expect("wide children present");
                children
                    .binary_search_by(|&c| self.name_bytes(c).cmp(name.as_slice()))
                    .unwrap_err()
            };
            self.wide_children.get_mut(&parent).unwrap().insert(pos, child);
            return;
        }
        // Check if inserting crosses WIDE_THRESHOLD; walk to find position & count.
        let name = self.name_bytes(child).to_vec();
        let mut count = 0usize;
        let mut prev: Option<u32> = None;
        let mut insert_after: Option<u32> = None;
        let mut found_pos = false;
        let mut cur = self.slot(parent).first_child();
        while let Some(c) = cur {
            count += 1;
            if !found_pos && self.name_bytes(c).cmp(name.as_slice()) == std::cmp::Ordering::Greater {
                insert_after = prev;
                found_pos = true;
            }
            prev = Some(c);
            cur = self.slot(c).next_sibling();
        }
        if !found_pos {
            insert_after = prev;
        }
        if count + 1 > WIDE_THRESHOLD {
            let mut list = self.take_children(parent);
            let pos = list
                .binary_search_by(|&c| self.name_bytes(c).cmp(name.as_slice()))
                .unwrap_err();
            list.insert(pos, child);
            let pending = self.collect_pending_list(&list);
            self.install_children(parent, list, &pending);
            return;
        }
        match insert_after {
            None => {
                let first = self.slot(parent).first_child();
                self.slot_mut(child).set_next_sibling(first);
                self.slot_mut(parent).set_first_child(Some(child));
            }
            Some(prev_id) => {
                let next = self.slot(prev_id).next_sibling();
                self.slot_mut(child).set_next_sibling(next);
                self.slot_mut(prev_id).set_next_sibling(Some(child));
            }
        }
    }

    fn take_children(&mut self, parent: u32) -> Vec<u32> {
        self.wide_pending.remove(&parent);
        if self.slot(parent).wide() {
            self.slot_mut(parent).set_wide(false);
            self.wide_children.remove(&parent).unwrap_or_default()
        } else {
            self.slot_mut(parent).set_small_pending(false);
            let mut out = Vec::new();
            let mut cur = self.slot(parent).first_child();
            self.slot_mut(parent).set_first_child(None);
            while let Some(child) = cur {
                let next = self.slot(child).next_sibling();
                self.slot_mut(child).set_next_sibling(None);
                out.push(child);
                cur = next;
            }
            out
        }
    }

    fn install_children(&mut self, parent: u32, children: Vec<u32>, pending: &[u32]) {
        self.wide_children.remove(&parent);
        self.wide_pending.remove(&parent);
        if children.len() > WIDE_THRESHOLD {
            self.wide_children.insert(parent, children);
            if !pending.is_empty() {
                self.wide_pending.insert(parent, pending.iter().copied().collect());
            }
            let node = self.slot_mut(parent);
            node.set_wide(true);
            node.set_first_child(None);
            node.set_small_pending(false);
        } else {
            let mut next = None;
            for &child in children.iter().rev() {
                self.slot_mut(child).set_next_sibling(next);
                next = Some(child);
            }
            let node = self.slot_mut(parent);
            node.set_wide(false);
            node.set_first_child(next);
            node.set_small_pending(!pending.is_empty());
        }
    }

    fn collect_pending_list(&self, children: &[u32]) -> Vec<u32> {
        children
            .iter()
            .copied()
            .filter(|&c| self.slot(c).included() && self.is_pending_subtree(c))
            .collect()
    }

    fn detach_child(&mut self, parent: u32, target: u32) {
        if self.slot(parent).wide() {
            if let Some(children) = self.wide_children.get_mut(&parent) {
                children.retain(|&c| c != target);
            }
        } else {
            let mut prev: Option<u32> = None;
            let mut cur = self.slot(parent).first_child();
            while let Some(c) = cur {
                let next = self.slot(c).next_sibling();
                if c == target {
                    match prev {
                        None => self.slot_mut(parent).set_first_child(next),
                        Some(prev_id) => self.slot_mut(prev_id).set_next_sibling(next),
                    }
                    self.slot_mut(target).set_next_sibling(None);
                    break;
                }
                prev = Some(c);
                cur = next;
            }
        }
    }

    fn is_pending_subtree(&self, id: u32) -> bool {
        let node = self.slot(id);
        node.state() != State::Read || self.has_pending_children(id)
    }

    fn has_pending_children(&self, id: u32) -> bool {
        let node = self.slot(id);
        if node.wide() {
            self.wide_pending.get(&id).is_some_and(|s| !s.is_empty())
        } else {
            node.small_pending()
        }
    }

    fn add_pending_child(&mut self, parent: u32, child: u32) {
        if self.slot(parent).wide() {
            self.wide_pending.entry(parent).or_default().insert(child);
        } else {
            self.slot_mut(parent).set_small_pending(true);
        }
    }

    fn remove_pending_child(&mut self, parent: u32, child: u32) {
        if self.slot(parent).wide() {
            if let Some(set) = self.wide_pending.get_mut(&parent) {
                set.remove(&child);
                if set.is_empty() {
                    self.wide_pending.remove(&parent);
                }
            }
        } else if self.slot(parent).small_pending() {
            let mut any = false;
            let mut cur = self.slot(parent).first_child();
            while let Some(c) = cur {
                let slot = self.slot(c);
                if slot.included() && self.is_pending_subtree(c) {
                    any = true;
                    break;
                }
                cur = slot.next_sibling();
            }
            self.slot_mut(parent).set_small_pending(any);
        }
    }

    fn parts(path: &Path) -> impl Iterator<Item = OsString> + '_ {
        // Keep relative and absolute trees separate, without canonicalizing or
        // following symlinks. ParentDir remains literal for the same reason.
        std::iter::once(OsString::from(if path.is_absolute() { "/" } else { "." })).chain(
            path.components().filter_map(|component| match component {
                Component::RootDir | Component::CurDir => None,
                other => Some(other.as_os_str().to_os_string()),
            }),
        )
    }

    fn find(&self, path: &Path) -> Option<u32> {
        let mut parts = Self::parts(path);
        let root = parts.next()?;
        let mut id = self
            .roots
            .iter()
            .copied()
            .find(|&id| self.name_bytes(id) == root.as_bytes())?;
        for part in parts {
            id = self.find_child(id, part.as_bytes())?;
        }
        Some(id)
    }

    fn ensure(&mut self, path: &Path) -> u32 {
        let mut parts = Self::parts(path);
        let anchor = parts.next().expect("every path has an anchor");
        let mut id = if let Some(id) = self
            .roots
            .iter()
            .copied()
            .find(|&id| self.name_bytes(id) == anchor.as_bytes())
        {
            id
        } else {
            let id = self.allocate(None, anchor.as_bytes(), false);
            self.roots.push(id);
            id
        };
        for part in parts {
            if let Some(child) = self.find_child(id, part.as_bytes()) {
                id = child;
            } else {
                // Membership is confirmed only by the parent's LevelRead.
                // An explicitly requested path may be a link or a mount,
                // even when its containing folder has not been read yet.
                let child = self.allocate(Some(id), part.as_bytes(), false);
                self.insert_child_sorted(id, child);
                id = child;
            }
        }
        id
    }

    fn path(&self, mut id: u32) -> PathBuf {
        let mut parts = Vec::new();
        loop {
            parts.push(OsStr::from_bytes(self.name_bytes(id)));
            match self.slot(id).parent() {
                Some(parent) => id = parent,
                None => break,
            }
        }
        parts.into_iter().rev().collect()
    }

    fn compute_total(&self, id: u32) -> DirSize {
        let node = self.slot(id);
        let child_bytes = self.get_child_bytes(id);
        let capped = node.state() != State::Read
            || node.unreadable()
            || self.get_capped_children(id) != 0;
        DirSize {
            bytes: (u128::from(node.own_bytes) + child_bytes).min(u128::from(u64::MAX)) as u64,
            capped,
        }
    }

    fn total(&self, id: u32) -> DirSize {
        let node = self.slot(id);
        if matches!(node.state(), State::Stale | State::Unverified) {
            if let Some(&frozen) = self.frozen_totals.get(&id) {
                return frozen;
            }
        }
        let total = self.compute_total(id);
        node.set_total_valid(true);
        total
    }

    fn mark_stale(&mut self, id: u32) {
        let state = self.slot(id).state();
        if !matches!(state, State::Stale | State::Unverified) {
            let cur = self.total(id);
            self.frozen_totals.insert(id, cur);
        }
        let node = self.slot_mut(id);
        node.set_state(State::Stale);
        node.set_total_valid(true);
    }

    fn summary(&self, id: u32) -> Summary {
        let size = self.total(id);
        let node = self.slot(id);
        Summary {
            bytes: size.bytes,
            capped: size.capped || matches!(node.state(), State::Unread | State::Stale),
            pending: node.state() != State::Read || self.has_pending_children(id),
        }
    }

    /// Updates each ancestor by a single child's delta, without scanning any
    /// siblings. Invalidation leaves ancestor caches empty; apply fills them.
    fn propagate(&mut self, mut id: u32, mut before: Summary, cache: bool) {
        let start = id;
        loop {
            let after = self.summary(id);
            let child = self.slot(id);
            let Some(parent) = child.parent().filter(|_| child.included()) else {
                break;
            };
            let previous_parent = self.summary(parent);
            let next_bytes =
                self.get_child_bytes(parent) - u128::from(before.bytes) + u128::from(after.bytes);
            self.set_child_bytes(parent, next_bytes);
            let next_capped =
                self.get_capped_children(parent) - u32::from(before.capped) + u32::from(after.capped);
            self.set_capped_children(parent, next_capped);
            if after.pending {
                self.add_pending_child(parent, id);
            } else {
                self.remove_pending_child(parent, id);
            }
            let pnode = self.slot(parent);
            if !matches!(pnode.state(), State::Stale | State::Unverified) {
                pnode.set_total_valid(false);
            }
            id = parent;
            before = previous_parent;
        }
        if !cache {
            // summary() materializes totals while forwarding deltas. Clear only
            // ancestors afterwards, leaving each Stale node's display intact.
            let mut current = start;
            while self.slot(current).included() {
                let Some(parent) = self.slot(current).parent() else {
                    break;
                };
                let pnode = self.slot(parent);
                if !matches!(pnode.state(), State::Stale | State::Unverified) {
                    pnode.set_total_valid(false);
                }
                current = parent;
            }
        }
    }

    fn remove_subtree(&mut self, id: u32) {
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            for child in self.take_children(id) {
                pending.push(child);
            }
            let len = self.slot(id).name_len();
            if len < NAME_LEN_OVERFLOW {
                self.names.release(len as usize);
            }
            self.long_names.remove(&id);
            self.ext_mtime.remove(&id);
            self.frozen_totals.remove(&id);
            self.wide_capped.remove(&id);
            self.wide_child_bytes.remove(&id);
            self.slot_mut(id).mark_free();
            self.free.push(id);
        }
        self.maybe_compact_names();
    }

    fn maybe_compact_names(&mut self) {
        const MIN_COMPACT_BYTES: usize = 4 * 1024 * 1024;
        let total = self.names.total_bytes();
        if total > MIN_COMPACT_BYTES && self.names.dead_bytes() > total / 2 {
            self.compact_names();
        }
    }

    /// Rebuilds the packed name pool from live nodes only so deleted subtrees
    /// do not leak dead name bytes indefinitely.
    pub(crate) fn compact_names(&mut self) {
        let mut next_pool = NamePool::default();
        let mut overflow = Vec::new();
        for slab_idx in 0..self.slabs.len() {
            for local in 0..self.slabs[slab_idx].len() {
                let id = ((slab_idx << SLAB_SHIFT) | local) as u32;
                let node = &self.slabs[slab_idx][local];
                if !node.is_live() {
                    continue;
                }
                let len = node.name_len();
                if len == NAME_LEN_OVERFLOW {
                    continue;
                }
                let bytes = self.names.slice(node.name_off(), len as usize);
                match next_pool.push(bytes) {
                    Some(off) => {
                        let node = &mut self.slabs[slab_idx][local];
                        node.w3 = (node.w3 & !NAME_OFF_MASK) | (off & NAME_OFF_MASK);
                    }
                    None => overflow.push((id, bytes.to_vec().into_boxed_slice())),
                }
            }
        }
        for (id, boxed) in overflow {
            self.long_names.insert(id, boxed);
            let node = self.slot_mut(id);
            node.w1 = (node.w1 & INDEX_MASK) | (u32::from(NAME_LEN_OVERFLOW) << 24);
            node.w3 &= !NAME_OFF_MASK;
        }
        self.names = next_pool;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod persist_tests;
