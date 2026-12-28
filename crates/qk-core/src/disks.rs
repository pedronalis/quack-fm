//! Block devices from `lsblk`, mounted and not, and mounting them through
//! `udisksctl` (the session's polkit asks when it must; never root here).

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

use crate::format_size;

/// One filesystem a disk holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockDevice {
    /// `/dev/sdb2`.
    pub device: PathBuf,
    pub label: Option<String>,
    pub fstype: Option<String>,
    pub mountpoint: Option<PathBuf>,
    pub size: u64,
    /// How the disk is attached ("usb", "sata", "nvme"), from the disk itself.
    pub transport: Option<String>,
    /// Plugged in and out while running: offered for ejecting.
    pub hotplug: bool,
    /// "SanDisk Cruzer", from the disk itself.
    pub model: Option<String>,
    /// The whole disk it lives on (`/dev/sdb` for `/dev/sdb2`).
    pub disk: PathBuf,
    /// The whole disk's size.
    pub disk_size: u64,
    /// An image opened as a disk: the file behind the loop device.
    pub backing_file: Option<PathBuf>,
    /// An encrypted disk still locked: a password opens it.
    pub locked: bool,
    /// Opened only for reading (an image opened as a disk).
    pub read_only: bool,
}

impl BlockDevice {
    /// What the sidebar calls it: the label, the disk model, or the device's own name.
    pub fn name(&self) -> String {
        self.label
            .clone()
            .or_else(|| self.model.as_deref().map(str::trim).filter(|m| !m.is_empty()).map(str::to_string))
            .unwrap_or_else(|| {
                self.device.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            })
    }

    /// "2 TB · NTFS · USB".
    pub fn describe(&self) -> String {
        let mut parts = vec![format_size(self.size)];
        if let Some(fstype) = &self.fstype {
            parts.push(fs_label(fstype));
        }
        if let Some(transport) = &self.transport {
            parts.push(match transport.as_str() {
                "nvme" => "NVMe".to_string(),
                other => other.to_uppercase(),
            });
        }
        parts.join(" · ")
    }
}

fn fs_label(fstype: &str) -> String {
    match fstype {
        "vfat" => "FAT32".to_string(),
        "exfat" => "exFAT".to_string(),
        "ntfs" | "ntfs3" => "NTFS".to_string(),
        "btrfs" => "Btrfs".to_string(),
        "crypto_LUKS" => tr!("Encrypted", "Criptografado").to_string(),
        other => other.to_uppercase(),
    }
}

#[derive(Deserialize)]
struct LsblkOutput {
    blockdevices: Vec<LsblkNode>,
}

#[derive(Deserialize)]
struct LsblkNode {
    path: Option<String>,
    label: Option<String>,
    fstype: Option<String>,
    mountpoint: Option<String>,
    size: Option<u64>,
    tran: Option<String>,
    hotplug: Option<bool>,
    #[serde(default)]
    rm: Option<bool>,
    #[serde(default)]
    ro: Option<bool>,
    parttypename: Option<String>,
    #[serde(rename = "maj:min")]
    majmin: Option<String>,
    model: Option<String>,
    #[serde(default)]
    children: Vec<LsblkNode>,
}

/// A filesystem type and its label, as udev read them.
pub type UdevFs = (String, Option<String>);

/// What the system knows beyond `lsblk`'s answer: udev's filesystem type and
/// label by `maj:min` (`lsblk` without udev access reports none), and the
/// image file behind a loop device the user opened.
pub struct Probe<'a> {
    pub udev: &'a dyn Fn(&str) -> Option<UdevFs>,
    pub backing: &'a dyn Fn(&Path) -> Option<PathBuf>,
}

impl Probe<'static> {
    /// This machine's udev database and loop devices.
    pub fn system() -> Self {
        Probe { udev: &udev_filesystem, backing: &own_loop_image }
    }
}

/// What a parent disk hands down to its partitions.
struct Inherited<'a> {
    disk: Option<&'a str>,
    transport: Option<&'a str>,
    hotplug: bool,
    rm: bool,
    model: Option<&'a str>,
    backing: Option<PathBuf>,
    disk_size: Option<u64>,
}

/// Filesystems that hold nothing to browse.
const SKIPPED_FS: &[&str] = &["swap", "crypto_LUKS", "LVM2_member", "linux_raid_member", "squashfs"];

/// Partitions an operating system keeps for itself.
const SKIPPED_PARTS: &[&str] =
    &["EFI System", "Microsoft reserved", "Windows recovery environment", "BIOS boot"];

/// Every filesystem in `lsblk -J -b -o PATH,LABEL,FSTYPE,MOUNTPOINT,SIZE,TRAN,HOTPLUG,PARTTYPENAME`,
/// partitions and whole disks alike; swap, encrypted containers and system
/// partitions are left out. A node without a filesystem type is kept only
/// when mounted (`lsblk` without udev access reports none).
pub fn parse_lsblk(json: &str) -> Vec<BlockDevice> {
    parse_lsblk_with(json, &Probe { udev: &|_| None, backing: &|_| None })
}

/// [`parse_lsblk`], filling the gaps from `probe`. Loop devices show only
/// when `probe` names the image behind them.
pub fn parse_lsblk_with(json: &str, probe: &Probe) -> Vec<BlockDevice> {
    parse_disks(json, probe, &[])
}

