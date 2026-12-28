//! Disk actions that change a disk (name, format, check, repair, unlock,
//! power off, write an image) over UDisks2 on the system bus. Every one goes
//! through [`guard`], the single door: a disk the system calls internal is
//! refused, and under `QUACK_DISK_SANDBOX=<folder>` only images inside that
//! folder. Only writing an image onto a real disk asks for a password (the
//! system's own window); everything else gets "no" from polkit instead.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;

use qk_core::disks::BlockDevice;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, Value};

const DEST: &str = "org.freedesktop.UDisks2";
const BLOCK: &str = "org.freedesktop.UDisks2.Block";
const LOOP: &str = "org.freedesktop.UDisks2.Loop";
const FILESYSTEM: &str = "org.freedesktop.UDisks2.Filesystem";
const ENCRYPTED: &str = "org.freedesktop.UDisks2.Encrypted";
const JOB: &str = "org.freedesktop.UDisks2.Job";

/// A disk the door let through.
pub struct Block {
    conn: Connection,
    path: OwnedObjectPath,
    /// The image file behind it, when it is an image opened as a disk.
    pub image: Option<PathBuf>,
}

impl Block {
    fn proxy(&self, interface: &'static str) -> Result<Proxy<'_>, String> {
        Proxy::new(&self.conn, DEST, self.path.as_ref(), interface).map_err(err)
    }

    /// udisks' name for the filesystem on it ("exfat", "vfat"…).
    pub fn fstype(&self) -> Result<String, String> {
        self.proxy(BLOCK)?.get_property::<String>("IdType").map_err(err)
    }
}

/// Never ask: the call fails instead of opening a password window.
fn options() -> HashMap<&'static str, Value<'static>> {
    HashMap::from([("auth.no_user_interaction", Value::from(true))])
}

fn err(error: zbus::Error) -> String {
    let text = match &error {
        zbus::Error::MethodError(name, detail, _) => {
            format!("{}: {}", name.as_str(), detail.as_deref().unwrap_or_default())
        }
        zbus::Error::FDO(fdo) => fdo.to_string(),
        other => other.to_string(),
    };
    qk_core::disks::udisks_error(&text)
}

/// The udisks object for `device`.
fn resolve(conn: &Connection, device: &Path) -> Result<OwnedObjectPath, String> {
    let manager = Proxy::new(conn, DEST, "/org/freedesktop/UDisks2/Manager", "org.freedesktop.UDisks2.Manager")
        .map_err(err)?;
    // Device nodes are ASCII; anything else is not one udisks made.
    let name = device.to_str().ok_or_else(|| tr!("Disk not found", "Disco não encontrado").to_string())?;
    let spec = HashMap::from([("path", Value::from(name))]);
    let found: Vec<OwnedObjectPath> = manager.call("ResolveDevice", &(spec, options())).map_err(err)?;
    found.into_iter().next().ok_or_else(|| tr!("Disk not found", "Disco não encontrado").to_string())
}

/// Opens `device` for a change, or says why not.
pub fn guard(device: &Path) -> Result<Block, String> {
    let conn = Connection::system().map_err(err)?;
    let path = resolve(&conn, device)?;
    let block = Block { conn, path, image: None };
    // An opened encrypted disk is judged by the disk under it.
    let under = block.crypto_backing();
    let judged = match &under {
        Some(path) => Block { conn: block.conn.clone(), path: path.clone(), image: None },
        None => Block { conn: block.conn.clone(), path: block.path.clone(), image: None },
    };
    let system: bool = judged.proxy(BLOCK)?.get_property("HintSystem").map_err(err)?;
    // An image this user opened is theirs, though udisks calls every loop internal.
    // Partitions of a loop device inherit ownership from their parent table object.
    let loop_owner = |target: &Block| {
        target.proxy(LOOP).ok().and_then(|proxy| {
            let file: Vec<u8> = proxy.get_property("BackingFile").ok()?;
            let owner: u32 = proxy.get_property("SetupByUID").ok()?;
            let file = file.split(|b| *b == 0).next().unwrap_or_default().to_vec();
            Some((PathBuf::from(OsString::from_vec(file)), owner))
        })
    };
    let image = loop_owner(&judged).or_else(|| {
        let table: OwnedObjectPath = judged
            .proxy("org.freedesktop.UDisks2.Partition")
            .ok()?
            .get_property("Table")
            .ok()?;
        let parent = Block { conn: block.conn.clone(), path: table, image: None };
        loop_owner(&parent)
    });
    // SAFETY: getuid has no preconditions and cannot fail.
    let mine = image.as_ref().is_some_and(|(_, owner)| *owner == unsafe { libc::getuid() });
    #[cfg(feature = "test-hooks")]
    let sandbox = std::env::var_os("QUACK_DISK_SANDBOX");
    #[cfg(not(feature = "test-hooks"))]
    let sandbox = None;
    admit(system, image.as_ref().map(|(file, _)| file.as_path()), mine, sandbox)?;
    Ok(Block { image: image.map(|(file, _)| file), ..block })
}

/// Under `QUACK_DISK_SANDBOX` (with `test-hooks`), mounting and unmounting
/// obey the door too: a test never touches a real disk. Otherwise anything goes.
pub fn sandbox_allows(device: &Path) -> Result<(), String> {
    #[cfg(feature = "test-hooks")]
    if std::env::var_os("QUACK_DISK_SANDBOX").is_some() {
        return guard(device).map(|_| ());
    }
    let _ = device;
    Ok(())
}

/// The door's rule, apart from the bus so it can be tested.
fn admit(system: bool, image: Option<&Path>, mine: bool, sandbox: Option<OsString>) -> Result<(), String> {
    if let Some(sandbox) = sandbox {
        let inside = image.zip(std::fs::canonicalize(sandbox).ok()).is_some_and(|(file, root)| {
            std::fs::canonicalize(file).is_ok_and(|file| file.starts_with(root))
        });
        if !inside || !mine {
            return Err(tr!("Outside the test sandbox", "Fora do sandbox de teste").to_string());
        }
    }
    if system && !mine {
        return Err(tr!("Quack never touches internal disks", "O Quack não mexe em disco interno").to_string());
    }
    Ok(())
}

impl Block {
    /// The encrypted container this opened disk lives in.
    fn crypto_backing(&self) -> Option<OwnedObjectPath> {
        let path: OwnedObjectPath = self.proxy(BLOCK).ok()?.get_property("CryptoBackingDevice").ok()?;
        (path.as_str() != "/").then_some(path)
    }

