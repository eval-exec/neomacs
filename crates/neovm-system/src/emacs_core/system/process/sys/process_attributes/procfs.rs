//! `/proc`-based process introspection for Linux and non-Darwin hosts.

use std::cfg_select;

use neovm_value::foreign_bytes::ForeignBytes;

/// Parsed fields of `/proc/<pid>/stat` (plus the derived tty name), in the raw
/// units the kernel reports. The parent converts ticks/pages to the Lisp
/// `process-attributes` representation.
#[derive(Clone, Debug)]
pub(crate) struct ProcStatSnapshot {
    pub comm: ForeignBytes,
    pub state: String,
    pub ppid: i64,
    pub(crate) pgrp: i64,
    pub sess: i64,
    pub(crate) tpgid: i64,
    pub(crate) minflt: i64,
    pub(crate) majflt: i64,
    pub(crate) cminflt: i64,
    pub(crate) cmajflt: i64,
    pub(crate) utime_ticks: i64,
    pub(crate) stime_ticks: i64,
    pub(crate) cutime_ticks: i64,
    pub(crate) cstime_ticks: i64,
    pub(crate) pri: i64,
    pub nice: i64,
    pub(crate) thcount: i64,
    pub(crate) start_ticks: i64,
    pub(crate) vsize: i64,
    pub rss: i64,
    pub(crate) ttname: String,
}

impl ProcStatSnapshot {
    /// The all-zero snapshot used when native data is unavailable but the
    /// process still exists. Unsupported fields retain these fallback values.
    pub fn fallback(_pid: i64) -> Self {
        Self {
            comm: ForeignBytes::default(),
            state: String::new(),
            ppid: 0,
            pgrp: 0,
            sess: 0,
            tpgid: 0,
            minflt: 0,
            majflt: 0,
            cminflt: 0,
            cmajflt: 0,
            utime_ticks: 0,
            stime_ticks: 0,
            cutime_ticks: 0,
            cstime_ticks: 0,
            pri: 0,
            nice: 0,
            thcount: 0,
            start_ticks: 0,
            vsize: 0,
            rss: 0,
            ttname: procfs_ttyname(0),
        }
    }
}

/// Enumerate the PIDs of every process on the host (unsorted; the caller
/// orders them). Empty on unsupported hosts without `/proc`.
pub(crate) fn list_process_ids() -> Vec<i64> {
    std::fs::read_dir("/proc")
        .ok()
        .into_iter()
        .flat_map(|entries| entries.filter_map(Result::ok))
        .filter_map(|entry| entry.file_name().to_string_lossy().parse::<i64>().ok())
        .collect()
}

fn parse_stat_i64_field(fields: &[&str], index: usize) -> Option<i64> {
    fields.get(index)?.parse::<i64>().ok()
}

fn page_size_kb() -> i64 {
    cfg_select! {
        unix => {
            let page_size_bytes = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            if page_size_bytes <= 0 {
                4
            } else {
                ((page_size_bytes as i64) / 1024).max(1)
            }
        }
        _ => {
            4
        }
    }
}

pub(crate) fn clock_ticks_per_second() -> i64 {
    cfg_select! {
        unix => {
            // SAFETY: `sysconf(_SC_CLK_TCK)` has no additional preconditions.
            let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
            if ticks <= 0 { 100 } else { ticks as i64 }
        }
        _ => {
            100
        }
    }
}

fn procfs_dev_major(rdev: i64) -> u64 {
    let dev = rdev as u64;
    (dev >> 8) & 0xfff
}

fn procfs_dev_minor(rdev: i64) -> u64 {
    let dev = rdev as u64;
    (dev & 0xff) | ((dev & 0xfff00000) >> 12)
}

fn parse_proc_minor_range(value: &str) -> Option<(u64, u64)> {
    if let Some((start, end)) = value.split_once('-') {
        Some((start.parse().ok()?, end.parse().ok()?))
    } else {
        let minor = value.parse().ok()?;
        Some((minor, minor))
    }
}

fn procfs_ttyname(rdev: i64) -> String {
    if rdev <= 0 {
        return String::new();
    }

    let major = procfs_dev_major(rdev);
    let minor = procfs_dev_minor(rdev);
    let Ok(drivers) = std::fs::read_to_string("/proc/tty/drivers") else {
        return String::new();
    };

    for line in drivers.lines() {
        let mut fields = line.split_whitespace();
        let _driver = fields.next();
        let Some(name) = fields.next() else {
            continue;
        };
        let Some(line_major) = fields.next().and_then(|field| field.parse::<u64>().ok()) else {
            continue;
        };
        let Some((minor_start, minor_end)) = fields.next().and_then(parse_proc_minor_range) else {
            continue;
        };
        if line_major == major && minor_start <= minor && minor <= minor_end {
            return format!("{name}{minor}");
        }
    }

    String::new()
}

/// The process's command line from `/proc/<pid>/cmdline`: the arguments joined
/// by spaces, with white space and backslashes in them escaped.  An empty
/// command line (a kernel thread) gives `[comm]`, and `None` means that the
/// file cannot be read.
pub(crate) fn process_cmdline(pid: i64, comm: &ForeignBytes) -> Option<ForeignBytes> {
    match std::fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(bytes) => Some(quote_cmdline(&bytes, comm)),
        // GNU on Windows has the attribute for every process.  Reading the
        // command line of a Windows process is not implemented here.
        Err(_) => cfg!(windows).then(ForeignBytes::default),
    }
}

