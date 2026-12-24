use std::os::unix::fs::MetadataExt;

use super::FileIdentity;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlatformFileIdentity {
    device: u64,
    inode: u64,
    changed_sec: i64,
    changed_nsec: i64,
}

pub(super) fn read_file_identity(file: &str) -> Option<FileIdentity> {
    let metadata = std::fs::metadata(file).ok()?;
    if !metadata.is_file() {
        return None;
    }
    Some(FileIdentity {
        len: metadata.len(),
        modified: metadata.modified().ok()?,
        platform: PlatformFileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
            changed_sec: metadata.ctime(),
            changed_nsec: metadata.ctime_nsec(),
        },
    })
}
