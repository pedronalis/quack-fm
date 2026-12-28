//! Disk discovery and udisks-facing request/outcome types.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Passphrase wrapper that zeroizes its heap buffer on drop via volatile writes.
pub struct SecretString(String);

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl std::ops::Deref for SecretString {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretString([redacted])")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        // SAFETY: `self.0` owns this buffer exclusively and we write only valid
        // ASCII zero bytes within its initialized length before it is freed.
        unsafe {
            let bytes = self.0.as_bytes_mut();
            for b in bytes {
                std::ptr::write_volatile(b, 0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

pub enum DiskRequest {
    Mount(PathBuf),
    Unmount(PathBuf),
    /// The filesystem's new name; `path` is the sidebar's (mount point or device).
    SetLabel { device: PathBuf, path: PathBuf, label: String },
    /// Unmount everything on the disk and switch it off.
    PowerOff { device: PathBuf, path: PathBuf },
    /// Erase into a new filesystem (`fstype` as udisks names it).
    Format { device: PathBuf, path: PathBuf, fstype: String, label: String },
    /// Check the filesystem, repairing it when needed.
    Check { device: PathBuf, path: PathBuf, cancel: Arc<AtomicBool> },
    /// Open an encrypted disk and mount what is inside.
    Unlock { device: PathBuf, path: PathBuf, passphrase: SecretString },
    OpenInDisks(PathBuf),
    /// An `.iso`/`.img` as a read-only disk, mounted.
    OpenImage(PathBuf),
    /// The disks this image could be written onto.
    WriteTargets(PathBuf),
}

/// What a [`ServiceEvent::DiskDone`] answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskVerb {
    Rename,
    PowerOff,
    Format,
    Check,
}

/// How a disk action that worked ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskOutcome {
    Done,
    /// The check found nothing.
    Clean,
    /// The check found problems and repaired them.
    Repaired,
}


/// Changes when a disk is mounted, unmounted, plugged or pulled: the mount
/// table, the kernel partition list and the labelled devices, read without
/// starting any program. The language counts too: it names the system's disk.
pub(crate) fn disks_stamp() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::fs::read("/proc/self/mounts").unwrap_or_default().hash(&mut hasher);
    std::fs::read("/proc/partitions").unwrap_or_default().hash(&mut hasher);
    let mut labels: Vec<_> = std::fs::read_dir("/dev/disk/by-label")
        .map(|dir| dir.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    labels.sort();
    labels.hash(&mut hasher);
    qk_core::lang::pt().hash(&mut hasher);
    hasher.finish()
}

/// `lsblk`'s view, or under `QUACK_DEBUG_LSBLK` a saved answer (the harness
/// has no disk to unplug), or with `/dev/…` there only those live devices
/// (the disk tests' images).
pub(crate) fn block_devices() -> Vec<qk_core::disks::BlockDevice> {
    #[cfg(feature = "test-hooks")]
    match std::env::var_os("QUACK_DEBUG_LSBLK") {
        Some(only) if only.as_encoded_bytes().starts_with(b"/dev/") => {
            let only: Vec<PathBuf> = std::env::split_paths(&only).collect();
            return qk_core::disks::block_devices_on(&only);
        }
        Some(file) => {
            return qk_core::disks::parse_lsblk_with(
                &std::fs::read_to_string(file).unwrap_or_default(),
                &qk_core::disks::Probe::system(),
            );
        }
        None => {}
    }
    qk_core::disks::block_devices()
}

pub(crate) fn device_mounted_at(path: &std::path::Path) -> Option<PathBuf> {
    qk_core::disks::device_at(&block_devices(), path).map(|d| d.device.clone())
}

/// The sidebar's disks: what `/proc/mounts` lists, then the filesystems
/// `lsblk` sees that nothing mounted.
pub fn read_disks() -> Vec<qk_ui::DiskView> {
    let devices = block_devices();
    let mut disks: Vec<qk_ui::DiskView> = qk_core::places::mounts()
        .into_iter()
        .map(|place| {
            let device = qk_core::disks::device_at(&devices, &place.path);
            let removable = place.path.starts_with("/run/media") || device.is_some_and(|d| d.hotplug);
            // A removable disk renamed while mounted keeps its old mount point.
            let label = match device.and_then(|d| d.label.clone()) {
                Some(label) if place.path.starts_with("/run/media") => label,
                _ => place.label,
            };
            qk_ui::DiskView {
                space: None,
                mounted: true,
                device: device.map(|d| d.device.clone()),
                detail: device.map(|d| d.describe()).unwrap_or_default(),
                ejectable: device.is_some() && removable && place.path != std::path::Path::new("/"),
                external: device.is_some_and(|d| d.hotplug),
                locked: false,
                size: device.map_or(0, |d| d.size),
                fstype: device.and_then(|d| d.fstype.clone()),
                disk: device.map(|d| d.disk.clone()),
                read_only: device.is_some_and(|d| d.read_only),
                label,
                path: place.path,
            }
        })
        .collect();
    disks.extend(qk_core::disks::unmounted(&devices).into_iter().map(|device| qk_ui::DiskView {
        label: device.name(),
        path: device.device.clone(),
        space: None,
        mounted: false,
        detail: device.describe(),
        external: device.hotplug,
        locked: device.locked,
        size: device.size,
        fstype: device.fstype.clone(),
        disk: Some(device.disk.clone()),
        read_only: device.read_only,
        device: Some(device.device),
        ejectable: false,
    }));
    disks
}