fn quote_cmdline(bytes: &[u8], comm: &ForeignBytes) -> ForeignBytes {
    let end = bytes
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |last| last + 1);
    if end == 0 {
        return ForeignBytes::from([b"[", comm.as_bytes(), b"]"].concat());
    }

    let mut quoted = Vec::with_capacity(end);
    for &byte in &bytes[..end] {
        if byte == 0 {
            quoted.push(b' ');
            continue;
        }
        // C's `isspace` also counts the vertical tab.
        if byte.is_ascii_whitespace() || matches!(byte, 0x0b | b'\\') {
            quoted.push(b'\\');
        }
        quoted.push(byte);
    }
    ForeignBytes::from(quoted)
}

/// The host boot time in epoch seconds, from `/proc/stat`'s `btime` line.
pub(crate) fn boot_time_secs() -> Option<i64> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    for line in stat.lines() {
        if let Some(rest) = line.strip_prefix("btime ") {
            return rest.trim().parse::<i64>().ok();
        }
    }
    None
}

/// Total physical memory in kilobytes, from `/proc/meminfo`'s `MemTotal` line.
pub(crate) fn total_memory_kb() -> Option<i64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb = rest.split_whitespace().next()?.parse::<i64>().ok()?;
            return Some(kb);
        }
    }
    None
}

/// Parse `/proc/<pid>/stat`. The `comm` field is delimited by parentheses and
/// may itself contain spaces, so it is extracted between the first `(` and last
/// `)` before the remaining space-separated fields are indexed.
pub(crate) fn process_stat(pid: i64) -> Option<ProcStatSnapshot> {
    parse_process_stat(&std::fs::read(format!("/proc/{pid}/stat")).ok()?)
}

fn parse_process_stat(stat: &[u8]) -> Option<ProcStatSnapshot> {
    let open_paren = stat.iter().position(|byte| *byte == b'(')?;
    let close_paren = stat.iter().rposition(|byte| *byte == b')')?;
    // The name of the program is any bytes at all; the rest is ASCII.
    let comm = ForeignBytes::from(stat.get((open_paren + 1)..close_paren)?.to_vec());
    let trailing = std::str::from_utf8(&stat[(close_paren + 1)..]).ok()?;
    let fields: Vec<&str> = trailing.split_whitespace().collect();
    if fields.len() < 22 {
        return None;
    }

    let state = fields[0].to_string();
    let ppid = parse_stat_i64_field(&fields, 1)?;
    let pgrp = parse_stat_i64_field(&fields, 2)?;
    let sess = parse_stat_i64_field(&fields, 3)?;
    let tty_nr = parse_stat_i64_field(&fields, 4)?;
    let tpgid = parse_stat_i64_field(&fields, 5)?;
    let minflt = parse_stat_i64_field(&fields, 7)?;
    let cminflt = parse_stat_i64_field(&fields, 8)?;
    let majflt = parse_stat_i64_field(&fields, 9)?;
    let cmajflt = parse_stat_i64_field(&fields, 10)?;
    let utime_ticks = parse_stat_i64_field(&fields, 11)?;
    let stime_ticks = parse_stat_i64_field(&fields, 12)?;
    let cutime_ticks = parse_stat_i64_field(&fields, 13)?;
    let cstime_ticks = parse_stat_i64_field(&fields, 14)?;
    let pri = parse_stat_i64_field(&fields, 15)?;
    let nice = parse_stat_i64_field(&fields, 16)?;
    let thcount = parse_stat_i64_field(&fields, 17)?;
    let start_ticks = parse_stat_i64_field(&fields, 19)?;
    let vsize = parse_stat_i64_field(&fields, 20)?;
    let rss_pages = parse_stat_i64_field(&fields, 21)?;
    let rss = rss_pages.saturating_mul(page_size_kb());
    let ttname = procfs_ttyname(tty_nr);

    Some(ProcStatSnapshot {
        comm,
        state,
        ppid,
        pgrp,
        sess,
        tpgid,
        minflt,
        majflt,
        cminflt,
        cmajflt,
        utime_ticks,
        stime_ticks,
        cutime_ticks,
        cstime_ticks,
        pri,
        nice,
        thcount,
        start_ticks,
        vsize,
        rss,
        ttname,
    })
}

/// The process's effective `(uid, gid)` from `/proc/<pid>/status`' `Uid:` /
/// `Gid:` lines (field index 1 is the effective id).
pub(crate) fn process_effective_ids(pid: i64) -> Option<(u32, u32)> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let mut euid = None;
    let mut egid = None;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let fields: Vec<&str> = rest.split_whitespace().collect();
            if fields.len() >= 2 {
                euid = fields[1].parse::<u32>().ok();
            }
        } else if let Some(rest) = line.strip_prefix("Gid:") {
            let fields: Vec<&str> = rest.split_whitespace().collect();
            if fields.len() >= 2 {
                egid = fields[1].parse::<u32>().ok();
            }
        }
        if euid.is_some() && egid.is_some() {
            break;
        }
    }
    Some((euid?, egid?))
}

#[cfg(test)]
#[path = "../tests/procfs_process_attributes_test.rs"]
mod tests;
