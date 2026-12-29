//! Folder watches straight on inotify. `notify` keeps two copies of every watched path and
//! the index needed a third: 360 MB for 600,000 folders. Here a folder is one node of a tree
//! and keeps only its own name.

use hashbrown::hash_table::{Entry, HashTable};
use notify::event::{CreateKind, DataChange, Flag, MetadataKind, ModifyKind, RemoveKind};
use notify::event::{EventKind, RenameMode};
use notify::Event;
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, PipeReader, PipeWriter, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What the index reacts to. Opening and closing stay out: the scan opens every folder right
/// after watching it, and each one would come back as an event.
const CHANGES: u32 = libc::IN_ATTRIB
    | libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_DELETE_SELF
    | libc::IN_MODIFY
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_MOVE_SELF;

const ROOT: u32 = 0;
const NONE: u32 = u32::MAX;
const UNWATCHED: i32 = -1;

#[derive(Clone, Copy)]
struct Node {
    parent: u32,
    first_child: u32,
    next: u32,
    previous: u32,
    watch: i32,
    name: u32,
    name_len: u16,
    /// The last request for this folder failed. A watch it had from before still reports.
    refused: bool,
}

impl Node {
    const EMPTY: Self = Self {
        parent: NONE,
        first_child: NONE,
        next: NONE,
        previous: NONE,
        watch: UNWATCHED,
        name: 0,
        name_len: 0,
        refused: false,
    };

    fn name<'a>(&self, names: &'a [u8]) -> &'a [u8] {
        &names[self.name as usize..][..self.name_len as usize]
    }
}

/// The watched folders and the folders on the way to them. The names live side by side in one
/// buffer, and both tables hold node numbers, which is what keeps a folder near 60 bytes.
struct Tree {
    nodes: Vec<Node>,
    free: Vec<u32>,
    names: Vec<u8>,
    unused_names: usize,
    by_name: HashTable<u32>,
    by_watch: HashTable<u32>,
    hasher: RandomState,
}

impl Tree {
    fn new() -> Self {
        Self {
            nodes: vec![Node::EMPTY],
            free: Vec::new(),
            names: Vec::new(),
            unused_names: 0,
            by_name: HashTable::new(),
            by_watch: HashTable::new(),
            hasher: RandomState::new(),
        }
    }

    fn find(&self, path: &Path) -> Option<u32> {
        names_of(path).try_fold(ROOT, |node, name| self.child(node, name))
    }

    fn child(&self, parent: u32, name: &[u8]) -> Option<u32> {
        let hash = self.hasher.hash_one((parent, name));
        self.by_name
            .find(hash, |&node| {
                let node = &self.nodes[node as usize];
                node.parent == parent && node.name(&self.names) == name
            })
            .copied()
    }

    fn watched(&self, path: &Path) -> bool {
        self.find(path).is_some_and(|node| {
            let node = &self.nodes[node as usize];
            node.watch != UNWATCHED && !node.refused
        })
    }

    fn of_watch(&self, watch: i32) -> Option<u32> {
        self.by_watch
            .find(self.hasher.hash_one(watch), |&node| {
                self.nodes[node as usize].watch == watch
            })
            .copied()
    }

    fn path(&self, node: u32) -> PathBuf {
        let mut names = Vec::new();
        let mut at = node;
        while at != ROOT {
            let node = &self.nodes[at as usize];
            names.push(OsStr::from_bytes(node.name(&self.names)));
            at = node.parent;
        }
        let mut path = PathBuf::from("/");
        path.extend(names.iter().rev());
        path
    }