    /// Locks the container under this opened disk, when it is one.
    fn lock_backing(&self) -> Result<(), String> {
        let Some(backing) = self.crypto_backing() else { return Ok(()) };
        let encrypted = Proxy::new(&self.conn, DEST, backing.as_ref(), ENCRYPTED).map_err(err)?;
        encrypted.call::<_, _, ()>("Lock", &(options(),)).map_err(err)
    }

    /// Unmounts each of `devices` mounted on `disk`, recording where they
    /// were mounted in `left`.
    fn unmount_on(&self, disk: &Path, devices: &[BlockDevice], left: &mut Vec<PathBuf>) -> Result<(), String> {
        for mounted in devices.iter().filter(|d| d.disk == disk) {
            let Some(point) = &mounted.mountpoint else { continue };
            let object = resolve(&self.conn, &mounted.device)?;
            let filesystem = Proxy::new(&self.conn, DEST, object.as_ref(), FILESYSTEM).map_err(err)?;
            filesystem.call::<_, _, ()>("Unmount", &(options(),)).map_err(err)?;
            left.push(point.clone());
        }
        Ok(())
    }

    /// Locks every opened encrypted part of `disk`: it keeps the disk busy.
    fn lock_opened_on(&self, disk: &Path, devices: &[BlockDevice]) -> Result<(), String> {
        for opened in devices.iter().filter(|d| d.disk == disk) {
            // A device gone since the listing has nothing left to lock.
            let Ok(path) = resolve(&self.conn, &opened.device) else { continue };
            Block { conn: self.conn.clone(), path, image: None }.lock_backing()?;
        }
        Ok(())
    }

