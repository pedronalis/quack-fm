use qk_core::ops::{ArchiveFormat, CompressOptions, SecretString};
use qk_core::{ops, ConflictPolicy, OpRequest};
use std::{fs, path::Path};

fn run(request: OpRequest) -> qk_core::OpOutcome {
    ops::execute(
        &request,
        ConflictPolicy::Ask,
        &|| false,
        &|| false,
        &mut |_| {},
    )
    .unwrap()
}

fn zip_req(sources: Vec<std::path::PathBuf>, dest: std::path::PathBuf) -> OpRequest {
    OpRequest::Compress { sources, dest, options: CompressOptions::default() }
}

fn ext_req(archive: std::path::PathBuf, dest_dir: std::path::PathBuf) -> OpRequest {
    OpRequest::Extract { archive, dest_dir, password: None }
}

#[test]
fn zip_round_trip_with_progress_and_unique_names() {
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    fs::create_dir_all(root.join("origem/fotos/vazia")).unwrap();
    fs::write(root.join("origem/fotos/café.txt"), "conteúdo").unwrap();
    let dest = root.join("fotos.zip");
    let request = zip_req(vec![root.join("origem/fotos")], dest.clone());
    let mut updates = Vec::new();
    let result = ops::execute(
        &request,
        ConflictPolicy::Ask,
        &|| false,
        &|| false,
        &mut |p| updates.push(p),
    )
    .unwrap();
    assert_eq!(result.completed, 1);
    assert!(updates.iter().any(|p| p.bytes_done > 0));
    fs::create_dir(root.join("saida")).unwrap();
    let result = run(ext_req(dest, root.join("saida")));
    assert_eq!(result.completed, 1);
    assert_eq!(
        fs::read_to_string(root.join("saida/fotos/café.txt")).unwrap(),
        "conteúdo"
    );
    assert!(root.join("saida/fotos/vazia").is_dir());
    let result = run(ext_req(root.join("fotos.zip"), root.join("saida")));
    assert_eq!(result.completed, 1);
    assert!(root.join("saida/fotos 2/café.txt").is_file());
}

fn tar_bytes() -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    h.set_size(5);
    h.set_mode(0o644);
    h.set_cksum();
    tar.append_data(&mut h, "a.txt", &b"hello"[..]).unwrap();
    tar.into_inner().unwrap()
}

fn save(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
}

#[test]
fn every_tar_format_extracts_to_a_named_folder() {
    use std::io::Write;
    let fx = tempfile::tempdir().unwrap();
    let data = tar_bytes();
    save(&fx.path().join("plain.tar"), &data);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&data).unwrap();
    let gz = gz.finish().unwrap();
    save(&fx.path().join("gzip.tar.gz"), &gz);
    save(&fx.path().join("short.tgz"), &gz);
    save(
        &fx.path().join("xz.tar.xz"),
        include_bytes!("fixtures/hello.tar.xz"),
    );
    save(
        &fx.path().join("zstd.tar.zst"),
        &zstd::encode_all(&data[..], 1).unwrap(),
    );
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
    bz.write_all(&data).unwrap();
    save(&fx.path().join("bzip.tar.bz2"), &bz.finish().unwrap());
    let mut lz = lzma_rust2::LzipWriter::new(Vec::new(), lzma_rust2::LzipOptions::with_preset(1));
    lz.write_all(&data).unwrap();
    save(&fx.path().join("lzip.tar.lz"), &lz.finish().unwrap());
    let options = lzma_rust2::LzmaOptions::with_preset(1);
    let mut lzma = lzma_rust2::LzmaWriter::new_use_header(Vec::new(), &options, None).unwrap();
    lzma.write_all(&data).unwrap();
    save(&fx.path().join("lzma.tar.lzma"), &lzma.finish().unwrap());
    for (name, folder) in [
        ("plain.tar", "plain"),
        ("gzip.tar.gz", "gzip"),
        ("short.tgz", "short"),
        ("xz.tar.xz", "xz"),
        ("zstd.tar.zst", "zstd"),
        ("bzip.tar.bz2", "bzip"),
        ("lzip.tar.lz", "lzip"),
        ("lzma.tar.lzma", "lzma"),
    ] {
        let result = run(ext_req(fx.path().join(name), fx.path().to_path_buf()));
        assert_eq!(result.completed, 1, "{name}: {result:?}");
        assert_eq!(
            fs::read(fx.path().join(folder).join("a.txt")).unwrap(),
            b"hello"
        );
    }
}