    /// Returns the watch the folder had before, when it is another one.
    fn insert(&mut self, path: &Path, watch: i32) -> Option<i32> {
        let mut node = ROOT;
        for name in names_of(path) {
            node = match self.child(node, name) {
                Some(child) => child,
                None => self.add_child(node, name),
            };
        }
        let old = if self.nodes[node as usize].watch == watch {
            None
        } else {
            self.take_watch(node)
        };
        self.nodes[node as usize].watch = watch;
        self.nodes[node as usize].refused = false;
        let (nodes, hasher) = (&self.nodes, &self.hasher);
        match self.by_watch.entry(
            hasher.hash_one(watch),
            |&node| nodes[node as usize].watch == watch,
            |&node| hasher.hash_one(nodes[node as usize].watch),
        ) {
            Entry::Occupied(mut entry) => *entry.get_mut() = node,
            Entry::Vacant(entry) => {
                entry.insert(node);
            }
        }
        old
    }

    fn add_child(&mut self, parent: u32, name: &[u8]) -> u32 {
        let new = Node {
            parent,
            next: self.nodes[parent as usize].first_child,
            name: self.names.len() as u32,
            name_len: name.len() as u16,
            ..Node::EMPTY
        };
        self.names.extend_from_slice(name);
        let node = match self.free.pop() {
            Some(node) => {
                self.nodes[node as usize] = new;
                node
            }
            None => {
                self.nodes.push(new);
                (self.nodes.len() - 1) as u32
            }
        };
        if new.next != NONE {
            self.nodes[new.next as usize].previous = node;
        }
        self.nodes[parent as usize].first_child = node;
        let (nodes, names, hasher) = (&self.nodes, &self.names, &self.hasher);
        self.by_name
            .insert_unique(hasher.hash_one((parent, name)), node, |&node| {
                let node = &nodes[node as usize];
                hasher.hash_one((node.parent, node.name(names)))
            });
        node
    }

    /// Leaves the folder unwatched and returns the watch to give back. Two paths to one folder
    /// (a bind mount) share a watch: it belongs to the last one that asked for it.
    fn take_watch(&mut self, node: u32) -> Option<i32> {
        let watch = std::mem::replace(&mut self.nodes[node as usize].watch, UNWATCHED);
        self.by_watch
            .find_entry(self.hasher.hash_one(watch), |&owner| owner == node)
            .ok()?
            .remove();
        Some(watch)
    }

    /// Takes a folder and everything under it out, and returns the watches to give back.
    fn remove(&mut self, top: u32) -> Vec<i32> {
        if top == ROOT {
            let watches = self.by_watch.iter();
            let watches = watches.map(|&n| self.nodes[n as usize].watch).collect();
            *self = Self::new();
            return watches;
        }
        let mut watches = Vec::new();
        let parent = self.nodes[top as usize].parent;
        let mut pending = vec![top];
        while let Some(node) = pending.pop() {
            let mut child = self.nodes[node as usize].first_child;
            while child != NONE {
                pending.push(child);
                child = self.nodes[child as usize].next;
            }
            watches.extend(self.take_watch(node));
            self.release(node);
        }
        self.prune(parent);
        self.pack_names();
        watches
    }

    /// Releases the folders that were only on the way to one that is gone.
    fn prune(&mut self, mut node: u32) {
        while node != ROOT {
            let Node {
                parent,
                first_child,
                watch,
                ..
            } = self.nodes[node as usize];
            if watch != UNWATCHED || first_child != NONE {
                return;
            }
            self.release(node);
            node = parent;
        }
    }

    fn release(&mut self, node: u32) {
        let old = self.nodes[node as usize];
        let hash = self
            .hasher
            .hash_one((old.parent, old.name(&self.names)));
        if let Ok(entry) = self.by_name.find_entry(hash, |&other| other == node) {
            entry.remove();
        }
        match old.previous {
            NONE => self.nodes[old.parent as usize].first_child = old.next,
            previous => self.nodes[previous as usize].next = old.next,
        }
        if old.next != NONE {
            self.nodes[old.next as usize].previous = old.previous;
        }
        self.unused_names += old.name_len as usize;
        self.nodes[node as usize] = Node::EMPTY;
        self.free.push(node);
    }

