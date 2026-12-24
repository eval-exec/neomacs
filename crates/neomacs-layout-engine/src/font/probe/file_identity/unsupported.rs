use super::FileIdentity;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlatformFileIdentity;

pub(super) fn read_file_identity(_file: &str) -> Option<FileIdentity> {
    None
}
