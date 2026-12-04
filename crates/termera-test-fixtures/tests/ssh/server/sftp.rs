// SPDX-License-Identifier: GPL-3.0-only

use russh_sftp::{
    protocol::{
        Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status,
        StatusCode,
    },
    server::Handler,
};

use super::{SFTP_FILE_SIZE, sftp_file_range};

#[derive(Default)]
pub(super) struct Directory {
    sent: bool,
}

fn sample_attrs() -> FileAttributes {
    FileAttributes {
        permissions: Some(0o100600),
        size: Some(SFTP_FILE_SIZE as u64),
        ..Default::default()
    }
}

impl Handler for Directory {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        if path != "." {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(Handle {
            id,
            handle: SftpHandle::from(b"directory"),
        })
    }

    async fn readdir(&mut self, id: u32, _: SftpHandle) -> Result<Name, Self::Error> {
        if self.sent {
            return Err(StatusCode::Eof);
        }
        self.sent = true;
        let mut files = vec![File::dummy("."), File::dummy("..")];
        files.extend((0..150).map(|index| File {
            filename: format!("entry-{index}").into(),
            longname: String::new(),
            attrs: sample_attrs(),
        }));
        Ok(Name { id, files })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        if path != "./entry-0" {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(Attrs {
            id,
            attrs: sample_attrs(),
        })
    }

    async fn fstat(&mut self, id: u32, _: SftpHandle) -> Result<Attrs, Self::Error> {
        Ok(Attrs {
            id,
            attrs: sample_attrs(),
        })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: SftpString,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        if filename != "./entry-0" || flags.bits() != OpenFlags::READ.bits() {
            return Err(StatusCode::PermissionDenied);
        }
        Ok(Handle {
            id,
            handle: SftpHandle::from(b"file"),
        })
    }

    async fn read(
        &mut self,
        id: u32,
        _: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let index = usize::try_from(offset).map_err(|_| StatusCode::Eof)?;
        let data = sftp_file_range(index, len as usize);
        if data.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Data { id, data })
    }

    async fn close(&mut self, id: u32, _: SftpHandle) -> Result<Status, Self::Error> {
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }
}
