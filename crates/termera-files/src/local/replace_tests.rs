// SPDX-License-Identifier: GPL-3.0-only

//! Focused tests for atomic, bounded local file replacement.

use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use cap_std::{ambient_authority, fs::Dir};
use termera_domain::{Error, files::MAX_READ_BYTES};

use super::replace;

fn fixture() -> (tempfile::TempDir, Dir) {
    let directory = tempfile::tempdir().unwrap();
    let root = Dir::open_ambient_dir(directory.path(), ambient_authority()).unwrap();
    (directory, root)
}

fn entries(directory: &Path) -> Vec<String> {
    let mut names = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn assert_entries(directory: &Path, expected: &[&str]) {
    let expected = expected
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    assert_eq!(entries(directory), expected);
}

#[test]
fn a_bounded_replacement_publishes_the_exact_replacement_bytes() {
    let (directory, root) = fixture();
    let destination = directory.path().join("note");
    let expected = vec![0x2a; MAX_READ_BYTES as usize];
    let replacement = (0..MAX_READ_BYTES)
        .map(|offset| (offset % 251) as u8)
        .collect::<Vec<_>>();
    fs::write(&destination, &expected).unwrap();

    assert_eq!(
        replace(&root, Path::new("note"), &expected, &replacement, || Ok(())),
        Ok(())
    );
    assert_eq!(replacement.len(), MAX_READ_BYTES as usize);
    assert_eq!(fs::read(&destination).unwrap(), replacement);
    assert_entries(directory.path(), &["note"]);
}

#[test]
fn replacement_preserves_unix_permissions_without_staging_residue() {
    let (directory, root) = fixture();
    let destination = directory.path().join("note");
    let expected = b"before".to_vec();
    let replacement = b"after the replacement".to_vec();
    fs::write(&destination, &expected).unwrap();
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o640)).unwrap();

    assert_eq!(
        replace(&root, Path::new("note"), &expected, &replacement, || Ok(())),
        Ok(())
    );
    let metadata = fs::metadata(&destination).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o7777, 0o640);
    assert_eq!(fs::read(&destination).unwrap(), replacement);
    assert_entries(directory.path(), &["note"]);
}

#[test]
fn a_mismatching_snapshot_is_a_conflict_and_leaves_the_file_untouched() {
    let (directory, root) = fixture();
    let destination = directory.path().join("note");
    let actual = b"current content".to_vec();
    let expected = vec![b'x'; actual.len()];
    let replacement = b"replacement".to_vec();
    fs::write(&destination, &actual).unwrap();

    assert_eq!(
        replace(&root, Path::new("note"), &expected, &replacement, || Ok(())),
        Err(Error::Conflict)
    );
    assert_eq!(fs::read(&destination).unwrap(), actual);
    assert_entries(directory.path(), &["note"]);
}

#[test]
fn a_swapped_entry_before_publication_is_a_conflict() {
    let (directory, root) = fixture();
    let destination = directory.path().join("note");
    let intruder = directory.path().join("intruder");
    let expected = b"original content".to_vec();
    let replacement = b"replacement".to_vec();
    fs::write(&destination, &expected).unwrap();
    fs::write(&intruder, b"swapped content").unwrap();
    let checks = AtomicUsize::new(0);

    let check = || {
        if checks.fetch_add(1, Ordering::Relaxed) == 1 {
            fs::rename(&intruder, &destination).unwrap();
        }
        Ok(())
    };
    assert_eq!(
        replace(&root, Path::new("note"), &expected, &replacement, check),
        Err(Error::Conflict)
    );
    assert_eq!(fs::read(&destination).unwrap(), b"swapped content");
    assert_entries(directory.path(), &["note"]);
}

#[test]
fn a_symlink_destination_is_never_followed() {
    let (directory, root) = fixture();
    let target = directory.path().join("target");
    let link = directory.path().join("link");
    let expected = b"target content".to_vec();
    let replacement = b"replacement".to_vec();
    fs::write(&target, &expected).unwrap();
    symlink("target", &link).unwrap();

    assert_eq!(
        replace(&root, Path::new("link"), &expected, &replacement, || Ok(())),
        Err(Error::Conflict)
    );
    assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from("target"));
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&target).unwrap(), expected);
    assert_entries(directory.path(), &["link", "target"]);
}

