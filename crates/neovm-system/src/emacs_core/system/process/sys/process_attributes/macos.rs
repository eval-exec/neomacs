//! Native Darwin process introspection via libproc and `sysctl`, matching
//! GNU `sysdep.c:4273-4459` and `sysdep.c:3349-3388`.

/// Native Darwin attributes, matching GNU `sysdep.c:4273-4459`. Every query
/// owns its buffers; snapshots contain no shared or thread-confined state.
#[derive(Debug)]
pub(crate) struct DarwinProcessSnapshot {
    pub(crate) euid: u32,
    /// GNU reports the saved group ID (`e_pcred.p_svgid`) on Darwin.
    pub(crate) egid: u32,
    pub comm: String,
    pub state: String,
    pub ppid: i64,
    pub(crate) pgrp: i64,
    pub(crate) tpgid: i64,
    pub nice: i64,
    pub start: DarwinStartTime,
    pub tty_name: Option<String>,
    pub usage: Option<DarwinProcessUsage>,
    pub memory: Option<DarwinProcessMemory>,
    pub args: Option<String>,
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

fn darwin_bsd_info(pid: libc::pid_t) -> Option<libc::proc_bsdinfo> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: storage is aligned and writable for the typed SDK record. arg=1
    // includes zombies without consuming their wait status.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            1,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    // SAFETY: the complete record was written; its fields are integers/arrays.
    Some(unsafe { info.assume_init() })
}

fn darwin_state(status: u32) -> &'static str {
    match status {
        libc::SRUN => "R",
        libc::SSLEEP => "S",
        libc::SZOMB => "Z",
        libc::SSTOP => "T",
        libc::SIDL => "I",
        _ => "",
    }
}

fn darwin_tty_name(device: u32) -> Option<String> {
    if device == u32::MAX {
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
    // matches Darwin Libc gen/devname.c. dev_t preserves the SDK device bits.
    let result = unsafe {
        devname_r(
            device as libc::dev_t,
            libc::S_IFCHR,
            buffer.as_mut_ptr().cast(),
            1024,
        )
    };
    if result.is_null() {
        return None;
    }
    let end = buffer.iter().position(|byte| *byte == 0)?;
    Some(String::from_utf8_lossy(&buffer[..end]).into_owned())
}

/// Gather Darwin's supported keys. A failed mandatory BSD query returns None;
/// optional facilities remain absent as in GNU. libproc can deny BSD info for
/// another user's process, unlike GNU's sysctl implementation.
pub(crate) fn darwin_process_snapshot(pid: i64) -> Option<DarwinProcessSnapshot> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    let info = darwin_bsd_info(pid)?;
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
        String::from_utf8_lossy(&bytes[start..]).into_owned()
    } else {
        let bytes: Vec<u8> = info
            .pbi_comm
            .iter()
            .map(|byte| *byte as u8)
            .take_while(|byte| *byte != 0)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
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
        euid: info.pbi_uid,
        egid: info.pbi_svgid,
        comm,
        state: darwin_state(info.pbi_status).to_owned(),
        ppid: i64::from(info.pbi_ppid),
        pgrp: i64::from(info.pbi_pgid),
        tpgid: i64::from(info.e_tpgid as i32),
        nice: i64::from(info.pbi_nice),
        start: DarwinStartTime {
            seconds: i64::try_from(info.pbi_start_tvsec).ok()?,
            microseconds: u32::try_from(info.pbi_start_tvusec)
                .ok()
                .filter(|usecs| *usecs < 1_000_000)?,
        },
        tty_name: darwin_tty_name(info.e_tdev),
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

fn darwin_process_args(pid: libc::pid_t) -> Option<String> {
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

fn parse_darwin_args(bytes: &[u8]) -> Option<String> {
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
        args.push(String::from_utf8_lossy(&remaining[..end]).into_owned());
        remaining = &remaining[end + 1..];
    }
    Some(args.join(" "))
}

#[cfg(test)]
#[path = "../tests/darwin_process_attributes_test.rs"]
mod darwin_tests;
