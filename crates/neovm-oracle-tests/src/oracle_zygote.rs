#![expect(
    clippy::disallowed_methods,
    reason = "test-support harness stimulus: fixtures, logs, and scratch trees this test-only crate creates; not a published artifact."
)]
//! Client for the pre-booted Neomacs batch `fork()` zygote pool.
//!
//! Routes eligible Neomacs oracle evaluations (default-environment batch runs
//! on Linux and macOS) through a keyed per-run zygote daemon over a Unix
//! domain socket so the 21 MiB `neomacs.pdump` (and, for eligible Org-mode
//! tests, the pre-warmed Org runtime) is loaded once per nextest run instead
//! of once per test case, while every test still executes inside its own
//! OS-isolated `fork()`ed child process.
//!
//! Enabled on Linux and macOS (`#[cfg(any(target_os = "linux", target_os = "macos"))]`),
//! where peer UID verification (`SO_PEERCRED` / `getpeereid`) is supported.
//! `cargo nextest run` starts the shared pool itself: the
//! `oracle-zygote-owner` setup script (`.config/nextest.toml`,
//! `scripts/oracle-zygote-owner.py`) starts a run owner that lives until the
//! cargo-nextest process exits, and exports its socket as
//! `NEOVM_ORACLE_ZYGOTE_OWNER`. The owner spawns, terminates and waits for
//! every shared daemon, and holds each daemon's stdin pipe, so no daemon
//! outlives it.
//! Falls back transparently to normal `Command::output()` without a run owner, when disabled
//! (`NEOVM_ORACLE_ZYGOTE=0`), on other platforms, when the binary has no final
//! pdump image (e.g. debug builds), or for tests with custom pre-boot
//! environment overrides.

use std::process::Output;
use std::time::Duration;

use neomacs_test_env::PinnedCommand;
use strum::{EnumCount, IntoStaticStr};

use crate::common::oracle_sandbox::OracleSandbox;

/// Pre-fork library profile for the keyed batch zygote pool.
///
/// Each profile runs its own lazily spawned zygote daemon keyed by
/// `(program, run_id, profile)` so heavy libraries are loaded once per test
/// run and shared across forked children via OS Copy-on-Write with full
/// process isolation.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, IntoStaticStr, EnumCount)]
pub(crate) enum ZygoteProfile {
    /// Vanilla `neomacs.pdump` with no extra libraries preloaded.
    #[default]
    #[strum(serialize = "base")]
    Base = 0,
    /// Pre-warmed with `(with-temp-buffer (org-mode))` (including all
    /// `org-load-modules-maybe` modules) so Org-mode oracle forms skip the
    /// ~300–700 ms per-test Org load while keeping full `fork()` isolation.
    #[strum(serialize = "org")]
    OrgMode = 1,
}

const _: () = assert!(ZygoteProfile::COUNT <= u8::BITS as usize);

