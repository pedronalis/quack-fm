//! Compatibility walk for callers that have not adopted incremental reads yet.

use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::sizetree::{read_level, SizeTree};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirSize {
    pub bytes: u64,
    /// Still counting or partly unreadable: `bytes` is a lower bound.
    pub capped: bool,
}

/// Sums regular-file st_size without following entry links or leaving the root
/// device. There is no entry or time limit. Run this only on a worker thread.
pub fn dir_size(dir: &Path) -> DirSize {
    let device = match std::fs::metadata(dir) {
        Ok(md) => md.dev(),
        Err(_) => {
            return DirSize {
                bytes: 0,
                capped: true,
            }
        }
    };
    let roots = [dir.to_path_buf()];
    let mut tree = SizeTree::new();
    loop {
        let pending = tree.next_reads(&roots, 64);
        if pending.is_empty() {
            break;
        }
        for path in pending {
            tree.apply(&path, read_level(&path, device));
        }
    }
    tree.get(dir).unwrap_or(DirSize {
        bytes: 0,
        capped: true,
    })
}