fn zip_entries(path: &Path, names: &[&str], link: Option<(&str, &str)>) {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    for name in names {
        zip.start_file(*name, options).unwrap();
        zip.write_all(b"payload").unwrap();
    }
    if let Some((name, target)) = link {
        zip.add_symlink(name, target, options).unwrap();
    }
    zip.finish().unwrap();
}
fn no_stage(root: &Path) {
    assert!(!fs::read_dir(root).unwrap().any(|e| e
        .unwrap()
        .file_name()
        .as_encoded_bytes()
        .starts_with(b".quack-")));
}
fn fails(archive: &Path, dest: &Path) {
    let result = run(ext_req(archive.to_path_buf(), dest.to_path_buf()));
    assert_eq!(result.completed, 0, "{result:?}");
    assert_eq!(result.failed.len(), 1, "{result:?}");
    assert!(result.undo.is_empty());
    no_stage(dest);
}

#[test]
fn zip_traversal_absolute_paths_and_escaping_links_roll_back_everything() {
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    for (i, name) in ["../fora", "/fora", "a/../../fora", "C:/fora", "a\\..\\fora"]
        .iter()
        .enumerate()
    {
        let archive = root.join(format!("bad{i}.zip"));
        zip_entries(&archive, &["valid/file", name], None);
        fails(&archive, root);
        assert!(!root.join("valid").exists());
        assert!(!root.join("fora").exists());
        assert!(!root.parent().unwrap().join("fora").exists());
    }
    for (i, link) in [
        ("link", "../../fora"),
        ("root/link", "../../fora"),
        ("root/link", "/tmp"),
        ("root/link", "../sibling"),
    ]
    .iter()
    .enumerate()
    {
        let archive = root.join(format!("link{i}.zip"));
        zip_entries(&archive, &["root/file"], Some(*link));
        fails(&archive, root);
        assert!(!root.join("root").exists());
    }
    let archive = root.join("pivot.zip");
    zip_entries(&archive, &["pivot/file"], Some(("pivot", "../outside")));
    fails(&archive, root);
}

fn tar_entry(
    tar: &mut tar::Builder<Vec<u8>>,
    name: &str,
    kind: tar::EntryType,
    target: Option<&str>,
) {
    let mut h = tar::Header::new_gnu();
    h.set_mode(0o644);
    h.set_entry_type(kind);
    h.set_size(if kind.is_file() { 1 } else { 0 });
    // Deliberately bypass Builder's safe-path check to make an actual hostile fixture.
    h.as_mut_bytes()[..100].fill(0);
    h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
    if let Some(target) = target {
        h.set_link_name(target).unwrap();
    }
    h.set_cksum();
    tar.append(&h, if kind.is_file() { &b"x"[..] } else { &b""[..] })
        .unwrap();
}

#[test]
fn tar_traversal_links_and_special_files_are_atomic_failures() {
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    for (i, (name, kind, target)) in [
        ("../fora", tar::EntryType::Regular, None),
        ("/fora", tar::EntryType::Regular, None),
        ("root/link", tar::EntryType::Symlink, Some("../../fora")),
        ("root/link", tar::EntryType::Link, Some("../fora")),
        ("root/fifo", tar::EntryType::Fifo, None),
    ]
    .into_iter()
    .enumerate()
    {
        let mut tar = tar::Builder::new(Vec::new());
        tar_entry(&mut tar, "root/valid", tar::EntryType::Regular, None);
        tar_entry(&mut tar, name, kind, target);
        let archive = root.join(format!("bad{i}.tar"));
        fs::write(&archive, tar.into_inner().unwrap()).unwrap();
        fails(&archive, root);
        assert!(!root.join("root").exists());
        assert!(!root.join("fora").exists());
        assert!(!root.parent().unwrap().join("fora").exists());
    }
    // A link followed by a write through that link is refused even with an internal target.
    let mut tar = tar::Builder::new(Vec::new());
    tar_entry(&mut tar, "root/link", tar::EntryType::Symlink, Some("dir"));
    tar_entry(&mut tar, "root/link/file", tar::EntryType::Regular, None);
    let archive = root.join("pivot.tar");
    fs::write(&archive, tar.into_inner().unwrap()).unwrap();
    fails(&archive, root);
}

