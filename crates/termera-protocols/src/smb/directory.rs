// SPDX-License-Identifier: GPL-3.0-only

use std::io::SeekFrom;

use binrw::BinRead;
use smb::{
    FileDirectoryInformation, QueryDirectoryInfo, QueryDirectoryInfoClass, QueryDirectoryInfoValue,
    SmbFsccError,
};

use super::DIRECTORY_BUFFER;

#[binrw::binrw]
#[derive(Debug)]
pub(super) struct BoundedDirectoryInformation(
    #[br(parse_with = read_bounded)] pub(super) FileDirectoryInformation,
);

#[binrw::parser(reader, endian)]
fn read_bounded() -> binrw::BinResult<FileDirectoryInformation> {
    // The record starts after the chain offset. Check the name length before SMB allocates it.
    const NAME_LENGTH_OFFSET: i64 = 56;
    let start = reader.stream_position()?;
    reader.seek(SeekFrom::Current(NAME_LENGTH_OFFSET))?;
    let length = u32::read_options(reader, endian, ())?;
    if length > DIRECTORY_BUFFER {
        return Err(binrw::Error::AssertFail {
            pos: start,
            message: "SMB directory name exceeds the query buffer".to_owned(),
        });
    }
    reader.seek(SeekFrom::Start(start))?;
    FileDirectoryInformation::read_options(reader, endian, ())
}

impl QueryDirectoryInfoValue for BoundedDirectoryInformation {
    const CLASS_ID: QueryDirectoryInfoClass = QueryDirectoryInfoClass::DirectoryInformation;
}

impl From<BoundedDirectoryInformation> for QueryDirectoryInfo {
    fn from(info: BoundedDirectoryInformation) -> Self {
        info.0.into()
    }
}

impl TryFrom<QueryDirectoryInfo> for BoundedDirectoryInformation {
    type Error = SmbFsccError;

    fn try_from(info: QueryDirectoryInfo) -> Result<Self, Self::Error> {
        FileDirectoryInformation::try_from(info).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use binrw::BinReaderExt;

    use super::*;

    #[test]
    fn rejects_names_outside_the_directory_buffer() {
        let mut record = [0; 60];
        record[56..].copy_from_slice(&(DIRECTORY_BUFFER + 2).to_le_bytes());
        let result = Cursor::new(record).read_le::<BoundedDirectoryInformation>();
        assert!(matches!(
            result.unwrap_err().root_cause(),
            binrw::Error::AssertFail { .. }
        ));
    }
}