    fn pack_names(&mut self) {
        if self.unused_names < 4096 || self.unused_names < self.names.len() / 2 {
            return;
        }
        let mut names = Vec::with_capacity(self.names.len() - self.unused_names);
        for node in &mut self.nodes {
            let name = node.name(&self.names);
            node.name = names.len() as u32;
            names.extend_from_slice(name);
        }
        self.names = names;
        self.unused_names = 0;
    }
}

fn names_of(path: &Path) -> impl Iterator<Item = &[u8]> {
    let bytes = path.as_os_str().as_bytes();
    bytes.split(|b| *b == b'/').filter(|name| !name.is_empty())
}

pub(crate) struct FolderWatcher {
    tree: Tree,
    renamed: Option<(u32, PathBuf)>,
    // Dropped in this order: closing a queue with hundreds of thousands of watches takes a
    // while, so the reader has to be the last to hold it.
    queue: Arc<File>,
    _stop: PipeWriter,
}

impl FolderWatcher {
    /// `send` gets the bytes of the queue from another thread; `events` reads them back.
    pub(crate) fn new(
        send: impl Fn(io::Result<Box<[u8]>>) + Send + 'static,
    ) -> io::Result<Self> {
        // SAFETY: no pointers; the result is checked before use.
        let queue = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if queue < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor was just created and has no other owner.
        let queue = Arc::new(File::from(unsafe { OwnedFd::from_raw_fd(queue) }));
        let (stopped, stop) = io::pipe()?;
        let reader = queue.clone();
        std::thread::Builder::new()
            .name("qk-watch".into())
            .stack_size(128 * 1024)
            .spawn(move || read_queue(&reader, &stopped, send))?;
        Ok(Self {
            tree: Tree::new(),
            renamed: None,
            queue,
            _stop: stop,
        })
    }

    pub(crate) fn watch(&mut self, path: &Path) -> io::Result<()> {
        let name = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: the descriptor is open and `name` ends in NUL.
        let watch = unsafe {
            libc::inotify_add_watch(self.queue.as_raw_fd(), name.as_ptr(), CHANGES)
        };
        if watch < 0 {
            return Err(io::Error::last_os_error());
        }
        if let Some(old) = self.tree.insert(path, watch) {
            self.give_back(old);
        }
        Ok(())
    }

    pub(crate) fn is_watching(&self, path: &Path) -> bool {
        self.tree.watched(path)
    }

    pub(crate) fn len(&self) -> usize {
        self.tree.by_watch.len()
    }

    /// Takes note that `watch` failed: the folder no longer counts as watched. The watch it may
    /// have from before stays, because a root has no other way to tell that it is readable again.
    pub(crate) fn refuse(&mut self, path: &Path) {
        if let Some(node) = self.tree.find(path) {
            self.tree.nodes[node as usize].refused = true;
        }
    }

    /// Stops watching a folder and everything under it. False when nothing was watched there.
    pub(crate) fn forget(&mut self, path: &Path) -> bool {
        let Some(top) = self.tree.find(path) else {
            return false;
        };
        let watches = self.tree.remove(top);
        for watch in &watches {
            self.give_back(*watch);
        }
        !watches.is_empty()
    }

    fn give_back(&self, watch: i32) {
        // SAFETY: no pointers. It fails when the folder is already gone, and so is its watch.
        unsafe { libc::inotify_rm_watch(self.queue.as_raw_fd(), watch) };
    }