#[test]
fn internal_links_and_unix_names_survive_and_undo_goes_to_an_isolated_trash() {
    use std::os::unix::ffi::OsStrExt;
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    let mut tar = tar::Builder::new(Vec::new());
    tar_entry(&mut tar, "root/a.txt", tar::EntryType::Regular, None);
    tar_entry(&mut tar, "root/sym", tar::EntryType::Symlink, Some("a.txt"));
    tar_entry(
        &mut tar,
        "root/hard",
        tar::EntryType::Link,
        Some("root/a.txt"),
    );
    let mut h = tar::Header::new_gnu();
    h.set_size(3);
    h.set_mode(0o644);
    h.set_cksum();
    tar.append_data(
        &mut h,
        Path::new(std::ffi::OsStr::from_bytes(b"root/caf\xff")),
        &b"raw"[..],
    )
    .unwrap();
    let archive = root.join(std::ffi::OsStr::from_bytes(b"caf\xff.tar"));
    fs::write(&archive, tar.into_inner().unwrap()).unwrap();
    let outcome = run(ext_req(archive.clone(), root.to_path_buf()));
    assert_eq!(outcome.completed, 1, "{outcome:?}");
    assert_eq!(
        fs::read_link(root.join("root/sym")).unwrap(),
        Path::new("a.txt")
    );
    assert_eq!(fs::read(root.join("root/hard")).unwrap(), b"x");
    assert_eq!(
        fs::read(root.join(std::ffi::OsStr::from_bytes(b"root/caf\xff"))).unwrap(),
        b"raw"
    );
    let trash = qk_core::trash::TrashDirs::at(root.join("Trash"));
    assert!(ops::apply_undo_in(&outcome.undo, &trash).is_empty());
    assert!(!root.join("root").exists());
    assert!(archive.exists());
    let items = qk_core::trash::list_trash_in(&trash);
    assert_eq!(items.len(), 1);
    assert!(items[0].trashed.join("sym").is_symlink());
    assert_eq!(fs::read(items[0].trashed.join("hard")).unwrap(), b"x");
    let raw = qk_core::UndoAction::TrashCreated(root.join(std::ffi::OsStr::from_bytes(b"caf\xff")));
    let saved = serde_json::to_string(&raw).unwrap();
    assert_eq!(
        serde_json::from_str::<qk_core::UndoAction>(&saved).unwrap(),
        raw
    );
}

#[test]
fn cancel_mid_stream_removes_staging_for_compression_and_extraction() {
    use std::cell::Cell;
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    fs::write(root.join("large.bin"), vec![42; 4 * 1024 * 1024]).unwrap();
    let request = zip_req(vec![root.join("large.bin")], root.join("large.zip"));
    let cancel = Cell::new(false);
    let out = ops::execute(
        &request,
        ConflictPolicy::Ask,
        &|| false,
        &|| cancel.get(),
        &mut |p| {
            if p.bytes_done > 0 {
                cancel.set(true);
            }
        },
    )
    .unwrap();
    assert!(out.cancelled);
    assert!(out.undo.is_empty());
    assert!(!root.join("large.zip").exists());
    no_stage(root);
    assert_eq!(run(request).completed, 1);
    cancel.set(false);
    let out = ops::execute(
        &ext_req(root.join("large.zip"), root.to_path_buf()),
        ConflictPolicy::Ask,
        &|| false,
        &|| cancel.get(),
        &mut |p| {
            if p.bytes_done > 0 {
                cancel.set(true);
            }
        },
    )
    .unwrap();
    assert!(out.cancelled);
    assert!(out.undo.is_empty());
    assert!(!root.join("large").exists());
    no_stage(root);
}

