//! Who may read and write a file, in the three words the pane offers, and
//! the names behind its owner and group ids.

use std::path::Path;

/// What one class of users may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    None,
    Read,
    ReadWrite,
}

impl Access {
    pub const ALL: [Access; 3] = [Access::None, Access::Read, Access::ReadWrite];

    pub fn label(self) -> &'static str {
        match self {
            Access::None => tr!("None", "Nenhum"),
            Access::Read => tr!("Read only", "Só ler"),
            Access::ReadWrite => tr!("Read and write", "Ler e escrever"),
        }
    }
}

/// Owner, group and everyone else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Owner,
    Group,
    Others,
}

impl Class {
    fn shift(self) -> u32 {
        match self {
            Class::Owner => 6,
            Class::Group => 3,
            Class::Others => 0,
        }
    }
}

/// What `class` may do under `mode`. Write without read reads as read and
/// write: the pane has no word for it, and it is never set from here.
pub fn access(mode: u32, class: Class) -> Access {
    let bits = (mode >> class.shift()) & 0o7;
    match (bits & 0o4 != 0, bits & 0o2 != 0) {
        (_, true) => Access::ReadWrite,
        (true, false) => Access::Read,
        (false, false) => Access::None,
    }
}

/// `mode` with `class` set to `access`. A folder's search bit follows read
/// (a folder you can read but not enter is useless); a file keeps its own
/// execute bit unless the class loses all access.
pub fn with_access(mode: u32, class: Class, access: Access, is_dir: bool) -> u32 {
    let shift = class.shift();
    let old = (mode >> shift) & 0o7;
    let bits = match access {
        Access::None => 0,
        Access::Read => 0o4,
        Access::ReadWrite => 0o6,
    };
    let exec = match access {
        Access::None => 0,
        _ if is_dir => 0o1,
        _ => old & 0o1,
    };
    (mode & !(0o7 << shift)) | ((bits | exec) << shift)
}

/// The name for `id` in a `passwd` or `group` file (`name:x:id:…`).
pub fn name_for_id(table: &str, id: u32) -> Option<String> {
    table.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let found: u32 = fields.nth(1)?.parse().ok()?;
        (found == id && !name.is_empty()).then(|| name.to_string())
    })
}

/// The user called `uid` on this machine.
pub fn user_name(uid: u32) -> Option<String> {
    name_for_id(&std::fs::read_to_string(Path::new("/etc/passwd")).ok()?, uid)
}

/// The group called `gid` on this machine.
pub fn group_name(gid: u32) -> Option<String> {
    name_for_id(&std::fs::read_to_string(Path::new("/etc/group")).ok()?, gid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_each_class() {
        assert_eq!(access(0o640, Class::Owner), Access::ReadWrite);
        assert_eq!(access(0o640, Class::Group), Access::Read);
        assert_eq!(access(0o640, Class::Others), Access::None);
    }

    #[test]
    fn sets_one_class_and_leaves_the_others() {
        assert_eq!(with_access(0o644, Class::Others, Access::None, false), 0o640);
        assert_eq!(with_access(0o640, Class::Group, Access::ReadWrite, false), 0o660);
        // A script keeps its execute bit; a folder gets search with read.
        assert_eq!(with_access(0o700, Class::Owner, Access::Read, false), 0o500);
        assert_eq!(with_access(0o700, Class::Group, Access::Read, true), 0o750);
        assert_eq!(with_access(0o755, Class::Others, Access::None, true), 0o750);
        // Higher bits (setgid, sticky) stay.
        assert_eq!(with_access(0o2775, Class::Others, Access::None, true), 0o2770);
    }

    #[test]
    fn finds_names_by_id() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\nana:x:1000:1000::/home/ana:/bin/zsh\n";
        assert_eq!(name_for_id(passwd, 1000).as_deref(), Some("ana"));
        assert_eq!(name_for_id(passwd, 0).as_deref(), Some("root"));
        assert_eq!(name_for_id(passwd, 42), None);
    }
}