    /// The changes in one read of the queue, in the words `notify` has for them. A folder that
    /// is gone keeps its watch here until `forget`.
    pub(crate) fn events(&mut self, mut queue: &[u8]) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some((header, rest)) = queue.split_first_chunk::<16>() {
            let field = |at: usize| u32::from_ne_bytes(std::array::from_fn(|i| header[at + i]));
            let (watch, mask, cookie) = (field(0) as i32, field(4), field(8));
            let (name, rest) = rest.split_at(rest.len().min(field(12) as usize));
            queue = rest;
            if mask & libc::IN_Q_OVERFLOW != 0 {
                events.push(Event::new(EventKind::Other).set_flag(Flag::Rescan));
            }
            let Some(node) = self.tree.of_watch(watch) else {
                continue;
            };
            let mut path = self.tree.path(node);
            // The kernel pads the name with zeros.
            let name = name.split(|b| *b == 0).next().unwrap_or_default();
            if !name.is_empty() {
                path.push(OsStr::from_bytes(name));
            }
            let folder = mask & libc::IN_ISDIR != 0;
            let mut push = |kind| events.push(Event::new(kind).add_path(path.clone()));
            let renamed = |mode| EventKind::Modify(ModifyKind::Name(mode));
            if mask & libc::IN_MOVE_SELF != 0 {
                push(renamed(RenameMode::From));
            }
            if mask & libc::IN_CREATE != 0 {
                push(EventKind::Create(if folder {
                    CreateKind::Folder
                } else {
                    CreateKind::File
                }));
            }
            if mask & libc::IN_DELETE != 0 {
                push(EventKind::Remove(if folder {
                    RemoveKind::Folder
                } else {
                    RemoveKind::File
                }));
            }
            if mask & libc::IN_DELETE_SELF != 0 {
                push(EventKind::Remove(RemoveKind::Folder));
            }
            if mask & libc::IN_MODIFY != 0 {
                push(EventKind::Modify(ModifyKind::Data(DataChange::Any)));
            }
            if mask & libc::IN_ATTRIB != 0 {
                push(EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)));
            }
            if mask & libc::IN_MOVED_FROM != 0 {
                push(renamed(RenameMode::From));
                self.renamed = Some((cookie, path));
            } else if mask & libc::IN_MOVED_TO != 0 {
                push(renamed(RenameMode::To));
                if let Some((_, from)) = self.renamed.take_if(|(half, _)| *half == cookie) {
                    let both = Event::new(renamed(RenameMode::Both));
                    events.push(both.add_path(from).add_path(path));
                }
            }
        }
        events
    }
}

/// Empties the queue as fast as it fills: past its limit (16,384 events) the kernel drops them.
fn read_queue(queue: &File, stopped: &PipeReader, send: impl Fn(io::Result<Box<[u8]>>)) {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let mut waits = [queue.as_raw_fd(), stopped.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: `waits` holds two entries, and both descriptors outlive the call.
        let ready = unsafe { libc::poll(waits.as_mut_ptr(), 2, -1) };
        // The other end of the pipe closes with the watcher.
        if ready > 0 && waits[1].revents != 0 {
            return;
        }
        let read = if ready > 0 {
            (&*queue).read(&mut buffer)
        } else {
            Err(io::Error::last_os_error())
        };
        match read {
            Ok(length) => send(Ok(buffer[..length].into())),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            // The queue is still there: giving up would leave the index behind until the next start.
            Err(error) => {
                send(Err(error));
                std::thread::sleep(AFTER_AN_ERROR);
            }
        }
    }
}

