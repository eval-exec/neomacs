use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_BASIC_INFO, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileBasicInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx,
};

use super::FileIdentity;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlatformFileIdentity {
    volume_serial: u32,
    file_index: u64,
    creation_time: u64,
    last_write_time: u64,
    /// NTFS `FILE_BASIC_INFO.ChangeTime` (100ns ticks), matching Unix
    /// `ctime` so in-place edits with a restored `LastWriteTime` still
    /// invalidate cached observations.
    change_time: Option<i64>,
    file_attributes: u32,
}

pub(super) fn read_file_identity(file: &str) -> Option<FileIdentity> {
    // Open with `access_mode(0)` (metadata-only, no read/write rights
    // required) and full share flags so system fonts in C:\Windows\Fonts
    // never fail with sharing violations. Do NOT pass
    // `FILE_FLAG_OPEN_REPARSE_POINT` so symlinks follow to the target file,
    // matching `std::fs::metadata` on Unix. `std::fs::File` closes the
    // handle deterministically on drop. If `GetFileInformationByHandle`
    // fails (e.g. a virtual filesystem without file-index identity), return
    // `None` so callers fail closed rather than pinning weak metadata.
    #[expect(
        clippy::disallowed_methods,
        reason = "Windows file-identity probe: opens font path with access_mode(0) to read BY_HANDLE_FILE_INFORMATION and FILE_BASIC_INFO; not a publication."
    )]
    let handle = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(file)
        .ok()?;
    let metadata = handle.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    let modified = metadata.modified().ok()?;
    let raw = handle.as_raw_handle() as HANDLE;
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` is a plain Win32 C POD struct
    // for which the all-zero bit pattern is valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `raw` is a live file handle owned by `handle` for the
    // duration of this call, and `info` is valid writable storage for
    // `BY_HANDLE_FILE_INFORMATION`.
    if unsafe { GetFileInformationByHandle(raw, &mut info) } == 0 {
        return None;
    }
    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return None;
    }
    // SAFETY: `FILE_BASIC_INFO` is a plain Win32 C POD struct of integer
    // fields for which the all-zero bit pattern is valid.
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: `raw` is a live handle and `basic` is valid writable storage
    // of exact size `size_of::<FILE_BASIC_INFO>()`.
    let change_time = (unsafe {
        GetFileInformationByHandleEx(
            raw,
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } != 0)
        .then_some(basic.ChangeTime);
    let len = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    let file_index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let creation_time = (u64::from(info.ftCreationTime.dwHighDateTime) << 32)
        | u64::from(info.ftCreationTime.dwLowDateTime);
    let last_write_time = (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
        | u64::from(info.ftLastWriteTime.dwLowDateTime);
    Some(FileIdentity {
        len,
        modified,
        platform: PlatformFileIdentity {
            volume_serial: info.dwVolumeSerialNumber,
            file_index,
            creation_time,
            last_write_time,
            change_time,
            file_attributes: info.dwFileAttributes,
        },
    })
}