#[test]
fn a_hard_linked_file_is_unsupported() {
    let (directory, root) = fixture();
    let destination = directory.path().join("note");
    let alias = directory.path().join("alias");
    let expected = b"shared content".to_vec();
    let replacement = b"replacement".to_vec();
    fs::write(&destination, &expected).unwrap();
    fs::hard_link(&destination, &alias).unwrap();

    assert_eq!(
        replace(&root, Path::new("note"), &expected, &replacement, || Ok(())),
        Err(Error::Unsupported)
    );
    let original = fs::metadata(&destination).unwrap();
    let linked = fs::metadata(&alias).unwrap();
    assert_eq!(
        (original.dev(), original.ino()),
        (linked.dev(), linked.ino())
    );
    assert_eq!(original.nlink(), 2);
    assert_eq!(fs::read(&destination).unwrap(), expected);
    assert_eq!(fs::read(&alias).unwrap(), expected);
    assert_entries(directory.path(), &["alias", "note"]);
}

#[test]
fn replacement_preserves_files_with_extended_attributes() {
    use rustix::fs::{XattrFlags, getxattr, setxattr};
    use rustix::io::Errno;

    let (directory, root) = fixture();
    let destination = directory.path().join("note");
    fs::write(&destination, b"before").unwrap();
    let name = "user.termera-test";
    let attribute = b"metadata";
    match setxattr(&destination, name, attribute, XattrFlags::empty()) {
        Ok(()) => {}
        Err(Errno::NOTSUP) => return,
        Err(error) => panic!("set fixture attribute: {error}"),
    }

    assert_eq!(
        replace(&root, Path::new("note"), b"before", b"after", || Ok(())),
        Err(Error::Unsupported)
    );
    let mut preserved = [0_u8; 8];
    assert_eq!(getxattr(&destination, name, &mut preserved[..]).unwrap(), 8);
    assert_eq!(&preserved, attribute);
    assert_eq!(fs::read(&destination).unwrap(), b"before");
    assert_entries(directory.path(), &["note"]);
}

#[cfg(target_os = "macos")]
#[test]
fn replacement_leaves_an_extended_acl_untouched() {
    let (directory, root) = fixture();
    let destination = directory.path().join("note");
    fs::write(&destination, b"before").unwrap();
    assert!(
        std::process::Command::new("/bin/chmod")
            .args(["+a", "everyone deny execute"])
            .arg(&destination)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        replace(&root, Path::new("note"), b"before", b"after", || Ok(())),
        Err(Error::Unsupported)
    );
    assert!(super::macos_acl::has_acl(fs::File::open(&destination).unwrap()).unwrap());
    assert_eq!(fs::read(&destination).unwrap(), b"before");
}

#[test]
fn cancellation_after_staging_keeps_the_original_file() {
    let (directory, root) = fixture();
    let destination = directory.path().join("note");
    let expected = b"stable content".to_vec();
    let replacement = b"replacement".to_vec();
    fs::write(&destination, &expected).unwrap();
    let before = fs::metadata(&destination).unwrap();
    let checks = AtomicUsize::new(0);

    let check = || {
        if checks.fetch_add(1, Ordering::Relaxed) >= 2 {
            let scratch = fs::read_dir(directory.path())
                .unwrap()
                .map(Result::unwrap)
                .find(|entry| entry.file_type().unwrap().is_dir())
                .expect("private edit directory");
            assert_eq!(scratch.metadata().unwrap().mode() & 0o777, 0o700);
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    };
    assert_eq!(
        replace(&root, Path::new("note"), &expected, &replacement, check),
        Err(Error::Cancelled)
    );
    assert_eq!(checks.load(Ordering::Relaxed), 3);
    let after = fs::metadata(&destination).unwrap();
    assert_eq!((after.dev(), after.ino()), (before.dev(), before.ino()));
    assert_eq!(fs::read(&destination).unwrap(), expected);
    assert_entries(directory.path(), &["note"]);
}