#[test]
fn broken_archives_and_name_collisions_never_replace_existing_data() {
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    let archive = root.join("broken.tar");
    let mut bytes = tar_bytes();
    bytes.truncate(514);
    fs::write(&archive, bytes).unwrap();
    fails(&archive, root);
    assert!(!root.join("broken").exists());
    fs::write(root.join("data"), b"original").unwrap();
    fs::write(root.join("data.zip"), b"keep").unwrap();
    let out = run(zip_req(vec![root.join("data")], root.join("data.zip")));
    assert_eq!(out.completed, 1, "{out:?}");
    assert_eq!(fs::read(root.join("data.zip")).unwrap(), b"keep");
    assert!(root.join("data 2.zip").is_file());
    std::os::unix::fs::symlink(root.join("missing"), root.join("dangling.zip")).unwrap();
    let out = run(zip_req(vec![root.join("data")], root.join("dangling.zip")));
    assert_eq!(out.completed, 1, "{out:?}");
    assert!(root.join("dangling.zip").is_symlink());
    assert!(!root.join("missing").exists());
    assert!(root.join("dangling 2.zip").is_file());
}

#[test]
fn seven_zip_extracts_via_stdout_and_refuses_traversal_before_writing() {
    use std::process::Command;
    if !qk_core::apps::executable_exists("7z") {
        return;
    }
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    fs::create_dir(root.join("input")).unwrap();
    fs::write(root.join("input/a[1].txt"), b"hello").unwrap();
    let status = Command::new("7z")
        .current_dir(root.join("input"))
        .args(["a", "-bd", "--"])
        .arg(root.join("test.7z"))
        .arg("a[1].txt")
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let out = run(ext_req(root.join("test.7z"), root.to_path_buf()));
    assert_eq!(out.completed, 1, "{out:?}");
    assert_eq!(fs::read(root.join("test/a[1].txt")).unwrap(), b"hello");
    zip_entries(&root.join("bad.7z"), &["valid", "../fora"], None);
    fails(&root.join("bad.7z"), root);
    assert!(!root.join("bad").exists());
}

#[test]
fn rar_is_decoded_by_the_same_safe_external_path() {
    if !qk_core::apps::executable_exists("unrar") {
        return;
    }
    let fx = tempfile::tempdir().unwrap();
    fs::write(
        fx.path().join("hello.rar"),
        include_bytes!("fixtures/hello.rar"),
    )
    .unwrap();
    let out = run(ext_req(fx.path().join("hello.rar"), fx.path().to_path_buf()));
    assert_eq!(out.completed, 1, "{out:?}");
    assert_eq!(fs::read(fx.path().join("hello/a.txt")).unwrap(), b"hello");
    no_stage(fx.path());
}

/// A `.part2.rar` that is no volume of a set is extracted as itself, even
/// next to a `.part1.rar`.
#[test]
fn a_lone_part_name_is_not_sent_to_its_neighbour() {
    if !qk_core::apps::executable_exists("unrar") {
        return;
    }
    let fx = tempfile::tempdir().unwrap();
    fs::write(fx.path().join("lone.part1.rar"), include_bytes!("fixtures/hello.rar")).unwrap();
    fs::write(fx.path().join("lone.part2.rar"), include_bytes!("fixtures/solid.rar")).unwrap();
    let out = run(ext_req(fx.path().join("lone.part2.rar"), fx.path().to_path_buf()));
    assert_eq!(out.completed, 1, "{out:?}");
    assert_eq!(fs::read(fx.path().join("lone/test1.bin")).unwrap().len(), 4096);
    assert!(!fx.path().join("lone/a.txt").exists());
}

