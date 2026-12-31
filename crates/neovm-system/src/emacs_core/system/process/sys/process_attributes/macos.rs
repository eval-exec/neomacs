//! Native Darwin process introspection via libproc and `sysctl`, matching
//! GNU `sysdep.c:4273-4459` and `sysdep.c:3349-3388`.

use neovm_value::foreign_bytes::ForeignBytes;

/// Native Darwin attributes, matching GNU `sysdep.c:4273-4459`. Every query
/// owns its buffers; snapshots contain no shared or thread-confined state.
#[derive(Debug)]
pub(crate) struct DarwinProcessSnapshot {
    pub(crate) euid: u32,
    /// GNU reports the saved group ID (`e_pcred.p_svgid`) on Darwin.
    pub(crate) egid: u32,
    pub comm: ForeignBytes,
    pub state: &'static str,
    pub ppid: i64,
    pub(crate) pgrp: i64,
    pub(crate) tpgid: i64,
    pub nice: i64,
    pub start: DarwinStartTime,
    pub tty_name: Option<ForeignBytes>,
    pub usage: Option<DarwinProcessUsage>,
    pub memory: Option<DarwinProcessMemory>,
    pub args: Option<ForeignBytes>,
}

/// An epoch timestamp; unlike `/proc` start ticks, this needs no boot time.
#[derive(Debug)]
pub(crate) struct DarwinStartTime {
    pub seconds: i64,
    pub(crate) microseconds: u32,
}

/// CPU duration in nanoseconds, preserving libproc's precision.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DarwinCpuTime(u64);

impl DarwinCpuTime {
    pub(crate) fn seconds_and_nanoseconds(self) -> (u64, u32) {
        (self.0 / 1_000_000_000, (self.0 % 1_000_000_000) as u32)
    }

    pub fn checked_add(self, other: Self) -> Option<Self> {
        self.0.checked_add(other.0).map(Self)
    }
}

#[derive(Debug)]
pub(crate) struct DarwinProcessUsage {
    pub user: DarwinCpuTime,
    pub system: DarwinCpuTime,
    pub(crate) pageins: u64,
}

#[derive(Debug)]
pub(crate) struct DarwinProcessMemory {
    pub(crate) virtual_kilobytes: u64,
    pub(crate) resident_kilobytes: u64,
    pub threads: i32,
}

/// The SDK's `struct kinfo_proc` (`<sys/sysctl.h>`), which libc does not
/// expose. Only the members GNU reads are named. The assertions below pin them
/// to the offsets the SDK gives on both 64-bit Darwin architectures.
#[repr(C)]
struct KinfoProc {
    /// `kp_proc.p_un.__p_starttime`
    start_time: libc::timeval,
    /// `kp_proc.p_vmspace`, `p_sigacts` and `p_flag`
    _vmspace_to_flag: [u8; 20],
    /// `kp_proc.p_stat`
    status: u8,
    /// `kp_proc.p_pid` to `p_usrpri`
    _pid_to_user_priority: [u8; 205],
    /// `kp_proc.p_nice`, a plain `char`
    nice: i8,
    /// `kp_proc.p_comm`
    comm: [u8; 17],
    /// `kp_proc.p_pgrp` to `kp_eproc.e_pcred.p_rgid`
    _pgrp_to_real_gid: [u8; 144],
    /// `kp_eproc.e_pcred.p_svgid`
    saved_gid: libc::gid_t,
    /// `kp_eproc.e_pcred.p_refcnt` to `e_ucred.cr_ref`
    _credential_references: [u8; 12],
    /// `kp_eproc.e_ucred.cr_uid`
    effective_uid: libc::uid_t,
    /// `kp_eproc.e_ucred.cr_ngroups` to `e_vm`
    _groups_to_vm: [u8; 136],
    /// `kp_eproc.e_ppid`
    parent_pid: libc::pid_t,
    /// `kp_eproc.e_pgid`
    process_group: libc::pid_t,
    /// `kp_eproc.e_jobc`
    _job_control: [u8; 4],
    /// `kp_eproc.e_tdev`
    terminal_device: libc::dev_t,
    /// `kp_eproc.e_tpgid`
    terminal_process_group: libc::pid_t,
    /// `kp_eproc.e_tsess` to `e_spare`
    _terminal_session_to_spare: [u8; 68],
}