impl ZygoteProfile {
    /// Short ASCII tag embedded in the managed Unix socket filename.
    pub(crate) fn socket_tag(self) -> &'static str {
        self.into()
    }

    /// Bit index in the per-process unavailability latch mask.
    const fn unavailable_bit(self) -> u8 {
        1u8 << (self as u8)
    }

    /// Optional Elisp form evaluated once in the zygote parent before `fork()`.
    ///
    /// For [`Self::OrgMode`]:
    /// - Temporarily binds `user-mail-address` / `user-login-name` /
    ///   `user-full-name` because `(require 'org)` reads `user-mail-address`
    ///   before per-child `finish_forked_runtime_evaluator` runs; each forked
    ///   child still installs its own real sandbox identity after `fork()`.
    /// - Deletes the parent-created `org-persist-directory` before `fork()` so
    ///   the parent leaks no temp dir and concurrent children never share a
    ///   cache directory; each child's harness prelude creates a private
    ///   `org-persist-directory` inside its own sandbox `TMPDIR`.
    pub(crate) const fn preload_eval(self) -> Option<&'static str> {
        match self {
            Self::Base => None,
            Self::OrgMode => Some(
                r#"(let ((user-mail-address "oracle@neomacs.test")
      (user-login-name "oracle")
      (user-full-name "Oracle"))
  (with-temp-buffer (org-mode))
  (when (and (boundp 'org-persist-directory)
             (stringp org-persist-directory)
             (file-directory-p org-persist-directory)
             (string-prefix-p "org-persist-"
                              (file-name-nondirectory
                               (directory-file-name org-persist-directory))))
    (delete-directory org-persist-directory t)))"#,
            ),
        }
    }

    /// Conservatively classify a Lisp oracle form into a safe pre-fork profile.
    ///
    /// Routes a form to [`Self::OrgMode`] only when:
    /// 1. Before the first unquoted `(org-mode)` call, only an explicit
    ///    allowlist of unconditional, side-effect-free wrapper/setup forms
    ///    appears: `progn`, `with-temp-buffer`, `insert`, `goto-char`,
    ///    `point-min`, `point-max`, `erase-buffer`, unconditional
    ///    `(require '<sym>)`, literal values (`nil`, `t`, strings, chars,
    ///    integers), and — only after an unconditional `(require 'org)` —
    ///    the exact `(let ((org-mode-hook nil)) ...)` wrapper. Every other
    ///    head (conditionals, binders, mutators, definers, arbitrary calls),
    ///    quoted list, or bare variable read before `(org-mode)` routes to
    ///    [`Self::Base`].
    /// 2. The form reaches an unquoted `(org-mode)` call outside strings,
    ///    comments, and character literals.
    /// 3. Nowhere in the form does a load-state, feature/symbol/binding
    ///    introspection, hook, persistence, identity, or GC-accounting symbol
    ///    appear that could observe preloaded libraries.
    pub(crate) fn classify_form(form: &str) -> Self {
        let bytes = form.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut calls_org_mode = false;
        let mut saw_require_org = false;
        let mut prev_was_symbol = false;
        let mut pending_quote = false;

        while i < len {
            let b = bytes[i];
            if b.is_ascii_whitespace() {
                prev_was_symbol = false;
                i += 1;
                continue;
            }
            // Line comment: skip through newline (does not clear `pending_quote`).
            if b == b';' {
                prev_was_symbol = false;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            // String literal: skip escaped bytes and closing quote.
            if b == b'"' {
                prev_was_symbol = false;
                pending_quote = false;
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(len);
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            // Character literal (`?x`, `?\(`, `?\"`, `?\\`): only at token start.
            if b == b'?' && !prev_was_symbol {
                prev_was_symbol = false;
                pending_quote = false;
                i += 1;
                if i < len {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(len);
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            // Quote / backquote prefix (whitespace and comments may follow before `(`).
            if matches!(b, b'\'' | b'`') {
                prev_was_symbol = false;
                pending_quote = true;
                i += 1;
                continue;
            }
            // List head inspection.
            if b == b'(' {
                let quoted = pending_quote;
                pending_quote = false;
                prev_was_symbol = false;
                let after_paren = &bytes[i + 1..];
                if !calls_org_mode {
                    if quoted {
                        return Self::Base;
                    }
                    if let Some(consumed) = match_org_mode_call(after_paren) {
                        calls_org_mode = true;
                        i += 1 + consumed;
                        continue;
                    }
                    if let Some((consumed, is_org)) = match_require_call(after_paren) {
                        if is_org {
                            saw_require_org = true;
                        }
                        i += 1 + consumed;
                        continue;
                    }
                    if saw_require_org
                        && let Some(consumed) = match_nil_org_mode_hook_let_prefix(after_paren)
                    {
                        i += 1 + consumed;
                        continue;
                    }
                    if let Some((head, head_end)) = leading_symbol_with_end(after_paren)
                        && is_pre_org_mode_allowed_head(head)
                    {
                        i += 1 + head_end;
                        continue;
                    }
                    return Self::Base;
                }
                i += 1;
                continue;
            }
            if b == b')' {
                prev_was_symbol = false;
                pending_quote = false;
                i += 1;
                continue;
            }
            if is_lisp_symbol_byte(b) {
                let start = i;
                while i < len && is_lisp_symbol_byte(bytes[i]) {
                    i += 1;
                }
                pending_quote = false;
                prev_was_symbol = true;
                let Ok(token) = std::str::from_utf8(&bytes[start..i]) else {
                    return Self::Base;
                };
                if is_org_preload_sensitive_symbol(token) {
                    return Self::Base;
                }
                if !calls_org_mode && !is_pre_org_mode_allowed_atom(token) {
                    return Self::Base;
                }
                continue;
            }
            // Any other reader syntax (`[`, `#`, `,`) before `(org-mode)` stays on Base.
            if !calls_org_mode {
                return Self::Base;
            }
            prev_was_symbol = false;
            pending_quote = false;
            i += 1;
        }

        if calls_org_mode {
            Self::OrgMode
        } else {
            Self::Base
        }
    }
}

fn is_lisp_symbol_byte(b: u8) -> bool {
    !b.is_ascii_whitespace()
        && !matches!(
            b,
            b'(' | b')' | b'[' | b']' | b'"' | b';' | b'\'' | b'`' | b',' | b'#'
        )
}

/// Advance past ASCII whitespace and `;...\n` line comments, returning the
/// byte offset into `s`.
fn skip_ws_and_comments(s: &[u8]) -> usize {
    let mut i = 0;
    while i < s.len() {
        if s[i].is_ascii_whitespace() {
            i += 1;
        } else if s[i] == b';' {
            while i < s.len() && s[i] != b'\n' {
                i += 1;
            }
        } else {
            break;
        }
    }
    i
}

fn leading_symbol_with_end(rest: &[u8]) -> Option<(&str, usize)> {
    let start = skip_ws_and_comments(rest);
    let end_rel = rest[start..]
        .iter()
        .position(|&b| !is_lisp_symbol_byte(b))
        .unwrap_or(rest.len() - start);
    if end_rel == 0 {
        return None;
    }
    let sym = std::str::from_utf8(&rest[start..start + end_rel]).ok()?;
    Some((sym, start + end_rel))
}

/// Match `org-mode)` at the start of a list, returning bytes consumed through `)`.
fn match_org_mode_call(rest: &[u8]) -> Option<usize> {
    let (sym, after_sym) = leading_symbol_with_end(rest)?;
    if sym != "org-mode" {
        return None;
    }
    let close = after_sym + skip_ws_and_comments(&rest[after_sym..]);
    (rest.get(close) == Some(&b')')).then_some(close + 1)
}

/// Match `require '<feature>)` at the start of a list, returning `(bytes_consumed, is_org)`.
fn match_require_call(rest: &[u8]) -> Option<(usize, bool)> {
    let (head, after_head) = leading_symbol_with_end(rest)?;
    if head != "require" {
        return None;
    }
    let qpos = after_head + skip_ws_and_comments(&rest[after_head..]);
    if rest.get(qpos) != Some(&b'\'') {
        return None;
    }
    let (feature, after_feat) = leading_symbol_with_end(&rest[qpos + 1..])?;
    if is_org_preload_sensitive_symbol(feature) {
        return None;
    }
    let after_feat = qpos + 1 + after_feat;
    let close = after_feat + skip_ws_and_comments(&rest[after_feat..]);
    (rest.get(close) == Some(&b')')).then_some((close + 1, feature == "org"))
}

/// Match `let ((org-mode-hook nil))` after an unconditional `(require 'org)`,
/// returning bytes consumed through the closing `)` of the binding list.
fn match_nil_org_mode_hook_let_prefix(rest: &[u8]) -> Option<usize> {
    let (head, after_head) = leading_symbol_with_end(rest)?;
    if head != "let" {
        return None;
    }
    let p1 = after_head + skip_ws_and_comments(&rest[after_head..]);
    if rest.get(p1) != Some(&b'(') {
        return None;
    }
    let p2 = p1 + 1 + skip_ws_and_comments(&rest[p1 + 1..]);
    if rest.get(p2) != Some(&b'(') {
        return None;
    }
    let (var, after_var_rel) = leading_symbol_with_end(&rest[p2 + 1..])?;
    if var != "org-mode-hook" {
        return None;
    }
    let after_var = p2 + 1 + after_var_rel;
    let (val, after_val_rel) = leading_symbol_with_end(&rest[after_var..])?;
    if val != "nil" {
        return None;
    }
    let after_val = after_var + after_val_rel;
    let c1 = after_val + skip_ws_and_comments(&rest[after_val..]);
    if rest.get(c1) != Some(&b')') {
        return None;
    }
    let c2 = c1 + 1 + skip_ws_and_comments(&rest[c1 + 1..]);
    (rest.get(c2) == Some(&b')')).then_some(c2 + 1)
}

fn is_pre_org_mode_allowed_head(head: &str) -> bool {
    matches!(
        head,
        "progn"
            | "with-temp-buffer"
            | "insert"
            | "goto-char"
            | "point-min"
            | "point-max"
            | "erase-buffer"
    )
}

fn is_pre_org_mode_allowed_atom(token: &str) -> bool {
    matches!(token, "nil" | "t") || (!token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()))
}

fn is_org_preload_sensitive_symbol(token: &str) -> bool {
    if token.starts_with("org-persist") {
        return true;
    }
    matches!(
        token,
        "featurep"
            | "features"
            | "fboundp"
            | "boundp"
            | "autoload"
            | "autoloadp"
            | "symbol-function"
            | "load-history"
            | "after-load-alist"
            | "eval-after-load"
            | "with-eval-after-load"
            | "unload-feature"
            | "load-path"
            | "locate-library"
            | "intern-soft"
            | "unintern"
            | "apropos-internal"
            | "org-modules"
            | "org-load-modules-maybe"
            | "org-directory"
            | "org-id-locations"
            | "org-id-locations-file"
            | "kill-emacs-hook"
            | "after-init-hook"
            | "obarray"
            | "mapatoms"
            | "gcs-done"
            | "gc-elapsed"
            | "memory-use-counts"
            | "face-list"
            | "user-mail-address"
            | "user-login-name"
            | "user-full-name"
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn try_run_neomacs_via_zygote(
    _cmd: &PinnedCommand,
    _sandbox: &OracleSandbox,
    _rlimit_as: Option<u64>,
    _timeout: Option<Duration>,
) -> Option<Result<Output, String>> {
    None
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn try_run_neomacs_via_zygote(
    cmd: &PinnedCommand,
    sandbox: &OracleSandbox,
    rlimit_as: Option<u64>,
    timeout: Option<Duration>,
) -> Option<Result<Output, String>> {
    unix_impl::try_run_neomacs_via_zygote(cmd, sandbox, rlimit_as, timeout)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_impl {
    use std::collections::BTreeMap;
    use std::collections::hash_map::DefaultHasher;
    use std::ffi::{OsStr, OsString};
    use std::fs::{self, OpenOptions};
    use std::hash::{Hash, Hasher};
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::ExitStatusExt;
    use std::path::{Path, PathBuf};
    use std::process::{ExitStatus, Output, Stdio};
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::time::{Duration, Instant};

    use neomacs_test_env::{CANONICAL_UMASK, PinnedCommand, bounded_temp_base, bounded_temp_dir};

    use super::ZygoteProfile;
    use crate::common::oracle_sandbox::OracleSandbox;

    const WIRE_MAGIC: &[u8; 4] = b"NVZ2";
    const RESP_EXITED: u8 = 0;
    const RESP_SIGNALED: u8 = 1;
    const STARTUP_WAIT_TIMEOUT: Duration = Duration::from_secs(15);

    /// POSIX signals whose `SIG_IGN` disposition is preserved across `execve()`
    /// and propagated from the calling test process into each forked zygote
    /// child. Must stay in identical bit order with `zygote::INHERITED_SIGNALS`.
    const INHERITED_SIGNALS: [libc::c_int; 8] = [
        libc::SIGHUP,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGPROF,
        libc::SIGTERM,
        libc::SIGTTOU,
        libc::SIGTTIN,
        libc::SIGTSTP,
    ];

    /// Per-profile bitmask latched when a target binary cannot launch a
    /// particular zygote profile (e.g. a debug build without a final pdump),
    /// so subsequent calls in this process skip retrying that profile without
    /// disabling unrelated profiles.
    static UNAVAILABLE_PROFILE_MASK: AtomicU8 = AtomicU8::new(0);

    fn is_profile_unavailable(profile: ZygoteProfile) -> bool {
        (UNAVAILABLE_PROFILE_MASK.load(Ordering::Relaxed) & profile.unavailable_bit()) != 0
    }

    fn mark_profile_unavailable(profile: ZygoteProfile) {
        UNAVAILABLE_PROFILE_MASK.fetch_or(profile.unavailable_bit(), Ordering::Relaxed);
    }

    fn preload_enabled() -> bool {
        !matches!(
            std::env::var("NEOVM_ORACLE_ZYGOTE_PRELOAD").ok().as_deref(),
            Some("0" | "off" | "false" | "no")
        )
    }

    const OWNER_ENV: &str = "NEOVM_ORACLE_ZYGOTE_OWNER";

    fn zygote_enabled() -> bool {
        shared_pool_enabled(
            std::env::var(OWNER_ENV).ok().as_deref(),
            std::env::var("NEOVM_ORACLE_ZYGOTE").ok().as_deref(),
        )
    }

    fn shared_pool_enabled(owner: Option<&str>, setting: Option<&str>) -> bool {
        owner.is_some_and(|path| !path.is_empty())
            && !matches!(setting, Some("0" | "off" | "false" | "no"))
    }

    /// The run owner owns this private directory and all endpoint/lock/marker
    /// entries below it. It removes them only after waiting for its daemons.
    fn private_owner_dir(owner: &Path) -> Result<PathBuf, String> {
        let dir = owner.parent().ok_or("zygote owner socket has no parent")?;
        let meta = fs::symlink_metadata(dir)
            .map_err(|err| format!("failed to stat zygote owner directory: {err}"))?;
        // SAFETY: `geteuid()` has no preconditions.
        let euid = unsafe { libc::geteuid() };
        if !dir.is_absolute()
            || !meta.is_dir()
            || meta.file_type().is_symlink()
            || meta.uid() != euid
            || (meta.mode() & 0o077) != 0
        {
            return Err(format!(
                "refusing insecure zygote owner directory {}",
                dir.display()
            ));
        }
        Ok(dir.to_path_buf())
    }

    fn verify_owned_socket(sock_path: &Path) -> Result<(), String> {
        // SAFETY: `geteuid()` has no preconditions.
        let euid = unsafe { libc::geteuid() };
        let meta = fs::symlink_metadata(sock_path).map_err(|err| {
            format!(
                "failed to stat zygote socket {}: {err}",
                sock_path.display()
            )
        })?;
        if meta.file_type().is_symlink() || !meta.file_type().is_socket() || meta.uid() != euid {
            return Err(format!(
                "refusing untrusted zygote socket {} (uid={})",
                sock_path.display(),
                meta.uid()
            ));
        }
        Ok(())
    }

    struct ZygoteEndpoint {
        path: PathBuf,
        /// True when `path` lives inside our user-private `0700` directory
        /// owned by the run owner, where reclaiming stale
        /// sockets is safe; false for explicit `NEOVM_ORACLE_ZYGOTE_SOCK`
        /// paths in caller-chosen directories.
        managed_dir: bool,
    }

    fn socket_endpoint_for(
        program: &OsStr,
        profile: ZygoteProfile,
    ) -> Result<ZygoteEndpoint, String> {
        if let Some(explicit) = std::env::var_os("NEOVM_ORACLE_ZYGOTE_SOCK")
            && !explicit.is_empty()
        {
            return Ok(ZygoteEndpoint {
                path: PathBuf::from(explicit),
                managed_dir: false,
            });
        }
        let owner = std::env::var_os(OWNER_ENV).ok_or("no zygote run owner")?;
        let dir = private_owner_dir(Path::new(&owner))?;
        managed_socket_endpoint_in(program, profile, &dir)
    }

    fn managed_socket_endpoint_in(
        program: &OsStr,
        profile: ZygoteProfile,
        dir: &Path,
    ) -> Result<ZygoteEndpoint, String> {
        let run_id = std::env::var("NEXTEST_RUN_ID").unwrap_or_else(|_| "manual".to_string());
        let tag = profile.socket_tag();
        let mut hasher = DefaultHasher::new();
        program.as_bytes().hash(&mut hasher);
        // Include binary metadata (size + mtime) so a rebuilt binary gets a
        // distinct endpoint digest and is never blocked by a stale `.failed`
        // marker left by an earlier build.
        if let Ok(meta) = fs::metadata(Path::new(program)) {
            meta.len().hash(&mut hasher);
            if let Ok(modified) = meta.modified()
                && let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH)
            {
                dur.as_secs().hash(&mut hasher);
                dur.subsec_nanos().hash(&mut hasher);
            }
        }
        run_id.hash(&mut hasher);
        tag.hash(&mut hasher);
        let digest = hasher.finish();
        // Keep socket path short (< 55 bytes) so it fits well inside macOS's
        // 104-byte `sun_path` limit.
        Ok(ZygoteEndpoint {
            path: dir.join(format!("{tag}-{digest:016x}.sock")),
            managed_dir: true,
        })
    }

    fn lock_path_for(sock_path: &Path) -> PathBuf {
        // Append `.lock` rather than replacing the extension so an explicit
        // socket path already ending in `.lock` never collides with its own
        // startup lock file.
        let mut os = sock_path.as_os_str().to_os_string();
        os.push(".lock");
        PathBuf::from(os)
    }

    fn failure_marker_path_for(sock_path: &Path) -> PathBuf {
        let mut os = sock_path.as_os_str().to_os_string();
        os.push(".failed");
        PathBuf::from(os)
    }

    fn has_persisted_failure_marker(endpoint: &ZygoteEndpoint) -> bool {
        endpoint.managed_dir && failure_marker_path_for(&endpoint.path).exists()
    }

    fn has_nextest_run_id() -> bool {
        std::env::var_os("NEXTEST_RUN_ID").is_some_and(|v| !v.is_empty())
    }

    fn record_profile_startup_failure(endpoint: &ZygoteEndpoint, profile: ZygoteProfile) {
        mark_profile_unavailable(profile);
        // Only persist cross-process markers when scoped to a unique
        // `NEXTEST_RUN_ID` so ad-hoc manual runs (`run_id == "manual"`) do not
        // poison subsequent manual invocations.
        if endpoint.managed_dir && has_nextest_run_id() {
            let _ = neomacs_atomic_publish::write_atomically(
                &failure_marker_path_for(&endpoint.path),
                b"",
            );
        }
    }

    fn acquire_flock(lock_path: &Path) -> Result<fs::File, String> {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(lock_path)
            .map_err(|e| format!("failed to open zygote lock {}: {e}", lock_path.display()))?;
        loop {
            // SAFETY: `file` is a valid open file descriptor.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc == 0 {
                return Ok(file);
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(format!(
                    "failed to flock zygote lock {}: {err}",
                    lock_path.display()
                ));
            }
        }
    }

    /// Verify via kernel peer credentials (`SO_PEERCRED` on Linux, `getpeereid`
    /// on macOS) that the connected zygote listener is running as the same
    /// effective user before sending any environment variables or arguments.
    fn verify_peer_same_uid(stream: &UnixStream) -> Result<(), String> {
        // SAFETY: `geteuid()` has no preconditions.
        let expected_uid = unsafe { libc::geteuid() };
        let fd = stream.as_raw_fd();
        #[cfg(target_os = "linux")]
        {
            let mut cred = libc::ucred {
                pid: 0,
                uid: u32::MAX,
                gid: u32::MAX,
            };
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            // SAFETY: valid connected Unix socket fd and properly sized `ucred`.
            let rc = unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
                    &mut len,
                )
            };
            if rc != 0 {
                return Err(format!(
                    "failed to query SO_PEERCRED on zygote socket: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if cred.uid != expected_uid {
                return Err(format!(
                    "refusing zygote listener owned by uid {} (expected {})",
                    cred.uid, expected_uid
                ));
            }
            Ok(())
        }
        #[cfg(target_os = "macos")]
        {
            let mut euid: libc::uid_t = u32::MAX;
            let mut egid: libc::gid_t = u32::MAX;
            // SAFETY: valid connected Unix socket fd and valid output pointers.
            let rc = unsafe { libc::getpeereid(fd, &mut euid, &mut egid) };
            if rc != 0 {
                return Err(format!(
                    "failed to query getpeereid on zygote socket: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if euid != expected_uid {
                return Err(format!(
                    "refusing zygote listener owned by uid {} (expected {})",
                    euid, expected_uid
                ));
            }
            Ok(())
        }
    }

    fn connect_verified(sock_path: &Path) -> Result<UnixStream, String> {
        verify_owned_socket(sock_path)?;
        let stream = UnixStream::connect(sock_path)
            .map_err(|e| format!("failed to connect to {}: {e}", sock_path.display()))?;
        verify_peer_same_uid(&stream)?;
        Ok(stream)
    }

    fn connect_or_spawn_zygote(
        program: &OsStr,
        endpoint: &ZygoteEndpoint,
        sandbox: &OracleSandbox,
        profile: ZygoteProfile,
    ) -> Result<UnixStream, String> {
        let sock_path = endpoint.path.as_path();
        if let Ok(stream) = connect_verified(sock_path) {
            return Ok(stream);
        }
        if !endpoint.managed_dir {
            return Err("explicit zygote sockets must already have a caller-owned server".into());
        }
        if has_persisted_failure_marker(endpoint) {
            mark_profile_unavailable(profile);
            return Err(format!(
                "neomacs zygote ({}) previously failed to start for {}",
                profile.socket_tag(),
                sock_path.display()
            ));
        }

        let lock_path = lock_path_for(sock_path);
        let _lock = acquire_flock(&lock_path)?;

        // Another parallel test process may have started the zygote (or
        // recorded a startup failure) while we waited on the lock.
        if let Ok(stream) = connect_verified(sock_path) {
            return Ok(stream);
        }
        if has_persisted_failure_marker(endpoint) {
            mark_profile_unavailable(profile);
            return Err(format!(
                "neomacs zygote ({}) previously failed to start for {}",
                profile.socket_tag(),
                sock_path.display()
            ));
        }

        // Only automatically reclaim a stale socket inside our private `0700`
        // managed directory. For explicit `NEOVM_ORACLE_ZYGOTE_SOCK` paths in
        // caller-chosen directories, leave any existing entry untouched and
        // report an error so the caller falls back cleanly.
        match fs::symlink_metadata(sock_path) {
            Ok(_) => {
                if !endpoint.managed_dir {
                    return Err(format!(
                        "refusing to reclaim existing explicit zygote path {}",
                        sock_path.display()
                    ));
                }
                verify_owned_socket(sock_path)?;
                let _ = fs::remove_file(sock_path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "failed to stat zygote socket {}: {err}",
                    sock_path.display()
                ));
            }
        }

        let mut cmd = sandbox.pinned_command(program);
        cmd.arg("--batch-zygote-socket").arg(sock_path);
        // Never inherit test stdout/stderr pipes: nextest treats inherited open
        // stdio pipes as a leaked-handle error.
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Clear any inherited `NEOMACS_LOG_FILE` so the zygote parent never
        // starts a background tracing file-appender thread before `fork()`.
        cmd.env_remove("NEOMACS_LOG_FILE");
        if let Some(preload_eval) = profile.preload_eval() {
            cmd.env("NEOMACS_ZYGOTE_PRELOAD_EVAL", preload_eval);
        } else {
            cmd.env_remove("NEOMACS_ZYGOTE_PRELOAD_EVAL");
        }

        let owner = std::env::var_os(OWNER_ENV).ok_or("no zygote run owner")?;
        connect_owned_zygote_until(
            &cmd,
            sock_path,
            Path::new(&owner),
            Instant::now() + STARTUP_WAIT_TIMEOUT,
            |failure| match failure {
                OwnedFailureKind::Startup => record_profile_startup_failure(endpoint, profile),
                OwnedFailureKind::Timeout => mark_profile_unavailable(profile),
            },
        )
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum OwnedFailureKind {
        Startup,
        Timeout,
    }

    /// The owner endpoint and deadline are explicit so protocol tests do not
    /// mutate process environment or the global profile-failure mask.
    fn connect_owned_zygote_until(
        cmd: &PinnedCommand,
        endpoint: &Path,
        owner: &Path,
        deadline: Instant,
        mut fail_profile: impl FnMut(OwnedFailureKind),
    ) -> Result<UnixStream, String> {
        let mut retirement_retries = 0;
        loop {
            if let Err(reason) = remaining_owned_budget(deadline) {
                if retirement_retries == 0 {
                    fail_profile(OwnedFailureKind::Timeout);
                }
                return Err(reason);
            }
            let response = match request_owned_spawn(cmd, endpoint, owner, deadline) {
                Ok(response) => response,
                Err(reason) => {
                    if retirement_retries == 0 && remaining_owned_budget(deadline).is_err() {
                        fail_profile(OwnedFailureKind::Timeout);
                    }
                    return Err(reason);
                }
            };
            match response {
                OwnedSpawnResponse::Ready => {}
                OwnedSpawnResponse::TimedOut(reason) => {
                    if retirement_retries == 0 {
                        fail_profile(OwnedFailureKind::Timeout);
                    }
                    return Err(reason);
                }
                OwnedSpawnResponse::Retired(reason) => {
                    // The broker already exhausted its pending readiness wait
                    // on published old work. Neither latch nor renew the budget.
                    return Err(reason);
                }
                OwnedSpawnResponse::StartupFailed(reason) => {
                    fail_profile(OwnedFailureKind::Startup);
                    return Err(reason);
                }
            }
            loop {
                if remaining_owned_budget(deadline).is_err() {
                    if retirement_retries == 0 {
                        fail_profile(OwnedFailureKind::Timeout);
                    }
                    return Err("timed out waiting for an owned zygote socket".into());
                }
                if let Ok(stream) = connect_verified(endpoint) {
                    if let Err(reason) = remaining_owned_budget(deadline) {
                        if retirement_retries == 0 {
                            fail_profile(OwnedFailureKind::Timeout);
                        }
                        return Err(reason);
                    }
                    return Ok(stream);
                }
                match query_owned_spawn(endpoint, owner, deadline) {
                    Ok(OwnedSpawnStatus::Alive) => {}
                    Ok(OwnedSpawnStatus::TimedOut(reason)) => {
                        if retirement_retries == 0 {
                            fail_profile(OwnedFailureKind::Timeout);
                        }
                        return Err(reason);
                    }
                    Ok(OwnedSpawnStatus::Retired(reason)) => {
                        if retirement_retries != 0 {
                            return Err(format!("zygote retired again while connecting: {reason}"));
                        }
                        retirement_retries += 1;
                        break; // same deadline; NVZO waits for natural old reap
                    }
                    Err(reason) => {
                        // Keep transport/deadline errors from poisoning a profile
                        // after a known retirement. Genuine replacement startup
                        // failure has its separate typed NVZO response above.
                        if retirement_retries == 0 {
                            let failure = if remaining_owned_budget(deadline).is_err() {
                                OwnedFailureKind::Timeout
                            } else {
                                OwnedFailureKind::Startup
                            };
                            fail_profile(failure);
                        }
                        return Err(reason);
                    }
                }
                let sleep_budget = match remaining_owned_budget(deadline) {
                    Ok(budget) => budget,
                    Err(reason) => {
                        if retirement_retries == 0 {
                            fail_profile(OwnedFailureKind::Timeout);
                        }
                        return Err(reason);
                    }
                };
                std::thread::sleep(Duration::from_millis(20).min(sleep_budget));
            }
        }
    }

    fn remaining_owned_budget(deadline: Instant) -> Result<Duration, String> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err("zygote owner startup deadline expired".into())
        } else {
            Ok(remaining)
        }
    }

    fn write_owner_frame_until(
        stream: &mut UnixStream,
        frame: &[u8],
        deadline: Instant,
    ) -> Result<(), String> {
        let mut remaining = frame;
        while !remaining.is_empty() {
            stream
                .set_write_timeout(Some(remaining_owned_budget(deadline)?))
                .map_err(|error| error.to_string())?;
            match stream.write(remaining) {
                Ok(0) => return Err("zygote owner request made no progress".into()),
                Ok(written) => remaining = &remaining[written..],
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(format!("zygote owner request: {error}")),
            }
        }
        remaining_owned_budget(deadline)?;
        Ok(())
    }

    fn read_owner_status_until(
        stream: &mut UnixStream,
        deadline: Instant,
    ) -> Result<(u8, String), String> {
        stream
            .set_read_timeout(Some(remaining_owned_budget(deadline)?))
            .map_err(|error| error.to_string())?;
        let mut status = [0];
        if let Err(error) = stream.read_exact(&mut status) {
            if matches!(
                error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) {
                return Ok((
                    4,
                    format!("zygote owner readiness response timed out: {error}"),
                ));
            }
            return Err(format!("zygote owner response: {error}"));
        }
        if status[0] == 0 {
            remaining_owned_budget(deadline)?;
            return Ok((0, String::new()));
        }
        let mut reason = Vec::new();
        while reason.len() < 4096 {
            let budget = match remaining_owned_budget(deadline) {
                Ok(budget) => budget,
                Err(_) => break, // preserve an already received typed status
            };
            stream
                .set_read_timeout(Some(budget))
                .map_err(|error| error.to_string())?;
            let mut block = [0; 512];
            let limit = block.len().min(4096 - reason.len());
            match stream.read(&mut block[..limit]) {
                Ok(0) => break,
                Ok(read) => reason.extend_from_slice(&block[..read]),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) =>
                {
                    break;
                }
                Err(error) => return Err(format!("zygote owner reason: {error}")),
            }
        }
        Ok((
            status[0],
            String::from_utf8(reason).map_err(|error| error.to_string())?,
        ))
    }

    enum OwnedSpawnResponse {
        Ready,
        StartupFailed(String),
        TimedOut(String),
        Retired(String),
    }

    enum OwnedSpawnStatus {
        Alive,
        Retired(String),
        TimedOut(String),
    }

    /// Ask the run owner to spawn this daemon as its direct child. Only startup
    /// is brokered; evaluation requests still use independent server connections.
    fn request_owned_spawn(
        cmd: &PinnedCommand,
        endpoint: &Path,
        owner: &Path,
        deadline: Instant,
    ) -> Result<OwnedSpawnResponse, String> {
        remaining_owned_budget(deadline)?;
        private_owner_dir(owner)?;
        let mut stream = connect_verified(owner)?;
        remaining_owned_budget(deadline)?;
        let mut payload = Vec::new();
        push_bytes(&mut payload, endpoint.as_os_str().as_bytes());
        push_bytes(&mut payload, cmd.get_program().as_bytes());
        let cwd = match cmd.get_current_dir() {
            Some(path) => path.to_path_buf(),
            None => std::env::current_dir().map_err(|e| e.to_string())?,
        };
        push_bytes(&mut payload, cwd.as_os_str().as_bytes());
        let args: Vec<_> = cmd.get_args().collect();
        payload.extend_from_slice(&(args.len() as u32).to_le_bytes());
        for arg in args {
            push_bytes(&mut payload, arg.as_bytes());
        }
        let env = effective_environment(cmd);
        payload.extend_from_slice(&(env.len() as u32).to_le_bytes());
        for (key, value) in env {
            push_bytes(&mut payload, key.as_bytes());
            push_bytes(&mut payload, value.as_bytes());
        }
        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(b"NVZO");
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&payload);
        write_owner_frame_until(&mut stream, &frame, deadline)?;
        let (status, reason) = read_owner_status_until(&mut stream, deadline)?;
        match status {
            0 => Ok(OwnedSpawnResponse::Ready),
            2 => Ok(OwnedSpawnResponse::Retired(reason)),
            4 => Ok(OwnedSpawnResponse::TimedOut(reason)),
            3 => Ok(OwnedSpawnResponse::StartupFailed(format!(
                "zygote owner startup failure: {reason}"
            ))),
            _ => Err(format!("zygote owner refused spawn: {reason}")),
        }
    }

    fn query_owned_spawn(
        endpoint: &Path,
        owner: &Path,
        deadline: Instant,
    ) -> Result<OwnedSpawnStatus, String> {
        remaining_owned_budget(deadline)?;
        let mut stream = connect_verified(owner)?;
        remaining_owned_budget(deadline)?;
        let mut payload = Vec::new();
        push_bytes(&mut payload, endpoint.as_os_str().as_bytes());
        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(b"NVZQ");
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&payload);
        write_owner_frame_until(&mut stream, &frame, deadline)?;
        let (status, reason) = read_owner_status_until(&mut stream, deadline)?;
        match status {
            0 => Ok(OwnedSpawnStatus::Alive),
            2 => Ok(OwnedSpawnStatus::Retired(reason)),
            4 => Ok(OwnedSpawnStatus::TimedOut(reason)),
            _ => Err(format!(
                "zygote exited before publishing its socket: {reason}"
            )),
        }
    }

    fn effective_environment(cmd: &PinnedCommand) -> BTreeMap<OsString, OsString> {
        let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
        for (key, value) in cmd.get_envs() {
            match value {
                Some(value) => {
                    env.insert(key.to_os_string(), value.to_os_string());
                }
                None => {
                    env.remove(key);
                }
            }
        }
        env
    }

    fn push_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
    }

    fn encode_request(
        cmd: &PinnedCommand,
        cwd: &Path,
        stdout_path: &Path,
        stderr_path: &Path,
        rlimit_as: Option<u64>,
    ) -> Vec<u8> {
        let mut payload = Vec::with_capacity(4096);

        let mut argv: Vec<&OsStr> = Vec::new();
        argv.push(cmd.get_program());
        argv.extend(cmd.get_args());
        payload.extend_from_slice(&(argv.len() as u32).to_le_bytes());
        for arg in argv {
            push_bytes(&mut payload, arg.as_bytes());
        }

        // Build the exact effective environment `Command::spawn` would pass:
        // inherited process env overlaid with explicit `env()` / `env_remove()`.
        let env_map = effective_environment(cmd);
        payload.extend_from_slice(&(env_map.len() as u32).to_le_bytes());
        for (key, value) in &env_map {
            push_bytes(&mut payload, key.as_bytes());
            push_bytes(&mut payload, value.as_bytes());
        }

        push_bytes(&mut payload, cwd.as_os_str().as_bytes());
        push_bytes(&mut payload, stdout_path.as_os_str().as_bytes());
        push_bytes(&mut payload, stderr_path.as_os_str().as_bytes());
        payload.extend_from_slice(&CANONICAL_UMASK.to_le_bytes());
        payload.extend_from_slice(&rlimit_as.unwrap_or(0).to_le_bytes());
        payload.extend_from_slice(&caller_ignored_signals_mask().to_le_bytes());

        let mut frame = Vec::with_capacity(8 + payload.len());
        frame.extend_from_slice(WIRE_MAGIC);
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&payload);
        frame
    }

    fn decode_exit_status(resp: &[u8; 9]) -> Result<ExitStatus, String> {
        if &resp[0..4] != WIRE_MAGIC {
            return Err(format!("invalid zygote response magic: {:?}", &resp[0..4]));
        }
        let kind = resp[4];
        let code = i32::from_le_bytes(resp[5..9].try_into().unwrap());
        match kind {
            RESP_EXITED => Ok(ExitStatus::from_raw((code & 0xff) << 8)),
            RESP_SIGNALED => Ok(ExitStatus::from_raw(code & 0x7f)),
            other => Err(format!("zygote server error (kind={other}, code={code})")),
        }
    }

    fn round_trip(
        stream: &mut UnixStream,
        frame: &[u8],
        timeout: Option<Duration>,
    ) -> Result<ExitStatus, String> {
        stream
            .write_all(frame)
            .map_err(|e| format!("failed to send request to neomacs zygote: {e}"))?;
        let _ = stream.set_read_timeout(timeout);
        let mut resp = [0u8; 9];
        stream
            .read_exact(&mut resp)
            .map_err(|e| format!("failed to read response from neomacs zygote: {e}"))?;
        decode_exit_status(&resp)
    }

    /// Snapshot which signals in `INHERITED_SIGNALS` currently have `SIG_IGN`
    /// in the calling test process so the forked zygote child reproduces the
    /// exact `execve()`-inherited signal dispositions regardless of which
    /// earlier test spawned the daemon.
    fn caller_ignored_signals_mask() -> u32 {
        let mut mask = 0u32;
        for (bit, &sig) in INHERITED_SIGNALS.iter().enumerate() {
            // SAFETY: querying current signal disposition with null `act`.
            let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
            if unsafe { libc::sigaction(sig, std::ptr::null(), &mut old) } == 0
                && old.sa_sigaction == libc::SIG_IGN
            {
                mask |= 1u32 << bit;
            }
        }
        mask
    }

    fn collect_captured_output(
        status: ExitStatus,
        stdout_path: &Path,
        stderr_path: &Path,
    ) -> Result<Output, String> {
        let stdout = fs::read(stdout_path).map_err(|e| {
            format!(
                "failed to read zygote stdout capture {}: {e}",
                stdout_path.display()
            )
        })?;
        let stderr = fs::read(stderr_path).map_err(|e| {
            format!(
                "failed to read zygote stderr capture {}: {e}",
                stderr_path.display()
            )
        })?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    /// Environment keys that fix a World at CONSTRUCTION. The zygote parent
    /// builds its World once, from its own environment; a request's env is
    /// applied only in the forked child, after that point. A child that
    /// overrides one of these would silently run with the PARENT's value
    /// (S3a finding: `NEOVM_THREADS=sim` under a Green-default parent ran
    /// Green). Such a run falls back to a direct spawn — the fallback this
    /// module documents for custom pre-boot environment overrides, which the
    /// sandbox path already triggers; this also covers `cmd.env(...)` callers.
    const PRE_BOOT_ENV_KEYS: &[&str] = &["NEOVM_THREADS"];

    fn overrides_pre_boot_env(cmd: &PinnedCommand) -> bool {
        for key in PRE_BOOT_ENV_KEYS {
            let key = OsStr::new(key);
            let Some((_, requested)) = cmd.get_envs().find(|(k, _)| *k == key) else {
                continue;
            };
            if requested != std::env::var_os(key).as_deref() {
                return true;
            }
        }
        false
    }

    /// An explicit `NEOVM_ORACLE_ZYGOTE_SOCK` path (`!managed_dir`) carries no
    /// profile tag, so only [`ZygoteProfile::Base`] may spawn or connect on it;
    /// otherwise an `OrgMode` test spawning first would contaminate later
    /// `Base` requests sharing the same path.
    fn endpoint_allows_profile(endpoint: &ZygoteEndpoint, profile: ZygoteProfile) -> bool {
        endpoint.managed_dir || profile == ZygoteProfile::Base
    }

    fn connect_profile_or_fallback(
        program: &OsStr,
        sandbox: &OracleSandbox,
        preferred: ZygoteProfile,
    ) -> Option<UnixStream> {
        let candidates: &[ZygoteProfile] = match preferred {
            ZygoteProfile::Base => &[ZygoteProfile::Base],
            ZygoteProfile::OrgMode => &[ZygoteProfile::OrgMode, ZygoteProfile::Base],
        };
        let mut fell_back_from: Option<(ZygoteProfile, String)> = None;
        for &profile in candidates {
            if is_profile_unavailable(profile) {
                if profile != ZygoteProfile::Base && fell_back_from.is_none() {
                    fell_back_from = Some((profile, "profile marked unavailable".to_string()));
                }
                continue;
            }
            let Ok(endpoint) = socket_endpoint_for(program, profile) else {
                continue;
            };
            if !endpoint_allows_profile(&endpoint, profile) {
                continue;
            }
            match connect_or_spawn_zygote(program, &endpoint, sandbox, profile) {
                Ok(stream) => {
                    if let Some((from, reason)) = fell_back_from {
                        tracing::warn!(
                            "neomacs zygote fell back from profile `{}` to `{}`: {reason}",
                            from.socket_tag(),
                            profile.socket_tag()
                        );
                    }
                    return Some(stream);
                }
                Err(err) => {
                    if profile != ZygoteProfile::Base && fell_back_from.is_none() {
                        fell_back_from = Some((profile, err));
                    }
                }
            }
            // Explicit socket overrides target a single caller-managed endpoint;
            // do not retry the same path under another profile.
            if !endpoint.managed_dir {
                break;
            }
        }
        None
    }

    pub(crate) fn try_run_neomacs_via_zygote(
        cmd: &PinnedCommand,
        sandbox: &OracleSandbox,
        rlimit_as: Option<u64>,
        timeout: Option<Duration>,
    ) -> Option<Result<Output, String>> {
        if !zygote_enabled() || !sandbox.extra_env_is_empty() || overrides_pre_boot_env(cmd) {
            return None;
        }

        let program = cmd.get_program();
        let preferred_profile = if preload_enabled() {
            sandbox.zygote_profile()
        } else {
            ZygoteProfile::Base
        };
        let cwd = match cmd.get_current_dir() {
            Some(dir) => dir.to_path_buf(),
            None => match std::env::current_dir() {
                Ok(dir) => dir,
                Err(e) => return Some(Err(format!("failed to determine cwd: {e}"))),
            },
        };

        // Establish connection before creating per-request files. If no
        // suitable zygote daemon can start (e.g. a debug binary without a final
        // pdump, or untrusted socket dir), return `None` so the caller falls
        // back transparently to `cmd.output()`.
        let mut stream = connect_profile_or_fallback(program, sandbox, preferred_profile)?;

        // Store stdout/stderr capture files in a separate private `0700` temp
        // directory outside `sandbox.case_root_path()` so forms whose
        // `default-directory` is the case root never observe extra capture
        // files that direct pipe execution would not create.
        let capture_dir = match bounded_temp_dir("nvz-io-") {
            Ok(dir) => dir,
            Err(_) => return None,
        };
        let stdout_path = capture_dir.path().join("stdout");
        let stderr_path = capture_dir.path().join("stderr");
        let frame = encode_request(cmd, &cwd, &stdout_path, &stderr_path, rlimit_as);

        // Do not retry once the request is dispatched: the server may already
        // have forked and started side-effecting evaluation.
        let result = round_trip(&mut stream, &frame, timeout)
            .and_then(|status| collect_captured_output(status, &stdout_path, &stderr_path));
        drop(capture_dir);
        Some(result)
    }

    #[cfg(test)]
    #[expect(
        clippy::disallowed_methods,
        reason = "test module: scratch files under a tempdir"
    )]
    mod tests {
        use super::*;
        use std::thread;

        fn run_direct_on_socket(
            sock_path: &Path,
            program: &Path,
            cwd: &Path,
            io_dir: &Path,
            tag: &str,
            extra_env: &[(&str, &str)],
            eval_form: &str,
        ) -> Output {
            let mut cmd = neomacs_test_env::CanonicalEnvironment::new(
                neomacs_test_env::CanonicalProfile::Oracle,
                io_dir,
                io_dir,
                io_dir,
            )
            .expect("canonical env")
            .command(program);
            cmd.current_dir(cwd);
            for (k, v) in extra_env {
                cmd.env(k, v);
            }
            cmd.args(["--batch", "-Q", "--eval", eval_form]);

            let stdout_path = io_dir.join(format!("{tag}.stdout"));
            let stderr_path = io_dir.join(format!("{tag}.stderr"));
            let frame = encode_request(&cmd, cwd, &stdout_path, &stderr_path, None);
            let mut stream = UnixStream::connect(sock_path).expect("connect to private zygote");
            let status =
                round_trip(&mut stream, &frame, Some(Duration::from_secs(15))).expect("round trip");
            let stdout = fs::read(&stdout_path).unwrap_or_default();
            let stderr = fs::read(&stderr_path).unwrap_or_default();
            Output {
                status,
                stdout,
                stderr,
            }
        }

        fn spawn_private_zygote(
            program: &Path,
            sock_path: &Path,
            work_dir: &Path,
        ) -> std::process::Child {
            spawn_private_zygote_with_profile(program, sock_path, work_dir, ZygoteProfile::Base)
        }

        fn spawn_private_zygote_with_profile(
            program: &Path,
            sock_path: &Path,
            work_dir: &Path,
            profile: ZygoteProfile,
        ) -> std::process::Child {
            let environment = neomacs_test_env::CanonicalEnvironment::new(
                neomacs_test_env::CanonicalProfile::Oracle,
                work_dir,
                work_dir,
                work_dir,
            )
            .expect("canonical env");
            let mut cmd = environment.command(program);
            cmd.arg("--batch-zygote-socket").arg(sock_path);
            // The returned `Child` holds the zygote's stdin pipe: dropping or
            // killing it ends the zygote.
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd.env_remove("NEOMACS_LOG_FILE");
            if let Some(preload_eval) = profile.preload_eval() {
                cmd.env("NEOMACS_ZYGOTE_PRELOAD_EVAL", preload_eval);
            } else {
                cmd.env_remove("NEOMACS_ZYGOTE_PRELOAD_EVAL");
            }
            let child = cmd.spawn().expect("spawn private zygote");
            let deadline = Instant::now() + STARTUP_WAIT_TIMEOUT;
            while Instant::now() < deadline {
                if sock_path.exists() {
                    return child;
                }
                thread::sleep(Duration::from_millis(5));
            }
            panic!("private zygote did not publish {}", sock_path.display());
        }

        #[test]
        fn owned_retirement_retry_is_bounded_deadlined_and_does_not_poison_profiles() {
            use std::os::unix::fs::PermissionsExt;
            use std::os::unix::net::UnixListener;

            #[derive(Clone, Copy, Debug, PartialEq, Eq)]
            enum Case {
                ReadyAfterRetirement,
                RetiresAgain,
                RetryDoesNotReply,
                InitialDoesNotReply,
                InitialStartupTimeout4,
                InitialRetirementTimeout2,
                RetryStartupTimeout4,
                StartupFailure17,
            }

            fn accept_until(listener: &UnixListener, deadline: Instant) -> UnixStream {
                loop {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            stream
                                .set_nonblocking(false)
                                .expect("blocking accepted stream");
                            stream
                                .set_read_timeout(Some(Duration::from_secs(3)))
                                .expect("read timeout");
                            return stream;
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "fake owner accept deadline");
                            thread::sleep(Duration::from_millis(1));
                        }
                        Err(error) => panic!("fake owner accept: {error}"),
                    }
                }
            }

            fn frame_until(
                listener: &UnixListener,
                deadline: Instant,
                expected: &[u8; 4],
            ) -> UnixStream {
                let mut stream = accept_until(listener, deadline);
                let mut header = [0; 8];
                stream
                    .read_exact(&mut header)
                    .expect("owner request header");
                assert_eq!(&header[..4], expected);
                let len = u32::from_le_bytes(header[4..8].try_into().expect("frame size")) as usize;
                assert!(len < 1024 * 1024, "bounded test frame");
                let mut payload = vec![0; len];
                stream
                    .read_exact(&mut payload)
                    .expect("owner request payload");
                stream
            }

            for case in [
                Case::ReadyAfterRetirement,
                Case::RetiresAgain,
                Case::RetryDoesNotReply,
                Case::InitialDoesNotReply,
                Case::InitialStartupTimeout4,
                Case::InitialRetirementTimeout2,
                Case::RetryStartupTimeout4,
                Case::StartupFailure17,
            ] {
                let dir = bounded_temp_dir("nvz-owned-race-").expect("owned protocol fixture");
                fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))
                    .expect("private owner fixture directory");
                let owner_path = dir.path().join("owner.sock");
                let endpoint = dir.path().join("base.sock");
                let failed_marker = dir.path().join("profile.failed");
                let listener = UnixListener::bind(&owner_path).expect("fake owner socket");
                listener
                    .set_nonblocking(true)
                    .expect("nonblocking fake owner");
                let server_endpoint = endpoint.clone();
                let server = thread::spawn(move || {
                    let deadline = Instant::now() + Duration::from_secs(6);
                    let mut initial = frame_until(&listener, deadline, b"NVZO");
                    if case == Case::InitialDoesNotReply {
                        // Model a live never-publishing child: the owner keeps
                        // the initial NVZO open until the client budget expires.
                        // No service socket exists and no readiness ACK is sent.
                        let mut byte = [0];
                        assert_eq!(
                            initial
                                .read(&mut byte)
                                .expect("initial deadline closes client"),
                            0
                        );
                        return 1;
                    }
                    if case == Case::InitialStartupTimeout4 {
                        initial
                            .write_all(b"\x04startup readiness budget exhausted")
                            .expect("explicit startup timeout");
                        return 1;
                    }
                    if case == Case::InitialRetirementTimeout2 {
                        initial
                            .write_all(b"\x02published old generation still retiring")
                            .expect("explicit retirement timeout");
                        return 1;
                    }
                    if case == Case::StartupFailure17 {
                        initial
                            .write_all(b"\x03owned zygote exited with status 17")
                            .expect("startup failure");
                        return 1;
                    }
                    // Publication happened, then withdrawal raced delivery of
                    // the ACK. The kernel listener is real, but its path is gone.
                    let old_listener = UnixListener::bind(&server_endpoint).expect("old service");
                    fs::remove_file(&server_endpoint).expect("withdraw old socket");
                    initial.write_all(b"\0").expect("initial ready ACK");
                    drop(initial);
                    let mut query = frame_until(&listener, deadline, b"NVZQ");
                    query
                        .write_all(b"\x02published zygote retired normally")
                        .expect("retired response");
                    drop(query);
                    let mut retry = frame_until(&listener, deadline, b"NVZO");
                    if case == Case::RetryStartupTimeout4 {
                        retry
                            .write_all(b"\x04replacement readiness budget exhausted")
                            .expect("timeout after known retirement");
                        return 3;
                    }
                    if case == Case::RetryDoesNotReply {
                        // The consumer must close on its remaining original
                        // budget, not wait another full STARTUP_WAIT_TIMEOUT.
                        let mut byte = [0];
                        assert_eq!(
                            retry.read(&mut byte).expect("retry deadline closes client"),
                            0
                        );
                        return 3;
                    }
                    let replacement =
                        UnixListener::bind(&server_endpoint).expect("replacement socket");
                    replacement
                        .set_nonblocking(true)
                        .expect("replacement listener");
                    if case == Case::RetiresAgain {
                        fs::remove_file(&server_endpoint).expect("second retirement");
                    }
                    retry.write_all(b"\0").expect("replacement ready ACK");
                    drop(retry);
                    if case == Case::RetiresAgain {
                        let mut again = frame_until(&listener, deadline, b"NVZQ");
                        again
                            .write_all(b"\x02published zygote retired again")
                            .expect("second retirement response");
                        return 4; // no second restart request is accepted
                    }
                    drop(accept_until(&replacement, deadline));
                    drop(old_listener);
                    3
                });

                let environment = neomacs_test_env::CanonicalEnvironment::new(
                    neomacs_test_env::CanonicalProfile::Oracle,
                    dir.path(),
                    dir.path(),
                    dir.path(),
                )
                .expect("pinned test command environment");
                let command =
                    environment.command(std::env::current_exe().expect("test executable"));
                let mut profile_latched = false;
                let mut failures = Vec::new();
                let started = Instant::now();
                let outcome = connect_owned_zygote_until(
                    &command,
                    &endpoint,
                    &owner_path,
                    started + Duration::from_secs(1),
                    |failure| {
                        profile_latched = true;
                        failures.push(failure);
                        // Production Timeout only latches this process; only
                        // Startup persists a managed run/profile .failed file.
                        if failure == OwnedFailureKind::Startup {
                            fs::write(&failed_marker, b"failed")
                                .expect("local failure-action witness");
                        }
                    },
                );
                let elapsed = started.elapsed();
                let requests = server.join().expect("fake owner thread retired");
                match case {
                    Case::ReadyAfterRetirement => {
                        assert!(outcome.is_ok());
                        assert_eq!(requests, 3);
                    }
                    Case::RetiresAgain => {
                        assert!(
                            outcome
                                .err()
                                .expect("bounded retry error")
                                .contains("retired again")
                        );
                        assert_eq!(requests, 4);
                    }
                    Case::RetryDoesNotReply => {
                        assert!(outcome.is_err());
                        assert!(
                            elapsed < Duration::from_millis(2500),
                            "retry reset the deadline: {elapsed:?}"
                        );
                        assert_eq!(requests, 3);
                    }
                    Case::InitialRetirementTimeout2 => {
                        assert!(outcome.is_err());
                        assert_eq!(requests, 1);
                    }
                    Case::RetryStartupTimeout4 => {
                        assert!(outcome.is_err());
                        assert_eq!(requests, 3);
                    }
                    Case::InitialDoesNotReply | Case::InitialStartupTimeout4 => {
                        assert!(outcome.is_err());
                        assert!(
                            elapsed < Duration::from_millis(2500),
                            "initial readiness wait ignored its budget: {elapsed:?}"
                        );
                        assert_eq!(failures, vec![OwnedFailureKind::Timeout]);
                        assert!(profile_latched, "initial timeout lost its process latch");
                        assert!(!failed_marker.exists(), "initial timeout persisted .failed");
                        assert_eq!(requests, 1);
                        continue;
                    }
                    Case::StartupFailure17 => {
                        assert!(outcome.err().expect("startup error").contains("status 17"));
                        assert_eq!(failures, vec![OwnedFailureKind::Startup]);
                        assert!(profile_latched);
                        assert!(failed_marker.exists());
                        assert_eq!(requests, 1);
                        continue;
                    }
                }
                assert!(
                    !profile_latched,
                    "retirement invoked the profile-failure action"
                );
                assert!(failures.is_empty());
                assert!(!failed_marker.exists(), "retirement wrote .failed");
                // Fixture sockets, marker and command environment remain scoped
                // to this owned TempDir. No process environment/global mask is changed.
            }
        }

        #[test]
        fn shared_zygote_requires_a_run_owner_even_when_explicitly_enabled() {
            for setting in [None, Some("1"), Some("on"), Some("0")] {
                assert!(!shared_pool_enabled(None, setting));
                assert!(!shared_pool_enabled(Some(""), setting));
            }
            assert!(shared_pool_enabled(Some("/tmp/owned/owner.sock"), None));
            assert!(shared_pool_enabled(
                Some("/tmp/owned/owner.sock"),
                Some("1")
            ));
            assert!(!shared_pool_enabled(
                Some("/tmp/owned/owner.sock"),
                Some("0")
            ));
        }

        #[test]
        fn decode_exit_status_handles_exit_signal_and_errors() {
            let mut exited = [0u8; 9];
            exited[0..4].copy_from_slice(WIRE_MAGIC);
            exited[4] = RESP_EXITED;
            exited[5..9].copy_from_slice(&42i32.to_le_bytes());
            assert_eq!(decode_exit_status(&exited).unwrap().code(), Some(42));

            let mut signaled = [0u8; 9];
            signaled[0..4].copy_from_slice(WIRE_MAGIC);
            signaled[4] = RESP_SIGNALED;
            signaled[5..9].copy_from_slice(&libc::SIGKILL.to_le_bytes());
            assert_eq!(
                std::os::unix::process::ExitStatusExt::signal(
                    &decode_exit_status(&signaled).unwrap()
                ),
                Some(libc::SIGKILL)
            );

            let mut bad_magic = [0u8; 9];
            bad_magic[0..4].copy_from_slice(b"XXXX");
            assert!(decode_exit_status(&bad_magic).is_err());
        }

        fn wait_for_exit(
            server: &mut std::process::Child,
            within: Duration,
        ) -> Option<std::process::ExitStatus> {
            let deadline = Instant::now() + within;
            while Instant::now() < deadline {
                if let Some(status) = server.try_wait().expect("poll server") {
                    return Some(status);
                }
                thread::sleep(Duration::from_millis(10));
            }
            None
        }

        /// The zygote lives as long as its owner: closing the owner's end of
        /// its stdin pipe stops it and withdraws its socket, with no timer.
        #[test]
        fn closing_the_owner_lifeline_stops_the_zygote() {
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = bounded_temp_dir("nvz-life-").expect("tempdir");
            let sock = dir.path().join("z.sock");
            let mut server = spawn_private_zygote(&program, &sock, dir.path());
            // Still serving while the owner holds the pipe.
            let out = run_direct_on_socket(
                &sock,
                &program,
                dir.path(),
                dir.path(),
                "alive",
                &[],
                "(kill-emacs 7)",
            );
            assert_eq!(out.status.code(), Some(7));
            assert!(server.try_wait().expect("poll server").is_none());

            drop(server.stdin.take());
            let status = wait_for_exit(&mut server, Duration::from_secs(5));
            if status.is_none() {
                let _ = server.kill();
                let _ = server.wait();
            }
            assert_eq!(
                status.and_then(|status| status.code()),
                Some(0),
                "the zygote did not stop when its owner's pipe closed"
            );
            assert!(!sock.exists(), "the stopped zygote left its socket");
        }

        /// Without an owner's pipe on stdin the zygote has nothing to tie its
        /// lifetime to, so it refuses to start.
        #[test]
        fn a_zygote_without_an_owner_lifeline_refuses_to_start() {
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = bounded_temp_dir("nvz-nolife-").expect("tempdir");
            let sock = dir.path().join("z.sock");
            let mut cmd = neomacs_test_env::CanonicalEnvironment::new(
                neomacs_test_env::CanonicalProfile::Oracle,
                dir.path(),
                dir.path(),
                dir.path(),
            )
            .expect("canonical env")
            .command(&program);
            cmd.arg("--batch-zygote-socket").arg(&sock);
            cmd.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            cmd.env_remove("NEOMACS_LOG_FILE");
            let out = cmd.output().expect("run zygote");
            assert_eq!(out.status.code(), Some(1));
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("stdin must be a pipe"),
                "unexpected stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(!sock.exists());
        }

        #[test]
        fn signal_shutdown_cancels_and_reaps_an_inflight_request() {
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = bounded_temp_dir("nvz-stop-").expect("tempdir");
            let sock = dir.path().join("z.sock");
            let marker = dir.path().join("worker.pid");
            let mut server = spawn_private_zygote(&program, &sock, dir.path());
            let observed_worker = (|| -> Result<(libc::pid_t, UnixStream), String> {
                let form = format!(
                    r#"(progn
 (write-region (number-to-string (emacs-pid)) nil {:?} nil 'silent)
 (while t (sleep-for 1)))"#,
                    marker.to_str().expect("UTF-8 test path")
                );
                let environment = neomacs_test_env::CanonicalEnvironment::new(
                    neomacs_test_env::CanonicalProfile::Oracle,
                    dir.path(),
                    dir.path(),
                    dir.path(),
                )
                .map_err(|e| e.to_string())?;
                let mut command = environment.command(&program);
                command.args(["--batch", "-Q", "--eval", &form]);
                let frame = encode_request(
                    &command,
                    dir.path(),
                    &dir.path().join("out"),
                    &dir.path().join("err"),
                    None,
                );
                let mut client = connect_verified(&sock)?;
                client.write_all(&frame).map_err(|e| e.to_string())?;
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    if let Ok(pid) = fs::read_to_string(&marker)
                        && let Ok(pid) = pid.parse::<libc::pid_t>()
                    {
                        // Keep the client connected until after SIGTERM so
                        // the disconnected-client path cannot satisfy this test.
                        unsafe { libc::kill(server.id() as libc::pid_t, libc::SIGTERM) };
                        return Ok((pid, client));
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err("worker did not publish its PID".into())
            })();
            // Also stop the server when request setup failed.
            unsafe { libc::kill(server.id() as libc::pid_t, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stopped = false;
            while Instant::now() < deadline {
                if server.try_wait().expect("poll server").is_some() {
                    stopped = true;
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            if !stopped {
                // Preserve the failed assertion while allowing an old server
                // to reap the deliberately infinite worker during cleanup.
                if let Ok((worker, _)) = &observed_worker {
                    unsafe { libc::kill(*worker, libc::SIGKILL) };
                }
                let cleanup_deadline = Instant::now() + Duration::from_secs(1);
                while Instant::now() < cleanup_deadline {
                    if server.try_wait().expect("poll failed server").is_some() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                let _ = server.kill();
                let _ = server.wait();
            }
            assert!(stopped, "signal shutdown did not cancel the live request");
            let (worker, client) = observed_worker.expect("in-flight worker observed");
            drop(client);
            assert_eq!(
                unsafe { libc::kill(worker, 0) },
                -1,
                "worker survived its server's completed wait"
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
            assert!(
                !sock.exists(),
                "server left its socket after signal shutdown"
            );
        }

        #[test]
        fn run_owner_configuration_selects_reuse_or_waited_direct_children() {
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = bounded_temp_dir("nvz-reuse-").expect("tempdir");
            let sandbox = OracleSandbox::new("(princ \"DONE\")", &[], dir.path()).expect("sandbox");
            if !zygote_enabled() {
                let mut command = sandbox.pinned_command(&program);
                command.args(["--batch", "-Q", "--eval", "(princ \"DONE\")"]);
                assert!(try_run_neomacs_via_zygote(&command, &sandbox, None, None).is_none());
                let output = command.output().expect("owned direct child");
                assert!(output.status.success(), "{output:?}");
                assert_eq!(output.stdout, b"DONE");
                return;
            }
            let owner = std::env::var_os(OWNER_ENV)
                .expect("profile reuse requires an explicit zygote run owner");
            assert!(
                !owner.is_empty(),
                "profile reuse requires a nonempty run owner"
            );
            let mut base_socket = None;
            for profile in [ZygoteProfile::Base, ZygoteProfile::OrgMode] {
                let endpoint = socket_endpoint_for(program.as_os_str(), profile).expect("endpoint");
                let first =
                    connect_or_spawn_zygote(program.as_os_str(), &endpoint, &sandbox, profile)
                        .expect("owner starts profile");
                let identity = fs::metadata(&endpoint.path).expect("first socket");
                drop(first);
                let second =
                    connect_or_spawn_zygote(program.as_os_str(), &endpoint, &sandbox, profile)
                        .expect("reuse owned profile");
                let reused = fs::metadata(&endpoint.path).expect("reused socket");
                assert_eq!(
                    (identity.dev(), identity.ino()),
                    (reused.dev(), reused.ino())
                );
                drop(second);
                if profile == ZygoteProfile::Base {
                    base_socket = Some(endpoint.path);
                }
            }
            let sock = base_socket.expect("base socket");
            // A filesystem rendezvous proves simultaneous execution: if the
            // owner or server serializes evaluations, the first request times out.
            let handles: Vec<_> = (0..4)
                .map(|index| {
                    let sock = sock.clone();
                    let program = program.clone();
                    let work = dir.path().to_path_buf();
                    thread::spawn(move || {
                        let marker = work.join(format!("ready-{index}"));
                        let form = format!(
                            r#"(progn
 (write-region "" nil {:?} nil 'silent)
 (let ((deadline (+ (float-time) 20)))
   (while (< (length (directory-files {:?} nil "^ready-")) 4)
     (when (> (float-time) deadline) (error "pool serialized requests"))
     (sleep-for 0.01)))
 (princ "DONE"))"#,
                            marker.to_str().expect("UTF-8 test path"),
                            work.to_str().expect("UTF-8 test path"),
                        );
                        run_direct_on_socket(
                            &sock,
                            &program,
                            &work,
                            &work,
                            &format!("overlap-{index}"),
                            &[],
                            &form,
                        )
                    })
                })
                .collect();
            for handle in handles {
                let output = handle.join().expect("concurrent request thread");
                assert!(output.status.success(), "{output:?}");
                assert_eq!(output.stdout, b"DONE");
            }
        }

        #[test]
        fn zygote_isolates_lisp_state_env_cwd_stdio_and_exit_code() {
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = neomacs_test_env::bounded_temp_dir("nvz-iso-").expect("tempdir");
            let sock = dir.path().join("z.sock");
            let cwd_a = dir.path().join("cwd-a");
            let cwd_b = dir.path().join("cwd-b");
            fs::create_dir_all(&cwd_a).unwrap();
            fs::create_dir_all(&cwd_b).unwrap();

            let mut server = spawn_private_zygote(&program, &sock, dir.path());

            // Request 1 mutates obarray, creates a buffer, writes stdout+stderr.
            let out1 = run_direct_on_socket(
                &sock,
                &program,
                &cwd_a,
                dir.path(),
                "req1",
                &[("NEOVM_ZYGOTE_TEST_TAG", "alpha")],
                r#"(progn
                     (defvar neovm--zygote-leak 'dirty)
                     (fset 'neovm--zygote-fn (lambda () 'dirty))
                     (get-buffer-create "*zygote-leak*")
                     (princ (format "%d:%s" (emacs-pid) (getenv "NEOVM_ZYGOTE_TEST_TAG")))
                     (princ "STDERR-ALPHA" 'external-debugging-output))"#,
            );
            assert!(out1.status.success(), "req1 failed: {out1:?}");
            let s1 = String::from_utf8_lossy(&out1.stdout);
            assert!(s1.ends_with(":alpha"), "unexpected stdout1: {s1:?}");
            assert!(
                String::from_utf8_lossy(&out1.stderr).contains("STDERR-ALPHA"),
                "missing stderr1: {:?}",
                String::from_utf8_lossy(&out1.stderr)
            );
            let pid1: i64 = s1.split(':').next().unwrap().parse().unwrap();

            // Request 2 on the SAME zygote must see zero leaked state and its own env/cwd/pid.
            let out2 = run_direct_on_socket(
                &sock,
                &program,
                &cwd_b,
                dir.path(),
                "req2",
                &[("NEOVM_ZYGOTE_TEST_TAG", "beta")],
                r#"(princ (format "%S"
                     (list (boundp 'neovm--zygote-leak)
                           (fboundp 'neovm--zygote-fn)
                           (not (null (get-buffer "*zygote-leak*")))
                           (emacs-pid)
                           (getenv "NEOVM_ZYGOTE_TEST_TAG")
                           (file-name-nondirectory (directory-file-name default-directory)))))"#,
            );
            assert!(out2.status.success(), "req2 failed: {out2:?}");
            let s2 = String::from_utf8_lossy(&out2.stdout);
            assert!(
                s2.starts_with("(nil nil nil ") && s2.ends_with(" \"beta\" \"cwd-b\")"),
                "state leaked or env/cwd mismatch: {s2:?}"
            );
            assert!(
                !String::from_utf8_lossy(&out2.stderr).contains("STDERR-ALPHA"),
                "stderr leaked into req2"
            );
            let pid2: i64 = s2.split_whitespace().nth(3).unwrap().parse().unwrap();
            assert_ne!(pid1, pid2, "forked children must have distinct PIDs");

            // Non-zero exit code via `kill-emacs` must propagate verbatim.
            let out3 = run_direct_on_socket(
                &sock,
                &program,
                &cwd_a,
                dir.path(),
                "req3",
                &[],
                "(kill-emacs 42)",
            );
            assert_eq!(out3.status.code(), Some(42));

            let _ = server.kill();
            let _ = server.wait();
        }

        #[test]
        fn zygote_concurrent_sleep_for_children_do_not_share_poller() {
            // Regression test: before deferring `ProcessManager::new()` until
            // post-image activation, forked children inherited one shared
            // `epoll`/`timerfd`/`kqueue` and deadlocked when sleeping together.
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = neomacs_test_env::bounded_temp_dir("nvz-slp-").expect("tempdir");
            let sock = dir.path().join("z.sock");

            let mut server = spawn_private_zygote(&program, &sock, dir.path());

            let t0 = Instant::now();
            let handles: Vec<_> = (0..4)
                .map(|i| {
                    let sock = sock.clone();
                    let program = program.clone();
                    let work = dir.path().to_path_buf();
                    thread::spawn(move || {
                        run_direct_on_socket(
                            &sock,
                            &program,
                            &work,
                            &work,
                            &format!("sleep-{i}"),
                            &[],
                            "(progn (sleep-for 0.15) (princ \"DONE\"))",
                        )
                    })
                })
                .collect();

            for (i, handle) in handles.into_iter().enumerate() {
                let out = handle.join().expect("worker thread panicked");
                assert!(out.status.success(), "sleep worker {i} failed: {out:?}");
                assert_eq!(String::from_utf8_lossy(&out.stdout), "DONE");
            }
            assert!(
                t0.elapsed() < Duration::from_secs(5),
                "concurrent sleep-for children took too long: {:?}",
                t0.elapsed()
            );

            let _ = server.kill();
            let _ = server.wait();
        }

        #[test]
        fn zygote_stalled_partial_client_does_not_block_other_requests() {
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = neomacs_test_env::bounded_temp_dir("nvz-stl-").expect("tempdir");
            let sock = dir.path().join("z.sock");

            let mut server = spawn_private_zygote(&program, &sock, dir.path());

            // Open a stalled client that sends only 4 bytes of an 8-byte header
            // and never finishes.
            let mut stalled = UnixStream::connect(&sock).expect("connect stalled");
            stalled.write_all(WIRE_MAGIC).expect("write partial header");

            // Another client must still complete quickly without waiting on the
            // stalled client's 5-second read deadline.
            let t0 = Instant::now();
            let out = run_direct_on_socket(
                &sock,
                &program,
                dir.path(),
                dir.path(),
                "fast",
                &[],
                "(princ \"FAST-OK\")",
            );
            assert!(out.status.success(), "fast req failed: {out:?}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), "FAST-OK");
            assert!(
                t0.elapsed() < Duration::from_secs(3),
                "fast request was blocked by stalled client: {:?}",
                t0.elapsed()
            );

            drop(stalled);
            let _ = server.kill();
            let _ = server.wait();
        }

        #[test]
        fn private_socket_dir_is_owner_only_0700() {
            let owned = bounded_temp_dir("nvz-owner-").expect("owned directory");
            // The run owner creates its directory with mode 0700. This
            // TempDir fixture otherwise uses the ambient creation mode.
            fs::set_permissions(owned.path(), fs::Permissions::from_mode(0o755)).unwrap();
            assert!(private_owner_dir(&owned.path().join("owner.sock")).is_err());
            fs::set_permissions(owned.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let dir =
                private_owner_dir(&owned.path().join("owner.sock")).expect("private directory");
            let meta = fs::symlink_metadata(&dir).expect("stat dir");
            assert!(meta.is_dir());
            assert!(!meta.file_type().is_symlink());
            assert_eq!(meta.mode() & 0o077, 0);
        }

        #[test]
        fn verify_owned_socket_rejects_regular_file_and_preserves_it() {
            let dir = neomacs_test_env::bounded_temp_dir("nvz-reg-").expect("tempdir");
            let regular = dir.path().join("not-a-socket.txt");
            fs::write(&regular, b"preserve-me").unwrap();
            assert!(verify_owned_socket(&regular).is_err());

            // Attempting to connect/spawn at a regular file must fail without
            // deleting or clobbering the file (for both managed and explicit endpoints).
            let sandbox = OracleSandbox::new("(princ \"ok\")", &[], dir.path()).expect("sandbox");
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            for managed_dir in [false, true] {
                let ep = ZygoteEndpoint {
                    path: regular.clone(),
                    managed_dir,
                };
                let err = connect_or_spawn_zygote(
                    program.as_os_str(),
                    &ep,
                    &sandbox,
                    ZygoteProfile::Base,
                );
                assert!(err.is_err(), "expected non-socket target to be rejected");
                assert_eq!(fs::read(&regular).unwrap(), b"preserve-me");
            }
        }

        #[test]
        fn lock_path_for_never_collides_with_socket_path() {
            assert_eq!(
                lock_path_for(Path::new("/tmp/nvz/abc.sock")),
                PathBuf::from("/tmp/nvz/abc.sock.lock")
            );
            assert_eq!(
                lock_path_for(Path::new("/tmp/nvz/oracle.lock")),
                PathBuf::from("/tmp/nvz/oracle.lock.lock")
            );
            assert_eq!(
                lock_path_for(Path::new("/tmp/nvz/noext")),
                PathBuf::from("/tmp/nvz/noext.lock")
            );
        }

        #[test]
        fn verify_peer_same_uid_accepts_same_user_socketpair() {
            let (a, _b) = UnixStream::pair().expect("socketpair");
            verify_peer_same_uid(&a).expect("same-user peer should be accepted");
        }

        #[test]
        fn collect_captured_output_allows_empty_and_propagates_read_errors() {
            let dir = bounded_temp_dir("nvz-cap-").expect("tempdir");
            let stdout_path = dir.path().join("stdout");
            let stderr_path = dir.path().join("stderr");
            let status = ExitStatus::from_raw(0);

            // Missing capture files must return Err rather than silently
            // synthesizing empty output.
            assert!(collect_captured_output(status, &stdout_path, &stderr_path).is_err());

            fs::write(&stdout_path, b"").unwrap();
            assert!(collect_captured_output(status, &stdout_path, &stderr_path).is_err());

            // Genuine empty capture files succeed.
            fs::write(&stderr_path, b"").unwrap();
            let out = collect_captured_output(status, &stdout_path, &stderr_path)
                .expect("empty capture files should succeed");
            assert!(out.stdout.is_empty());
            assert!(out.stderr.is_empty());
        }

        #[test]
        fn zygote_capture_files_do_not_appear_in_case_working_directory() {
            // Regression test: when a sandbox runs with `cwd == case_root`,
            // listing `default-directory` under the zygote must not reveal any
            // capture files (matching direct pipe execution).
            let dir = bounded_temp_dir("nvz-cwd-").expect("tempdir");
            let form =
                r#"(princ (format "%S" (sort (directory-files default-directory) #'string<)))"#;
            let sandbox = OracleSandbox::new(form, &[], dir.path()).expect("sandbox");
            let program = PathBuf::from(crate::common::neomacs_binary_path());

            let mut cmd = sandbox.pinned_command(&program);
            cmd.current_dir(sandbox.case_root_path());
            cmd.args(["--batch", "-Q", "--eval", form]);

            // Compare direct pipe execution against zygote execution in the
            // exact same case working directory.
            let direct = cmd.output().expect("direct output");
            assert!(direct.status.success(), "direct run failed: {direct:?}");

            if zygote_enabled() {
                let zygote_out =
                    try_run_neomacs_via_zygote(&cmd, &sandbox, None, Some(Duration::from_secs(15)))
                        .expect("expected zygote execution when zygote is enabled")
                        .expect("zygote run");
                assert!(
                    zygote_out.status.success(),
                    "zygote run failed: {zygote_out:?}"
                );
                assert_eq!(
                    String::from_utf8_lossy(&zygote_out.stdout),
                    String::from_utf8_lossy(&direct.stdout),
                    "zygote leaked capture files into case working directory"
                );
            }
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn zygote_propagates_caller_sigttou_disposition_without_test_order_leak() {
            // Regression test: verify that ONE shared zygote daemon faithfully
            // propagates the caller's SIGTTOU disposition (SIG_DFL vs SIG_IGN)
            // per request regardless of the daemon's own inherited disposition.
            struct SigRestore(libc::c_int, libc::sigaction);
            impl Drop for SigRestore {
                fn drop(&mut self) {
                    // SAFETY: restoring previously queried `sigaction`.
                    unsafe {
                        libc::sigaction(self.0, &self.1, std::ptr::null_mut());
                    }
                }
            }
            let set_sig = |sig: libc::c_int, disp: usize| -> SigRestore {
                // SAFETY: querying and setting a standard catchable signal.
                let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
                let mut act: libc::sigaction = unsafe { std::mem::zeroed() };
                act.sa_sigaction = disp;
                assert_eq!(unsafe { libc::sigemptyset(&mut act.sa_mask) }, 0);
                assert_eq!(unsafe { libc::sigaction(sig, &act, &mut old) }, 0);
                SigRestore(sig, old)
            };

            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = bounded_temp_dir("nvz-sig-").expect("tempdir");
            let sock = dir.path().join("z.sock");
            let mut server = spawn_private_zygote(&program, &sock, dir.path());

            let form = r#"(with-temp-buffer
                (insert-file-contents "/proc/self/status")
                (re-search-forward "^SigIgn:[ \t]+\\([0-9a-fA-F]+\\)")
                (princ (match-string 1)))"#;
            let ttou_bit = 1u64 << ((libc::SIGTTOU - 1) as u32);

            let read_sigign = |tag: &str| -> u64 {
                let out =
                    run_direct_on_socket(&sock, &program, dir.path(), dir.path(), tag, &[], form);
                assert!(out.status.success(), "{tag} failed: {out:?}");
                let hex = String::from_utf8_lossy(&out.stdout);
                u64::from_str_radix(hex.trim(), 16)
                    .unwrap_or_else(|e| panic!("invalid SigIgn {hex:?}: {e}"))
            };

            let _orig = set_sig(libc::SIGTTOU, libc::SIG_DFL);
            assert_eq!(
                read_sigign("dfl1") & ttou_bit,
                0,
                "expected SIGTTOU=SIG_DFL in child"
            );

            let _ign = set_sig(libc::SIGTTOU, libc::SIG_IGN);
            assert_ne!(
                read_sigign("ign") & ttou_bit,
                0,
                "expected SIGTTOU=SIG_IGN in child"
            );

            drop(_ign);
            assert_eq!(
                read_sigign("dfl2") & ttou_bit,
                0,
                "expected SIGTTOU restored to SIG_DFL in child"
            );

            let _ = server.kill();
            let _ = server.wait();
        }

        #[test]
        fn zygote_refreshes_startup_buffers_cwd_and_emacsloadpath_per_child() {
            // Regression test for the deeper pre-fork seam: the zygote parent
            // pre-activates the image (`no_site_lisp=true`, no `EMACSLOADPATH`)
            // and runs `bootstrap_buffers` once before `fork()`. Each forked
            // child must still receive its own `default-directory` on all
            // startup buffers (`*scratch*`, `*Messages*`, ` *Minibuf-0*`), its
            // own `EMACSLOADPATH` prefix in `load-path`, and its own process
            // environment.  The environment probe is a non-pinned variable:
            // `USER` is a canonical pin, and `PinnedCommand` refuses a raw
            // `env("USER", ..)` before the child ever runs.
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = bounded_temp_dir("nvz-preact-").expect("tempdir");
            let sock = dir.path().join("z.sock");
            let parent_work = dir.path().join("parent-dir");
            let cwd_a = dir.path().join("child-cwd-a");
            let cwd_b = dir.path().join("child-cwd-b");
            let extra_lisp = dir.path().join("extra-lisp");
            for d in [&parent_work, &cwd_a, &cwd_b, &extra_lisp] {
                fs::create_dir_all(d).unwrap();
            }

            let mut server = spawn_private_zygote(&program, &sock, &parent_work);

            let inspect_form = r#"(princ (format "%S"
                (list
                  (mapcar (lambda (name)
                            (with-current-buffer name
                              (file-name-nondirectory
                                (directory-file-name default-directory))))
                          '("*scratch*" "*Messages*" " *Minibuf-0*"))
                  (car load-path)
                  (getenv "NEOVM_ZYGOTE_PROBE_TAG"))))"#;

            let out_a = run_direct_on_socket(
                &sock,
                &program,
                &cwd_a,
                dir.path(),
                "child-a",
                &[
                    ("EMACSLOADPATH", &format!("{}:", extra_lisp.display())),
                    ("NEOVM_ZYGOTE_PROBE_TAG", "alice"),
                ],
                inspect_form,
            );
            assert!(out_a.status.success(), "child-a failed: {out_a:?}");
            let s_a = String::from_utf8_lossy(&out_a.stdout);
            assert!(
                s_a.starts_with(r#"(("child-cwd-a" "child-cwd-a" "child-cwd-a") "#),
                "startup buffers did not update default-directory for child-a: {s_a}"
            );
            assert!(
                s_a.contains(extra_lisp.to_str().unwrap()),
                "EMACSLOADPATH was not applied to child-a load-path: {s_a}"
            );
            assert!(
                s_a.ends_with(r#" "alice")"#),
                "per-child env mismatch in child-a: {s_a}"
            );

            // Child B on the SAME zygote has no EMACSLOADPATH and a different cwd/tag.
            let out_b = run_direct_on_socket(
                &sock,
                &program,
                &cwd_b,
                dir.path(),
                "child-b",
                &[("NEOVM_ZYGOTE_PROBE_TAG", "bob")],
                inspect_form,
            );
            assert!(out_b.status.success(), "child-b failed: {out_b:?}");
            let s_b = String::from_utf8_lossy(&out_b.stdout);
            assert!(
                s_b.starts_with(r#"(("child-cwd-b" "child-cwd-b" "child-cwd-b") "#),
                "startup buffers did not update default-directory for child-b: {s_b}"
            );
            assert!(
                !s_b.contains(extra_lisp.to_str().unwrap()),
                "child-a EMACSLOADPATH leaked into child-b: {s_b}"
            );
            assert!(
                s_b.ends_with(r#" "bob")"#),
                "per-child env mismatch in child-b: {s_b}"
            );

            let _ = server.kill();
            let _ = server.wait();
        }

        #[test]
        fn zygote_child_uses_its_own_runtime_root_for_load_path_and_directories() {
            // The zygote parent sets the runtime-root-dependent variables
            // (`load-path`, `data-directory`, `doc-directory`,
            // `source-directory`, `installation-directory`) before `fork()`.
            // A request that names a different valid `NEOMACS_RUNTIME_ROOT` must
            // get that root's values, as a cold start of the same request does,
            // not the parent's.
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = bounded_temp_dir("nvz-root-").expect("tempdir");
            let sock = dir.path().join("z.sock");
            let parent_work = dir.path().join("parent-dir");
            let cwd = dir.path().join("child-cwd");
            for d in [&parent_work, &cwd] {
                fs::create_dir_all(d).unwrap();
            }
            // A second valid runtime root: `lisp/` and `etc/` of the real one.
            let real_root = crate::common::oracle_sandbox::project_root();
            let other_root = dir.path().join("other-root");
            fs::create_dir_all(&other_root).unwrap();
            for sub in ["lisp", "etc"] {
                std::os::unix::fs::symlink(real_root.join(sub), other_root.join(sub)).unwrap();
            }
            let other = other_root.to_str().unwrap();
            let form = r#"(princ (format "%S"
                (list data-directory doc-directory source-directory installation-directory
                      (let ((hit nil))
                        (dolist (d load-path) (when (string-prefix-p (getenv "NEOVM_ZYGOTE_PROBE_ROOT") d) (setq hit t)))
                        hit))))"#;
            let env = [
                ("NEOMACS_RUNTIME_ROOT", other),
                ("NEOVM_ZYGOTE_PROBE_ROOT", other),
            ];

            let mut server = spawn_private_zygote(&program, &sock, &parent_work);
            let forked =
                run_direct_on_socket(&sock, &program, &cwd, dir.path(), "root", &env, form);
            let _ = server.kill();
            let _ = server.wait();
            assert!(forked.status.success(), "zygote child failed: {forked:?}");
            let out = String::from_utf8_lossy(&forked.stdout);
            let expected =
                format!("(\"{other}/etc/\" \"{other}/etc/\" \"{other}/\" \"{other}/\" t)");
            assert_eq!(out, expected, "child kept the zygote parent's runtime root");
        }

        #[test]
        fn zygote_child_buffer_list_order_matches_cold_start() {
            // The zygote parent runs `bootstrap_buffers` before `fork()`, so
            // each child refreshes `default-directory` on startup buffers that
            // already exist.  GNU's `init_buffer` does that without
            // `record_buffer` (`src/buffer.c:4939,4984`), so the refresh must
            // not reorder `buffer-list`: a forked child and a cold `--batch -Q`
            // start of the same binary must agree.  GNU 31.1 prints
            // ("*scratch*" " *Minibuf-0*" "*Messages*") for this form.
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = bounded_temp_dir("nvz-order-").expect("tempdir");
            let sock = dir.path().join("z.sock");
            let parent_work = dir.path().join("parent-dir");
            let cwd = dir.path().join("child-cwd");
            for d in [&parent_work, &cwd] {
                fs::create_dir_all(d).unwrap();
            }
            let form = r#"(princ (format "%S" (mapcar (function buffer-name) (buffer-list))))"#;

            let mut cold = neomacs_test_env::CanonicalEnvironment::new(
                neomacs_test_env::CanonicalProfile::Oracle,
                dir.path(),
                dir.path(),
                dir.path(),
            )
            .expect("canonical env")
            .command(&program);
            cold.current_dir(&cwd);
            cold.args(["--batch", "-Q", "--eval", form]);
            let cold = cold.output().expect("cold neomacs run");
            assert!(cold.status.success(), "cold run failed: {cold:?}");

            let mut server = spawn_private_zygote(&program, &sock, &parent_work);
            let forked =
                run_direct_on_socket(&sock, &program, &cwd, dir.path(), "order", &[], form);
            let _ = server.kill();
            let _ = server.wait();
            assert!(forked.status.success(), "zygote child failed: {forked:?}");

            assert_eq!(
                String::from_utf8_lossy(&forked.stdout),
                String::from_utf8_lossy(&cold.stdout),
                "zygote child buffer-list differs from a cold start"
            );
            assert_eq!(
                String::from_utf8_lossy(&cold.stdout),
                r#"("*scratch*" " *Minibuf-0*" "*Messages*")"#
            );
        }

        #[test]
        fn classify_form_routes_safe_org_mode_forms_and_rejects_sensitive_ones() {
            // Eligible Org-mode forms.
            assert_eq!(
                ZygoteProfile::classify_form(
                    r#"(with-temp-buffer (org-mode) (insert "* H") (org-element-parse-buffer))"#
                ),
                ZygoteProfile::OrgMode
            );
            assert_eq!(
                ZygoteProfile::classify_form(
                    r#"(progn (require 'org) (with-temp-buffer ( org-mode ) (insert "* A")))"#
                ),
                ZygoteProfile::OrgMode
            );
            // Character literals like `?"` or `?;` must not confuse string/comment scanning.
            assert_eq!(
                ZygoteProfile::classify_form(
                    r#"(with-temp-buffer (org-mode) (insert (char-to-string ?") (char-to-string ?;)))"#
                ),
                ZygoteProfile::OrgMode
            );
            // `(let ((org-mode-hook nil)) ...)` is safe after `(require 'org)`
            // because `org.el` already declared `org-mode-hook` special.
            assert_eq!(
                ZygoteProfile::classify_form(
                    r#"(progn (require 'org) (let ((org-mode-hook nil)) (with-temp-buffer (org-mode) (insert "* H"))))"#
                ),
                ZygoteProfile::OrgMode
            );

            // Non-org or non-calling forms stay on Base (including whitespace/comments after quote).
            for form in [
                "(+ 1 2)",
                r#"(org-export-string-as "* H" 'html)"#,
                r#"(progn "(org-mode)")"#,
                "; (org-mode)\n(+ 1 2)",
                "'(org-mode)",
                "' (org-mode)",
                "'\n(org-mode)",
                "'; comment\n(org-mode)",
                "`(org-mode)",
                "` (org-mode)",
                "(org-mode t)",
            ] {
                assert_eq!(
                    ZygoteProfile::classify_form(form),
                    ZygoteProfile::Base,
                    "expected Base for {form}"
                );
            }

            // Unapproved pre-`(org-mode)` forms (conditionals, binders, mutators,
            // definers, or variable/hook reads) must stay on Base.
            for form in [
                "(let ((org-mode-hook nil)) (with-temp-buffer (org-mode)))",
                "(progn (when nil (require 'org)) (let ((org-mode-hook nil)) (with-temp-buffer (org-mode))))",
                "(progn (require 'org) (let ((org-list-allow-alphabetical t)) (with-temp-buffer (org-mode))))",
                "(progn (require 'org) (let* ((org-link-parameters nil)) (with-temp-buffer (org-mode))))",
                "(progn (require 'org) (require 'oc) (let ((orig org-cite--processors)) (with-temp-buffer (org-mode) orig)))",
                "(progn (set-default 'org-list-allow-alphabetical t) (with-temp-buffer (org-mode)))",
                "(progn (if-let ((x 1)) x) (with-temp-buffer (org-mode)))",
                "(progn (when-let ((x 1)) x) (with-temp-buffer (org-mode)))",
                "(progn (setf foo 1) (with-temp-buffer (org-mode)))",
                "(progn (add-to-list 'foo 1) (with-temp-buffer (org-mode)))",
                "(progn (defvar-local foo 1) (with-temp-buffer (org-mode)))",
                "(list org-todo-keywords (with-temp-buffer (org-mode)))",
                "(list org-mode-hook (with-temp-buffer (org-mode)))",
                "(progn org-mode-hook (with-temp-buffer (org-mode)))",
                "(progn (setq foo 1) (with-temp-buffer (org-mode) foo))",
            ] {
                assert_eq!(
                    ZygoteProfile::classify_form(form),
                    ZygoteProfile::Base,
                    "expected unapproved pre-org-mode form to stay on Base: {form}"
                );
            }

            // Forms inspecting load/introspection/symbol-table/persistence/GC state stay on Base.
            for form in [
                "(progn (fboundp 'org-mode) (with-temp-buffer (org-mode)))",
                "(progn (boundp 'org-babel-default-header-args) (with-temp-buffer (org-mode)))",
                "(progn (featurep 'org) (with-temp-buffer (org-mode)))",
                "(with-temp-buffer (org-mode) (memq 'org features))",
                "(with-temp-buffer (org-mode) (symbol-function 'org-mode))",
                "(with-temp-buffer (org-mode) (intern-soft \"org-todo\"))",
                "(with-temp-buffer (org-mode) (apropos-internal \"^org-\"))",
                "(with-temp-buffer (org-mode) org-persist-directory)",
                "(with-temp-buffer (org-mode) org-id-locations)",
                "(with-temp-buffer (org-mode) org-id-locations-file)",
                "(with-temp-buffer (org-mode) org-directory)",
                "(with-temp-buffer (org-mode) (list gcs-done gc-elapsed))",
                "(with-temp-buffer (org-mode) after-init-hook)",
            ] {
                assert_eq!(
                    ZygoteProfile::classify_form(form),
                    ZygoteProfile::Base,
                    "expected sensitive form to stay on Base: {form}"
                );
            }
        }

        #[test]
        fn sandbox_zygote_profile_forces_base_for_custom_env_or_loads() {
            let dir = bounded_temp_dir("nvz-prof-").expect("tempdir");
            let org_form = "(with-temp-buffer (org-mode) (insert \"* H\"))";

            let plain = OracleSandbox::new(org_form, &[], dir.path()).expect("plain");
            assert_eq!(plain.zygote_profile(), ZygoteProfile::OrgMode);

            let with_load =
                OracleSandbox::new(org_form, &["emacs-lisp/subr-x.el"], dir.path()).expect("load");
            assert_eq!(with_load.zygote_profile(), ZygoteProfile::Base);

            let with_probe_root = OracleSandbox::new(org_form, &[], dir.path())
                .expect("probe")
                .with_probe_load_root();
            assert_eq!(with_probe_root.zygote_profile(), ZygoteProfile::Base);

            let with_env = OracleSandbox::new(org_form, &[], dir.path())
                .expect("env")
                .with_extra_env(&[("FOO", "bar")]);
            assert_eq!(with_env.zygote_profile(), ZygoteProfile::Base);
        }

        #[test]
        fn socket_endpoints_are_distinct_per_zygote_profile() {
            // Only meaningful when no explicit NEOVM_ORACLE_ZYGOTE_SOCK overrides it.
            if std::env::var_os("NEOVM_ORACLE_ZYGOTE_SOCK").is_some_and(|v| !v.is_empty()) {
                return;
            }
            let prog = OsStr::new("/usr/local/bin/neomacs");
            let dir = bounded_temp_dir("nvz-keys-").expect("tempdir");
            let base = managed_socket_endpoint_in(prog, ZygoteProfile::Base, dir.path())
                .expect("base endpoint");
            let org = managed_socket_endpoint_in(prog, ZygoteProfile::OrgMode, dir.path())
                .expect("org endpoint");
            assert_ne!(base.path, org.path);
            assert!(
                base.path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("base-"))
            );
            assert!(
                org.path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("org-"))
            );
        }

        #[test]
        fn org_mode_zygote_preloads_org_isolates_children_and_cleans_parent_persist_dir() {
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = bounded_temp_dir("nvz-org-").expect("tempdir");
            let sock = dir.path().join("org.sock");
            let parent_work = dir.path().join("parent");
            let cwd_a = dir.path().join("cwd-a");
            let cwd_b = dir.path().join("cwd-b");
            for d in [&parent_work, &cwd_a, &cwd_b] {
                fs::create_dir_all(d).unwrap();
            }

            let mut server = spawn_private_zygote_with_profile(
                &program,
                &sock,
                &parent_work,
                ZygoteProfile::OrgMode,
            );

            // Child 1 verifies `org` and `org-element` are already loaded before
            // running `(org-mode)`, mutates an Org global, and checks that
            // parent's deleted `org-persist-directory` was cleaned up.
            let out1 = run_direct_on_socket(
                &sock,
                &program,
                &cwd_a,
                dir.path(),
                "org1",
                &[],
                r#"(progn
                     (defvar neovm--org-zygote-leak 'dirty)
                     (setq org-stored-links '(("file:leak" "leak")))
                     (princ (format "%S"
                       (list (featurep 'org)
                             (featurep 'org-element)
                             (mapcar #'buffer-name (buffer-list))
                             (file-directory-p org-persist-directory)))))"#,
            );
            assert!(out1.status.success(), "org1 failed: {out1:?}");
            assert_eq!(
                String::from_utf8_lossy(&out1.stdout),
                r#"(t t ("*scratch*" " *Minibuf-0*" "*Messages*") nil)"#,
                "unexpected org1 output"
            );

            // Child 2 on the same warm Org zygote must see zero leaked mutations.
            let out2 = run_direct_on_socket(
                &sock,
                &program,
                &cwd_b,
                dir.path(),
                "org2",
                &[],
                r#"(princ (format "%S"
                     (list (boundp 'neovm--org-zygote-leak)
                           org-stored-links
                           (with-temp-buffer
                             (org-mode)
                             (insert "* TODO Hello\n")
                             (org-element-property :raw-value
                               (car (org-element-map (org-element-parse-buffer) 'headline #'identity)))))))"#,
            );
            assert!(out2.status.success(), "org2 failed: {out2:?}");
            assert_eq!(
                String::from_utf8_lossy(&out2.stdout),
                r#"(nil nil "Hello")"#,
                "state leaked between warm Org zygote children"
            );

            let _ = server.kill();
            let _ = server.wait();
        }

        #[test]
        fn persisted_failure_marker_short_circuits_managed_profile_spawn() {
            let dir = bounded_temp_dir("nvz-fail-").expect("tempdir");
            let sock = dir.path().join("org-deadbeef.sock");
            let ep = ZygoteEndpoint {
                path: sock.clone(),
                managed_dir: true,
            };
            assert!(!has_persisted_failure_marker(&ep));
            fs::write(failure_marker_path_for(&sock), b"").unwrap();
            assert!(has_persisted_failure_marker(&ep));

            // Explicit (unmanaged) endpoints never consult managed failure markers.
            let unmanaged = ZygoteEndpoint {
                path: sock.clone(),
                managed_dir: false,
            };
            assert!(!has_persisted_failure_marker(&unmanaged));

            // `connect_or_spawn_zygote` must return immediately without spawning
            // when the failure marker exists (even with a non-existent binary).
            let prev_mask = UNAVAILABLE_PROFILE_MASK.load(Ordering::Relaxed);
            let sandbox = OracleSandbox::new("(with-temp-buffer (org-mode))", &[], dir.path())
                .expect("sandbox");
            let err = connect_or_spawn_zygote(
                OsStr::new("/nonexistent/neomacs-binary"),
                &ep,
                &sandbox,
                ZygoteProfile::OrgMode,
            )
            .expect_err("expected persisted failure marker to skip spawn");
            UNAVAILABLE_PROFILE_MASK.store(prev_mask, Ordering::Relaxed);
            assert!(
                err.contains("previously failed to start"),
                "unexpected error: {err}"
            );
        }

        #[test]
        fn explicit_socket_endpoint_allows_only_base_profile() {
            let explicit = ZygoteEndpoint {
                path: PathBuf::from("/tmp/explicit.sock"),
                managed_dir: false,
            };
            assert!(endpoint_allows_profile(&explicit, ZygoteProfile::Base));
            assert!(!endpoint_allows_profile(&explicit, ZygoteProfile::OrgMode));

            let managed = ZygoteEndpoint {
                path: PathBuf::from("/tmp/nvz-1000/org-1234.sock"),
                managed_dir: true,
            };
            assert!(endpoint_allows_profile(&managed, ZygoteProfile::Base));
            assert!(endpoint_allows_profile(&managed, ZygoteProfile::OrgMode));
        }

        #[test]
        fn org_mode_zygote_refreshes_tmpdir_persist_dir_and_org_id_home_after_parent_sandbox_removed()
         {
            // Regression test for cross-child TMPDIR and HOME isolation:
            // spawn a warm OrgMode zygote inside a temporary parent sandbox,
            // DELETE the parent's HOME and TMPDIR completely, then run a child
            // with its own fresh HOME and TMPDIR through the harness refresh
            // logic and verify `temporary-file-directory`, `org-persist-directory`,
            // and `org-id-locations-file` all resolve inside the child's sandbox.
            let program = PathBuf::from(crate::common::neomacs_binary_path());
            let dir = bounded_temp_dir("nvz-orph-").expect("tempdir");
            let sock = dir.path().join("org.sock");
            let parent_home = dir.path().join("parent-home");
            let parent_tmp = dir.path().join("parent-tmp");
            let child_home = dir.path().join("child-home");
            let child_tmp = dir.path().join("child-tmp");
            for d in [&parent_home, &parent_tmp, &child_home, &child_tmp] {
                fs::create_dir_all(d).unwrap();
            }

            let parent_env = neomacs_test_env::CanonicalEnvironment::new(
                neomacs_test_env::CanonicalProfile::Oracle,
                &parent_home,
                &parent_tmp,
                dir.path(),
            )
            .expect("parent env");
            let mut cmd = parent_env.command(&program);
            cmd.arg("--batch-zygote-socket").arg(&sock);
            // `server` holds the zygote's stdin pipe for the test's lifetime.
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd.env_remove("NEOMACS_LOG_FILE");
            cmd.env(
                "NEOMACS_ZYGOTE_PRELOAD_EVAL",
                ZygoteProfile::OrgMode.preload_eval().expect("org preload"),
            );
            let mut server = cmd.spawn().expect("spawn org zygote");
            let deadline = Instant::now() + STARTUP_WAIT_TIMEOUT;
            while Instant::now() < deadline && !sock.exists() {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(sock.exists(), "org zygote did not publish socket");

            // Remove the spawning sandbox's HOME and TMPDIR before any child runs.
            fs::remove_dir_all(&parent_home).unwrap();
            fs::remove_dir_all(&parent_tmp).unwrap();

            // Run a child with its own HOME and TMPDIR and apply the exact
            // harness refresh block from `common.rs`.
            let child_env = neomacs_test_env::CanonicalEnvironment::new(
                neomacs_test_env::CanonicalProfile::Oracle,
                &child_home,
                &child_tmp,
                dir.path(),
            )
            .expect("child env");
            let mut child_cmd = child_env.command(&program);
            child_cmd.current_dir(&child_tmp);
            child_cmd.args([
                "--batch",
                "-Q",
                "--eval",
                r#"(progn
                     (let ((sandbox-tmpdir (getenv "TMPDIR")))
                       (when (and sandbox-tmpdir (> (length sandbox-tmpdir) 0))
                         (setq temporary-file-directory
                               (file-name-as-directory sandbox-tmpdir))))
                     (when (and (featurep 'org-persist)
                                (boundp 'org-persist--disable-when-emacs-Q)
                                org-persist--disable-when-emacs-Q
                                (not user-init-file)
                                (or (not (stringp org-persist-directory))
                                    (not (file-directory-p org-persist-directory))))
                       (setq org-persist-directory (make-temp-file "org-persist-" 'dir)))
                     (when (and (featurep 'org-id)
                                (boundp 'org-id-locations-file))
                       (setq org-id-locations-file
                             (locate-user-emacs-file ".org-id-locations")))
                     (princ (format "%S"
                       (list (file-directory-p org-persist-directory)
                             (string-prefix-p (file-name-as-directory (getenv "TMPDIR"))
                                              org-persist-directory)
                             (string-prefix-p (file-name-as-directory (getenv "HOME"))
                                              (expand-file-name org-id-locations-file))))))"#,
            ]);
            let stdout_path = dir.path().join("child.stdout");
            let stderr_path = dir.path().join("child.stderr");
            let frame = encode_request(&child_cmd, &child_tmp, &stdout_path, &stderr_path, None);
            let mut stream = UnixStream::connect(&sock).expect("connect to org zygote");
            let status =
                round_trip(&mut stream, &frame, Some(Duration::from_secs(15))).expect("round trip");
            let stdout = fs::read_to_string(&stdout_path).unwrap_or_default();
            let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
            assert!(
                status.success(),
                "child failed: status={status:?} stdout={stdout:?} stderr={stderr:?}"
            );
            assert_eq!(
                stdout, "(t t t)",
                "org-persist-directory or org-id-locations-file did not refresh into child sandbox"
            );

            let _ = server.kill();
            let _ = server.wait();
        }
    }
}
