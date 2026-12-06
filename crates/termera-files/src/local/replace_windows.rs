// SPDX-License-Identifier: GPL-3.0-only

#![allow(unsafe_code)]

use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Write},
    mem::{offset_of, size_of, size_of_val},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Path, PathBuf},
    ptr::{self, null_mut},
    slice,
};

use cap_std::fs::{Dir, OpenOptions, OpenOptionsExt};
use termera_domain::Error;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_RENAME_INFORMATION, FILE_RENAME_POSIX_SEMANTICS, FILE_RENAME_REPLACE_IF_EXISTS,
    FileRenameInformationEx, NtSetInformationFile,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_HANDLE_EOF, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FUNCTION,
        ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_MORE_DATA, ERROR_NOT_SUPPORTED,
        ERROR_SHARING_VIOLATION, ERROR_USER_MAPPED_FILE, GENERIC_READ, GENERIC_WRITE, HANDLE,
        INVALID_HANDLE_VALUE, LocalFree, RtlNtStatusToDosError,
    },
    Security::{
        Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
            SE_FILE_OBJECT,
        },
        DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SACL_SECURITY_INFORMATION,
        SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateFileW, DELETE, FILE_ATTRIBUTE_ARCHIVE,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
        FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_INFO_BY_HANDLE_CLASS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_STREAM_INFO, FileBasicInfo, FileDispositionInfo, FileStreamInfo,
        GetFileInformationByHandle, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
        SetFileInformationByHandle, VOLUME_NAME_GUID,
    },
    System::IO::IO_STATUS_BLOCK,
};

use super::{copy::temporary_name, file_error, open_parent};

const BASIC_ATTRIBUTES: u32 = FILE_ATTRIBUTE_ARCHIVE
    | FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_NORMAL
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
    | FILE_ATTRIBUTE_SYSTEM;
const SECURITY_INFO: u32 = OWNER_SECURITY_INFORMATION
    | GROUP_SECURITY_INFORMATION
    | DACL_SECURITY_INFORMATION
    | LABEL_SECURITY_INFORMATION;

pub(super) fn replace(
    root: &Dir,
    path: &Path,
    expected: &[u8],
    replacement: &[u8],
    check: impl Fn() -> Result<(), Error>,
) -> Result<(), Error> {
    check()?;
    let (parent, name) = open_parent(root, path).map_err(file_error)?;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let mut original = parent
        .open_with(name, &options)
        .map_err(replacement_error)?
        .into_std();
    let version = Version::read(&original)?;
    if version.attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(Error::Conflict);
    }
    if version.attributes & !BASIC_ATTRIBUTES != 0 || version.links != 1 {
        return Err(Error::Unsupported);
    }
    if version.length != expected.len() as u64 {
        return Err(Error::Conflict);
    }
    check_streams(&original)?;
    let security = SecurityDescriptor::read(&original)?;
    let expected_security = security.sddl()?;
    let mut draft = Draft::create(&parent, &original, &security)?;
    draft.file.write_all(replacement).map_err(file_error)?;
    // Preserve the creation time and file flags while letting a save update mtime.
    let basic = FILE_BASIC_INFO {
        CreationTime: version.created,
        FileAttributes: version.attributes,
        ..Default::default()
    };
    set_info(&draft.file, FileBasicInfo, &basic).map_err(replacement_error)?;
    draft.file.sync_all().map_err(file_error)?;
    if SecurityDescriptor::read(&draft.file)?.sddl()? != expected_security {
        return Err(Error::Unsupported);
    }

    let mut contents = Vec::with_capacity(expected.len());
    (&mut original)
        .take(expected.len() as u64 + 1)
        .read_to_end(&mut contents)
        .map_err(replacement_error)?;
    if contents != expected {
        return Err(Error::Conflict);
    }
    options
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    let entry = parent
        .open_with(name, &options)
        .map_err(replacement_error)?
        .into_std();
    if Version::read(&entry)? != version
        || SecurityDescriptor::read(&original)?.sddl()? != expected_security
    {
        return Err(Error::Conflict);
    }
    check()?;
    draft.publish(name)
}

#[derive(PartialEq, Eq)]
struct Version {
    id: (u32, u32, u32),
    length: u64,
    links: u32,
    attributes: u32,
    created: i64,
    modified: i64,
    changed: i64,
}