const AFTER_AN_ERROR: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_failed_read_does_not_end_the_watch() {
        let queue = File::open(env!("CARGO_MANIFEST_DIR")).unwrap();
        let (stopped, watcher) = io::pipe().unwrap();
        let (errors, seen) = mpsc::channel();
        let reader = std::thread::spawn(move || read_queue(&queue, &stopped, |read| errors.send(read.is_err()).unwrap()));
        for _ in 0..2 {
            assert!(seen.recv_timeout(Duration::from_secs(20)).unwrap(), "a folder cannot be read");
        }
        drop(watcher);
        reader.join().unwrap();
    }

    /// The tree against plain full paths, through a long run of random changes.
    #[test]
    fn the_tree_agrees_with_a_map_of_full_paths() {
        let names: [&[u8]; 7] = [b"a", b"a-b", b"ab", b"\xff", b"b", b"node_modules", b"c d"];
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let mut tree = Tree::new();
        let mut model = BTreeMap::<PathBuf, i32>::new();
        let mut packed = 0;
        for step in 1..60_000 {
            let mut path = PathBuf::from("/");
            let names_before = tree.names.len();
            for _ in 0..random(6) {
                path.push(OsStr::from_bytes(names[random(names.len())]));
            }
            match random(20) {
                0 if step % 100 == 0 || path != Path::new("/") => {
                    let mut given = tree.find(&path).map_or(vec![], |top| tree.remove(top));
                    let gone = |other: &Path| other.starts_with(&path);
                    let mut expected: Vec<_> = model
                        .iter()
                        .filter_map(|(other, watch)| gone(other).then_some(*watch))
                        .collect();
                    model.retain(|other, _| !gone(other));
                    given.sort_unstable();
                    expected.sort_unstable();
                    assert_eq!(given, expected);
                }
                _ => assert_eq!(tree.insert(&path, step), model.insert(path.clone(), step)),
            }
            assert_eq!(tree.watched(&path), model.contains_key(&path));
            assert_eq!(tree.by_watch.len(), model.len());
            packed += usize::from(tree.names.len() < names_before && !model.is_empty());
            if step % 500 == 0 {
                for (path, watch) in &model {
                    let node = tree.of_watch(*watch).unwrap();
                    assert_eq!(&tree.path(node), path);
                }
                let live = tree.nodes.len() - tree.free.len() - 1;
                assert_eq!(live, tree.by_name.len());
                let on_the_way: std::collections::BTreeSet<_> = model
                    .keys()
                    .flat_map(|path| path.ancestors())
                    .filter(|path| *path != Path::new("/"))
                    .collect();
                assert_eq!(live, on_the_way.len());
            }
        }
        assert!(packed > 0, "the names were never packed");
        tree.remove(ROOT);
        assert!(tree.by_watch.is_empty() && tree.by_name.is_empty());
    }

    /// A bind mount gives one folder two paths and one watch.
    #[test]
    fn a_shared_watch_goes_with_the_last_path_that_asked_for_it() {
        let mut tree = Tree::new();
        assert_eq!(tree.insert(Path::new("/a"), 1), None);
        assert_eq!(tree.insert(Path::new("/b"), 1), None);
        assert_eq!(tree.path(tree.of_watch(1).unwrap()), Path::new("/b"));
        let a = tree.find(Path::new("/a")).unwrap();
        assert!(tree.remove(a).is_empty());
        assert!(tree.watched(Path::new("/b")));
        let b = tree.find(Path::new("/b")).unwrap();
        assert_eq!(tree.remove(b), [1]);
        assert_eq!(tree.of_watch(1), None);
    }

    struct Scene {
        root: PathBuf,
        watcher: FolderWatcher,
        queue: mpsc::Receiver<io::Result<Box<[u8]>>>,
    }

    impl Scene {
        fn new(name: &str) -> Self {
            let root = format!("quack-watcher-{name}-{}", std::process::id());
            let root = std::env::temp_dir().join(root);
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("sub")).unwrap();
            let (tx, queue) = mpsc::channel();
            let mut watcher = FolderWatcher::new(move |raw| drop(tx.send(raw))).unwrap();
            watcher.watch(&root).unwrap();
            watcher.watch(&root.join("sub")).unwrap();
            Self {
                root,
                watcher,
                queue,
            }
        }

        /// Everything up to the creation of `end`, as `kind path [path]`.
        fn until(&mut self, end: &str) -> Vec<String> {
            let last = self.root.join(end);
            std::fs::create_dir(&last).unwrap();
            let mut seen = Vec::new();
            loop {
                let raw = self.queue.recv_timeout(Duration::from_secs(10)).unwrap();
                for event in self.watcher.events(&raw.unwrap()) {
                    if event.paths == [last.clone()] {
                        return seen;
                    }
                    let paths = event.paths.iter().map(|path| {
                        let path = path.strip_prefix(&self.root).unwrap();
                        format!(" {}", path.display())
                    });
                    seen.push(format!("{:?}{}", event.kind, paths.collect::<String>()));
                }
            }
        }
    }

    impl Drop for Scene {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn every_change_comes_out_with_its_path_and_reading_comes_out_as_nothing() {
        let mut scene = Scene::new("kinds");
        let (sub, moved) = (scene.root.join("sub"), scene.root.join("moved"));
        for _ in 0..1000 {
            assert_eq!(std::fs::read_dir(&sub).unwrap().count(), 0);
        }
        assert_eq!(scene.until("read"), [""; 0]);
        std::fs::write(sub.join("a.txt"), b"x").unwrap();
        std::fs::rename(sub.join("a.txt"), sub.join("b.txt")).unwrap();
        std::fs::remove_file(sub.join("b.txt")).unwrap();
        assert_eq!(
            scene.until("files"),
            [
                "Create(File) sub/a.txt",
                "Modify(Data(Any)) sub/a.txt",
                "Modify(Name(From)) sub/a.txt",
                "Modify(Name(To)) sub/b.txt",
                "Modify(Name(Both)) sub/a.txt sub/b.txt",
                "Remove(File) sub/b.txt",
            ]
        );
        std::fs::rename(&sub, &moved).unwrap();
        assert_eq!(
            scene.until("rename"),
            [
                "Modify(Name(From)) sub",
                "Modify(Name(To)) moved",
                "Modify(Name(Both)) sub moved",
                "Modify(Name(From)) sub",
            ]
        );
        assert!(scene.watcher.forget(&sub));
        assert!(!scene.watcher.forget(&sub));
        std::fs::write(moved.join("unseen"), b"x").unwrap();
        assert_eq!(scene.until("forgotten"), [""; 0]);
        scene.watcher.watch(&moved).unwrap();
        std::fs::remove_file(moved.join("unseen")).unwrap();
        std::fs::remove_dir(&moved).unwrap();
        assert_eq!(
            scene.until("folder"),
            [
                "Remove(File) moved/unseen",
                "Remove(Folder) moved",
                "Remove(Folder) moved",
            ]
        );
        assert_eq!(scene.watcher.len(), 2);
        assert!(scene.watcher.forget(&scene.root.clone()));
        assert_eq!(scene.watcher.len(), 0);
    }

    /// The root of the index has no watched folder above it to tell that it is readable again.
    #[test]
    fn a_refused_folder_still_tells_what_happens_to_it() {
        let mut scene = Scene::new("refused");
        let root = scene.root.clone();
        scene.watcher.refuse(&root);
        assert!(!scene.watcher.is_watching(&root));
        let same = std::fs::metadata(&root).unwrap().permissions();
        std::fs::set_permissions(&root, same).unwrap();
        assert_eq!(scene.until("after"), ["Modify(Metadata(Any)) "]);
        scene.watcher.watch(&root).unwrap();
        assert!(scene.watcher.is_watching(&root));
    }

    #[test]
    fn a_full_queue_asks_for_a_new_scan() {
        let mut scene = Scene::new("overflow");
        let mut raw = vec![0; 16];
        raw[..4].copy_from_slice(&(-1_i32).to_ne_bytes());
        raw[4..8].copy_from_slice(&libc::IN_Q_OVERFLOW.to_ne_bytes());
        let events = scene.watcher.events(&raw);
        assert!(events.len() == 1 && events[0].need_rescan() && events[0].paths.is_empty());
    }

    #[test]
    fn dropping_the_watcher_ends_its_reader() {
        let mut scene = Scene::new("stop");
        let (tx, ended) = mpsc::channel::<()>();
        scene.watcher = FolderWatcher::new(move |_| {
            let _ = tx.send(());
        })
        .unwrap();
        let queue = Arc::downgrade(&scene.watcher.queue);
        scene.watcher = FolderWatcher::new(|_| {}).unwrap();
        // The closure, and the sender in it, goes away with the thread.
        assert_eq!(
            ended.recv_timeout(Duration::from_secs(10)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert!(queue.upgrade().is_none());
    }
}
