//! Cross-platform native file identity used to detect replacement, truncation,
//! or in-place modification (including restored-mtime edits) of font files.

std::cfg_select! {
    unix => {
        mod unix;
        use unix::{PlatformFileIdentity, read_file_identity};
    }
    windows => {
        mod windows;
        use windows::{PlatformFileIdentity, read_file_identity};
    }
    _ => {
        mod unsupported;
        use unsupported::{PlatformFileIdentity, read_file_identity};
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileIdentity {
    len: u64,
    modified: std::time::SystemTime,
    platform: PlatformFileIdentity,
}

impl FileIdentity {
    pub(super) fn for_file(file: &str) -> Option<Self> {
        read_file_identity(file)
    }
}