/// [`parse_lsblk_with`] keeping only the whole disks in `only` (all when empty).
fn parse_disks(json: &str, probe: &Probe, only: &[PathBuf]) -> Vec<BlockDevice> {
    let Ok(output) = serde_json::from_str::<LsblkOutput>(json) else { return Vec::new() };
    let mut devices = Vec::new();
    let wanted = |node: &&LsblkNode| only.is_empty() || node.path.as_deref().is_some_and(|p| only.iter().any(|o| o == Path::new(p)));
    for node in output.blockdevices.iter().filter(wanted) {
        let top = Inherited { disk: None, transport: None, hotplug: false, rm: false, model: None, backing: None, disk_size: None };
        collect(node, &top, probe, &mut devices);
    }
    devices
}

fn collect(node: &LsblkNode, up: &Inherited, probe: &Probe, out: &mut Vec<BlockDevice>) {
    let path = node.path.as_deref();
    if path.is_some_and(|p| p.starts_with("/dev/zram")) {
        return;
    }
    let backing = match (&up.backing, path.filter(|p| p.starts_with("/dev/loop"))) {
        (Some(file), _) => Some(file.clone()),
        (None, Some(path)) => match (probe.backing)(Path::new(path)) {
            Some(file) => Some(file),
            None => return,
        },
        (None, None) => None,
    };
    let rm = up.rm || node.rm.unwrap_or(false);
    let here = Inherited {
        disk: up.disk.or(path),
        transport: node.tran.as_deref().or(up.transport),
        hotplug: up.hotplug || node.hotplug.unwrap_or(false) || rm || backing.is_some(),
        rm,
        model: node.model.as_deref().map(str::trim).filter(|m| !m.is_empty()).or(up.model),
        backing,
        disk_size: up.disk_size.or(node.size),
    };
    if !node.children.is_empty() {
        let before = out.len();
        for child in &node.children {
            collect(child, &here, probe, out);
        }
        // A hybrid/Live ISO pendrive whose only child was a skipped EFI
        // partition should still surface as a removable disk.
        if out.len() > before || !here.hotplug {
            return;
        }
    }
    let Some(path) = path else { return };
    let udev = match node.fstype.as_deref().filter(|f| !f.is_empty()) {
        Some(_) => None,
        None => node.majmin.as_deref().and_then(probe.udev),
    };
    let fstype = node.fstype.as_deref().filter(|f| !f.is_empty()).or(udev.as_ref().map(|(t, _)| t.as_str()));
    let label = node.label.clone().or_else(|| udev.as_ref().and_then(|(_, l)| l.clone()));
    let mountpoint = node.mountpoint.as_deref().filter(|m| m.starts_with('/'));
    // Unlocked, the container has the open filesystem as its child (above).
    // Only a removable one: an internal encrypted partition stays the system's.
    let locked = fstype == Some("crypto_LUKS") && here.hotplug;
    let removable_blank = here.hotplug && (here.rm || here.transport == Some("usb"));
    if (fstype.is_some_and(|f| SKIPPED_FS.contains(&f)) && !locked)
        || node.parttypename.as_deref().is_some_and(|p| SKIPPED_PARTS.contains(&p))
        // A blank removable drive (or one with a filesystem nobody knows) stays.
        || (fstype.is_none() && mountpoint.is_none() && !removable_blank)
    {
        return;
    }
    out.push(BlockDevice {
        device: PathBuf::from(path),
        label: label.filter(|l| !l.is_empty()),
        fstype: fstype.map(str::to_string),
        mountpoint: mountpoint.map(PathBuf::from),
        size: node.size.unwrap_or(0),
        transport: here.transport.map(str::to_string),
        hotplug: here.hotplug,
        model: here.model.map(str::to_string),
        disk: PathBuf::from(here.disk.unwrap_or(path)),
        disk_size: here.disk_size.unwrap_or(0),
        backing_file: here.backing,
        locked,
        read_only: node.ro.unwrap_or(false),
    });
}

/// Runs `lsblk`; empty when it is missing or fails.
pub fn block_devices() -> Vec<BlockDevice> {
    block_devices_on(&[])
}

/// [`block_devices`] for only these whole disks, with what is on them (all
/// of them when empty). `lsblk` itself is asked for everything: given a
/// device it lists an opened encrypted disk apart from its container.
pub fn block_devices_on(only: &[PathBuf]) -> Vec<BlockDevice> {
    let output = Command::new("lsblk")
        // -T: without the NAME column, lsblk 2.42 lists flat unless the tree is asked for.
        .args(["-J", "-T", "-b", "-o", "PATH,LABEL,FSTYPE,MOUNTPOINT,SIZE,TRAN,HOTPLUG,RM,PARTTYPENAME,MAJ:MIN,MODEL,RO"])
        .output();
    match output {
        Ok(output) if output.status.success() => {
            parse_disks(&String::from_utf8_lossy(&output.stdout), &Probe::system(), only)
        }
        _ => Vec::new(),
    }
}

/// udev's record of a block device: its filesystem type and label.
fn udev_filesystem(majmin: &str) -> Option<UdevFs> {
    let text = std::fs::read_to_string(format!("/run/udev/data/b{majmin}")).ok()?;
    parse_udev(&text)
}

/// `E:ID_FS_TYPE=exfat` and `E:ID_FS_LABEL_ENC=Meu\x20Disco` from a udev
/// database file.
pub fn parse_udev(text: &str) -> Option<UdevFs> {
    let value = |key: &str| text.lines().find_map(|l| l.strip_prefix("E:")?.strip_prefix(key)?.strip_prefix('='));
    let fstype = value("ID_FS_TYPE").filter(|t| !t.is_empty())?.to_string();
    let label = value("ID_FS_LABEL_ENC").map(unescape_udev).filter(|l| !l.is_empty());
    Some((fstype, label))
}

