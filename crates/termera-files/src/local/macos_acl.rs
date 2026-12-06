// SPDX-License-Identifier: GPL-3.0-only

#![allow(unsafe_code)]

use std::{
    ffi::{c_int, c_void},
    io,
    os::fd::{AsFd, AsRawFd},
    ptr::null_mut,
};

const ACL_TYPE_EXTENDED: c_int = 0x100;
const ACL_FIRST_ENTRY: c_int = 0;

unsafe extern "C" {
    fn acl_get_fd_np(fd: c_int, acl_type: c_int) -> *mut c_void;
    fn acl_get_entry(acl: *mut c_void, index: c_int, entry: *mut *mut c_void) -> c_int;
    fn acl_free(acl: *mut c_void) -> c_int;
}

pub(super) fn has_acl(file: impl AsFd) -> io::Result<bool> {
    // SAFETY: The borrowed descriptor stays live through this call.
    let acl = unsafe { acl_get_fd_np(file.as_fd().as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        return match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::Unsupported => Ok(false),
            _ => Err(error),
        };
    }
    // SAFETY: acl is Darwin's returned ACL; entry is a writable out pointer.
    // Darwin reports EINVAL for an absent first entry in this ACL.
    let result = unsafe { acl_get_entry(acl, ACL_FIRST_ENTRY, &mut null_mut()) };
    let error = io::Error::last_os_error();
    // SAFETY: Darwin returns an owned ACL, which is released only here.
    unsafe { acl_free(acl) };
    if result == 0 {
        Ok(true)
    } else if error.kind() == io::ErrorKind::InvalidInput {
        Ok(false)
    } else {
        Err(error)
    }
}