    fn mount(&self) -> Result<PathBuf, String> {
        let filesystem = self.proxy(FILESYSTEM)?;
        filesystem.call::<_, _, String>("Mount", &(options(),)).map(PathBuf::from).map_err(err)
    }
}

/// Opens the encrypted `device` with `passphrase` and mounts what is inside;
/// where it was mounted.
pub fn unlock(device: &Path, passphrase: &str) -> Result<PathBuf, String> {
    let block = guard(device)?;
    let encrypted = block.proxy(ENCRYPTED)?;
    let opened: OwnedObjectPath = encrypted.call("Unlock", &(passphrase, options())).map_err(|error| {
        // cryptsetup's "No key available" comes back as a failed activation.
        let text = error.to_string();
        if text.contains("No key") || text.contains("passphrase") {
            tr!("Wrong password", "Senha incorreta").to_string()
        } else {
            err(error)
        }
    })?;
    let inside = Block { conn: block.conn.clone(), path: opened, image: None };
    inside.mount().inspect_err(|_| {
        // Open but not mounted would leave no way to lock it from here.
        let _ = encrypted.call::<_, _, ()>("Lock", &(options(),));
    })
}

/// After `device` was unmounted: the encrypted container under it is locked
/// again. Locking takes nothing away, so no door to pass.
pub fn lock_after_unmount(device: &Path) -> Result<(), String> {
    let conn = Connection::system().map_err(err)?;
    let block = Block { path: resolve(&conn, device)?, conn, image: None };
    block.lock_backing()
}

/// Gives the filesystem on `device` a new name, fitted to what it allows.
pub fn set_label(device: &Path, wanted: &str) -> Result<(), String> {
    let block = guard(device)?;
    let label = qk_core::disks::label_for(&block.fstype()?, wanted)?;
    let filesystem = block.proxy(FILESYSTEM)?;
    filesystem.call::<_, _, ()>("SetLabel", &(label, options())).map_err(err)
}

/// How a check ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    Clean,
    Repaired,
}

/// Erases `device` into a new `fstype` ("exfat", "vfat", "ntfs", "ext4")
/// named `label`, unmounting it first (where it was goes into `left`). An
/// ext4 disk is handed to this user.
pub fn format(
    device: &Path,
    fstype: &str,
    label: &str,
    devices: &[BlockDevice],
    left: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let block = guard(device)?;
    let label = qk_core::disks::label_for(fstype, label)?;
    let targets: Vec<BlockDevice> = devices
        .iter()
        .filter(|d| d.device == device || d.disk == device)
        .map(|d| BlockDevice { disk: device.to_path_buf(), ..d.clone() })
        .collect();
    block.unmount_on(device, &targets, left)?;
    block.lock_opened_on(device, &targets)?;
    let mut options = options();
    options.insert("label", Value::from(label));
    options.insert("update-partition-type", Value::from(true));
    if fstype == "ext4" {
        options.insert("take-ownership", Value::from(true));
    }
    let proxy = block.proxy(BLOCK)?;
    proxy.call::<_, _, ()>("Format", &(fstype, options)).map_err(err)
}

/// `device` alone, as its own disk, for [`Block::unmount_on`].
fn only(device: &Path, devices: &[BlockDevice]) -> Vec<BlockDevice> {
    devices
        .iter()
        .filter(|d| d.device == device)
        .map(|d| BlockDevice { disk: device.to_path_buf(), ..d.clone() })
        .collect()
}

/// Checks the filesystem on `device` and repairs it when the check finds a
/// problem; a mounted disk is unmounted for it (into `left`) and mounted
/// again after. `progress` hears udisks' fraction (`None` while it gives
/// none); setting `cancel` stops the running job.
pub fn check(
    device: &Path,
    devices: &[BlockDevice],
    left: &mut Vec<PathBuf>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(Option<f32>) + Sync),
) -> Result<Checked, String> {
    if cancel.load(Relaxed) {
        return Err(tr!("Check canceled", "Verificação cancelada").to_string());
    }
    let block = guard(device)?;
    block.unmount_on(device, &only(device, devices), left)?;
    let filesystem = block.proxy(FILESYSTEM)?;
    let done = AtomicBool::new(false);
    let outcome = std::thread::scope(|scope| {
        scope.spawn(|| watch_job(&block, &done, cancel, progress));
        let outcome = (|| {
            let clean: bool = filesystem.call("Check", &(options(),)).map_err(err)?;
            if clean {
                return Ok(Checked::Clean);
            }
            if cancel.load(Relaxed) {
                return Err(tr!("Check canceled", "Verificação cancelada").to_string());
            }
            let repaired: bool = filesystem.call("Repair", &(options(),)).map_err(err)?;
            if repaired { Ok(Checked::Repaired) } else { Err(tr!("Could not repair the disk", "Não deu para reparar o disco").to_string()) }
        })();
        done.store(true, Relaxed);
        outcome
    });
    if !left.is_empty() && block.mount().is_ok_and(|again| left.contains(&again)) {
        // Back where it was: nothing left after all.
        left.clear();
    }
    match outcome {
        Err(error) if cancel.load(Relaxed) && error.to_lowercase().contains("cancel") => {
            Err(tr!("Check canceled", "Verificação cancelada").to_string())
        }
        other => other,
    }
}