/// Our cut of `unrar p` matches what `unrar x` writes itself, for a solid
/// archive and for a set opened from a middle part.
#[test]
fn solid_and_multi_part_rar_match_unrar_itself() {
    if !qk_core::apps::executable_exists("unrar") {
        return;
    }
    let fx = tempfile::tempdir().unwrap();
    let parts: [(&str, &[u8]); 7] = [
        ("solid.rar", include_bytes!("fixtures/solid.rar")),
        ("multi.part1.rar", include_bytes!("fixtures/multi.part1.rar")),
        ("multi.part2.rar", include_bytes!("fixtures/multi.part2.rar")),
        ("multi.part3.rar", include_bytes!("fixtures/multi.part3.rar")),
        ("multi.part4.rar", include_bytes!("fixtures/multi.part4.rar")),
        ("multi.part5.rar", include_bytes!("fixtures/multi.part5.rar")),
        ("multi.part6.rar", include_bytes!("fixtures/multi.part6.rar")),
    ];
    for (name, bytes) in parts {
        fs::write(fx.path().join(name), bytes).unwrap();
    }
    for (clicked, first, folder) in [
        ("solid.rar", "solid.rar", "solid"),
        ("multi.part3.rar", "multi.part1.rar", "multi"),
    ] {
        let dest = fx.path().join(format!("out-{folder}"));
        fs::create_dir(&dest).unwrap();
        let out = run(ext_req(fx.path().join(clicked), dest.clone()));
        assert_eq!(out.completed, 1, "{out:?}");
        let truth = fx.path().join(format!("truth-{folder}"));
        let status = std::process::Command::new("unrar")
            .args(["x", "-inul", "-p-"])
            .arg(fx.path().join(first))
            .arg(format!("{}/", truth.display()))
            .status()
            .unwrap();
        assert!(status.success());
        let mut expected = Vec::new();
        for entry in fs::read_dir(&truth).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                expected.push(entry.file_name());
            }
        }
        assert!(expected.len() > 1, "{expected:?}");
        // Several top-level files land in one folder named after the archive.
        let got = dest.join(folder);
        for name in expected {
            assert_eq!(fs::read(got.join(&name)).unwrap(), fs::read(truth.join(&name)).unwrap(), "{name:?}");
        }
        no_stage(&dest);
    }
}

#[test]
fn compression_refuses_non_utf8_instead_of_renaming_it_and_preserves_all_sources() {
    use std::os::unix::ffi::OsStrExt;
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    let source = root.join(std::ffi::OsStr::from_bytes(b"caf\xff"));
    fs::write(&source, b"raw").unwrap();
    let out = run(zip_req(vec![source.clone()], root.join("out.zip")));
    assert_eq!(out.completed, 0);
    assert!(out.failed[0].1.contains("UTF-8"));
    assert_eq!(fs::read(source).unwrap(), b"raw");
    assert!(!root.join("out.zip").exists());
    no_stage(root);
    assert_eq!(
        qk_core::archives::zip_name(&[root.join("a.txt")]),
        "a.txt.zip"
    );
    assert_eq!(
        qk_core::archives::zip_name(&[root.join("a"), root.join("b")]),
        "Archive.zip"
    );
}

#[test]
fn a_top_level_link_counts_when_deciding_whether_to_wrap_the_result() {
    let fx = tempfile::tempdir().unwrap(); let root = fx.path();
    let archive = root.join("mixed.zip");
    zip_entries(&archive, &["folder/file"], Some(("shortcut", "folder/file")));
    let out = run(ext_req(archive, root.to_path_buf()));
    assert_eq!(out.completed, 1, "{out:?}");
    assert!(root.join("mixed/folder/file").is_file());
    assert_eq!(fs::read(root.join("mixed/shortcut")).unwrap(), b"payload");
    assert!(!root.join("folder").exists());
}