/// udev writes unsafe bytes as `\xNN`.
fn unescape_udev(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'x') {
            if let Some(byte) = text.get(i + 2..i + 4).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(byte);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The image behind `/dev/loopN`, when it is a file of this user's: an image
/// they opened as a disk. Other loops (snaps, containers) stay hidden.
fn own_loop_image(device: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::MetadataExt;
    let name = device.file_name()?.to_str()?;
    let mut bytes = std::fs::read(format!("/sys/block/{name}/loop/backing_file")).ok()?;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    let file = PathBuf::from(std::ffi::OsString::from_vec(bytes));
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    (std::fs::metadata(&file).ok()?.uid() == uid).then_some(file)
}

/// Filesystems worth offering to mount: labelled or encrypted disks, plus any
/// unmounted removable/hotplug disk (even without a label or format).
pub fn unmounted(devices: &[BlockDevice]) -> Vec<BlockDevice> {
    devices
        .iter()
        .filter(|d| d.mountpoint.is_none() && ((d.fstype.is_some() && (d.label.is_some() || d.locked)) || d.hotplug))
        .cloned()
        .collect()
}

/// The device mounted at `mountpoint`, if `lsblk` saw it.
pub fn device_at<'a>(devices: &'a [BlockDevice], mountpoint: &Path) -> Option<&'a BlockDevice> {
    devices.iter().find(|d| d.mountpoint.as_deref() == Some(mountpoint))
}

/// `udisksctl mount -b <device>`; the mount point it chose, as the kernel
/// lists it (bytes, so any name survives).
pub fn mount(device: &Path) -> Result<PathBuf, String> {
    let output = udisksctl("mount", device)?;
    let table = std::fs::read("/proc/self/mounts").unwrap_or_default();
    mount_point_of(device, &table)
        .or_else(|| parse_mounted_at(&output))
        .ok_or_else(|| tr!("Mounted, but the reply did not say where", "Montado, mas o local não veio na resposta").to_string())
}

/// Where `device` is mounted in a `/proc/mounts` table.
pub fn mount_point_of(device: &Path, table: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let wanted = device.as_os_str().as_bytes();
    let real = std::fs::canonicalize(device).ok();
    table.split(|b| *b == b'\n').find_map(|line| {
        let mut fields = line.split(|b| *b == b' ');
        let source = unescape_mount(fields.next()?);
        let point = unescape_mount(fields.next()?);
        let same = source == wanted
            || real.as_deref().is_some_and(|r| {
                std::fs::canonicalize(std::ffi::OsStr::from_bytes(&source)).ok().as_deref() == Some(r)
            });
        same.then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&point)))
    })
}

/// Network filesystems by their type in /proc/mounts: the kernel's, any FUSE
/// one not known to be local, and an automount point (reaching into it mounts
/// it, and hangs while its server is away).
pub fn network_fs(kind: &[u8]) -> bool {
    const NETWORK: &[&[u8]] = &[
        b"nfs", b"nfs4", b"cifs", b"smb", b"smb3", b"smbfs", b"ncpfs", b"afs", b"ceph", b"glusterfs",
        b"davfs", b"9p", b"lustre", b"beegfs", b"sshfs", b"autofs",
    ];
    const LOCAL_FUSE: &[&[u8]] = &[
        b"gocryptfs", b"encfs", b"cryfs", b"securefs", b"ntfs-3g", b"ntfs", b"exfat", b"bindfs", b"mergerfs",
        b"fuse-overlayfs", b"overlayfs", b"squashfuse", b"appimage", b"lxcfs", b"dislocker", b"fuse-zip",
        b"archivemount", b"ext4fuse", b"apfs-fuse", b"portal", b"portal-fuse", b"portal-gtk", b"portal-kde",
    ];
    NETWORK.contains(&kind) || kind.strip_prefix(b"fuse.").is_some_and(|name| !LOCAL_FUSE.contains(&name))
}

/// Network/remote mount points strictly inside any root in `roots`, as the walk
/// spells them (handling symlinks to roots).
pub fn remote_mounts_inside(table: &[u8], roots: &[PathBuf]) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let canonical: Vec<Option<PathBuf>> = roots.iter().map(|root| std::fs::canonicalize(root).ok()).collect();
    let mut points: Vec<PathBuf> = Vec::new();
    for line in table.split(|&b| b == b'\n') {
        let mut fields = line.split(|&b| b == b' ');
        let (Some(_), Some(point), Some(kind)) = (fields.next(), fields.next(), fields.next()) else { continue };
        if !network_fs(kind) {
            continue;
        }
        let point = PathBuf::from(std::ffi::OsString::from_vec(unescape_mount(point)));
        for (root, real) in roots.iter().zip(&canonical) {
            for base in std::iter::once(root).chain(real.iter().filter(|real| *real != root)) {
                if let Ok(rest) = point.strip_prefix(base) {
                    if !rest.as_os_str().is_empty() {
                        points.push(root.join(rest));
                    }
                }
            }
        }
    }
    points.sort();
    points.dedup();
    points
}

/// Reads `/proc/self/mounts` and returns remote mount points strictly inside `roots`.
pub fn read_remote_mounts(roots: &[PathBuf]) -> Vec<PathBuf> {
    let Ok(table) = std::fs::read("/proc/self/mounts") else { return Vec::new() };
    remote_mounts_inside(&table, roots)
}