impl Version {
    fn read(file: &File) -> Result<Self, Error> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: The handle is borrowed and the output structure is writable.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(replacement_error(io::Error::last_os_error()));
        }
        let mut basic = FILE_BASIC_INFO::default();
        get_info(file, FileBasicInfo, &mut basic).map_err(replacement_error)?;
        Ok(Self {
            id: (
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
            ),
            length: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
            links: info.nNumberOfLinks,
            attributes: basic.FileAttributes,
            created: basic.CreationTime,
            modified: basic.LastWriteTime,
            changed: basic.ChangeTime,
        })
    }
}

#[repr(C)]
#[derive(Default)]
struct StreamInfo {
    next: u32,
    name_bytes: u32,
    size: i64,
    allocation: i64,
    name: [u16; 32],
}

fn check_streams(file: &File) -> Result<(), Error> {
    const _: () = assert!(offset_of!(StreamInfo, name) == offset_of!(FILE_STREAM_INFO, StreamName));
    let mut stream = StreamInfo::default();
    const DEFAULT_STREAM: [u16; 7] = [58, 58, 36, 68, 65, 84, 65]; // ::$DATA
    match get_info(file, FileStreamInfo, &mut stream) {
        Ok(())
            if stream.next == 0
                && stream.name_bytes as usize == size_of_val(&DEFAULT_STREAM)
                && stream.name.starts_with(&DEFAULT_STREAM) =>
        {
            Ok(())
        }
        Err(error) if error.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) => Ok(()),
        Ok(()) => Err(Error::Unsupported),
        Err(error) => match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_MORE_DATA | ERROR_INSUFFICIENT_BUFFER) => Err(Error::Unsupported),
            _ => Err(replacement_error(error)),
        },
    }
}

struct SecurityDescriptor(PSECURITY_DESCRIPTOR);

impl SecurityDescriptor {
    fn read(file: &File) -> Result<Self, Error> {
        let mut descriptor = null_mut();
        // SAFETY: The live handle and writable output pointer satisfy GetSecurityInfo's contract.
        let result = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                SECURITY_INFO,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        if result != 0 {
            return Err(replacement_error(io::Error::from_raw_os_error(
                result as i32,
            )));
        }
        Ok(Self(descriptor))
    }

    fn sddl(&self) -> Result<Vec<u16>, Error> {
        let mut string = null_mut();
        let mut units = 0;
        // SAFETY: The descriptor is live and the name and length outputs are writable.
        let result = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                self.0,
                SDDL_REVISION_1,
                SECURITY_INFO | SACL_SECURITY_INFORMATION,
                &mut string,
                &mut units,
            )
        };
        if result == 0 {
            return Err(replacement_error(io::Error::last_os_error()));
        }
        // SAFETY: The API allocated a UTF-16 string of the returned length.
        unsafe {
            let text = slice::from_raw_parts(string, units as usize).to_vec();
            LocalFree(string.cast());
            Ok(text)
        }
    }
}

impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: GetSecurityInfo allocated this descriptor with LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

struct Draft {
    file: File,
    published: bool,
}

impl Draft {
    fn create(parent: &Dir, original: &File, security: &SecurityDescriptor) -> Result<Self, Error> {
        let directory = volume_path(parent)?;
        let name = directory.join(temporary_name(".termera-edit")?);
        let name: Vec<u16> = name.as_os_str().encode_wide().chain([0]).collect();
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security.0,
            bInheritHandle: 0,
        };
        // SAFETY: The path and security descriptor live through the call. The original
        // template supplies extended attributes. No sharing exposes the staged bytes.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE | DELETE,
                0,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                original.as_raw_handle(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(replacement_error(io::Error::last_os_error()));
        }
        // SAFETY: CreateFileW returned a new and uniquely owned file handle.
        let file = unsafe { File::from_raw_handle(handle) };
        Ok(Self {
            file,
            published: false,
        })
    }

    fn publish(mut self, name: &OsStr) -> Result<(), Error> {
        #[repr(C)]
        struct Rename {
            flags: u32,
            parent: HANDLE,
            name_bytes: u32,
            name: [u16; 257],
        }
        const _: () =
            assert!(offset_of!(Rename, name) == offset_of!(FILE_RENAME_INFORMATION, FileName));
        let mut rename = Rename {
            flags: FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS,
            parent: null_mut(),
            name_bytes: 0,
            name: [0; 257],
        };
        for (index, character) in name.encode_wide().enumerate() {
            if index == 255 {
                return Err(Error::Unsupported);
            }
            rename.name[index] = character;
            rename.name_bytes += 2;
        }
        // The native API resolves a simple name beside the open draft.
        // SAFETY: The synchronous file handle, byte-counted name, and status
        // output satisfy NtSetInformationFile's rename contract.
        let status = unsafe {
            NtSetInformationFile(
                self.file.as_raw_handle(),
                &mut IO_STATUS_BLOCK::default(),
                ptr::from_ref(&rename).cast(),
                size_of::<FILE_RENAME_INFORMATION>() as u32 + rename.name_bytes,
                FileRenameInformationEx,
            )
        };
        if status < 0 {
            // SAFETY: The value is the NTSTATUS from NtSetInformationFile.
            let code = unsafe { RtlNtStatusToDosError(status) };
            return Err(replacement_error(io::Error::from_raw_os_error(code as i32)));
        }
        self.published = true;
        Ok(())
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        if !self.published {
            let _ = set_info(
                &self.file,
                FileDispositionInfo,
                // `FILE_DISPOSITION_INFO::DeleteFile` is a `BOOLEAN` (u8) in this release.
                &FILE_DISPOSITION_INFO { DeleteFile: 1 },
            );
        }
    }
}

