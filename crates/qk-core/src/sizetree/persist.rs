//! QKSZ1: magic, u32 record count, parent-before-child records, BLAKE3 digest.
//! Integers are little endian; names are length-prefixed Unix bytes. A record
//! holds parent (u32::MAX for anchor), name, signed epoch stamp, own bytes,
//! displayed bytes and flags (included/capped/unreadable/must-read). No paths,
//! arena holes or derived indices are serialized. Unknown flags are rejected.

use super::*;
use std::io::{self, Read, Write};
use std::time::Duration;

const MAGIC: &[u8; 5] = b"QKSZ1";
pub(super) const MAX_FILE: usize = 40_000_000 - 1;
const MIN_KEEP: u64 = 1_000_000;
// Real-home measurements crossed 60 MB RSS before the 40 MB file ceiling.
// Use a conservative node threshold to persist only >=1 MB subtrees there.
const MAX_FULL_NODES: usize = 100_000;
const NO_PARENT: u32 = u32::MAX;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid folder-size cache")
}

impl SizeTree {
    /// Writes beside the destination, then renames atomically. A failed write
    /// leaves the previous cache intact and the temporary file is removed.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        self.save_bounded(path, MAX_FILE)
    }

    pub(super) fn save_bounded(&self, path: &Path, limit: usize) -> io::Result<()> {
        let live = self.slot_len().saturating_sub(self.free.len());
        let bytes = self
            .encode(live > MAX_FULL_NODES, limit)
            .or_else(|| self.encode(true, limit))
            .ok_or_else(|| io::Error::other("folder-size cache exceeds disk budget"))?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|err| err.error)?;
        Ok(())
    }

    fn encode(&self, compact: bool, limit: usize) -> Option<Vec<u8>> {
        // Retain structural ancestors of independently measured roots too.
        // Compact only if the complete representation exceeds the budget.
        let mut keep = vec![!compact; self.slot_len()];
        if compact {
            let mut order = self.roots.clone();
            let mut i = 0;
            while i < order.len() {
                let id = order[i];
                self.for_each_child(id, |child| order.push(child));
                i += 1;
            }
            for &id in order.iter().rev() {
                let node = self.slot(id);
                let mut any_kept_child = false;
                self.for_each_child(id, |child| {
                    if keep[child as usize] {
                        any_kept_child = true;
                    }
                });
                keep[id as usize] = node.parent().is_none()
                    || self.total(id).bytes >= MIN_KEEP
                    || any_kept_child;
            }
        }
        let mut out = MAGIC.to_vec();
        out.extend(0u32.to_le_bytes());
        let mut stack: Vec<_> = self.roots.iter().rev().map(|&id| (id, NO_PARENT)).collect();
        let mut count = 0u32;
        while let Some((id, parent)) = stack.pop() {
            let node = self.slot(id);
            let name = self.name_bytes(id);
            let size = self.total(id);
            let mut own = node.own_bytes;
            let mut omitted = false;
            let mut unreadable = node.unreadable();
            let mut kept_children = Vec::new();
            self.for_each_child(id, |child| {
                if keep[child as usize] {
                    kept_children.push(child);
                } else if self.slot(child).included() {
                    omitted = true;
                    let size = self.total(child);
                    own = own.saturating_add(size.bytes);
                    unreadable |= size.capped;
                }
            });
            out.extend(parent.to_le_bytes());
            out.extend(u32::try_from(name.len()).ok()?.to_le_bytes());
            out.extend(name);
            let (sign, duration) = match self.get_mtime(id) {
                None => (0, Duration::ZERO),
                Some(time) => match time.duration_since(SystemTime::UNIX_EPOCH) {
                    Ok(duration) => (1, duration),
                    Err(err) => (2, err.duration()),
                },
            };
            out.push(sign);
            out.extend(duration.as_secs().to_le_bytes());
            out.extend(duration.subsec_nanos().to_le_bytes());
            out.extend(own.to_le_bytes());
            out.extend(size.bytes.to_le_bytes());
            let must_read = omitted
                || node.unreadable()
                || node.verification_read()
                || matches!(node.state(), State::Unread | State::Stale);
            out.push(
                u8::from(node.included())
                    | (u8::from(size.capped) << 1)
                    | (u8::from(unreadable) << 2)
                    | (u8::from(must_read) << 3),
            );
            let index = count;
            count = count.checked_add(1)?;
            stack.extend(kept_children.into_iter().rev().map(|child| (child, index)));
            if out.len().checked_add(32)? > limit {
                return None;
            }
        }
        out[5..9].copy_from_slice(&count.to_le_bytes());
        let digest = blake3::hash(&out);
        out.extend(digest.as_bytes());
        (out.len() <= limit).then_some(out)
    }

    /// Invalid, unsupported and truncated files return Err. The worker treats
    /// every load error as an empty disposable cache, without a UI error event.
    pub fn load(path: &Path) -> io::Result<Self> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take((MAX_FILE + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FILE || bytes.len() < 9 + 32 {
            return Err(invalid());
        }
        let (payload, digest) = bytes.split_at(bytes.len() - 32);
        if blake3::hash(payload).as_bytes() != digest {
            return Err(invalid());
        }
        let mut input = payload;
        if take(&mut input, 5)? != MAGIC {
            return Err(invalid());
        }
        let count = u32_value(&mut input)? as usize;
        // Minimum record length bounds allocations even for hostile lengths.
        if count > input.len() / 39 {
            return Err(invalid());
        }
        let mut tree = Self::new();
        for index in 0..count {
            let parent = u32_value(&mut input)?;
            let len = u32_value(&mut input)? as usize;
            let name = take(&mut input, len)?;
            let sign = take(&mut input, 1)?[0];
            let secs = u64_value(&mut input)?;
            let nanos = u32_value(&mut input)?;
            if nanos >= 1_000_000_000 {
                return Err(invalid());
            }
            let duration = Duration::new(secs, nanos);
            let mtime = match sign {
                0 if duration.is_zero() => None,
                1 => Some(
                    SystemTime::UNIX_EPOCH
                        .checked_add(duration)
                        .ok_or_else(invalid)?,
                ),
                2 => Some(
                    SystemTime::UNIX_EPOCH
                        .checked_sub(duration)
                        .ok_or_else(invalid)?,
                ),
                _ => return Err(invalid()),
            };
            let own = u64_value(&mut input)?;
            let total = u64_value(&mut input)?;
            let flags = take(&mut input, 1)?[0];
            if flags & !15 != 0 {
                return Err(invalid());
            }
            let parent = if parent == NO_PARENT {
                if (name != b"/" && name != b".")
                    || flags & 1 != 0
                    || tree.roots.iter().any(|&id| tree.name_bytes(id) == name)
                {
                    return Err(invalid());
                }
                None
            } else {
                let parent_usize = parent as usize;
                if parent_usize >= index
                    || name.is_empty()
                    || name.contains(&b'/')
                    || name.contains(&0)
                    || name == b"."
                    || tree.find_child(parent, name).is_some()
                {
                    return Err(invalid());
                }
                Some(parent)
            };
            let id = tree.allocate(parent, name, flags & 1 != 0);
            tree.set_mtime(id, mtime);
            tree.frozen_totals.insert(
                id,
                DirSize {
                    bytes: total,
                    capped: flags & 2 != 0,
                },
            );
            let node = tree.slot_mut(id);
            node.own_bytes = own;
            node.set_state(State::Unverified);
            node.set_total_valid(true);
            node.set_unreadable(flags & 4 != 0);
            node.set_verification_read(flags & 8 != 0);
            if let Some(parent) = parent {
                tree.insert_child_sorted(parent, id);
            } else {
                tree.roots.push(id);
            }
        }
        if !input.is_empty() {
            return Err(invalid());
        }
        // Rebuild aggregates bottom-up in linear time; parents precede children.
        for id in (0..tree.slot_len() as u32).rev() {
            let (parent, included) = {
                let node = tree.slot(id);
                (node.parent(), node.included())
            };
            if let Some(parent) = parent.filter(|_| included) {
                let summary = tree.summary(id);
                let next_bytes = tree.get_child_bytes(parent) + u128::from(summary.bytes);
                tree.set_child_bytes(parent, next_bytes);
                let next_capped = tree.get_capped_children(parent) + u32::from(summary.capped);
                tree.set_capped_children(parent, next_capped);
                if summary.pending {
                    tree.add_pending_child(parent, id);
                }
            }
        }
        Ok(tree)
    }
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> io::Result<&'a [u8]> {
    if len > input.len() {
        return Err(invalid());
    }
    let (bytes, rest) = input.split_at(len);
    *input = rest;
    Ok(bytes)
}
fn u32_value(input: &mut &[u8]) -> io::Result<u32> {
    Ok(u32::from_le_bytes(take(input, 4)?.try_into().unwrap()))
}
fn u64_value(input: &mut &[u8]) -> io::Result<u64> {
    Ok(u64::from_le_bytes(take(input, 8)?.try_into().unwrap()))
}