/// A lone compressed file decodes next to itself, under its own name, with
/// its permissions, and never over an existing file.
#[test]
fn a_lone_compressed_file_decodes_next_to_it() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    let text = b"notas\n".repeat(1000);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&text).unwrap();
    let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
    bz.write_all(&text).unwrap();
    let mut xz = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
    xz.write_all(&text).unwrap();
    let mut lz = lzma_rust2::LzipWriter::new(Vec::new(), lzma_rust2::LzipOptions::with_preset(1));
    lz.write_all(&text).unwrap();
    let options = lzma_rust2::LzmaOptions::with_preset(1);
    let mut lzma = lzma_rust2::LzmaWriter::new_use_header(Vec::new(), &options, None).unwrap();
    lzma.write_all(&text).unwrap();
    let cases = [
        ("a.txt.gz", gz.finish().unwrap()),
        ("b.txt.BZ2", bz.finish().unwrap()),
        ("c.txt.zst", zstd::encode_all(&text[..], 1).unwrap()),
        ("d.txt.xz", xz.finish().unwrap()),
        ("e.txt.lz", lz.finish().unwrap()),
        ("f.txt.lzma", lzma.finish().unwrap()),
    ];
    for (name, bytes) in cases {
        let archive = root.join(name);
        fs::write(&archive, bytes).unwrap();
        fs::set_permissions(&archive, fs::Permissions::from_mode(0o640)).unwrap();
        let out = run(ext_req(archive, root.to_path_buf()));
        assert_eq!(out.completed, 1, "{name}: {out:?}");
        let got = root.join(name.rsplit_once('.').unwrap().0);
        assert_eq!(fs::read(&got).unwrap(), text, "{name}");
        assert_eq!(fs::metadata(&got).unwrap().permissions().mode() & 0o777, 0o640, "{name}");
        assert!(matches!(&out.undo[..], [qk_core::UndoAction::TrashCreated(p)] if *p == got), "{name}");
    }
    let before = fs::read_dir(root).unwrap().count();
    fs::write(root.join("a.txt"), b"mine").unwrap();
    let out = run(ext_req(root.join("a.txt.gz"), root.to_path_buf()));
    assert_eq!(out.completed, 1, "{out:?}");
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"mine");
    assert_eq!(fs::read_dir(root).unwrap().count(), before + 1);
    fs::write(root.join("quebrado.gz"), b"not gzip at all").unwrap();
    fails(&root.join("quebrado.gz"), root);
    assert!(!root.join("quebrado").exists());
    no_stage(root);
}

/// RAR and 7z links that stay inside the folder are kept, as zip and tar
/// ones are; a link out of it fails the whole extraction.
#[test]
fn links_inside_rar_and_7z_survive_and_escaping_ones_roll_back() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    if qk_core::apps::executable_exists("unrar") {
        fs::write(root.join("cinco.rar"), include_bytes!("fixtures/symlink5.rar")).unwrap();
        fs::write(root.join("quatro.rar"), include_bytes!("fixtures/symlink4.rar")).unwrap();
        for name in ["cinco.rar", "quatro.rar"] {
            let out = run(ext_req(root.join(name), root.to_path_buf()));
            assert_eq!(out.completed, 1, "{name}: {out:?}");
        }
        let five = root.join("cinco");
        assert_eq!(fs::read_link(five.join("symlink.txt")).unwrap(), Path::new("file.txt"));
        assert_eq!(fs::read(five.join("symlink.txt")).unwrap(), b"1234\n");
        assert_eq!(fs::read_link(five.join("dirlink")).unwrap(), Path::new("dir"));
        assert!(five.join("dirlink").is_dir());
        let four = root.join("quatro");
        assert_eq!(fs::read_link(four.join("testlink")).unwrap(), Path::new("test.txt"));
        assert_eq!(fs::read(four.join("testlink")).unwrap(), fs::read(four.join("test.txt")).unwrap());
        assert_eq!(fs::read(four.join("testdir/test.txt")).unwrap(), fs::read(four.join("test.txt")).unwrap());
        assert_eq!(fs::metadata(four.join("test.txt")).unwrap().permissions().mode() & 0o777, 0o644);
    }
    if qk_core::apps::executable_exists("7z") {
        let src = root.join("src");
        fs::create_dir_all(src.join("dir")).unwrap();
        fs::write(src.join("file.txt"), b"1234").unwrap();
        fs::set_permissions(src.join("file.txt"), fs::Permissions::from_mode(0o750)).unwrap();
        symlink("file.txt", src.join("link.txt")).unwrap();
        symlink("dir", src.join("dirlink")).unwrap();
        symlink("/etc/passwd", src.join("abs")).unwrap();
        symlink("../fora", src.join("up")).unwrap();
        let seven = |archive: &str, names: &[&str]| {
            let status = std::process::Command::new("7z")
                .current_dir(&src)
                .args(["a", "-bd", "-snl", "--"])
                .arg(root.join(archive))
                .args(names)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
        };
        seven("dentro.7z", &["file.txt", "link.txt", "dir", "dirlink"]);
        let out = run(ext_req(root.join("dentro.7z"), root.to_path_buf()));
        assert_eq!(out.completed, 1, "{out:?}");
        assert_eq!(fs::read_link(root.join("dentro/link.txt")).unwrap(), Path::new("file.txt"));
        assert_eq!(fs::read(root.join("dentro/link.txt")).unwrap(), b"1234");
        assert_eq!(fs::metadata(root.join("dentro/file.txt")).unwrap().permissions().mode() & 0o777, 0o750);
        assert_eq!(fs::read_link(root.join("dentro/dirlink")).unwrap(), Path::new("dir"));
        for (archive, link) in [("absoluto.7z", "abs"), ("acima.7z", "up")] {
            seven(archive, &["file.txt", link]);
            fails(&root.join(archive), root);
            assert!(!root.join(archive.trim_end_matches(".7z")).exists());
        }
    }
}