fn volume_path(directory: &Dir) -> Result<PathBuf, Error> {
    let mut path = vec![0; 32768];
    // SAFETY: The live directory handle and full UTF-16 buffer are valid for the call.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            directory.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            VOLUME_NAME_GUID,
        )
    } as usize;
    if length == 0 || length >= path.len() {
        return Err(Error::Unsupported);
    }
    Ok(PathBuf::from(OsString::from_wide(&path[..length])))
}

fn get_info<T>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS, info: &mut T) -> io::Result<()> {
    // SAFETY: Each caller supplies the writable structure required by its information class.
    let status = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            class,
            ptr::from_mut(info).cast(),
            size_of::<T>() as u32,
        )
    };
    if status == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn set_info<T>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS, info: &T) -> io::Result<()> {
    // SAFETY: Each caller supplies the initialized structure required by its information class.
    let status = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            class,
            ptr::from_ref(info).cast(),
            size_of::<T>() as u32,
        )
    };
    if status == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn replacement_error(error: io::Error) -> Error {
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_USER_MAPPED_FILE) => {
            Error::Conflict
        }
        Some(ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER) => {
            Error::Unsupported
        }
        _ if error.kind() == io::ErrorKind::NotFound => Error::Conflict,
        _ => file_error(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_std::ambient_authority;
    use std::{fs, os::windows::fs::MetadataExt};

    fn fixture() -> (tempfile::TempDir, Dir) {
        let directory = tempfile::tempdir().unwrap();
        let root = Dir::open_ambient_dir(directory.path(), ambient_authority()).unwrap();
        fs::write(directory.path().join("note.txt"), b"before").unwrap();
        (directory, root)
    }

    #[test]
    fn replacement_preserves_windows_security_and_creation_time() {
        let (directory, root) = fixture();
        let path = directory.path().join("note.txt");
        let before = fs::metadata(&path).unwrap();
        let security = SecurityDescriptor::read(&File::open(&path).unwrap())
            .unwrap()
            .sddl()
            .unwrap();

        replace(&root, Path::new("note.txt"), b"before", b"saved", || Ok(())).unwrap();

        assert_eq!(fs::read(&path).unwrap(), b"saved");
        assert_eq!(
            fs::metadata(&path).unwrap().creation_time(),
            before.creation_time()
        );
        assert_eq!(
            SecurityDescriptor::read(&File::open(&path).unwrap())
                .unwrap()
                .sddl()
                .unwrap(),
            security
        );
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn stale_snapshot_and_sharing_conflicts_leave_the_original() {
        let (directory, root) = fixture();
        let path = directory.path().join("note.txt");
        let replace_note =
            |expected: &[u8]| replace(&root, Path::new("note.txt"), expected, b"after", || Ok(()));
        assert_eq!(replace_note(b"latest"), Err(Error::Conflict));

        let writer = fs::OpenOptions::new().write(true).open(&path).unwrap();
        assert_eq!(replace_note(b"before"), Err(Error::Conflict));
        drop(writer);
        assert_eq!(fs::read(&path).unwrap(), b"before");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn replacement_leaves_named_streams_untouched() {
        let (directory, root) = fixture();
        let stream = directory.path().join("note.txt:termera");
        fs::write(&stream, b"metadata").unwrap();
        assert_eq!(
            replace(&root, Path::new("note.txt"), b"before", b"after", || Ok(())),
            Err(Error::Unsupported)
        );
        assert_eq!(fs::read(&stream).unwrap(), b"metadata");
        assert_eq!(
            fs::read(directory.path().join("note.txt")).unwrap(),
            b"before"
        );
    }
}