const _: () = {
    use std::mem::offset_of;
    assert!(std::mem::size_of::<KinfoProc>() == 648);
    assert!(offset_of!(KinfoProc, start_time) == 0);
    assert!(offset_of!(KinfoProc, status) == 36);
    assert!(offset_of!(KinfoProc, nice) == 242);
    assert!(offset_of!(KinfoProc, comm) == 243);
    assert!(offset_of!(KinfoProc, saved_gid) == 404);
    assert!(offset_of!(KinfoProc, effective_uid) == 420);
    assert!(offset_of!(KinfoProc, parent_pid) == 560);
    assert!(offset_of!(KinfoProc, process_group) == 564);
    assert!(offset_of!(KinfoProc, terminal_device) == 572);
    assert!(offset_of!(KinfoProc, terminal_process_group) == 576);
};

/// GNU's `KERN_PROC_PID` query (`sysdep.c:4284-4296`). The kernel answers it
/// for every process, whoever owns it, while `proc_pidinfo`'s
/// `PROC_PIDTBSDINFO` is refused for other users' processes. A missing process
/// gives an empty answer, not an error.
fn darwin_kinfo_proc(pid: libc::pid_t) -> Option<KinfoProc> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let mut info = std::mem::MaybeUninit::<KinfoProc>::zeroed();
    let mut length = std::mem::size_of::<KinfoProc>();
    // SAFETY: mib holds the four integers announced, and info is aligned and
    // writable for length bytes.
    let status = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            4,
            info.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 || length != std::mem::size_of::<KinfoProc>() {
        return None;
    }
    // SAFETY: the kernel wrote the complete record; its members are integers
    // and byte arrays, for which every bit pattern is valid.
    Some(unsafe { info.assume_init() })
}

fn darwin_state(status: u8) -> &'static str {
    match u32::from(status) {
        libc::SRUN => "R",
        libc::SSLEEP => "S",
        libc::SZOMB => "Z",
        libc::SSTOP => "T",
        libc::SIDL => "I",
        _ => "",
    }
}

fn darwin_tty_name(device: libc::dev_t) -> Option<ForeignBytes> {
    // The SDK's NODEV.
    if device == -1 {
        return None;
    }
    // libc does not expose this SDK function. The reentrant variant writes
    // caller-owned storage and avoids devname's shared static buffer.
    unsafe extern "C" {
        fn devname_r(
            dev: libc::dev_t,
            kind: libc::mode_t,
            buf: *mut libc::c_char,
            len: libc::c_int,
        ) -> *mut libc::c_char;
    }
    let mut buffer = [0u8; 1024];
    // SAFETY: the buffer is writable for the supplied length, and the ABI
    // matches Darwin Libc gen/devname.c.
    let result = unsafe { devname_r(device, libc::S_IFCHR, buffer.as_mut_ptr().cast(), 1024) };
    if result.is_null() {
        return None;
    }
    std::ffi::CStr::from_bytes_until_nul(&buffer)
        .ok()
        .map(ForeignBytes::from_c_str)
}