/// Polls this user's check or repair job on `block` until `done`: reports
/// its progress and cancels it once `cancel` is set. The whole object tree is
/// read only until the job shows up; then just the job.
fn watch_job(block: &Block, done: &AtomicBool, cancel: &AtomicBool, progress: &(dyn Fn(Option<f32>) + Sync)) {
    let Ok(manager) = zbus::blocking::fdo::ObjectManagerProxy::builder(&block.conn)
        .destination(DEST)
        .and_then(|b| b.path("/org/freedesktop/UDisks2"))
        .and_then(|b| b.build())
    else {
        return;
    };
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let mut job: Option<Proxy> = None;
    let mut cancelled = false;
    while !done.load(Relaxed) {
        if job.is_none() {
            let objects = manager.get_managed_objects().unwrap_or_default();
            let ours = objects.iter().find_map(|(path, interfaces)| {
                let (_, props) = interfaces.iter().find(|(name, _)| name.as_str() == JOB)?;
                let operation = props.get("Operation").and_then(|v| String::try_from(v.try_clone().ok()?).ok())?;
                let owner = props.get("StartedByUID").and_then(|v| u32::try_from(v).ok())?;
                let objects = props.get("Objects").and_then(|v| Vec::<OwnedObjectPath>::try_from(v.try_clone().ok()?).ok())?;
                let mine = owner == uid && operation.starts_with("filesystem-") && objects.contains(&block.path);
                mine.then(|| path.clone())
            });
            // Uncached: a cached property would outlive the job and hide its end.
            job = ours.and_then(|path| {
                zbus::blocking::proxy::Builder::<Proxy>::new(&block.conn)
                    .destination(DEST)
                    .and_then(|b| b.path(path))
                    .and_then(|b| b.interface(JOB))
                    .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
                    .and_then(|b| b.build())
                    .ok()
            });
        }
        let mut ended = false;
        if let Some(proxy) = &job {
            if cancel.load(Relaxed) && !cancelled {
                cancelled = proxy.call::<_, _, ()>("Cancel", &(options(),)).is_ok();
            }
            let valid = proxy.get_property::<bool>("ProgressValid");
            let fraction = proxy.get_property::<f64>("Progress");
            match (valid, fraction) {
                (Ok(valid), Ok(fraction)) => progress(valid.then_some(fraction as f32)),
                // The job ended; Repair may start another.
                _ => ended = true,
            }
        }
        if ended {
            job = None;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Unmounts everything `devices` shows mounted on the same disk as `device`
/// (into `left`), then switches the disk off; an image stops being a disk.
pub fn power_off(device: &Path, devices: &[BlockDevice], left: &mut Vec<PathBuf>) -> Result<(), String> {
    let block = guard(device)?;
    let disk = devices.iter().find(|d| d.device == device).map_or(device, |d| d.disk.as_path());
    block.unmount_on(disk, devices, left)?;
    // An opened encrypted disk keeps the one under it busy.
    block.lock_opened_on(disk, devices)?;
    let whole = Block { conn: block.conn.clone(), path: resolve(&block.conn, disk)?, image: None };
    if block.image.is_some() {
        let image = whole.proxy(LOOP)?;
        return image.call::<_, _, ()>("Delete", &(options(),)).map_err(err);
    }
    let drive: OwnedObjectPath = whole.proxy(BLOCK)?.get_property("Drive").map_err(err)?;
    let drive = Proxy::new(&block.conn, DEST, drive.as_ref(), "org.freedesktop.UDisks2.Drive").map_err(err)?;
    drive.call::<_, _, ()>("PowerOff", &(options(),)).map_err(err)
}

/// The whole disk `device`, open for an image to be written over it; what
/// was mounted on it is unmounted first (into `left`). An image opened as a
/// disk is written through its own file. A real disk asks polkit, which
/// shows the system's password window: the one action here that does.
pub fn open_for_restore(
    device: &Path,
    expected_size: u64,
    devices: &[BlockDevice],
    left: &mut Vec<PathBuf>,
) -> Result<std::fs::File, String> {
    let block = guard(device)?;
    if block.proxy("org.freedesktop.UDisks2.Partition").is_ok() {
        return Err(tr!("Only a whole disk can receive an image", "Só um disco inteiro pode receber uma imagem").to_string());
    }
    // An image opened only for reading stays as it is, file included.
    let proxy = block.proxy(BLOCK)?;
    if proxy.get_property::<bool>("ReadOnly").map_err(err)? {
        return Err(tr!("The disk is open read-only", "O disco está aberto só para leitura").to_string());
    }
    let actual_size: u64 = proxy.get_property("Size").map_err(err)?;
    if actual_size != expected_size {
        return Err(tr!("The device changed since it was listed", "O dispositivo mudou desde a listagem").to_string());
    }
    block.unmount_on(device, devices, left)?;
    block.lock_opened_on(device, devices)?;
    if let Some(image) = &block.image {
        return std::fs::File::options().write(true).open(image).map_err(|error| error.to_string());
    }
    let ask = HashMap::<&str, Value>::new();
    let opened = block.proxy(BLOCK)?.call::<_, _, zbus::zvariant::OwnedFd>("OpenForRestore", &(ask,));
    match opened {
        Ok(fd) => Ok(std::fs::File::from(std::os::fd::OwnedFd::from(fd))),
        Err(error) => {
            // The password refused or cancelled: what was mounted comes back.
            // shortcut: an encrypted part stays locked, it needs its own password again.
            let mut remounted = Vec::new();
            for mounted in devices.iter().filter(|d| d.disk == device) {
                let Some(point) = &mounted.mountpoint else { continue };
                if qk_core::disks::mount(&mounted.device).is_ok() {
                    remounted.push(point.clone());
                }
            }
            left.retain(|p| !remounted.contains(p));
            Err(err(error))
        }
    }
}

/// Opens `image` as a read-only disk and mounts what is on it; where the
/// first one was mounted. Ejecting it frees the image: the disk goes away
/// once nothing on it is mounted.
pub fn open_image(image: &Path) -> Result<PathBuf, String> {
    // Opened before: the same disk, not a second one.
    let (device, fresh) = match qk_core::disks::loop_of(image) {
        Some(device) => (device, false),
        None => (qk_core::disks::loop_setup(image)?, true),
    };
    // udev reads the new disk before its filesystems can be mounted.
    let _ = std::process::Command::new("udevadm")
        .args(["settle", "-t", "5"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let mut first = None;
    for part in qk_core::disks::block_devices_on(std::slice::from_ref(&device)) {
        let point = match part.mountpoint {
            Some(point) => Some(point),
            None if part.fstype.is_some() && !part.locked => qk_core::disks::mount(&part.device).ok(),
            None => None,
        };
        if let Some(point) = point {
            first.get_or_insert(point);
        }
    }
    let Some(point) = first else {
        if fresh {
            let _ = qk_core::disks::loop_delete(&device);
        }
        return Err(tr!("The image has nothing to open", "A imagem não tem nada para abrir").to_string());
    };
    // Only once mounted: with nothing holding it, the disk would go at once.
    // The image is open either way; a failure only leaves the disk after ejecting.
    let autoclear = Connection::system().map_err(err).and_then(|conn| {
        let looped = Block { path: resolve(&conn, &device)?, conn, image: None };
        let proxy = looped.proxy(LOOP)?;
        proxy.call::<_, _, ()>("SetAutoclear", &(true, options())).map_err(err)
    });
    if let Err(error) = autoclear {
        qk_core::log::warn("udisks", format_args!("autoclear {}: {error}", device.display()));
    }
    Ok(point)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_door_refuses_internal_disks_and_anything_outside_the_sandbox() {
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("a.img");
        std::fs::write(&image, b"x").unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();

        // A pendrive: not internal.
        assert!(admit(false, None, false, None).is_ok());
        // The system disk, and someone else's image.
        assert!(admit(true, None, false, None).is_err());
        assert!(admit(true, Some(&image), false, None).is_err());
        // An image this user opened.
        assert!(admit(true, Some(&image), true, None).is_ok());

        let sandbox = || Some(root.path().as_os_str().to_owned());
        assert!(admit(true, Some(&image), true, sandbox()).is_ok());
        assert!(admit(false, None, false, sandbox()).is_err(), "a real pendrive is out of the test's reach");
        assert!(admit(true, Some(outside.path()), true, sandbox()).is_err());
        let sneaky = root.path().join("..").join(outside.path().file_name().unwrap());
        assert!(admit(true, Some(&sneaky), true, sandbox()).is_err());
    }
}