/// `/proc/mounts` writes space, tab, newline and backslash as `\ooo`.
pub fn unescape_mount(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let octal = field
            .get(i + 1..i + 4)
            .filter(|d| field[i] == b'\\' && d.iter().all(|c| (b'0'..=b'7').contains(c)));
        match octal {
            Some(d) => {
                let value = u16::from(d[0] - b'0') * 64 + u16::from(d[1] - b'0') * 8 + u16::from(d[2] - b'0');
                out.push(value as u8);
                i += 4;
            }
            None => {
                out.push(field[i]);
                i += 1;
            }
        }
    }
    out
}

/// `udisksctl unmount -b <device>`.
pub fn unmount(device: &Path) -> Result<(), String> {
    udisksctl("unmount", device).map(|_| ())
}

/// `udisksctl power-off -b <disk>`: the whole disk, once nothing on it is mounted.
pub fn power_off(disk: &Path) -> Result<(), String> {
    udisksctl("power-off", disk).map(|_| ())
}

/// `udisksctl loop-setup -r -f <image>`: the image as a read-only disk; its loop device.
pub fn loop_setup(image: &Path) -> Result<PathBuf, String> {
    let output = run_udisksctl(Command::new("udisksctl").arg("loop-setup").arg("-r").arg("-f").arg(image))?;
    parse_mapped(&output).ok_or_else(|| tr!("The image opened, but the reply did not name the disk", "A imagem abriu, mas o disco não veio na resposta").to_string())
}

/// A disk an image can be written onto.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    /// The whole disk, `/dev/sdc`.
    pub device: PathBuf,
    /// "SanDisk".
    pub name: String,
    pub size: u64,
    /// "32 GB · exFAT · USB".
    pub detail: String,
}

const OS_MOUNTS: &[&str] = &["/", "/boot", "/boot/efi", "/home", "/usr", "/var", "/etc"];

/// The disks `image` (`image_size` bytes) can be written onto: plugged in by
/// USB, or an image opened as a disk; big enough; and not the one holding
/// the image itself or any OS mount.
pub fn write_targets(devices: &[BlockDevice], image: &Path, image_size: u64) -> Vec<Drive> {
    use std::os::unix::fs::MetadataExt;
    if image_size == 0 {
        return Vec::new();
    }
    let canonical_image = std::fs::canonicalize(image).unwrap_or_else(|_| image.to_path_buf());
    let image_dev = std::fs::metadata(&canonical_image).ok().map(|m| m.dev());
    let mut drives: Vec<Drive> = Vec::new();
    for device in devices {
        if drives.iter().any(|d| d.device == device.disk) {
            continue;
        }
        let on_disk: Vec<&BlockDevice> = devices.iter().filter(|d| d.disk == device.disk).collect();
        let usb = device.hotplug && device.transport.as_deref() == Some("usb");
        let is_os_mount = on_disk.iter().any(|d| {
            d.mountpoint.as_deref().is_some_and(|m| OS_MOUNTS.iter().any(|os| m == Path::new(os)))
        });
        let holds_image = on_disk.iter().any(|d| {
            d.backing_file.as_deref().is_some_and(|b| {
                b == image
                    || b == canonical_image
                    || std::fs::canonicalize(b).ok().as_deref() == Some(canonical_image.as_path())
            }) || d.mountpoint.as_deref().is_some_and(|m| {
                image.starts_with(m)
                    || canonical_image.starts_with(m)
                    || image_dev.is_some_and(|dev| std::fs::metadata(m).ok().map(|md| md.dev()) == Some(dev))
            })
        });
        let read_only = on_disk.iter().any(|d| d.read_only);
        if !(usb || device.backing_file.is_some()) || is_os_mount || holds_image || read_only || device.disk_size < image_size {
            continue;
        }
        let name = device
            .model
            .clone()
            .or_else(|| on_disk.iter().find_map(|d| d.label.clone()))
            .unwrap_or_else(|| device.disk.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let mut detail = vec![format_size(device.disk_size)];
        detail.extend(device.fstype.as_deref().map(fs_label));
        detail.push(if usb { "USB".to_string() } else { tr!("Image", "Imagem").to_string() });
        drives.push(Drive { device: device.disk.clone(), name, size: device.disk_size, detail: detail.join(" · ") });
    }
    drives
}

/// The loop disk `image` is already open as, if any.
pub fn loop_of(image: &Path) -> Option<PathBuf> {
    let image = std::fs::canonicalize(image).ok()?;
    std::fs::read_dir("/sys/block").ok()?.flatten().find_map(|entry| {
        let name = entry.file_name();
        let device = PathBuf::from("/dev").join(&name);
        name.to_str()?.starts_with("loop").then_some(())?;
        (own_loop_image(&device)? == image).then_some(device)
    })
}

/// `udisksctl loop-delete -b <loop>`: the image stops being a disk.
pub fn loop_delete(device: &Path) -> Result<(), String> {
    udisksctl("loop-delete", device).map(|_| ())
}

/// "Mapped file /x/a.iso as /dev/loop3."
pub fn parse_mapped(stdout: &str) -> Option<PathBuf> {
    let line = stdout.lines().find(|l| l.starts_with("Mapped file "))?;
    let (_, device) = line.rsplit_once(" as ")?;
    Some(PathBuf::from(device.trim_end().trim_end_matches('.')))
}

/// The label a filesystem can hold, from the name asked for: FAT32 keeps 11
/// characters in capitals, exFAT 15, NTFS 32 and ext4 16 bytes. Characters
/// FAT refuses, an empty name or one too long come back as the reason.
pub fn label_for(fstype: &str, wanted: &str) -> Result<String, String> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return Err(tr!("The name can't be empty", "O nome não pode ficar vazio").to_string());
    }
    let (label, limit, unit) = match fstype {
        "vfat" | "fat" | "fat32" | "msdos" => {
            if let Some(bad) = wanted.chars().find(|c| "\"*/:<>?\\|+,.;=[]".contains(*c) || c.is_control()) {
                return Err(trf!("FAT32 does not allow “{bad}” in the name", "FAT32 não aceita “{bad}” no nome"));
            }
            if !wanted.is_ascii() {
                return Err(tr!("FAT32 only allows unaccented letters", "FAT32 só aceita letras sem acento").to_string());
            }
            (wanted.to_uppercase(), 11, wanted.len())
        }
        "exfat" => {
            if let Some(bad) = wanted.chars().find(|c| *c == '/' || c.is_control()) {
                return Err(trf!("exFAT does not allow “{bad}” in the name", "exFAT não aceita “{bad}” no nome"));
            }
            (wanted.to_string(), 15, wanted.encode_utf16().count())
        }
        "ntfs" | "ntfs3" => {
            if let Some(bad) = wanted.chars().find(|c| *c == '/' || c.is_control()) {
                return Err(trf!("NTFS does not allow “{bad}” in the name", "NTFS não aceita “{bad}” no nome"));
            }
            (wanted.to_string(), 32, wanted.encode_utf16().count())
        }
        "ext2" | "ext3" | "ext4" => {
            if let Some(bad) = wanted.chars().find(|c| *c == '/' || c.is_control()) {
                return Err(trf!("{} does not allow “{bad}” in the name", "{} não aceita “{bad}” no nome", fs_label(fstype)));
            }
            (wanted.to_string(), 16, wanted.len())
        }
        "btrfs" => {
            if let Some(bad) = wanted.chars().find(|c| *c == '/' || c.is_control()) {
                return Err(trf!("Btrfs does not allow “{bad}” in the name", "Btrfs não aceita “{bad}” no nome"));
            }
            (wanted.to_string(), 255, wanted.len())
        }
        "xfs" => {
            if let Some(bad) = wanted.chars().find(|c| *c == '/' || c.is_control()) {
                return Err(trf!("XFS does not allow “{bad}” in the name", "XFS não aceita “{bad}” no nome"));
            }
            (wanted.to_string(), 12, wanted.len())
        }
        other => return Err(trf!("{} names can't be edited here", "{} não tem nome editável aqui", fs_label(other))),
    };
    if unit > limit {
        return Err(trf!("{} allows up to {limit} characters in the name", "{} aceita até {limit} letras no nome", fs_label(fstype)));
    }
    Ok(label)
}