/// Gather Darwin's supported keys. None means there is no such process.
/// The kernel refuses usage, memory and arguments for another user's process,
/// and those stay absent as in GNU.
pub(crate) fn darwin_process_snapshot(pid: i64) -> Option<DarwinProcessSnapshot> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    let info = darwin_kinfo_proc(pid)?;
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: path is writable for exactly the supplied buffer size.
    let path_length =
        unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    let comm = if path_length > 0 {
        let end = path.iter().position(|byte| *byte == 0)?;
        let bytes = &path[..end];
        let start = bytes
            .iter()
            .rposition(|byte| *byte == b'/')
            .map_or(0, |position| position + 1);
        ForeignBytes::from(bytes[start..].to_vec())
    } else {
        let end = info
            .comm
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(info.comm.len());
        ForeignBytes::from(info.comm[..end].to_vec())
    };
    let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v0>::zeroed();
    // SAFETY: RUSAGE_INFO_V0 writes exactly the typed v0 record. The SDK's
    // rusage_info_t* denotes the record address, not a separately allocated pointer.
    let usage =
        if unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, usage.as_mut_ptr().cast()) }
            == 0
        {
            // SAFETY: successful proc_pid_rusage initialized the entire v0 record.
            let usage = unsafe { usage.assume_init() };
            Some(DarwinProcessUsage {
                user: DarwinCpuTime(usage.ri_user_time),
                system: DarwinCpuTime(usage.ri_system_time),
                pageins: usage.ri_pageins,
            })
        } else {
            None
        };
    let mut memory = std::mem::MaybeUninit::<libc::proc_taskinfo>::zeroed();
    let memory_size = libc::c_int::try_from(std::mem::size_of::<libc::proc_taskinfo>()).ok()?;
    // SAFETY: storage matches the flavor and is writable for memory_size bytes.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            memory.as_mut_ptr().cast(),
            memory_size,
        )
    };
    let memory = if read == memory_size {
        // SAFETY: the complete typed record was written.
        let memory = unsafe { memory.assume_init() };
        Some(DarwinProcessMemory {
            virtual_kilobytes: memory.pti_virtual_size / 1024,
            resident_kilobytes: memory.pti_resident_size / 1024,
            threads: memory.pti_threadnum,
        })
    } else {
        None
    };
    Some(DarwinProcessSnapshot {
        euid: info.effective_uid,
        egid: info.saved_gid,
        comm,
        state: darwin_state(info.status),
        ppid: i64::from(info.parent_pid),
        pgrp: i64::from(info.process_group),
        tpgid: i64::from(info.terminal_process_group),
        nice: i64::from(info.nice),
        start: DarwinStartTime {
            seconds: info.start_time.tv_sec,
            microseconds: u32::try_from(info.start_time.tv_usec)
                .ok()
                .filter(|usecs| *usecs < 1_000_000)?,
        },
        tty_name: darwin_tty_name(info.terminal_device),
        usage,
        memory,
        args: darwin_process_args(pid),
    })
}

/// Native Darwin enumeration, analogous to GNU's KERN_PROC_ALL query
/// (`sysdep.c:3349-3388`), without duplicating the SDK kinfo_proc ABI.
pub(crate) fn list_process_ids() -> Vec<i64> {
    // SAFETY: a null buffer queries the number of process IDs.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Some(capacity) = usize::try_from(count)
        .ok()
        .filter(|count| *count > 0)
        .and_then(|count| count.checked_add(32))
    else {
        return Vec::new();
    };
    let Some(byte_count) = capacity
        .checked_mul(std::mem::size_of::<libc::pid_t>())
        .and_then(|bytes| libc::c_int::try_from(bytes).ok())
    else {
        return Vec::new();
    };
    let mut pids = Vec::<libc::pid_t>::new();
    if pids.try_reserve_exact(capacity).is_err() {
        return Vec::new();
    }
    pids.resize(capacity, 0);
    // SAFETY: pids owns byte_count aligned writable bytes. libproc returns
    // the number of IDs written, rather than the number of bytes.
    let read = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), byte_count) };
    let Ok(read) = usize::try_from(read) else {
        return Vec::new();
    };
    if read > pids.len() {
        return Vec::new();
    }
    pids.truncate(read);
    pids.into_iter().map(i64::from).collect()
}

fn darwin_process_args(pid: libc::pid_t) -> Option<ForeignBytes> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut length = 0usize;
    // SAFETY: mib is readable; a null output queries the required byte count.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || length == 0
    {
        return None;
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).ok()?;
    bytes.resize(length, 0);
    // SAFETY: bytes owns length writable bytes; sysctl reports the bytes used.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            bytes.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || length > bytes.len()
    {
        return None;
    }
    parse_darwin_args(&bytes[..length])
}

fn parse_darwin_args(bytes: &[u8]) -> Option<ForeignBytes> {
    let argc = i32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?);
    let argc = usize::try_from(argc).ok()?;
    let mut remaining = bytes.get(4..)?;
    let executable_end = remaining.iter().position(|byte| *byte == 0)?;
    remaining = &remaining[executable_end + 1..];
    let padding = remaining
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(remaining.len());
    remaining = &remaining[padding..];
    let mut args = Vec::new();
    for _ in 0..argc {
        let end = remaining.iter().position(|byte| *byte == 0)?;
        args.push(&remaining[..end]);
        remaining = &remaining[end + 1..];
    }
    Some(ForeignBytes::from(args.join(&b' ')))
}

#[cfg(test)]
#[path = "../tests/darwin_process_attributes_test.rs"]
mod darwin_tests;