#[test]
fn multi_format_roundtrip_and_selective_extract() {
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    let src = root.join("proj");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("keep.txt"), b"keep-me").unwrap();
    fs::write(src.join("skip.txt"), b"skip-me").unwrap();

    for fmt in ArchiveFormat::ALL {
        if fmt == ArchiveFormat::SevenZip && !qk_core::apps::executable_exists("7z") {
            continue;
        }
        let dest = root.join(format!("out{}", fmt.extension()));
        let res = run(OpRequest::Compress {
            sources: vec![src.clone()],
            dest: dest.clone(),
            options: CompressOptions { format: fmt, level: 3, password: None },
        });
        assert_eq!(res.completed, 1, "{fmt:?}: {res:?}");
        let out_dir = root.join(format!("ext-{}", fmt.label().trim_start_matches('.')));
        fs::create_dir_all(&out_dir).unwrap();
        let ext = run(OpRequest::ExtractSelected {
            archive: dest,
            dest_dir: out_dir.clone(),
            entries: vec!["proj/keep.txt".into()],
            password: None,
        });
        assert_eq!(ext.completed, 1, "{fmt:?}: {ext:?}");
        assert_eq!(fs::read(out_dir.join("proj/keep.txt")).unwrap(), b"keep-me");
        assert!(!out_dir.join("proj/skip.txt").exists(), "{fmt:?} leaked skip.txt");
    }
}

#[test]
fn encrypted_seven_zip_and_zip_require_and_accept_password() {
    if !qk_core::apps::executable_exists("7z") {
        return;
    }
    let fx = tempfile::tempdir().unwrap();
    let root = fx.path();
    let src = root.join("secret.txt");
    fs::write(&src, b"top-secret").unwrap();

    for fmt in [ArchiveFormat::SevenZip, ArchiveFormat::Zip] {
        let dest = root.join(format!("locked{}", fmt.extension()));
        let res = run(OpRequest::Compress {
            sources: vec![src.clone()],
            dest: dest.clone(),
            options: CompressOptions {
                format: fmt,
                level: 1,
                password: Some(SecretString::new("segredo-123")),
            },
        });
        assert_eq!(res.completed, 1, "{fmt:?}: {res:?}");

        let no_pw = run(ext_req(dest.clone(), root.to_path_buf()));
        assert_eq!(no_pw.completed, 0, "{fmt:?}");
        assert!(qk_core::archives::is_password_error(&no_pw.failed[0].1), "{fmt:?}: {:?}", no_pw.failed);

        let wrong_pw = run(OpRequest::Extract {
            archive: dest.clone(),
            dest_dir: root.to_path_buf(),
            password: Some(SecretString::new("errada")),
        });
        assert_eq!(wrong_pw.completed, 0, "{fmt:?}");
        assert!(qk_core::archives::is_password_error(&wrong_pw.failed[0].1), "{fmt:?}: {:?}", wrong_pw.failed);

        let out_dir = root.join(format!("open-{}", fmt.label().trim_start_matches('.')));
        fs::create_dir_all(&out_dir).unwrap();
        let ok = run(OpRequest::Extract {
            archive: dest,
            dest_dir: out_dir.clone(),
            password: Some(SecretString::new("segredo-123")),
        });
        assert_eq!(ok.completed, 1, "{fmt:?}: {ok:?}");
        assert_eq!(fs::read(out_dir.join("locked/secret.txt")).unwrap(), b"top-secret");
    }
}