fn udisksctl(verb: &str, device: &Path) -> Result<String, String> {
    run_udisksctl(Command::new("udisksctl").arg(verb).arg("-b").arg(device))
}

fn run_udisksctl(command: &mut Command) -> Result<String, String> {
    let output = command
        .output()
        .map_err(|e| trf!("udisksctl did not run: {e}", "udisksctl não rodou: {e}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    Err(udisks_error(&String::from_utf8_lossy(&output.stderr)))
}

/// "Mounted /dev/sdb2 at /run/media/ana/Meu HD" (older versions end with a dot).
pub fn parse_mounted_at(stdout: &str) -> Option<PathBuf> {
    let line = stdout.lines().find(|l| l.starts_with("Mounted "))?;
    let (_, at) = line.split_once(" at ")?;
    let at = at.trim_end();
    let at = at.strip_suffix('.').filter(|_| !Path::new(at).exists()).unwrap_or(at);
    Some(PathBuf::from(at))
}

/// udisks errors come as "Error mounting /dev/sdb2: GDBus.Error:…: <reason>";
/// only the reason is worth showing.
pub fn udisks_error(stderr: &str) -> String {
    let text = stderr.trim();
    if text.contains("NotAuthorized") || text.contains("not authorized") {
        return tr!("Not authorized", "Sem autorização para isso").to_string();
    }
    if text.contains("looking up object") {
        return tr!("Disk not found", "Disco não encontrado").to_string();
    }
    if text.contains("DeviceBusy") || text.contains("target is busy") {
        return tr!("The disk is in use", "O disco está em uso").to_string();
    }
    let reason = text.rsplit(": ").next().unwrap_or(text).trim();
    if reason.is_empty() { tr!("udisksctl failed", "udisksctl falhou").to_string() } else { reason.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    /// Saved from this machine (labels filled in as udev gives them).
    const LSBLK: &str = r#"{
   "blockdevices": [
      {"path": "/dev/sda", "label": null, "fstype": null, "mountpoint": null, "size": 4000787030016,
       "tran": "sata", "hotplug": false, "parttypename": null, "children": [
         {"path": "/dev/sda1", "label": "Backup", "fstype": "ext4", "mountpoint": "/media/Backup",
          "size": 4000785104896, "tran": null, "hotplug": false, "parttypename": "Linux filesystem"}
      ]},
      {"path": "/dev/sdb", "label": null, "fstype": null, "mountpoint": null, "size": 4000787030016,
       "tran": "usb", "hotplug": true, "parttypename": null, "children": [
         {"path": "/dev/sdb1", "label": null, "fstype": "vfat", "mountpoint": null, "size": 209715200,
          "tran": null, "hotplug": true, "parttypename": "EFI System"},
         {"path": "/dev/sdb2", "label": "Meu HD", "fstype": "ntfs", "mountpoint": null,
          "size": 4000575160320, "tran": null, "hotplug": true, "parttypename": "Microsoft basic data"}
      ]},
      {"path": "/dev/zram0", "label": "zram0", "fstype": "swap", "mountpoint": "[SWAP]", "size": 33554432000,
       "tran": null, "hotplug": false, "parttypename": null},
      {"path": "/dev/nvme0n1", "label": null, "fstype": null, "mountpoint": null, "size": 1000204886016,
       "tran": "nvme", "hotplug": false, "parttypename": null, "children": [
         {"path": "/dev/nvme0n1p2", "label": null, "fstype": "ext4", "mountpoint": "/boot",
          "size": 2147483648, "tran": "nvme", "hotplug": false, "parttypename": "Linux extended boot"},
         {"path": "/dev/nvme0n1p3", "label": "fedora", "fstype": "btrfs", "mountpoint": "/home",
          "size": 997426462720, "tran": "nvme", "hotplug": false, "parttypename": "Linux filesystem"},
         {"path": "/dev/nvme0n1p4", "label": null, "fstype": "ntfs", "mountpoint": null,
          "size": 775946240, "tran": "nvme", "hotplug": false, "parttypename": "Windows recovery environment"}
      ]}
   ]
}"#;

    #[test]
    fn lsblk_keeps_filesystems_and_inherits_the_disk() {
        let devices = parse_lsblk(LSBLK);
        let paths: Vec<_> = devices.iter().map(|d| d.device.to_string_lossy().into_owned()).collect();
        assert_eq!(paths, ["/dev/sda1", "/dev/sdb2", "/dev/nvme0n1p2", "/dev/nvme0n1p3"]);

        let usb = &devices[1];
        assert_eq!(usb.name(), "Meu HD");
        assert!(usb.hotplug && usb.mountpoint.is_none());
        assert_eq!(usb.transport.as_deref(), Some("usb"));
        assert_eq!(usb.describe(), format!("{} · NTFS · USB", format_size(4000575160320)));
        assert_eq!(devices[0].mountpoint.as_deref(), Some(Path::new("/media/Backup")));

        let offered = unmounted(&devices);
        assert_eq!(offered.len(), 1);
        assert_eq!(offered[0].device, PathBuf::from("/dev/sdb2"));
        assert_eq!(
            device_at(&devices, Path::new("/home")).map(|d| d.device.clone()),
            Some(PathBuf::from("/dev/nvme0n1p3"))
        );
    }

    #[test]
    fn lsblk_without_udev_keeps_only_what_is_mounted() {
        let json = r#"{"blockdevices": [
            {"path": "/dev/sdb2", "label": null, "fstype": null, "mountpoint": "/run/media/p/X", "size": 10,
             "tran": null, "hotplug": true, "parttypename": null},
            {"path": "/dev/sdb3", "label": null, "fstype": null, "mountpoint": null, "size": 10,
             "tran": null, "hotplug": true, "parttypename": null}]}"#;
        let devices = parse_lsblk(json);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name(), "sdb2");
        assert!(parse_lsblk("not json").is_empty());
    }

    #[test]
    fn udisks_answers() {
        assert_eq!(
            parse_mounted_at("Mounted /dev/sdb2 at /run/media/ana/Meu HD\n"),
            Some(PathBuf::from("/run/media/ana/Meu HD"))
        );
        assert_eq!(
            parse_mounted_at("Mounted /dev/sdc1 at /run/media/ana/PEN.\n"),
            Some(PathBuf::from("/run/media/ana/PEN"))
        );
        assert_eq!(
            udisks_error(
                "Error unmounting /dev/sdb2: GDBus.Error:org.freedesktop.UDisks2.Error.DeviceBusy: Error unmounting /dev/sdb2: target is busy\n"
            ),
            "The disk is in use"
        );
        assert_eq!(
            udisks_error(
                "Error mounting /dev/sdb2: GDBus.Error:org.freedesktop.UDisks2.Error.Failed: wrong fs type\n"
            ),
            "wrong fs type"
        );
        let table =
            b"/dev/sdb2 /run/media/p/Caf\\303\\251\\040\\377 ntfs3 rw 0 0\n/dev/sda1 /media/B ext4 rw 0 0\n";
        assert_eq!(
            mount_point_of(Path::new("/dev/sdb2"), table).map(|p| p.into_os_string().into_vec()),
            Some(b"/run/media/p/Caf\xc3\xa9 \xff".to_vec())
        );
        assert_eq!(mount_point_of(Path::new("/dev/sdc1"), table), None);
        assert_eq!(udisks_error("Error looking up object for device /dev/sdx1\n"), "Disk not found");
        assert_eq!(parse_mapped("Mapped file /tmp/a b.iso as /dev/loop3.\n"), Some(PathBuf::from("/dev/loop3")));
        assert_eq!(parse_mapped("nada\n"), None);
    }

    #[test]
    fn labels_follow_each_filesystem() {
        assert_eq!(label_for("vfat", " pendrive "), Ok("PENDRIVE".to_string()));
        assert!(label_for("vfat", "doze letras!").is_err());
        assert!(label_for("vfat", "A.B").is_err());
        assert!(label_for("vfat", "Música").is_err());
        assert_eq!(label_for("vfat", "abcdefghijk"), Ok("ABCDEFGHIJK".to_string()));
        assert!(label_for("vfat", "abcdefghijkl").is_err());
        assert_eq!(label_for("exfat", "Músicas da Ana T"), Err("exFAT allows up to 15 characters in the name".to_string()));
        assert_eq!(label_for("exfat", "Músicas da Ana"), Ok("Músicas da Ana".to_string()));
        assert_eq!(label_for("ntfs", &"n".repeat(32)), Ok("n".repeat(32)));
        assert!(label_for("ntfs", &"n".repeat(33)).is_err());
        // ext4 counts bytes: 8 "é" are 16 bytes, 9 are too many.
        assert!(label_for("ext4", &"é".repeat(8)).is_ok());
        assert!(label_for("ext4", &"é".repeat(9)).is_err());
        assert!(label_for("exfat", "  ").is_err());
        assert!(label_for("iso9660", "X").is_err());
    }

    #[test]
    fn an_image_is_written_only_onto_a_big_enough_usb_disk_that_does_not_hold_it() {
        let node = |path: &str, size: u64, tran: &str, children: &str| {
            format!(r#"{{"path": "{path}", "label": null, "fstype": null, "mountpoint": null, "size": {size},
              "tran": "{tran}", "hotplug": {}, "parttypename": null, "model": "M{path}", "children": [{children}]}}"#, tran == "usb")
        };
        let part = |path: &str, mountpoint: &str| {
            format!(r#"{{"path": "{path}", "label": "L", "fstype": "exfat", "mountpoint": {mountpoint}, "size": 1,
              "tran": null, "hotplug": true, "parttypename": null}}"#)
        };
        // A blank pendrive: no partition, no filesystem.
        let blank = node("/dev/sde", 16, "usb", "").replace(r#", "children": []"#, "");
        let read_only = node("/dev/sdf", 16, "usb", &part("/dev/sdf1", "null").replace(r#""size": 1,"#, r#""size": 1, "ro": true,"#));
        let json = format!(
            r#"{{"blockdevices": [{}, {}, {}, {}, {blank}, {read_only}]}}"#,
            node("/dev/sda", 500, "sata", &part("/dev/sda1", r#""/home""#)),
            node("/dev/sdb", 32, "usb", &part("/dev/sdb1", "null")),
            node("/dev/sdc", 64, "usb", &part("/dev/sdc1", r#""/run/media/p/X""#)),
            node("/dev/sdd", 4, "usb", &part("/dev/sdd1", "null")),
        );
        let devices = parse_lsblk(&json);
        assert_eq!(unmounted(&devices).len(), 4, "the blank pendrive is offered in Discos too");
        let targets = write_targets(&devices, Path::new("/run/media/p/X/a.iso"), 10);
        assert_eq!(targets.len(), 2, "{targets:?}");
        assert_eq!(targets[0].device, PathBuf::from("/dev/sdb"));
        assert_eq!((targets[0].name.as_str(), targets[0].size), ("M/dev/sdb", 32));
        assert!(targets[0].detail.ends_with("exFAT · USB"), "{}", targets[0].detail);
        assert_eq!((targets[1].device.as_path(), targets[1].detail.as_str()), (Path::new("/dev/sde"), "16 B · USB"));
    }

    #[test]
    fn udev_fills_what_lsblk_could_not_read() {
        let record = "S:disk/by-uuid/X\nE:ID_FS_TYPE=exfat\nE:ID_FS_LABEL=Meu_Disco\nE:ID_FS_LABEL_ENC=Meu\\x20Disco\\xc3\\xa9\n";
        assert_eq!(parse_udev(record), Some(("exfat".to_string(), Some("Meu Discoé".to_string()))));
        assert_eq!(parse_udev("E:ID_FS_TYPE=\n"), None);

        let json = r#"{"blockdevices": [
            {"path": "/dev/sdc", "label": null, "fstype": null, "mountpoint": null, "size": 32000000000,
             "tran": "usb", "hotplug": true, "parttypename": null, "maj:min": "8:32", "model": "SanDisk  ",
             "children": [
               {"path": "/dev/sdc1", "label": null, "fstype": null, "mountpoint": null, "size": 31000000000,
                "tran": null, "hotplug": true, "parttypename": null, "maj:min": "8:33", "model": null}]},
            {"path": "/dev/loop0", "label": null, "fstype": null, "mountpoint": null, "size": 67108864,
             "tran": null, "hotplug": false, "parttypename": null, "maj:min": "7:0", "model": null},
            {"path": "/dev/loop1", "label": null, "fstype": "squashfs", "mountpoint": null, "size": 1,
             "tran": null, "hotplug": false, "parttypename": null, "maj:min": "7:1", "model": null}]}"#;
        let udev = |majmin: &str| match majmin {
            "8:33" => Some(("exfat".to_string(), Some("SanDisk".to_string()))),
            "7:0" => Some(("vfat".to_string(), Some("IMAGEM".to_string()))),
            _ => None,
        };
        let backing = |device: &Path| {
            (device == Path::new("/dev/loop0")).then(|| PathBuf::from("/home/p/a.img"))
        };
        let devices = parse_lsblk_with(json, &Probe { udev: &udev, backing: &backing });
        assert_eq!(devices.len(), 2, "{devices:?}");
        let stick = &devices[0];
        assert_eq!((stick.name(), stick.fstype.as_deref()), ("SanDisk".to_string(), Some("exfat")));
        assert_eq!(stick.model.as_deref(), Some("SanDisk"));
        assert_eq!(stick.disk, PathBuf::from("/dev/sdc"));
        let image = &devices[1];
        assert_eq!(image.backing_file.as_deref(), Some(Path::new("/home/p/a.img")));
        assert!(image.hotplug, "an opened image can be ejected");
        assert_eq!(image.disk, PathBuf::from("/dev/loop0"));
        let luks = r#"{"blockdevices": [
            {"path": "/dev/sdd", "label": null, "fstype": null, "mountpoint": null, "size": 8, "tran": "usb",
             "hotplug": true, "parttypename": null, "children": [
               {"path": "/dev/sdd1", "label": "Vault", "fstype": "crypto_LUKS", "mountpoint": null, "size": 8,
                "tran": null, "hotplug": true, "parttypename": null}]},
            {"path": "/dev/sde1", "label": null, "fstype": "crypto_LUKS", "mountpoint": null, "size": 8, "tran": "usb",
             "hotplug": true, "parttypename": null, "children": [
               {"path": "/dev/mapper/luks-1", "label": "Dentro", "fstype": "exfat", "mountpoint": "/run/media/p/Dentro",
                "size": 7, "tran": null, "hotplug": false, "parttypename": null}]}]}"#;
        let devices = parse_lsblk(luks);
        assert_eq!(devices.len(), 2);
        assert!(devices[0].locked && devices[0].describe().contains("Encrypted"));
        assert_eq!(unmounted(&devices).len(), 1, "a locked disk is offered to open");
        assert!(!devices[1].locked && devices[1].hotplug);
        let internal = luks.replace("\"hotplug\": true", "\"hotplug\": false").replace("\"usb\"", "\"sata\"");
        assert!(parse_lsblk(&internal).iter().all(|d| !d.locked), "an internal encrypted partition stays hidden");
        assert_eq!(devices[1].disk, PathBuf::from("/dev/sde1"));
        // Without a probe, loops stay out.
        assert!(parse_lsblk(json).iter().all(|d| d.backing_file.is_none() && !d.device.starts_with("/dev/loop")));
    }

    #[test]
    fn unlabeled_blank_rm_and_hybrid_iso_pendrives_appear_in_unmounted() {
        let json = r#"{"blockdevices": [
            {"path": "/dev/sdc", "label": null, "fstype": null, "mountpoint": null, "size": 32000000000,
             "tran": "usb", "hotplug": true, "rm": true, "parttypename": null, "model": "Cruzer Fit",
             "children": [
               {"path": "/dev/sdc1", "label": null, "fstype": "vfat", "mountpoint": null, "size": 31990000000,
                "tran": null, "hotplug": true, "rm": true, "parttypename": "Microsoft basic data"}
             ]},
            {"path": "/dev/sdd", "label": null, "fstype": null, "mountpoint": null, "size": 16000000000,
             "tran": "usb", "hotplug": true, "rm": true, "parttypename": null, "model": "Blank Stick"},
            {"path": "/dev/sde", "label": null, "fstype": null, "mountpoint": null, "size": 64000000000,
             "tran": null, "hotplug": false, "rm": true, "parttypename": null, "model": "SD Reader",
             "children": [
               {"path": "/dev/sde1", "label": null, "fstype": "exfat", "mountpoint": null, "size": 63990000000,
                "tran": null, "hotplug": false, "rm": true, "parttypename": null}
             ]},
            {"path": "/dev/sdf", "label": null, "fstype": "iso9660", "mountpoint": null, "size": 8000000000,
             "tran": "usb", "hotplug": true, "rm": true, "parttypename": null, "model": "Fedora Live",
             "children": [
               {"path": "/dev/sdf2", "label": "ANACONDA", "fstype": "vfat", "mountpoint": null, "size": 10000000,
                "tran": null, "hotplug": true, "rm": true, "parttypename": "EFI System"}
             ]}
        ]}"#;
        let devices = parse_lsblk(json);
        let offered = unmounted(&devices);
        let names: Vec<_> = offered.iter().map(|d| (d.device.to_string_lossy().into_owned(), d.name(), d.fstype.clone())).collect();
        assert_eq!(names, vec![
            ("/dev/sdc1".to_string(), "Cruzer Fit".to_string(), Some("vfat".to_string())),
            ("/dev/sdd".to_string(), "Blank Stick".to_string(), None),
            ("/dev/sde1".to_string(), "SD Reader".to_string(), Some("exfat".to_string())),
            ("/dev/sdf".to_string(), "Fedora Live".to_string(), Some("iso9660".to_string())),
        ]);
    }

    #[test]
    fn write_targets_rejects_zero_size_symlinked_source_and_os_mounts() {
        let dir = tempfile::tempdir().unwrap();
        let real_iso = dir.path().join("a.iso");
        std::fs::write(&real_iso, b"iso").unwrap();
        let link_iso = dir.path().join("link.iso");
        std::os::unix::fs::symlink(&real_iso, &link_iso).unwrap();
        let usb = |dev: &str, mp: Option<&str>| BlockDevice {
            device: PathBuf::from(format!("{dev}1")),
            label: Some("USB".into()),
            fstype: Some("exfat".into()),
            mountpoint: mp.map(PathBuf::from),
            size: 32_000,
            transport: Some("usb".into()),
            hotplug: true,
            model: Some("Stick".into()),
            disk: PathBuf::from(dev),
            disk_size: 32_000,
            backing_file: None,
            locked: false,
            read_only: false,
        };
        assert!(write_targets(&[usb("/dev/sdb", None)], &real_iso, 0).is_empty());
        assert!(write_targets(&[usb("/dev/sdb", Some("/"))], &real_iso, 10).is_empty());
        assert!(write_targets(&[usb("/dev/sdb", Some("/boot"))], &real_iso, 10).is_empty());
        assert!(write_targets(&[usb("/dev/sdb", Some(dir.path().to_str().unwrap()))], &link_iso, 10).is_empty());
    }
}
