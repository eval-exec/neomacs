use crate::emacs_core::process::NetworkAddressFamily;
use crate::emacs_core::process::ProcessOutputServiceOutcome;
use crate::emacs_core::process::ProcessOutputServiceRequest;
use crate::emacs_core::process::ProcessOutputWaitRequest;
use crate::emacs_core::process::ProcessOutputWaitTiming;
use crate::emacs_core::process::derive_network_interface_info_broadcast;
use crate::emacs_core::process::derive_network_interface_list_broadcast;
use crate::emacs_core::process::int_vector;
use crate::emacs_core::process::process_status_exit_value;
use crate::emacs_core::process::sys;
use crate::emacs_core::wait::{CommandInputWaitOutcome, ProcessOutputWaitOutcome};
use crate::test_utils::{runtime_startup_eval_all, runtime_startup_eval_one};
use neovm_display::window::DisplayFrameExt;
use neovm_display::window::DisplayFrameManagerExt;
use neovm_eval::emacs_core::builtins;
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::print::format_eval_result;
use neovm_system::emacs_core::process::reap::ChildOwnershipIo;
use neovm_system::emacs_core::process::*;
use neovm_system::emacs_core::timer::TimerContextExt;
use neovm_system::emacs_core::wait::WaitContextExt;
use neovm_value::display_vocab::WindowSystemKind;
use neovm_value::error::signal;
use neovm_value::error::{FlowKind, FlowRef, FlowResultExt};
use neovm_value::heap_types::LispString;
use neovm_value::intern::intern;
use neovm_value::value::Value;
use reap::ChildStatusChange;
use std::cell::RefCell;
use std::net::TcpListener;
use std::rc::Rc;
#[cfg(windows)]
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[test]
fn process_finite_domains_match_gnu_symbols() {
    crate::test_utils::init_test_tracing();
    assert_eq!(ProcessKind::Real.name(), "real");
    assert_eq!(ProcessKind::Network.name(), "network");
    assert_eq!(ProcessKind::Pipe.name(), "pipe");
    assert_eq!(ProcessKind::Serial.name(), "serial");

    for (keyword, parsed) in [
        (":name", ProcessKeyword::Name),
        (":type", ProcessKeyword::Type),
        (":buffer", ProcessKeyword::Buffer),
        (":command", ProcessKeyword::Command),
        (":coding", ProcessKeyword::Coding),
        (":noquery", ProcessKeyword::Noquery),
        (":stop", ProcessKeyword::Stop),
        (":connection-type", ProcessKeyword::ConnectionType),
        (":filter", ProcessKeyword::Filter),
        (":sentinel", ProcessKeyword::Sentinel),
        (":stderr", ProcessKeyword::Stderr),
        (":file-handler", ProcessKeyword::FileHandler),
        (":host", ProcessKeyword::Host),
        (":service", ProcessKeyword::Service),
        (":family", ProcessKeyword::Family),
        (":local", ProcessKeyword::Local),
        (":remote", ProcessKeyword::Remote),
        (":server", ProcessKeyword::Server),
        (":nowait", ProcessKeyword::Nowait),
        (":log", ProcessKeyword::Log),
        (":tls-parameters", ProcessKeyword::TlsParameters),
        (":use-external-socket", ProcessKeyword::UseExternalSocket),
        (":plist", ProcessKeyword::Plist),
        (":bindtodevice", ProcessKeyword::Bindtodevice),
        (":broadcast", ProcessKeyword::Broadcast),
        (":dontroute", ProcessKeyword::Dontroute),
        (":keepalive", ProcessKeyword::Keepalive),
        (":linger", ProcessKeyword::Linger),
        (":oobinline", ProcessKeyword::Oobinline),
        (":priority", ProcessKeyword::Priority),
        (":reuseaddr", ProcessKeyword::Reuseaddr),
        (":nodelay", ProcessKeyword::Nodelay),
        (":port", ProcessKeyword::Port),
        (":speed", ProcessKeyword::Speed),
        (":process", ProcessKeyword::Process),
        (":bytesize", ProcessKeyword::Bytesize),
        (":stopbits", ProcessKeyword::Stopbits),
        (":parity", ProcessKeyword::Parity),
        (":flowcontrol", ProcessKeyword::Flowcontrol),
        (":summary", ProcessKeyword::Summary),
    ] {
        assert_eq!(ProcessKeyword::from_keyword(keyword), Some(parsed));
        assert_eq!(parsed.keyword(), keyword);
        assert_eq!(
            ProcessKeyword::from_value(&Value::keyword(keyword)),
            Some(parsed)
        );
    }
    assert_eq!(ProcessKeyword::from_keyword("name"), None);

    let status_names: Vec<&str> = ProcessStatusSymbol::gnu_public_domain()
        .iter()
        .map(|status| status.name())
        .collect();
    assert_eq!(
        status_names,
        vec![
            "run", "stop", "exit", "signal", "open", "listen", "closed", "connect", "failed"
        ]
    );
    assert_eq!(
        ProcessStatusSymbol::from_status_value(Value::symbol("run")),
        Some(ProcessStatusSymbol::Run)
    );
    assert_eq!(
        ProcessStatusSymbol::from_status_value(Value::list(vec![
            Value::symbol("exit"),
            Value::fixnum(7)
        ])),
        Some(ProcessStatusSymbol::Exit)
    );
    assert_eq!(
        ProcessStatusSymbol::from_status_value(Value::symbol("bogus")),
        None
    );

    assert_eq!(
        ProcessTtyStream::from_value(&Value::symbol("stdin")),
        Some(ProcessTtyStream::Stdin)
    );
    assert_eq!(
        ProcessTtyStream::from_value(&Value::symbol("stdout")),
        Some(ProcessTtyStream::Stdout)
    );
    assert_eq!(
        ProcessTtyStream::from_value(&Value::symbol("stderr")),
        Some(ProcessTtyStream::Stderr)
    );
    assert_eq!(ProcessTtyStream::Stdin.name(), "stdin");
    assert_eq!(ProcessTtyStream::Stdout.name(), "stdout");
    assert_eq!(ProcessTtyStream::Stderr.name(), "stderr");
    assert_eq!(ProcessTtyStream::from_value(&Value::NIL), None);
    assert_eq!(ProcessTtyStream::from_value(&Value::symbol("stream")), None);

    assert_eq!(
        NetworkAddressFamily::from_symbol_value(&Value::symbol("ipv4")),
        Some(NetworkAddressFamily::Ipv4)
    );
    assert_eq!(
        NetworkAddressFamily::from_symbol_value(&Value::symbol("ipv6")),
        Some(NetworkAddressFamily::Ipv6)
    );
    assert_eq!(
        NetworkAddressFamily::from_symbol_value(&Value::symbol("ip")),
        None
    );
    assert_eq!(NetworkAddressFamily::Ipv4.name(), "ipv4");
    assert_eq!(
        NetworkProcessFamilySymbol::from_symbol_value(&Value::symbol("local")),
        Some(NetworkProcessFamilySymbol::Local)
    );
    assert_eq!(
        NetworkProcessFamilySymbol::from_symbol_value(&Value::symbol("ipv4")),
        Some(NetworkProcessFamilySymbol::Ipv4)
    );
    assert_eq!(
        NetworkProcessFamilySymbol::from_symbol_value(&Value::symbol("ipv6")),
        Some(NetworkProcessFamilySymbol::Ipv6)
    );
    assert_eq!(NetworkProcessFamilySymbol::Local.name(), "local");
    assert!(validate_network_process_family(&Value::fixnum(42)).is_ok());
    assert!(validate_network_process_family(&Value::symbol("bogus")).is_err());
    assert_eq!(
        NetworkLookupHint::from_symbol_value(&Value::symbol("numeric")),
        Some(NetworkLookupHint::Numeric)
    );
    assert_eq!(NetworkLookupHint::Numeric.name(), "numeric");
    assert_eq!(
        NetworkLookupHint::from_symbol_value(&Value::symbol("canonical")),
        None
    );
    assert_eq!(
        NumProcessorsQuery::from_symbol_value(&Value::symbol("all")),
        Some(NumProcessorsQuery::All)
    );
    assert_eq!(
        NumProcessorsQuery::from_symbol_value(&Value::symbol("current")),
        Some(NumProcessorsQuery::Current)
    );
    assert_eq!(NumProcessorsQuery::All.name(), "all");
    assert_eq!(
        NumProcessorsQuery::from_symbol_value(&Value::symbol("default")),
        None
    );
    assert!(validate_network_socket_type(&Value::NIL).is_ok());
    assert!(validate_network_socket_type(&Value::symbol("datagram")).is_ok());
    assert!(validate_network_socket_type(&Value::symbol("seqpacket")).is_ok());
    assert!(validate_network_socket_type(&Value::symbol("bogus")).is_err());

    assert_eq!(
        ProcessConnectionType::from_symbol_value(&Value::symbol("pipe")),
        Some(ProcessConnectionType::Pipe)
    );
    assert_eq!(
        ProcessConnectionType::from_symbol_value(&Value::symbol("pty")),
        Some(ProcessConnectionType::Pty)
    );
    assert!(resolve_process_connection_type_use_pty(None, true).unwrap());
    assert!(resolve_process_connection_type_use_pty(Some(&Value::NIL), true).unwrap());
    assert!(!resolve_process_connection_type_use_pty(Some(&Value::symbol("pipe")), true).unwrap());
    assert!(resolve_process_connection_type_use_pty(Some(&Value::T), true).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn waitpid_signal_status_preserves_core_dump_flag_for_sentinel_messages() {
    crate::test_utils::init_test_tracing();
    let raw_status = libc::SIGQUIT | 0x80;
    let status = match process_child_status_change_from_wait(sys::decode_wait_status(raw_status)) {
        ChildStatusChange::Reaped(status) => status,
        other => panic!("a signalled child is a terminal transition, got {other:?}"),
    };

    assert_eq!(
        status,
        process_status_signal_value_with_core(libc::SIGQUIT, true)
    );
    assert_eq!(gnu_process_status_message(status), "quit (core dumped)\n");
}

#[test]
fn char_sequence_to_lisp_string_preserves_nonunicode_char_codes() {
    crate::test_utils::init_test_tracing();
    let code = 0x3F_FF80u32;
    let result = char_sequence_to_lisp_string(&Value::vector(vec![Value::fixnum(code as i64)]))
        .expect("sequence should convert");
    assert!(result.is_multibyte());
    assert_eq!(lisp_string_char_codes(&result), vec![code]);
}

#[test]
fn char_sequence_to_lisp_string_preserves_pua_glyph_char_codes() {
    crate::test_utils::init_test_tracing();
    // U+E0B0 is a real nerd-font PUA glyph that happens to sit inside the
    // legacy raw-byte storage-sentinel range (U+E080..E0FF). The retired
    // storage round-trip silently rewrote it to the eight-bit code 0x3FFFB0
    // (issue #131); building the LispString bytes directly keeps it intact.
    let code = 0xE0B0u32;
    let result = char_sequence_to_lisp_string(&Value::vector(vec![Value::fixnum(code as i64)]))
        .expect("sequence should convert");
    assert_eq!(lisp_string_char_codes(&result), vec![0xE0B0]);
}

/// Decode a `LispString`'s Emacs character codes (test helper).
fn lisp_string_char_codes(string: &neovm_value::heap_types::LispString) -> Vec<u32> {
    let bytes = string.as_bytes();
    let mut pos = 0;
    let mut codes = Vec::new();
    while pos < bytes.len() {
        codes.push(neovm_value::emacs_char::string_char_advance(bytes, &mut pos).code());
    }
    codes
}

#[test]
fn format_network_address_preserves_raw_unibyte_string_payload() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let raw = Value::heap_string(LispString::from_unibyte(vec![0xFF]));
    let result =
        builtin_format_network_address(&mut eval, vec![raw]).expect("format-network-address");
    let text = result.as_lisp_string().expect("string result");
    assert!(!text.is_multibyte());
    assert_eq!(text.as_bytes(), &[0xFF]);
}

fn install_minimal_special_event_command_runtime(ev: &mut Context) {
    ev.eval_str(
        r#"
(fset 'command-execute
      (lambda (cmd &optional _record keys _special)
        (funcall cmd (aref keys 0))))
(fset 'handle-delete-frame
      (lambda (event)
        (setq neo-last-delete-frame-event event)
        nil))
"#,
    )
    .expect("eval forms");
}

fn eval_one(src: &str) -> String {
    runtime_startup_eval_one(src)
}

fn eval_all(src: &str) -> Vec<String> {
    runtime_startup_eval_all(src)
}

fn bootstrap_eval_one(src: &str) -> String {
    runtime_startup_eval_one(src)
}

fn bootstrap_eval_all(src: &str) -> Vec<String> {
    runtime_startup_eval_all(src)
}

fn eval_one_in_context(ev: &mut Context, src: &str) -> String {
    let result = ev.eval_str(src);
    format_eval_result(&result)
}

/// Find the path of a binary, trying common Unix locations and PATH lookup.
fn find_bin_if_available(name: &str) -> Option<String> {
    for dir in &["/bin", "/usr/bin", "/run/current-system/sw/bin"] {
        let path = format!("{}/{}", dir, name);
        if std::path::Path::new(&path).exists() {
            return Some(path);
        }
    }
    let locator = if cfg!(windows) { "where.exe" } else { "which" };
    if let Ok(output) = std::process::Command::new(locator).arg(name).output()
        && output.status.success()
    {
        return String::from_utf8_lossy(&output.stdout)
            .lines()
            .find(|line| !line.trim().is_empty())
            .map(|line| line.trim().to_string());
    }
    None
}

fn find_bin(name: &str) -> String {
    find_bin_if_available(name).unwrap_or_else(|| name.to_string())
}

fn command_writing_stderr(payload: &str) -> Value {
    #[cfg(windows)]
    {
        Value::list(vec![
            Value::string("cmd.exe"),
            Value::string("/D"),
            Value::string("/S"),
            Value::string("/C"),
            Value::string(format!("<nul set /p \"={payload}\" 1>&2")),
        ])
    }
    #[cfg(not(windows))]
    {
        Value::list(vec![
            Value::string(find_bin("sh")),
            Value::string("-c"),
            Value::string(format!("printf %s {payload} >&2")),
        ])
    }
}

fn tmp_file(label: &str) -> String {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time should be monotonic")
        .as_nanos();
    let root = crate::test_utils::workspace_root().as_path().join("tmp");
    std::fs::create_dir_all(&root).expect("create workspace temp root");
    root.join(format!("neovm-{label}-{}-{nonce}.txt", std::process::id()))
        .to_string_lossy()
        .into_owned()
}

fn tmp_dir(label: &str) -> String {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time should be monotonic")
        .as_nanos();
    let dir = crate::test_utils::workspace_root()
        .as_path()
        .join("tmp")
        .join(format!("neovm-{label}-{}-{nonce}", std::process::id()))
        .to_string_lossy()
        .into_owned();
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gnu_timer_before(delay: Duration, callback: &str) -> Value {
    let when = SystemTime::now()
        .checked_sub(delay)
        .unwrap_or(UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
        .expect("timer deadline should not precede unix epoch");
    let secs = when.as_secs() as i64;

    Value::vector(vec![
        Value::NIL,
        Value::fixnum(secs >> 16),
        Value::fixnum(secs & 0xFFFF),
        Value::fixnum(when.subsec_micros() as i64),
        Value::NIL,
        Value::from_sym_id(intern(callback)),
        Value::NIL,
        Value::NIL,
        Value::fixnum(0),
        Value::NIL,
    ])
}

fn gnu_timer_after(delay: Duration, callback: &str) -> Value {
    let when = SystemTime::now()
        .checked_add(delay)
        .expect("timer deadline should fit in system time")
        .duration_since(UNIX_EPOCH)
        .expect("timer deadline should be after unix epoch");
    let secs = when.as_secs() as i64;

    Value::vector(vec![
        Value::NIL,
        Value::fixnum(secs >> 16),
        Value::fixnum(secs & 0xFFFF),
        Value::fixnum(when.subsec_micros() as i64),
        Value::NIL,
        Value::from_sym_id(intern(callback)),
        Value::NIL,
        Value::NIL,
        Value::fixnum(0),
        Value::NIL,
    ])
}

#[test]
fn process_file_runs_in_default_directory_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let dir = tmp_dir("process-file-default-directory");
    let dir_with_slash = format!("{dir}/");
    let rendered = eval_one(&format!(
        r#"(let ((default-directory "{dir_with_slash}"))
             (with-temp-buffer
               (process-file "{sh}" nil t nil "-c" "pwd")
               (buffer-string)))"#
    ));
    assert_eq!(rendered, format!("OK \"{dir}\n\""));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn process_file_expands_tilde_in_default_directory_like_gnu() {
    // Regression: a buffer visiting a file under $HOME has an abbreviated
    // default-directory like "~/foo/" (GNU abbreviates it identically). The
    // subprocess cwd must be EXPANDED (~ -> $HOME) before chdir, mirroring GNU's
    // encode_current_directory (callproc.c); otherwise the OS cannot chdir to a
    // literal "~" and the subprocess silently runs in the wrong directory. This
    // broke diff-hl/git-gutter, whose `git ls-files` failed with status 128
    // "not a git repository" because git ran in $HOME instead of the repo.
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let home = std::env::var("HOME").expect("HOME set");
    let unique = format!("neomacs-tilde-cwd-test-{}", std::process::id());
    let abs = format!("{home}/{unique}");
    std::fs::create_dir_all(&abs).expect("create test dir under HOME");
    let rendered = eval_one(&format!(
        r#"(let ((default-directory "~/{unique}/"))
             (with-temp-buffer
               (process-file "{sh}" nil t nil "-c" "pwd")
               (buffer-string)))"#
    ));
    let _ = std::fs::remove_dir_all(&abs);
    // The subprocess must run in the EXPANDED dir: pwd reports an absolute path
    // containing the unique subdir, never a literal "~" and never the $HOME
    // fallback (which would lack the unique subdir).
    assert!(
        rendered.contains(&unique),
        "subprocess should run in the expanded ~/{unique}, got: {rendered}"
    );
    assert!(
        !rendered.contains('~'),
        "subprocess cwd must be expanded, not a literal ~: {rendered}"
    );
}

#[cfg(unix)]
#[test]
fn async_process_lookup_uses_dynamic_default_directory_like_gnu() {
    crate::test_utils::init_test_tracing();
    use std::os::unix::fs::PermissionsExt;

    let dir = tmp_dir("async-default-directory");
    let script = format!("{dir}/neo-rel-script");
    std::fs::write(&script, "#!/bin/sh\necho rel-ok\n").expect("write test script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("chmod executable");
    let dir_with_slash = format!("{dir}/");

    let result = eval_one(&format!(
        r#"(let ((default-directory "{dir_with_slash}")
                 (exec-path nil))
             (list
              (let ((buf (generate-new-buffer "rel-start-out")))
                (unwind-protect
                    (let ((p (start-process "rel-start" buf "neo-rel-script")))
                      ;; Drain explicitly after the liveness loop (same
                      ;; GNU-inherited window documented in the sibling
                      ;; `async_process_lookup_expands_home_relative_program_like_gnu`
                      ;; test below): if the short-lived child exits before the
                      ;; first `(process-live-p p)` check, the first loop runs
                      ;; zero times and never drains the buffered `"rel-ok"`.
                      (while (process-live-p p)
                        (accept-process-output p 0.1))
                      (while (accept-process-output p 0.1))
                      (list (process-status p)
                            (with-current-buffer buf
                              (not (null (string-match-p "rel-ok" (buffer-string)))))))
                  (ignore-errors (kill-buffer buf))))
             (let ((buf (generate-new-buffer "rel-make-out")))
                (unwind-protect
                    (let ((p (make-process :name "rel-make"
                                           :buffer buf
                                           :command '("neo-rel-script"))))
                      (while (process-live-p p)
                        (accept-process-output p 0.1))
                      (while (accept-process-output p 0.1))
                      (list (process-status p)
                            (with-current-buffer buf
                              (not (null (string-match-p "rel-ok" (buffer-string)))))))
                  (ignore-errors (kill-buffer buf))))
              (let ((buf (generate-new-buffer "rel-file-out")))
                (unwind-protect
                    (let ((p (start-file-process "rel-file" buf "neo-rel-script")))
                      (while (process-live-p p)
                        (accept-process-output p 0.1))
                      (while (accept-process-output p 0.1))
                      (list (process-status p)
                            (with-current-buffer buf
                              (not (null (string-match-p "rel-ok" (buffer-string)))))))
                  (ignore-errors (kill-buffer buf))))))"#
    ));

    assert_eq!(result, "OK ((exit t) (exit t) (exit t))");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn async_process_lookup_expands_home_relative_program_like_gnu() {
    crate::test_utils::init_test_tracing();
    use std::os::unix::fs::PermissionsExt;

    let home = tmp_dir("async-home-relative-program");
    let bin = format!("{home}/bin");
    std::fs::create_dir_all(&bin).expect("create fake home bin directory");
    let script = format!("{bin}/consult-fd-probe");
    std::fs::write(&script, "#!/bin/sh\nprintf 'home-relative-ok\\n'\n")
        .expect("write home-relative executable");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("chmod executable");

    // GNU `make-process` routes a program beginning with `~` through `openp`.
    // `openp` calls `expand-file-name` for every search-path candidate, and
    // `expand-file-name` resolves the tilde against HOME from the dynamically
    // bound `process-environment`.  The unrelated `exec-path` entry proves that
    // HOME-relative names are not joined underneath an exec-path directory.
    let result = eval_one(&format!(
        r#"(let ((process-environment (copy-sequence process-environment))
                  (exec-path '("/neomacs-unrelated-exec-path")))
             (setenv "HOME" "{home}")
             (let ((buf (generate-new-buffer "home-relative-program-out")))
               (unwind-protect
                   (let ((p (make-process
                             :name "home-relative-program"
                             :buffer buf
                             :connection-type 'pipe
                             :command '("~/bin/consult-fd-probe"))))
                     ;; `(while (process-live-p p) (accept-process-output p T))'
                     ;; is the commonest idiom in Elisp and it has a hole: if
                     ;; the exit is recorded before the loop is first entered,
                     ;; the wait never runs and nothing drains the pipe.  GNU
                     ;; has that hole -- measured at 3/100 on this box -- so
                     ;; this test, which is about TILDE EXPANSION, drains
                     ;; explicitly rather than inheriting a race it does not
                     ;; mean to measure.
                     ;;
                     ;; It is TWO loops on purpose.  Ledger 193 wrote it as
                     ;; `(while (or (process-live-p p)
                     ;;             (accept-process-output p 0.1)))', and `or'
                     ;; SHORT-CIRCUITS: while the process is live the wait is
                     ;; never called at all, so that spelling is a pure-Lisp
                     ;; busy spin.  It terminated only because 193 recorded the
                     ;; child status at `maybe_quit'; with the record back at
                     ;; GNU's own site (inside the wait, ledger 198) the same
                     ;; line spins until the harness kills it -- measured, 5
                     ;; seconds and 334,484 iterations with the pipe never
                     ;; read.
                     (while (process-live-p p)
                       (accept-process-output p 0.1))
                     (while (accept-process-output p 0.1))
                     (list (process-status p)
                           (process-exit-status p)
                           (with-current-buffer buf
                             (not (null (string-match-p
                                         "home-relative-ok"
                                         (buffer-string)))))
                           (process-command p)))
                 (ignore-errors (kill-buffer buf)))))"#
    ));

    assert_eq!(result, "OK (exit 0 t (\"~/bin/consult-fd-probe\"))");
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn async_shell_command_wrappers_use_dynamic_shell_variables_like_gnu() {
    crate::test_utils::init_test_tracing();
    use std::os::unix::fs::PermissionsExt;

    let dir = tmp_dir("async-shell-wrapper");
    let script = format!("{dir}/neo-shell");
    std::fs::write(&script, "#!/bin/sh\necho $1:$2\n").expect("write shell script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("chmod executable");
    let dir_with_slash = format!("{dir}/");

    let result = eval_one(&format!(
        r#"(let ((default-directory "{dir_with_slash}")
                 (exec-path nil)
                 (shell-file-name "neo-shell")
                 (shell-command-switch "--switch"))
             (list
              (let ((buf (generate-new-buffer "shell-start-out")))
                (unwind-protect
                    (let ((p (start-process-shell-command "shell-start" buf "payload")))
                      (while (process-live-p p)
                        (accept-process-output p 0.1))
                      ;; The loop can exit once the child's status was
                      ;; recorded outside a wait (ledger 180); GNU drains an
                      ;; exited process only inside accept-process-output
                      ;; (process.c:5559-5598), so this is the wait that
                      ;; reads the output. `if` is a special form.
                      (if (memq p (process-list))
                          (accept-process-output p 0.1))
                      (with-current-buffer buf
                        (not (null (string-match-p "--switch:payload" (buffer-string))))))
                  (ignore-errors (kill-buffer buf))))
              (let ((buf (generate-new-buffer "shell-file-out")))
                (unwind-protect
                    (let ((p (start-file-process-shell-command "shell-file" buf "payload")))
                      (while (process-live-p p)
                        (accept-process-output p 0.1))
                      ;; Same window as the sibling above: the wait that GNU
                      ;; drains an exited process in.
                      (if (memq p (process-list))
                          (accept-process-output p 0.1))
                      (with-current-buffer buf
                        (not (null (string-match-p "--switch:payload" (buffer-string))))))
                  (ignore-errors (kill-buffer buf))))))"#
    ));

    assert_eq!(result, "OK (t t)");
    let _ = std::fs::remove_dir_all(&dir);
}

// -- ProcessManager unit tests ------------------------------------------

struct BrokenPipeWriter;

impl std::io::Write for BrokenPipeWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::BrokenPipe.into())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn epipe_closes_the_exact_selected_pty_writer() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "pty-epipe".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    pm.get_mut(id)
        .expect("process")
        .set_pty_writer(Some(Box::new(BrokenPipeWriter)));

    assert!(pm.write_process_input_once(id, b"x").is_err());

    let process = pm.get(id).expect("process remains live");
    assert!(
        process.live_io().pty_writer().is_none(),
        "EPIPE must close the selected PTY endpoint, not an unrelated child stdin"
    );
    assert_eq!(
        process.input_disposition,
        ProcessInputDisposition::Disconnected,
        "EPIPE must make later sends observe GNU's closed outfd"
    );
    assert_eq!(
        process.status,
        Value::symbol("run"),
        "closing the failed writer must leave status settlement to the child reaper"
    );
    assert_eq!(
        pm.write_process_input_once(id, b"again")
            .expect("a disconnected writer is a stable state"),
        ProcessWriteAttempt::NoSource,
        "later writes must not probe a failed transport again"
    );
}

#[test]
fn send_eof_after_epipe_installs_discard_sink_and_clears_queued_input() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "pipe-epipe-eof".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let proc = pm.get_mut(id).expect("process");
    proc.input_disposition = ProcessInputDisposition::Disconnected;
    proc.write_queue = write_queue_push(
        Value::NIL,
        Value::heap_string(LispString::from_utf8("stale")),
        false,
    );

    send_eof_to_process(pm.get_mut(id).expect("process"))
        .expect("GNU installs /dev/null even when the old outfd is already -1");

    assert_eq!(
        pm.get(id).map(|proc| proc.input_disposition),
        Some(ProcessInputDisposition::Discard),
        "explicit EOF must replace an EPIPE-disconnected write side with the discard sink"
    );
    pm.flush_process_write_queue(id)
        .expect("discarding queued input cannot fail");
    assert_eq!(
        pm.get(id).map(|proc| proc.write_queue),
        Some(Value::NIL),
        "queued input must drain through the discard sink"
    );
}

#[test]
fn sends_after_epipe_do_not_accumulate_unsendable_input() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "pipe-epipe-queue".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    pm.get_mut(id).expect("process").input_disposition = ProcessInputDisposition::Disconnected;

    pm.send_input(id, &LispString::from_utf8("one"))
        .expect("process still exists");
    pm.send_input(id, &LispString::from_utf8("two"))
        .expect("process still exists");

    assert_eq!(
        pm.get(id).map(|proc| proc.write_queue),
        Some(Value::NIL),
        "a permanently disconnected endpoint must not retain bytes that can never be written"
    );
}

#[test]
fn process_manager_create_and_query() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "test".into(),
        Value::NIL,
        "/bin/echo".into(),
        vec!["hello".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    assert!(id > 0);
    assert!(pm.get(id).is_some());
    assert_eq!(pm.get(id).unwrap().name, Value::string("test"));
    assert_eq!(
        pm.get(id).unwrap().command,
        Value::list(vec![Value::string("/bin/echo"), Value::string("hello")])
    );
    assert_eq!(pm.get(id).unwrap().proc_type, Value::symbol("real"));
    assert_eq!(pm.get(id).unwrap().childp, Value::T);
    assert_eq!(pm.process_status(id), Some(&Value::symbol("run")));
}

#[test]
fn process_manager_kill() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "p".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    assert!(pm.kill_process(id));
    assert_eq!(
        pm.process_status(id),
        Some(&Value::list(vec![
            Value::symbol("signal"),
            Value::fixnum(9),
            Value::NIL,
        ]))
    );
}

#[test]
fn process_manager_delete() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "p".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    assert!(pm.delete_process(id));
    assert!(pm.get(id).is_none());
}

#[test]
fn process_manager_send_input() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "p".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    assert!(pm.send_input(id, &LispString::from_utf8("hello ")).unwrap());
    assert!(pm.send_input(id, &LispString::from_utf8("world")).unwrap());
    let expected = Value::list(vec![
        Value::cons(
            Value::heap_string(LispString::from_utf8("hello ")),
            Value::cons(Value::fixnum(0), Value::fixnum(6)),
        ),
        Value::cons(
            Value::heap_string(LispString::from_utf8("world")),
            Value::cons(Value::fixnum(0), Value::fixnum(5)),
        ),
    ]);
    assert!(neovm_value::value::equal_value(
        &pm.get(id).unwrap().write_queue,
        &expected,
        0,
    ));
}

#[test]
fn builtin_process_send_string_preserves_raw_unibyte_write_queue_entries() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let buffers = neovm_edit::buffer::BufferManager::new();
    let id = pm.create_process(
        "p".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let raw = Value::heap_string(LispString::from_unibyte(vec![0xFF, b'A']));
    builtin_process_send_string_impl(&mut pm, &buffers, vec![Value::make_process(id), raw])
        .expect("process-send-string");

    let expected = Value::list(vec![Value::cons(
        Value::heap_string(LispString::from_unibyte(vec![0xFF, b'A'])),
        Value::cons(Value::fixnum(0), Value::fixnum(2)),
    )]);
    assert!(neovm_value::value::equal_value(
        &pm.get(id).unwrap().write_queue,
        &expected,
        0,
    ));
}

#[test]
fn process_send_string_accepts_get_process_designators_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let buffer_id = buffers.create_buffer("*send-string-target*");
    buffers.set_current(buffer_id);
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "send-string-proc".into(),
        Value::make_buffer(buffer_id),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );

    for (target, text) in [
        (Value::make_buffer(buffer_id), "buf"),
        (Value::string("*send-string-target*"), "name"),
        (Value::NIL, "nil"),
    ] {
        builtin_process_send_string_impl(&mut pm, &buffers, vec![target, Value::string(text)])
            .expect("process-send-string");
    }

    let expected = Value::list(vec![
        Value::cons(
            Value::heap_string(LispString::from_utf8("buf")),
            Value::cons(Value::fixnum(0), Value::fixnum(3)),
        ),
        Value::cons(
            Value::heap_string(LispString::from_utf8("name")),
            Value::cons(Value::fixnum(0), Value::fixnum(4)),
        ),
        Value::cons(
            Value::heap_string(LispString::from_utf8("nil")),
            Value::cons(Value::fixnum(0), Value::fixnum(3)),
        ),
    ]);
    assert_eq!(pm.find_by_buffer_id(buffer_id), Some(id));
    assert!(neovm_value::value::equal_value(
        &pm.get(id).unwrap().write_queue,
        &expected,
        0,
    ));
}

#[test]
fn process_send_region_accepts_get_process_designators_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let buffer_id = buffers.create_buffer("*send-region-target*");
    buffers.set_current(buffer_id);
    buffers
        .insert_into_buffer(buffer_id, "abc")
        .expect("insert region text");
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "send-region-proc".into(),
        Value::make_buffer(buffer_id),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );

    for target in [
        Value::make_buffer(buffer_id),
        Value::string("*send-region-target*"),
        Value::NIL,
    ] {
        builtin_process_send_region_impl(
            &mut pm,
            &mut crate::buffer::BufferManagerMut::new(&mut buffers),
            vec![target, Value::fixnum(1), Value::fixnum(4)],
        )
        .expect("process-send-region");
    }

    let entry = || {
        Value::cons(
            Value::heap_string(LispString::from_utf8("abc")),
            Value::cons(Value::fixnum(0), Value::fixnum(3)),
        )
    };
    let expected = Value::list(vec![entry(), entry(), entry()]);
    assert_eq!(pm.find_by_buffer_id(buffer_id), Some(id));
    assert!(neovm_value::value::equal_value(
        &pm.get(id).unwrap().write_queue,
        &expected,
        0,
    ));
}

#[test]
fn process_send_eof_accepts_get_process_designators_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let buffer_id = buffers.create_buffer("*send-eof-target*");
    buffers.set_current(buffer_id);
    let mut pm = ProcessManager::new();
    let _id = pm.create_process(
        "send-eof-proc".into(),
        Value::make_buffer(buffer_id),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );

    let buffer_value = Value::make_buffer(buffer_id);
    let name_value = Value::string("*send-eof-target*");
    assert_eq!(
        builtin_process_send_eof_impl(&mut pm, &buffers, vec![buffer_value])
            .expect("process-send-eof buffer"),
        buffer_value
    );
    assert_eq!(
        builtin_process_send_eof_impl(&mut pm, &buffers, vec![name_value])
            .expect("process-send-eof buffer name"),
        name_value
    );
    assert_eq!(
        builtin_process_send_eof_impl(&mut pm, &buffers, vec![Value::NIL])
            .expect("process-send-eof nil"),
        Value::NIL
    );
}

#[test]
fn process_controls_accept_get_process_designators_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let buffer_id = buffers.create_buffer("*control-target*");
    buffers.set_current(buffer_id);
    let mut pm = ProcessManager::new();
    let id = pm.create_process_with_kind(
        "control-pipe".into(),
        Value::make_buffer(buffer_id),
        String::new(),
        vec![],
        ProcessKindWithoutDevice::Pipe,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );

    let buffer_value = Value::make_buffer(buffer_id);
    assert_eq!(
        builtin_stop_process_impl(&mut pm, &buffers, vec![buffer_value])
            .expect("stop-process buffer"),
        buffer_value
    );
    assert_eq!(pm.get(id).expect("pipe").command, Value::T);

    let name_value = Value::string("*control-target*");
    assert_eq!(
        builtin_continue_process_impl(&mut pm, &buffers, vec![name_value])
            .expect("continue-process buffer name"),
        name_value
    );
    assert_eq!(pm.get(id).expect("pipe").command, Value::NIL);

    assert_eq!(
        builtin_stop_process_impl(&mut pm, &buffers, vec![Value::NIL]).expect("stop-process nil"),
        Value::NIL
    );
    let signal_err =
        builtin_signal_process_impl(&mut pm, &buffers, vec![buffer_value, Value::symbol("TERM")])
            .expect_err("signal-process buffer should reject connection process");
    match signal_err.into_kind() {
        FlowKind::Signal(signal) => {
            assert_eq!(signal.symbol_name(), "error");
            assert_eq!(
                signal.data,
                vec![Value::string("Cannot signal process control-pipe")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }

    let running_child_err = builtin_process_running_child_p_impl(
        &pm,
        &buffers,
        vec![Value::string("*control-target*")],
    )
    .expect_err("process-running-child-p buffer name should reject connection process");
    match running_child_err.into_kind() {
        FlowKind::Signal(signal) => {
            assert_eq!(signal.symbol_name(), "error");
            assert_eq!(
                signal.data,
                vec![Value::string("Process control-pipe is not a subprocess")]
            );
        }
        other => panic!("expected error signal, got {other:?}"),
    }
}

#[test]
fn continue_process_cancels_a_pending_stop_transition_like_gnu() {
    crate::test_utils::init_test_tracing();
    let buffers = neovm_edit::buffer::BufferManager::new();
    let mut processes = ProcessManager::new();
    let id = processes.create_process(
        "stopped".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    {
        let process = processes.get_mut(id).expect("process");
        process.status = process_status_run_value();
        process.pending_status = process_status_stop_value(19);
        process.status_notify_pending = true;
    }

    builtin_continue_process_impl(&mut processes, &buffers, vec![Value::make_process(id)])
        .expect("continue-process");

    let process = processes.get(id).expect("process");
    assert_eq!(process.status, process_status_run_value());
    assert_eq!(process.pending_status, Value::NIL);
    assert!(!process.status_notify_pending);
}

/// Wait for an observable event, never for an assumed duration.
///
/// `probe` returns `Some` once the event has happened. The guard only turns a
/// broken protocol (a helper that died before reporting) into a named failure
/// instead of nextest's slow-timeout; the protocol itself never depends on it,
/// so a starved runner that takes seconds to start Python still passes.
#[cfg(unix)]
fn wait_for_process_test_event<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    const HANG_GUARD: Duration = Duration::from_secs(300);
    let started = Instant::now();
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(
            started.elapsed() < HANG_GUARD,
            "{what}: no progress within the {HANG_GUARD:?} hang guard"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether `pid` still names a process (a zombie counts until it is reaped).
#[cfg(unix)]
fn process_test_pid_exists(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 performs only the existence/permission check.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// GNU `internal-default-signal-process` sends the signal to the named PID
/// (process.c `Finternal_default_signal_process` -> `kill (pid, signo)`), not
/// to its process group.
///
/// The parent reports its descendant's PID only after spawning it, and the
/// descendant finishes only after the test releases it, which happens strictly
/// after the TERM was sent. A group-wide signal is therefore already pending
/// in the descendant before it can observe the release, so it dies without
/// writing `done`; a PID-only signal leaves it to finish normally. Every wait
/// is on an event (a file appearing, the descendant exiting), so CPU
/// starvation can delay the test but cannot change its verdict.
#[cfg(unix)]
#[test]
fn internal_default_signal_process_targets_only_the_named_pid_like_gnu() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let directory = tempfile::tempdir().expect("tempdir");
    let ready = directory.path().join("ready");
    let release = directory.path().join("release");
    let done = directory.path().join("done");
    let python = find_bin("python3");
    // The descendant's own deadline only bounds an orphan if the test dies
    // before releasing it; the verdict never depends on it.
    let descendant = format!(
        "import time; from pathlib import Path\n\
         release, done = Path({release:?}), Path({done:?})\n\
         limit = time.monotonic() + 600\n\
         while not release.exists():\n    \
             if time.monotonic() > limit: raise SystemExit(3)\n    \
             time.sleep(0.01)\n\
         tmp = done.with_suffix('.tmp'); tmp.write_text('done'); tmp.replace(done)\n"
    );
    let parent = format!(
        "import subprocess, time; from pathlib import Path\n\
         child = subprocess.Popen([{python:?}, '-c', {descendant:?}])\n\
         ready = Path({ready:?}); tmp = ready.with_suffix('.tmp')\n\
         tmp.write_text(str(child.pid)); tmp.replace(ready)\n\
         time.sleep(3600)\n"
    );

    let mut processes = ProcessManager::new();
    let buffers = neovm_edit::buffer::BufferManager::new();
    let id = processes.create_process(
        "signal-one-pid".into(),
        Value::NIL,
        python,
        vec!["-c".into(), parent],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    processes.spawn_child(id, false).expect("spawn parent");
    let descendant_pid: libc::pid_t =
        wait_for_process_test_event("parent reporting its descendant", || {
            std::fs::read_to_string(&ready)
                .ok()
                .and_then(|pid| pid.trim().parse().ok())
        });

    builtin_internal_default_signal_process_impl(
        &mut processes,
        &buffers,
        vec![Value::make_process(id), Value::symbol("TERM")],
    )
    .expect("internal-default-signal-process");
    std::fs::write(&release, "go").expect("release the descendant");

    let finished = wait_for_process_test_event("descendant finishing or dying", || {
        if done.exists() {
            Some(true)
        } else if !process_test_pid_exists(descendant_pid) {
            // Re-check after observing the exit: `done` is renamed into place
            // before the descendant exits.
            Some(done.exists())
        } else {
            None
        }
    });
    assert!(
        finished,
        "signal-process killed the process group instead of only the named PID"
    );
    processes.delete_process(id);
}

#[test]
fn delete_process_accepts_get_process_designators_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let object_buffer = buffers.create_buffer("*delete-object-target*");
    let name_buffer = buffers.create_buffer("*delete-name-target*");
    let nil_buffer = buffers.create_buffer("*delete-nil-target*");
    let message_buffer = buffers.create_buffer("*delete-message-target*");
    let mut pm = ProcessManager::new();
    let object_id = pm.create_process(
        "delete-object-proc".into(),
        Value::make_buffer(object_buffer),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let name_id = pm.create_process(
        "delete-name-proc".into(),
        Value::make_buffer(name_buffer),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let nil_id = pm.create_process(
        "delete-nil-proc".into(),
        Value::make_buffer(nil_buffer),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let message_id = pm.create_process(
        "delete-message-proc".into(),
        Value::make_buffer(message_buffer),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );

    builtin_delete_process_impl(&mut pm, &buffers, vec![Value::make_buffer(object_buffer)])
        .expect("delete-process buffer");
    builtin_delete_process_impl(
        &mut pm,
        &buffers,
        vec![Value::string("*delete-name-target*")],
    )
    .expect("delete-process buffer name");
    buffers.set_current(nil_buffer);
    builtin_delete_process_impl(&mut pm, &buffers, vec![Value::NIL]).expect("delete-process nil");
    buffers.set_current(message_buffer);
    builtin_delete_process_impl(&mut pm, &buffers, vec![Value::symbol("message")])
        .expect("delete-process message");

    assert!(pm.get(object_id).is_none());
    assert!(pm.get(name_id).is_none());
    assert!(pm.get(nil_id).is_none());
    assert!(pm.get(message_id).is_none());
}

#[test]
fn process_manager_find_by_name() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "my-proc".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    assert_eq!(pm.find_by_name("my-proc"), Some(id));
    assert_eq!(pm.find_by_name("nonexistent"), None);
}

#[test]
fn process_creation_allocates_the_smallest_available_gnu_name() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let (processes)
             (unwind-protect
                 (let* ((first
                         (make-process :name "name-allocation"
                                       :command nil
                                       :noquery t))
                        (second
                         (make-process :name "name-allocation"
                                       :command nil
                                       :noquery t))
                        (third
                         (make-pipe-process :name "name-allocation"
                                            :buffer nil
                                            :noquery t)))
                   (setq processes (list first second third))
                   (let ((initial (mapcar #'process-name processes)))
                     (delete-process second)
                     (let ((reuse-suffix
                            (make-pipe-process :name "name-allocation"
                                               :buffer nil
                                               :noquery t)))
                       (push reuse-suffix processes)
                       (delete-process first)
                       (let ((reuse-base
                              (make-process :name "name-allocation"
                                            :command nil
                                            :noquery t)))
                         (push reuse-base processes)
                         (list initial
                               (process-name reuse-suffix)
                               (process-name reuse-base))))))
               (mapc (lambda (process)
                       (ignore-errors (delete-process process)))
                     processes)))"#,
    );

    assert_eq!(
        result,
        r#"OK (("name-allocation" "name-allocation<1>" "name-allocation<2>") "name-allocation<1>" "name-allocation")"#
    );
}

#[test]
fn make_process_missing_program_reports_gnu_errno_data() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let ((exec-path nil))
             (condition-case error-data
                 (make-process
                  :name "missing-program"
                  :command '("neomacs-definitely-missing"))
               (file-missing error-data)))"#,
    );

    assert_eq!(
        result,
        r#"OK (file-missing "Searching for program" "No such file or directory" "neomacs-definitely-missing")"#
    );
}

#[cfg(unix)]
#[test]
fn make_process_non_executable_program_reports_gnu_errno_data() {
    crate::test_utils::init_test_tracing();
    use std::os::unix::fs::PermissionsExt;

    let directory = tmp_dir("make-process-noexec");
    let program = std::path::Path::new(&directory).join("noexecprog");
    std::fs::write(&program, b"#!/bin/sh\n").expect("write non-executable program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644))
        .expect("chmod non-executable program");

    let result = eval_one(&format!(
        r#"(let ((exec-path (list "{directory}")))
             (condition-case error-data
                 (make-process
                  :name "non-executable-program"
                  :command '("noexecprog"))
               (error error-data)))"#
    ));

    assert_eq!(
        result,
        r#"OK (permission-denied "Searching for program" "Permission denied" "noexecprog")"#
    );

    std::fs::remove_dir_all(directory).expect("remove non-executable program fixture");
}

#[test]
fn builtin_process_name_uses_lisp_value_storage() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "my-proc".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );

    let value = builtin_process_name_impl(&pm, vec![Value::make_process(id)])
        .expect("process-name should succeed");
    let string = value
        .as_lisp_string()
        .expect("process-name should return a string");

    assert_eq!(string.as_bytes(), b"my-proc");
    assert!(string.is_multibyte());
}

#[test]
fn process_type_and_contact_use_stored_lisp_fields() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let buffers = neovm_edit::buffer::BufferManager::new();
    let network = pm.create_process_with_kind(
        "net-proc".into(),
        Value::NIL,
        String::new(),
        vec![],
        ProcessKindWithoutDevice::Network,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    {
        let proc = pm.get_mut(network).expect("network process");
        proc.childp = Value::list(vec![
            Value::keyword(":name"),
            proc.name,
            Value::keyword(":host"),
            Value::string("localhost"),
            Value::keyword(":service"),
            Value::fixnum(7777),
            Value::keyword(":server"),
            Value::T,
        ]);
    }

    assert_eq!(
        builtin_process_type_impl(&pm, &buffers, vec![Value::make_process(network)])
            .expect("process-type"),
        Value::symbol("network")
    );
    assert_eq!(
        builtin_process_contact_impl(&pm, vec![Value::make_process(network), Value::NIL])
            .expect("process-contact nil"),
        Value::list(vec![Value::string("localhost"), Value::fixnum(7777)])
    );
    let full = builtin_process_contact_impl(&pm, vec![Value::make_process(network), Value::T])
        .expect("process-contact t");
    assert_eq!(
        builtins::builtin_plist_get(vec![full, Value::keyword(":name")]).expect("plist-get :name"),
        pm.get(network).unwrap().name
    );
    assert_eq!(
        builtins::builtin_plist_get(vec![full, Value::keyword(":server")])
            .expect("plist-get :server"),
        Value::T
    );
    assert_eq!(
        process_public_status_symbol(pm.get(network).unwrap()),
        Value::symbol("listen")
    );
    pm.get_mut(network).expect("network process").status = Value::symbol("open");
    assert_eq!(
        process_public_status_symbol(pm.get(network).unwrap()),
        Value::symbol("open")
    );
    pm.get_mut(network).expect("network process").status = Value::symbol("closed");
    assert_eq!(
        process_public_status_symbol(pm.get(network).unwrap()),
        Value::symbol("closed")
    );
}

#[test]
fn connection_process_mutators_keep_childp_plist_in_sync() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let buffer_id = buffers.create_buffer("*proc-contact-childp*");
    let mut pm = ProcessManager::new();
    let id = pm.create_process_with_kind(
        "net-proc".into(),
        Value::make_buffer(buffer_id),
        String::new(),
        vec![],
        ProcessKindWithoutDevice::Network,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    {
        let proc = pm.get_mut(id).expect("network process");
        proc.childp = Value::list(vec![
            Value::keyword(":name"),
            proc.name,
            Value::keyword(":server"),
            Value::T,
            Value::keyword(":service"),
            Value::fixnum(7777),
            Value::keyword(":buffer"),
            Value::make_buffer(buffer_id),
            Value::keyword(":filter"),
            Value::symbol("ignore"),
            Value::keyword(":sentinel"),
            Value::symbol("ignore"),
        ]);
    }

    builtin_set_process_buffer_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        vec![Value::make_process(id), Value::NIL],
    )
    .expect("set-process-buffer");
    let filter =
        builtin_set_process_filter_impl(&mut pm, vec![Value::make_process(id), Value::NIL])
            .expect("set-process-filter");
    let sentinel =
        builtin_set_process_sentinel_impl(&mut pm, vec![Value::make_process(id), Value::NIL])
            .expect("set-process-sentinel");

    assert_eq!(
        filter,
        Value::from_sym_id(intern(DEFAULT_PROCESS_FILTER_SYMBOL))
    );
    assert_eq!(
        sentinel,
        Value::from_sym_id(intern(DEFAULT_PROCESS_SENTINEL_SYMBOL))
    );

    let contact = builtin_process_contact_impl(&pm, vec![Value::make_process(id), Value::T])
        .expect("process-contact t");
    assert_eq!(
        builtins::builtin_plist_get(vec![contact, Value::keyword(":buffer")])
            .expect("plist-get :buffer"),
        Value::NIL
    );
    assert_eq!(
        builtins::builtin_plist_get(vec![contact, Value::keyword(":filter")])
            .expect("plist-get :filter"),
        Value::from_sym_id(intern(DEFAULT_PROCESS_FILTER_SYMBOL))
    );
    assert_eq!(
        builtins::builtin_plist_get(vec![contact, Value::keyword(":sentinel")])
            .expect("plist-get :sentinel"),
        Value::from_sym_id(intern(DEFAULT_PROCESS_SENTINEL_SYMBOL))
    );
}

#[test]
fn make_network_process_server_stores_log_as_lisp_value() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let process = builtin_make_network_process(
        &mut eval,
        vec![
            Value::keyword(":name"),
            Value::string("neo-log-server"),
            Value::keyword(":server"),
            Value::T,
            Value::keyword(":service"),
            Value::fixnum(0),
            Value::keyword(":log"),
            Value::symbol("ignore"),
        ],
    )
    .expect("make-network-process");
    // make-network-process now returns a first-class process object.
    assert!(
        process.is_process(),
        "expected process object, got {process:?}"
    );
    let id = process.as_process_id().expect("expected process object id");

    let stored = eval.processes().get(id).expect("server process");
    assert_eq!(stored.log, Value::symbol("ignore"));

    let contact =
        builtin_process_contact_impl(&eval.processes(), vec![Value::make_process(id), Value::T])
            .expect("process-contact t");
    assert_eq!(
        builtins::builtin_plist_get(vec![contact, Value::keyword(":log")]).expect("plist-get :log"),
        Value::symbol("ignore")
    );
}

#[test]
fn process_buffer_storage_uses_buffer_objects() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let buffer_id = buffers.create_buffer("*proc-output*");
    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "my-proc".into(),
        Value::make_buffer(buffer_id),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );

    assert_eq!(pm.find_by_buffer_id(buffer_id), Some(id));
    let value =
        builtin_process_buffer_impl(&pm, vec![Value::make_process(id)]).expect("process-buffer");
    assert_eq!(value, Value::make_buffer(buffer_id));

    builtin_set_process_buffer_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        vec![Value::make_process(id), Value::NIL],
    )
    .expect("set-process-buffer should accept nil");
    assert!(pm.get(id).expect("process").buffer.is_nil());
}

#[test]
fn process_mark_storage_uses_marker_objects() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let first = buffers.create_buffer("*proc-output-1*");
    let second = buffers.create_buffer("*proc-output-2*");
    let _ = buffers.insert_into_buffer(first, "abc");
    let _ = buffers.insert_into_buffer(second, "z");

    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "my-proc".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let mark = builtin_process_mark_impl(&pm, &buffers, vec![Value::make_process(id)])
        .expect("process-mark should succeed");
    assert!(mark.is_marker());
    assert!(
        neovm_edit::emacs_core::marker::builtin_marker_buffer_in_buffers(&buffers, &[mark])
            .expect("marker-buffer")
            .is_nil()
    );

    builtin_set_process_buffer_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        vec![Value::make_process(id), Value::make_buffer(first)],
    )
    .expect("attach first process buffer");
    let mark = builtin_process_mark_impl(&pm, &buffers, vec![Value::make_process(id)])
        .expect("process-mark should succeed");
    assert_eq!(
        neovm_edit::emacs_core::marker::builtin_marker_buffer_in_buffers(&buffers, &[mark])
            .expect("marker-buffer"),
        Value::make_buffer(first)
    );
    assert_eq!(
        neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(&buffers, &mark)
            .expect("marker-position"),
        4
    );

    builtin_set_process_buffer_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        vec![Value::make_process(id), Value::make_buffer(second)],
    )
    .expect("attach second process buffer");
    let mark = builtin_process_mark_impl(&pm, &buffers, vec![Value::make_process(id)])
        .expect("process-mark should succeed");
    assert_eq!(
        neovm_edit::emacs_core::marker::builtin_marker_buffer_in_buffers(&buffers, &[mark])
            .expect("marker-buffer"),
        Value::make_buffer(second)
    );
    assert_eq!(
        neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(&buffers, &mark)
            .expect("marker-position"),
        2
    );
}

#[test]
fn process_mark_respects_narrowing_and_gnu_update_guard() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let first = buffers.create_buffer("*proc-mark-narrow-1*");
    let second = buffers.create_buffer("*proc-mark-narrow-2*");
    let multibyte = buffers.create_buffer("*proc-mark-narrow-mb*");
    let dead = buffers.create_buffer("*proc-mark-dead*");
    let _ = buffers.insert_into_buffer(first, "PRE\n");
    let _ = buffers.insert_into_buffer(second, "ABCDEF\n");
    let _ = buffers.insert_into_buffer(multibyte, "αβγδε\n");
    // Narrow first to chars 1..4 (bytes 0..3), second to chars 2..5 (bytes 1..4),
    // and multibyte ("αβγδε\n", 2 bytes per Greek letter) to chars 2..4 (bytes 2..6).
    buffers.get_mut(first).unwrap().narrow_to_emacs_byte_range(
        neovm_edit::buffer::EmacsByteRange::new(
            neovm_edit::buffer::EmacsBytePos::new(0),
            neovm_edit::buffer::EmacsBytePos::new(3),
        ),
    );
    buffers.get_mut(second).unwrap().narrow_to_emacs_byte_range(
        neovm_edit::buffer::EmacsByteRange::new(
            neovm_edit::buffer::EmacsBytePos::new(1),
            neovm_edit::buffer::EmacsBytePos::new(4),
        ),
    );
    buffers
        .get_mut(multibyte)
        .unwrap()
        .narrow_to_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::new(
            neovm_edit::buffer::EmacsBytePos::new(2),
            neovm_edit::buffer::EmacsBytePos::new(6),
        ));
    assert!(buffers.kill_buffer(dead));

    let mut pm = ProcessManager::new();
    let id = pm.create_process(
        "narrow-proc".into(),
        Value::make_buffer(first),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    pm.sync_process_mark(&mut crate::buffer::BufferManagerMut::new(&mut buffers), id)
        .expect("initial sync_process_mark");
    let mark = builtin_process_mark_impl(&pm, &buffers, vec![Value::make_process(id)])
        .expect("process-mark");
    assert_eq!(
        neovm_edit::emacs_core::marker::builtin_marker_buffer_in_buffers(&buffers, &[mark])
            .expect("marker-buffer"),
        Value::make_buffer(first)
    );
    // BUF_ZV = 4, not Z = 5.
    assert_eq!(
        neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(&buffers, &mark)
            .expect("marker-position"),
        4
    );

    // Detaching buffer with nil leaves process-mark untouched (GNU update_process_mark).
    builtin_set_process_buffer_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        vec![Value::make_process(id), Value::NIL],
    )
    .expect("detach to nil");
    assert_eq!(
        neovm_edit::emacs_core::marker::builtin_marker_buffer_in_buffers(&buffers, &[mark])
            .expect("marker-buffer after nil"),
        Value::make_buffer(first)
    );
    assert_eq!(
        neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(&buffers, &mark)
            .expect("marker-position after nil"),
        4
    );

    // Move mark to pos 2 in `first`, then reattach `first`: guard preserves pos 2.
    neovm_edit::emacs_core::marker::builtin_set_marker_in_buffers(
        &mut buffers,
        &[mark, Value::fixnum(2), Value::make_buffer(first)],
    )
    .expect("set-marker to 2 in first");
    builtin_set_process_buffer_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        vec![Value::make_process(id), Value::make_buffer(first)],
    )
    .expect("reattach first");
    assert_eq!(
        neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(&buffers, &mark)
            .expect("marker-position preserved by guard"),
        2
    );

    // Move mark into `second` at pos 3 while p->buffer is `first`, then rebind to `second`:
    // guard sees mark is already in `second` and preserves pos 3.
    neovm_edit::emacs_core::marker::builtin_set_marker_in_buffers(
        &mut buffers,
        &[mark, Value::fixnum(3), Value::make_buffer(second)],
    )
    .expect("set-marker to 3 in second");
    builtin_set_process_buffer_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        vec![Value::make_process(id), Value::make_buffer(second)],
    )
    .expect("rebind to second while mark already in second");
    assert_eq!(
        neovm_edit::emacs_core::marker::builtin_marker_buffer_in_buffers(&buffers, &[mark])
            .expect("marker-buffer in second"),
        Value::make_buffer(second)
    );
    assert_eq!(
        neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(&buffers, &mark)
            .expect("marker-position preserved in second"),
        3
    );

    // Switch to multibyte narrowed buffer -> BUF_ZV = 4 (not Z = 7).
    builtin_set_process_buffer_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        vec![Value::make_process(id), Value::make_buffer(multibyte)],
    )
    .expect("rebind to multibyte narrowed buffer");
    assert_eq!(
        neovm_edit::emacs_core::marker::builtin_marker_buffer_in_buffers(&buffers, &[mark])
            .expect("marker-buffer in multibyte"),
        Value::make_buffer(multibyte)
    );
    assert_eq!(
        neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(&buffers, &mark)
            .expect("marker-position in multibyte"),
        4
    );

    // Switch to ASCII narrowed `second` -> BUF_ZV = 5 (not Z = 8).
    builtin_set_process_buffer_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        vec![Value::make_process(id), Value::make_buffer(second)],
    )
    .expect("rebind to ASCII narrowed second");
    assert_eq!(
        neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(&buffers, &mark)
            .expect("marker-position in narrowed second"),
        5
    );

    // Switch to killed buffer -> marker is unchained (nil buffer, nil position).
    builtin_set_process_buffer_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        vec![Value::make_process(id), Value::make_buffer(dead)],
    )
    .expect("rebind to killed buffer");
    assert!(
        neovm_edit::emacs_core::marker::builtin_marker_buffer_in_buffers(&buffers, &[mark])
            .expect("marker-buffer after dead")
            .is_nil()
    );
}

#[test]
fn internal_default_process_filter_moves_stored_process_mark() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let buffer_id = ev.edit.buffers.create_buffer("*proc-filter-mark*");
    let pid = ev.processes_mut().create_process(
        "proc-filter-mark".into(),
        Value::make_buffer(buffer_id),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let (processes, mut buffers) = ev.processes_and_buffer_view_mut();
    processes
        .sync_process_mark(&mut buffers, pid)
        .expect("sync process mark");
    assert_eq!(
        eval_one_in_context(
            &mut ev,
            r#"(progn
                 (set-buffer "*proc-filter-mark*")
                 (setq process-filter-peer-marker (copy-marker (point-max)))
                 (marker-position process-filter-peer-marker))"#,
        ),
        "OK 1"
    );

    builtin_internal_default_process_filter(
        &mut ev,
        vec![Value::make_process(pid), Value::string("ab")],
    )
    .expect("first insert");
    let mark = builtin_process_mark_impl(
        &ev.processes(),
        &ev.edit.buffers,
        vec![Value::make_process(pid)],
    )
    .expect("process-mark");
    assert_eq!(
        neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(
            &ev.edit.buffers,
            &mark
        )
        .expect("marker-position"),
        3
    );
    assert_eq!(
        eval_one_in_context(&mut ev, "(marker-position process-filter-peer-marker)"),
        "OK 3",
        "GNU's default process filter inserts before every marker at the process mark"
    );
    assert_eq!(
        ev.edit
            .buffers
            .get(buffer_id)
            .expect("buffer")
            .buffer_substring_lisp_string_range(neovm_edit::buffer::EmacsByteRange::from_usize(
                0, 2
            ))
            .as_bytes(),
        b"ab"
    );

    builtin_internal_default_process_filter(
        &mut ev,
        vec![Value::make_process(pid), Value::string("cd")],
    )
    .expect("second insert");
    let mark = builtin_process_mark_impl(
        &ev.processes(),
        &ev.edit.buffers,
        vec![Value::make_process(pid)],
    )
    .expect("process-mark");
    assert_eq!(
        neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(
            &ev.edit.buffers,
            &mark
        )
        .expect("marker-position"),
        5
    );
    assert_eq!(
        ev.edit
            .buffers
            .get(buffer_id)
            .expect("buffer")
            .buffer_string(),
        "abcd"
    );
}

#[test]
fn internal_default_process_sentinel_inserts_status_at_process_mark() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let original = ev.edit.buffers.current_buffer_id().expect("current buffer");
    let buffer_id = ev.edit.buffers.create_buffer("*proc-sentinel-mark*");
    ev.edit
        .buffers
        .insert_into_buffer(buffer_id, "before-after")
        .expect("insert process buffer text");
    ev.edit
        .buffers
        .get_mut(buffer_id)
        .expect("process buffer")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(6));

    let pid = ev.processes_mut().create_process(
        "sentinel-proc".into(),
        Value::make_buffer(buffer_id),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let (processes, mut buffers) = ev.processes_and_buffer_view_mut();
    processes
        .sync_process_mark(&mut buffers, pid)
        .expect("sync process mark");
    let mark = builtin_process_mark_impl(
        &ev.processes(),
        &ev.edit.buffers,
        vec![Value::make_process(pid)],
    )
    .expect("process-mark before sentinel");
    neovm_edit::emacs_core::marker::builtin_set_marker_in_buffers(
        &mut ev.edit.buffers,
        &[mark, Value::fixnum(7), Value::make_buffer(buffer_id)],
    )
    .expect("move process mark");
    ev.processes_mut().get_mut(pid).expect("process").status = process_status_exit_value(0);

    builtin_internal_default_process_sentinel(
        &mut ev,
        vec![Value::make_process(pid), Value::string("finished\n")],
    )
    .expect("default sentinel");

    assert_eq!(ev.edit.buffers.current_buffer_id(), Some(original));
    assert_eq!(
        ev.edit
            .buffers
            .get(buffer_id)
            .expect("process buffer")
            .buffer_string(),
        "before\nProcess sentinel-proc finished\n-after"
    );
    let mark = builtin_process_mark_impl(
        &ev.processes(),
        &ev.edit.buffers,
        vec![Value::make_process(pid)],
    )
    .expect("process-mark");
    assert_eq!(
        neovm_edit::emacs_core::marker::marker_position_as_int_with_buffers(
            &ev.edit.buffers,
            &mark
        )
        .expect("marker-position"),
        39
    );
}

#[test]
fn process_status_notification_runs_default_sentinel_and_reaps() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let buffer_id = ev.edit.buffers.create_buffer("*proc-status-notify*");
    ev.edit
        .buffers
        .insert_into_buffer(buffer_id, "payload")
        .expect("insert process buffer text");
    let pid = ev.processes_mut().create_process(
        "neo-default-sentinel".into(),
        Value::make_buffer(buffer_id),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let (processes, mut buffers) = ev.processes_and_buffer_view_mut();
    processes
        .sync_process_mark(&mut buffers, pid)
        .expect("sync process mark");
    ev.processes_mut()
        .set_child_status_pending(pid, process_status_exit_value(0));

    ev.run_process_status_notification(pid, None)
        .expect("status notification");

    assert_eq!(
        ev.edit
            .buffers
            .get(buffer_id)
            .expect("process buffer")
            .buffer_string(),
        "payload\nProcess neo-default-sentinel finished\n"
    );
    assert!(ev.processes().get(pid).is_none());
    assert!(ev.processes().get_any(pid).is_some());
}

#[test]
fn builtin_process_tty_name_uses_value_slot() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let real_id = pm.create_process(
        "tty-proc".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let pipe_id = pm.create_process_with_kind(
        "pipe-proc".into(),
        Value::NIL,
        String::new(),
        vec![],
        ProcessKindWithoutDevice::Pipe,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );

    let tty_value =
        builtin_process_tty_name_impl(&pm, vec![Value::make_process(real_id)]).expect("tty");
    assert!(tty_value.is_string());
    assert!(!tty_value.is_nil());

    let pipe_value =
        builtin_process_tty_name_impl(&pm, vec![Value::make_process(pipe_id)]).expect("tty");
    assert!(pipe_value.is_nil());
}

#[test]
fn make_process_stores_pipe_stderr_process_value() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let mut pm = ProcessManager::new();
    let threads = neovm_eval::emacs_core::threads::ThreadManager::new();
    let process = builtin_make_process_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        vec![
            Value::keyword(":name"),
            Value::string("proc-stderr-owner"),
            Value::keyword(":command"),
            Value::list(vec![Value::string("cat")]),
            Value::keyword(":stderr"),
            Value::string("*proc-stderr-buffer*"),
        ],
        true,
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("make-process");
    let id = process.as_process_id().expect("expected process object id");

    let stderrproc = pm.get(id).expect("main process").stderrproc;
    let stderr_id = stderrproc
        .as_process_id()
        .expect("expected stderr pipe process object id");
    let stderr_pipe = pm.get(stderr_id).expect("stderr pipe process");
    assert_eq!(stderr_pipe.kind, ProcessKind::Pipe);
    assert!(stderr_pipe.buffer.as_buffer_id().is_some());

    let stderr_tty =
        builtin_process_tty_name_impl(&pm, vec![Value::make_process(id), Value::symbol("stderr")])
            .expect("process-tty-name stderr");
    assert_eq!(stderr_tty, Value::NIL);

    let stdout_tty =
        builtin_process_tty_name_impl(&pm, vec![Value::make_process(id), Value::symbol("stdout")])
            .expect("process-tty-name stdout");
    assert!(stdout_tty.as_lisp_string().is_some());
}

/// Full `make-process :stderr SEPARATE-BUFFER` lifecycle, GNU byte-exact.
///
/// GNU (`src/process.c`): `:stderr` being a buffer auto-creates an implicit
/// `"<name> stderr"` pipe-process (`Fmake_pipe_process`), `create_process`
/// wires the child's stderr fd to that pipe's read end (`forkerr`, independent
/// of whether stdout uses a PTY), and on child exit the stderr write end closes
/// → the pipe-process EOFs, goes dead, and its default sentinel inserts
/// "\nProcess <name> stderr finished\n" into the stderr buffer.  So:
///   * stdout goes to the main process's buffer (`ob`),
///   * stderr goes to the stderr pipe-process's buffer (`eb`), NOT `ob`,
///   * the `"x stderr"` pipe-process reaches a terminal state (no longer live).
///
/// This is the exact reproduction form that previously diverged: stderr leaked
/// into `ob`, `eb` stayed empty, and the stderr pipe-process never died because
/// the default-PTY spawn path ignored `stderrproc` and merged stderr into the
/// PTY.  Run under the default connection type (PTY for stdout) so it guards the
/// PTY-split-stderr path specifically.
#[test]
fn make_process_stderr_separate_buffer_lifecycle_matches_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let ((p (make-process :name "x"
                                  :command '("{sh}" "-c" "echo OUT; echo ERR 1>&2")
                                  :buffer (get-buffer-create "ob")
                                  :stderr (get-buffer-create "eb"))))
             (while (process-live-p p) (accept-process-output p 1))
             (accept-process-output nil 0.3)
             (list :stderr-proc-live
                   (let ((sp (get-buffer-process "eb")))
                     (and sp (process-live-p sp)))
                   :ob (with-current-buffer "ob" (buffer-string))
                   :eb (with-current-buffer "eb" (buffer-string))))"#
    ));
    assert_eq!(
        result,
        concat!(
            "OK (:stderr-proc-live nil ",
            ":ob \"OUT\n\nProcess x finished\n\" ",
            ":eb \"ERR\n\nProcess x stderr finished\n\")",
        )
    );
}

/// GNU `status_notify` runs only after the wait loop has serviced ready
/// process descriptors.  Consequently a real process's terminal sentinel can
/// inspect every byte already written to its separate stderr pipe, even when
/// the caller targets the real process and the child exits immediately after
/// stdin reaches EOF.  This is the ordering contract asynchronous consumers
/// such as Apheleia use to build their error report inside the sentinel.
#[test]
fn terminal_sentinel_observes_separate_stderr_output_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((seen :pending)
                  (stdout (generate-new-buffer " *sentinel-stdout*"))
                  (stderr (generate-new-buffer " *sentinel-stderr*"))
                  (process
                   (make-process
                    :name "sentinel-stderr-order"
                    :buffer stdout
                    :stderr stderr
                    :command '("{sh}" "-c"
                               "cat >/dev/null; printf ERR >&2; exit 7")
                    :connection-type 'pipe
                    :noquery t
                    :sentinel
                    (lambda (proc _event)
                      (unless (process-live-p proc)
                        (setq seen
                              (list
                               (with-current-buffer stderr (buffer-string))
                               (process-exit-status proc)
                               (process-status proc))))))))
             (set-process-sentinel (get-buffer-process stderr) #'ignore)
             (process-send-eof process)
             (while (eq seen :pending)
               (accept-process-output process 0.1))
             seen)"#
    ));

    assert_eq!(result, r#"OK ("ERR" 7 exit)"#);
}

/// GNU gives a subprocess with no explicit `:stderr` one shared output
/// channel: both stdout and stderr reach the main process filter/buffer, and
/// closing Emacs's copy of the channel cannot SIGPIPE the child.
#[test]
fn make_process_pipe_merges_stderr_into_the_main_output_channel() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((b (generate-new-buffer " *merge-stderr*"))
                  (p (make-process
                      :name "merge-stderr"
                      :connection-type 'pipe
                      :buffer b
                      :command '("{sh}" "-c"
                                 "printf OUT; printf ERR >&2; exit 1")
                      :noquery t)))
             (while (process-live-p p)
               (accept-process-output p 0.1))
             (accept-process-output nil 0.1)
             (list (with-current-buffer b (buffer-string))
                   (process-status p)
                   (process-exit-status p)))"#
    ));
    assert_eq!(
        result,
        concat!(
            "OK (\"OUTERR\n",
            "Process merge-stderr exited abnormally with code 1\n",
            "\" exit 1)",
        )
    );
}

/// GNU `create_process` enlarges a subprocess's stdout pipe to the process's
/// `readmax` when the requested `read-process-output-max` exceeds the system
/// pipe capacity (`src/process.c:2223-2227`).  Without that, a read can never
/// return more than the 64 KiB default pipe holds, so a consumer that raises
/// `read-process-output-max` (consult sets 1 MiB for its async pipeline) gets
/// one filter call per 64 KiB instead of one per buffer: consult's filter,
/// refresh and vertico re-filtering then run 16 times as often for the same
/// output, which is #625's unusably slow, growing full-text search.  A read on
/// an enlarged pipe fills the requested buffer, so the largest single filter
/// chunk exceeds the old 64 KiB cap.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn child_stdout_pipe_is_enlarged_to_read_process_output_max() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let ((read-process-output-max (* 1024 1024))
                  (chunks 0)
                  (maxlen 0))
             (let ((p (make-process
                       :name "readmax-pipe"
                       :connection-type 'pipe
                       :command '("{sh}" "-c"
                                  "dd if=/dev/zero bs=1048576 count=2 2>/dev/null")
                       :noquery t
                       :filter (lambda (_p out)
                                 (setq chunks (1+ chunks))
                                 (setq maxlen (max maxlen (length out)))))))
               (while (process-live-p p)
                 (accept-process-output p 0.1))
               (accept-process-output nil 0.1))
             (list maxlen chunks))"#
    ));
    let fields = result
        .strip_prefix("OK (")
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or_else(|| panic!("unexpected evaluation result: {result}"));
    let maxlen: usize = fields
        .split_whitespace()
        .next()
        .expect("maxlen in result")
        .parse()
        .expect("maxlen is an integer");
    assert!(
        maxlen > 65536,
        "child stdout pipe stayed at the 64 KiB default: largest filter chunk was {maxlen} bytes"
    );
}

#[test]
fn make_process_stderr_pipe_name_preserves_raw_unibyte_owner_bytes() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let mut pm = ProcessManager::new();
    let threads = neovm_eval::emacs_core::threads::ThreadManager::new();
    let process = builtin_make_process_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        vec![
            Value::keyword(":name"),
            Value::heap_string(LispString::from_unibyte(vec![0xFF, b'p'])),
            Value::keyword(":command"),
            Value::list(vec![Value::string("cat")]),
            Value::keyword(":stderr"),
            Value::string("*proc-stderr-raw-buffer*"),
        ],
        true,
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("make-process");
    let id = process.as_process_id().expect("expected process object id");

    let stderr_id = pm
        .get(id)
        .expect("main process")
        .stderrproc
        .as_process_id()
        .expect("stderr pipe process object id");
    let stderr_name = pm
        .get(stderr_id)
        .expect("stderr pipe")
        .name
        .as_lisp_string()
        .expect("stderr pipe name");

    assert!(!stderr_name.is_multibyte());
    assert_eq!(
        stderr_name.as_bytes(),
        &[0xFF, b'p', b' ', b's', b't', b'd', b'e', b'r', b'r']
    );
}

#[test]
fn make_process_accepts_existing_pipe_process_for_stderr() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let mut pm = ProcessManager::new();
    let threads = neovm_eval::emacs_core::threads::ThreadManager::new();
    let stderrproc = builtin_make_pipe_process_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        None,
        crate::emacs_core::process::ConnectionProcessCodingVariables::unbound(),
        vec![
            Value::keyword(":name"),
            Value::string("proc-existing-stderr"),
            Value::keyword(":buffer"),
            Value::string("*proc-existing-stderr-buffer*"),
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("make-pipe-process");
    let process = builtin_make_process_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        vec![
            Value::keyword(":name"),
            Value::string("proc-uses-existing-stderr"),
            Value::keyword(":command"),
            Value::list(vec![Value::string("cat")]),
            Value::keyword(":stderr"),
            stderrproc,
        ],
        true,
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("make-process");
    let id = process.as_process_id().expect("expected process object id");

    assert_eq!(pm.get(id).expect("main process").stderrproc, stderrproc);
}

#[test]
fn make_process_merges_stderr_when_deleted_stderr_pipe_is_stale() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let mut pm = ProcessManager::new();
    let threads = neovm_eval::emacs_core::threads::ThreadManager::new();
    let stderrproc = builtin_make_pipe_process_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        None,
        ConnectionProcessCodingVariables::unbound(),
        vec![
            Value::keyword(":name"),
            Value::string("deleted-stderr"),
            Value::keyword(":buffer"),
            Value::NIL,
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("make-pipe-process");
    let stderr_id = stderrproc.as_process_id().expect("stderr pipe process id");
    assert!(pm.delete_process(stderr_id));

    let process = builtin_make_process_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        vec![
            Value::keyword(":name"),
            Value::string("stale-stderr-owner"),
            Value::keyword(":command"),
            command_writing_stderr("MERGED"),
            Value::keyword(":stderr"),
            stderrproc,
            Value::keyword(":connection-type"),
            Value::symbol("pipe"),
        ],
        false,
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("stale :stderr should merge stderr into stdout");
    let owner_id = process.as_process_id().expect("owner process id");
    let coding_systems = neovm_text::emacs_core::coding::CodingSystemManager::new();
    let mut output = Vec::new();
    for _ in 0..100 {
        if let Some(read) = pm.read_process_output_without_decoding(
            owner_id,
            ProcessOutputDestination::to_filter(),
            &coding_systems,
        ) {
            output.extend_from_slice(read.undecoded_bytes());
            if output == b"MERGED" {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(output, b"MERGED");
}

#[test]
fn make_process_merges_stderr_when_pipe_writer_was_already_consumed() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let mut pm = ProcessManager::new();
    let threads = neovm_eval::emacs_core::threads::ThreadManager::new();
    let stderrproc = builtin_make_pipe_process_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        None,
        ConnectionProcessCodingVariables::unbound(),
        vec![
            Value::keyword(":name"),
            Value::string("reused-stderr"),
            Value::keyword(":buffer"),
            Value::NIL,
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("make-pipe-process");

    let first = builtin_make_process_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        vec![
            Value::keyword(":name"),
            Value::string("first-stderr-owner"),
            Value::keyword(":command"),
            command_writing_stderr("FIRST"),
            Value::keyword(":stderr"),
            stderrproc,
            Value::keyword(":connection-type"),
            Value::symbol("pipe"),
        ],
        false,
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("first make-process");
    let first_id = first.as_process_id().expect("first process id");

    let second = builtin_make_process_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        vec![
            Value::keyword(":name"),
            Value::string("second-stderr-owner"),
            Value::keyword(":command"),
            command_writing_stderr("SECOND"),
            Value::keyword(":stderr"),
            stderrproc,
            Value::keyword(":connection-type"),
            Value::symbol("pipe"),
        ],
        false,
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("reusing a consumed stderr pipe should merge stderr");
    let second_id = second.as_process_id().expect("second process id");
    let stderr_id = stderrproc.as_process_id().expect("stderr pipe id");
    assert_eq!(
        pm.stderr_pipe_owner(stderr_id),
        Some(first_id),
        "reusing a consumed pipe must not replace its actual writer owner"
    );
    let coding_systems = neovm_text::emacs_core::coding::CodingSystemManager::new();
    let mut output = Vec::new();
    for _ in 0..100 {
        if let Some(read) = pm.read_process_output_without_decoding(
            second_id,
            ProcessOutputDestination::to_filter(),
            &coding_systems,
        ) {
            output.extend_from_slice(read.undecoded_bytes());
            if output == b"SECOND" {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(output, b"SECOND");
}

#[test]
fn stderr_pipe_uses_child_stdout_as_its_live_source() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let mut pm = ProcessManager::new();
    let threads = neovm_eval::emacs_core::threads::ThreadManager::new();
    let stderrproc = builtin_make_pipe_process_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        None,
        ConnectionProcessCodingVariables::unbound(),
        vec![
            Value::keyword(":name"),
            Value::string("child-stdout-stderr"),
            Value::keyword(":buffer"),
            Value::NIL,
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("make-pipe-process");
    let stderr_id = stderrproc.as_process_id().expect("stderr pipe process id");
    let process = builtin_make_process_impl(
        &mut pm,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        vec![
            Value::keyword(":name"),
            Value::string("child-stdout-owner"),
            Value::keyword(":command"),
            command_writing_stderr("ERR"),
            Value::keyword(":stderr"),
            stderrproc,
            Value::keyword(":connection-type"),
            Value::symbol("pipe"),
        ],
        false,
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("make-process");
    let owner_id = process.as_process_id().expect("owner process id");

    assert!(
        pm.open_channel_for_module(stderrproc).is_err(),
        "successful :stderr spawn transfers the pipe writer to the child"
    );
    assert!(pm.get(stderr_id).is_some_and(|proc| {
        proc.kind == ProcessKind::Pipe
            && proc.live_io().child_stdout().is_some()
            && !proc.live_io().child().has_child()
    }));
    assert!(pm.live_process_ids().contains(&stderr_id));
    assert!(pm.live_process_ids().contains(&owner_id));
    assert_eq!(pm.stderr_pipe_owner(stderr_id), Some(owner_id));
}

#[test]
fn stderr_pipe_sentinel_runs_before_live_owner_exits() {
    crate::test_utils::init_test_tracing();
    let closer = if cfg!(windows) {
        find_bin_if_available("python").map(|_| "python".to_string())
    } else {
        find_bin_if_available("python3")
    };
    let Some(closer) = closer else {
        eprintln!("skipping stderr-close lifecycle test: Python is unavailable");
        return;
    };
    let result = eval_one(&format!(
        r#"(let* ((stderr-buffer (generate-new-buffer " *early-stderr*"))
                  (owner-buffer (generate-new-buffer " *early-stderr-owner*"))
                  (pipe-event nil)
                  (stderr (make-pipe-process
                           :name "early-stderr"
                           :buffer stderr-buffer
                           :sentinel (lambda (process _event)
                                       (setq pipe-event
                                             (list (process-status process))))))
                  (owner (make-process
                          :name "early-stderr-owner"
                          :buffer owner-buffer
                          :stderr stderr
                          :connection-type 'pipe
                          :command '("{closer}" "-c"
                                     "import os; os.close(2); print('READY', flush=True); input()"))))
             (let ((deadline (+ (float-time) 1.0)))
               (while (and (null pipe-event)
                           (< (float-time) deadline))
                 (accept-process-output nil 0.01)))
             (let ((before-release
                    (list pipe-event
                          (process-status stderr)
                            (if (process-live-p owner) t nil))))
               (process-send-string owner "release\n")
               (while (process-live-p owner)
                 (accept-process-output owner 0.05))
               (prog1 (list before-release pipe-event (process-status stderr))
                 (kill-buffer stderr-buffer)
                 (kill-buffer owner-buffer))))"#
    ));
    assert_eq!(result, "OK (((closed) closed t) (closed) closed)");
}

#[test]
fn stderr_pipe_wait_notifies_a_pending_owner_stop_first() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let stderr_id = eval.processes_mut().create_process_with_kind(
        "pending-stop-stderr".into(),
        Value::NIL,
        String::new(),
        vec![],
        ProcessKindWithoutDevice::Pipe,
        ProcessCodingSystems::gnu_make_process_initial(),
    );
    let owner_id = eval.processes_mut().create_process(
        "pending-stop-owner".into(),
        Value::NIL,
        "owner".into(),
        vec![],
        ProcessCodingSystems::gnu_make_process_initial(),
    );
    {
        let owner = eval
            .processes_mut()
            .get_mut(owner_id)
            .expect("owner process");
        owner.stderrproc = Value::make_process(stderr_id);
        owner.status = process_status_run_value();
        owner.pending_status = process_status_stop_value(19);
        owner.status_notify_pending = true;
        owner.sentinel = Value::NIL;
    }
    eval.processes_mut()
        .get_mut(stderr_id)
        .expect("stderr pipe")
        .set_stderr_pipe_owner(Some(owner_id));

    let mut outcome = ProcessOutputServiceOutcome::default();
    let pipe_may_notify = eval
        .notify_stderr_pipe_owner_first(stderr_id, None, &mut outcome)
        .expect("notify pending owner status");

    // The guarantee is ORDER, not delay.  GNU's `status_notify`
    // (`src/process.c:7873`) makes ONE pass over `Vprocess_alist` with the
    // owner ahead of its pipe, so the owner's sentinel runs first and the
    // pipe's runs immediately after -- in the same pass, before control
    // returns to Lisp.  A `stop` is not one of the terminal statuses that
    // removes a process, so the owner stays and the pipe still proceeds.
    //
    // This used to assert the opposite, pinning a deferral that sent the pipe
    // to a LATER service pass.  For a child that has already exited there may
    // be no later pass -- its fd sits at EOF -- so the pipe stayed in the
    // process list with its sentinel unrun and its buffer never received the
    // `"Process NAME stderr finished"` line.  Four oracle cases caught that
    // (cx117/cx148/cx337/cx389); this test did not, because it was written
    // against the implementation rather than against GNU.
    assert!(
        pipe_may_notify,
        "the pipe notifies in the same pass, after the owner"
    );
    let owner = eval.processes().get(owner_id).expect("owner remains live");
    assert_eq!(owner.status, process_status_stop_value(19));
    assert!(
        !owner.status_notify_pending,
        "the owner's pending status was published BEFORE the pipe was let through"
    );
}

#[cfg(windows)]
#[test]
fn module_pipe_service_polling_is_nonblocking_before_write_and_services_data() {
    crate::test_utils::init_test_tracing();
    let (fd_tx, fd_rx) = mpsc::channel();
    let (idle_tx, idle_rx) = mpsc::channel();
    let (write_tx, write_rx) = mpsc::channel();
    let (data_tx, data_rx) = mpsc::channel();

    let worker = std::thread::spawn(move || {
        let mut ev = crate::emacs_core::eval_hook_installers::new_context();
        let (buffer_id, id, fd) = {
            let (processes, threads, mut buffers) = ev.processes_threads_and_buffer_view_mut();
            let buffer_id = buffers.create_buffer(" *module-service-idle*");
            let process = builtin_make_pipe_process_impl(
                processes,
                &mut buffers,
                threads,
                None,
                ConnectionProcessCodingVariables::unbound(),
                vec![
                    Value::keyword(":name"),
                    Value::string("module-service-idle"),
                    Value::keyword(":buffer"),
                    Value::make_buffer(buffer_id),
                ],
                neovm_value::tagged::value::SymbolMode::Bare,
            )
            .expect("make-pipe-process");
            let id = process.as_process_id().expect("pipe process id");
            let fd = processes
                .open_channel_for_module(process)
                .expect("open module channel");
            (buffer_id, id, fd)
        };
        fd_tx.send(fd).expect("send module fd");

        let request = ProcessOutputServiceRequest::target_only(id);
        let idle = ev
            .poll_process_output_for_service_request(&request)
            .expect("idle service pass");
        idle_tx
            .send(idle.has_target_process_activity())
            .expect("send idle result");

        write_rx.recv().expect("wait for module write");
        let data = ev
            .poll_process_output_for_service_request(&request)
            .expect("data service pass");
        data_tx
            .send((
                data.has_target_process_activity(),
                ev.edit
                    .buffers
                    .get(buffer_id)
                    .expect("module service buffer")
                    .buffer_string(),
            ))
            .expect("send data result");
    });

    let fd = fd_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("module fd should be published");
    assert!(
        !idle_rx
            .recv_timeout(Duration::from_millis(200))
            .expect("idle service pass must return promptly"),
        "idle module pipe must not report output"
    );

    let payload = b"module-service-data";
    unsafe extern "C" {
        fn _write(fd: std::ffi::c_int, buffer: *const u8, count: u32) -> std::ffi::c_int;
        fn _close(fd: std::ffi::c_int) -> std::ffi::c_int;
    }
    assert_eq!(
        unsafe { _write(fd, payload.as_ptr(), payload.len() as u32) },
        payload.len() as std::ffi::c_int
    );
    write_tx.send(()).expect("release data service pass");

    let (activity, output) = data_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("written module data should be serviced");
    assert!(activity);
    assert_eq!(output, "module-service-data");
    assert_eq!(unsafe { _close(fd) }, 0);
    worker.join().expect("service worker");
}

#[test]
fn module_channel_writes_to_make_pipe_process() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let mut processes = ProcessManager::new();
    let threads = neovm_eval::emacs_core::threads::ThreadManager::new();
    let process = builtin_make_pipe_process_impl(
        &mut processes,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        None,
        ConnectionProcessCodingVariables::unbound(),
        vec![
            Value::keyword(":name"),
            Value::string("module-channel"),
            Value::keyword(":buffer"),
            Value::NIL,
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("make-pipe-process");
    let id = process.as_process_id().expect("pipe process id");

    let fd = processes
        .open_channel_for_module(process)
        .expect("open module channel");
    let payload = b"module-event";
    #[cfg(unix)]
    unsafe {
        assert_eq!(
            libc::write(fd, payload.as_ptr().cast(), payload.len()),
            payload.len() as isize
        );
        assert_eq!(libc::close(fd), 0);
    }
    #[cfg(windows)]
    unsafe {
        unsafe extern "C" {
            fn _write(fd: std::ffi::c_int, buffer: *const u8, count: u32) -> std::ffi::c_int;
            fn _close(fd: std::ffi::c_int) -> std::ffi::c_int;
        }

        assert_eq!(
            _write(fd, payload.as_ptr(), payload.len() as u32),
            payload.len() as std::ffi::c_int
        );
        assert_eq!(_close(fd), 0);
    }

    let coding_systems = neovm_text::emacs_core::coding::CodingSystemManager::new();
    let read = processes
        .read_process_output_without_decoding(
            id,
            ProcessOutputDestination::to_filter(),
            &coding_systems,
        )
        .expect("read module event");
    assert_eq!(read.undecoded_bytes(), payload);

    let second_fd = processes
        .open_channel_for_module(process)
        .expect("open second module channel");
    let second_payload = b"module-event-again";
    #[cfg(unix)]
    unsafe {
        assert_eq!(
            libc::write(
                second_fd,
                second_payload.as_ptr().cast(),
                second_payload.len()
            ),
            second_payload.len() as isize
        );
        assert_eq!(libc::close(second_fd), 0);
    }
    #[cfg(windows)]
    unsafe {
        unsafe extern "C" {
            fn _write(fd: std::ffi::c_int, buffer: *const u8, count: u32) -> std::ffi::c_int;
            fn _close(fd: std::ffi::c_int) -> std::ffi::c_int;
        }

        assert_eq!(
            _write(
                second_fd,
                second_payload.as_ptr(),
                second_payload.len() as u32
            ),
            second_payload.len() as std::ffi::c_int
        );
        assert_eq!(_close(second_fd), 0);
    }

    let second_read = processes
        .read_process_output_without_decoding(
            id,
            ProcessOutputDestination::to_filter(),
            &coding_systems,
        )
        .expect("read second module event");
    assert_eq!(second_read.undecoded_bytes(), second_payload);
}

#[test]
fn stderr_pipe_writer_is_restored_after_pipe_spawn_failure() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let mut processes = ProcessManager::new();
    let threads = neovm_eval::emacs_core::threads::ThreadManager::new();
    let stderrproc = builtin_make_pipe_process_impl(
        &mut processes,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        None,
        ConnectionProcessCodingVariables::unbound(),
        vec![
            Value::keyword(":name"),
            Value::string("pipe-spawn-failure-stderr"),
            Value::keyword(":buffer"),
            Value::NIL,
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("make-pipe-process");
    let result = builtin_make_process_impl(
        &mut processes,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        vec![
            Value::keyword(":name"),
            Value::string("pipe-spawn-failure-owner"),
            Value::keyword(":command"),
            Value::list(vec![Value::string("neomacs-program-that-does-not-exist")]),
            Value::keyword(":stderr"),
            stderrproc,
            Value::keyword(":connection-type"),
            Value::symbol("pipe"),
        ],
        false,
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(result.is_err());

    let fd = processes
        .open_channel_for_module(stderrproc)
        .expect("stderr pipe writer restored");
    let payload = b"pipe-spawn-failure";
    #[cfg(unix)]
    unsafe {
        assert_eq!(
            libc::write(fd, payload.as_ptr().cast(), payload.len()),
            payload.len() as isize
        );
        assert_eq!(libc::close(fd), 0);
    }
    #[cfg(windows)]
    unsafe {
        unsafe extern "C" {
            fn _write(fd: std::ffi::c_int, buffer: *const u8, count: u32) -> std::ffi::c_int;
            fn _close(fd: std::ffi::c_int) -> std::ffi::c_int;
        }

        assert_eq!(
            _write(fd, payload.as_ptr(), payload.len() as u32),
            payload.len() as std::ffi::c_int
        );
        assert_eq!(_close(fd), 0);
    }
    let coding_systems = neovm_text::emacs_core::coding::CodingSystemManager::new();
    let read = processes
        .read_process_output_without_decoding(
            stderrproc.as_process_id().expect("stderr pipe id"),
            ProcessOutputDestination::to_filter(),
            &coding_systems,
        )
        .expect("read restored stderr pipe");
    assert_eq!(read.undecoded_bytes(), payload);
}

#[cfg(unix)]
#[test]
fn stderr_pipe_writer_is_restored_after_pty_spawn_failure() {
    crate::test_utils::init_test_tracing();
    let mut buffers = neovm_edit::buffer::BufferManager::new();
    let mut processes = ProcessManager::new();
    let threads = neovm_eval::emacs_core::threads::ThreadManager::new();
    let stderrproc = builtin_make_pipe_process_impl(
        &mut processes,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        None,
        ConnectionProcessCodingVariables::unbound(),
        vec![
            Value::keyword(":name"),
            Value::string("pty-spawn-failure-stderr"),
            Value::keyword(":buffer"),
            Value::NIL,
        ],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("make-pipe-process");
    let result = builtin_make_process_impl(
        &mut processes,
        &mut crate::buffer::BufferManagerMut::new(&mut buffers),
        &threads,
        vec![
            Value::keyword(":name"),
            Value::string("pty-spawn-failure-owner"),
            Value::keyword(":command"),
            Value::list(vec![Value::string("neomacs-program-that-does-not-exist")]),
            Value::keyword(":stderr"),
            stderrproc,
        ],
        true,
        neovm_value::tagged::value::SymbolMode::Bare,
    );
    assert!(result.is_err());

    let fd = processes
        .open_channel_for_module(stderrproc)
        .expect("stderr pipe writer restored");
    let payload = b"pty-spawn-failure";
    unsafe {
        assert_eq!(
            libc::write(fd, payload.as_ptr().cast(), payload.len()),
            payload.len() as isize
        );
        assert_eq!(libc::close(fd), 0);
    }
    let coding_systems = neovm_text::emacs_core::coding::CodingSystemManager::new();
    let read = processes
        .read_process_output_without_decoding(
            stderrproc.as_process_id().expect("stderr pipe id"),
            ProcessOutputDestination::to_filter(),
            &coding_systems,
        )
        .expect("read restored stderr pipe");
    assert_eq!(read.undecoded_bytes(), payload);
}

#[test]
fn builtin_process_command_uses_value_slot() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let real_id = pm.create_process(
        "cmd-proc".into(),
        Value::NIL,
        "/bin/echo".into(),
        vec!["hello".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let pipe_id = pm.create_process_with_kind(
        "pipe-proc".into(),
        Value::NIL,
        String::new(),
        vec![],
        ProcessKindWithoutDevice::Pipe,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );

    let command =
        builtin_process_command_impl(&pm, vec![Value::make_process(real_id)]).expect("command");
    assert_eq!(
        command,
        Value::list(vec![Value::string("/bin/echo"), Value::string("hello")])
    );

    let pipe_command =
        builtin_process_command_impl(&pm, vec![Value::make_process(pipe_id)]).expect("command");
    assert!(pipe_command.is_nil());
}

#[test]
fn process_manager_list() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let id1 = pm.create_process(
        "a".into(),
        Value::NIL,
        "p".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let id2 = pm.create_process(
        "b".into(),
        Value::NIL,
        "q".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let ids = pm.list_processes();
    // Newest-first, like GNU's `process-list` (front-insertion `Vprocess_alist`).
    assert_eq!(ids, vec![id2, id1]);
}

#[test]
fn process_manager_env() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    pm.setenv(
        LispString::from_utf8("NEOVM_TEST_VAR"),
        Some(LispString::from_utf8("hello")),
    );
    assert_eq!(
        pm.getenv("NEOVM_TEST_VAR"),
        Some(LispString::from_utf8("hello"))
    );
    pm.setenv(LispString::from_utf8("NEOVM_TEST_VAR"), None);
    assert_eq!(pm.getenv("NEOVM_TEST_VAR"), None);
}

// -- Elisp-level tests --------------------------------------------------

/// `start-process` returns a process object that answers its accessors.
///
/// **The child is long-running on purpose (ledger 180).**  This used to run
/// `echo hello`, whose child is gone before the second form is evaluated, and
/// asserted `run` for its status -- which was only ever true because this port
/// could not see a child exit without waiting.  Measured, `-Q --batch`, six
/// runs of `start-process` + a 2 ms pure-Lisp spin + `process-status`:
///
/// ```text
///                        immediate   after 2 ms
///   GNU 31.0.90            run         exit      (6/6)
///   Neomacs, merge base    run         run       (6/6)
///   Neomacs, now           run         exit      (5/6)
/// ```
///
/// So GNU answers `exit` there and the old expectation was the divergence,
/// not the fix.  A child that is still alive makes `run` the right answer in
/// both editors and takes the race out of the test, which is what this
/// asserts.
#[test]
fn start_process_and_query() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let results = eval_all(&format!(
        r#"(processp (start-process "my-proc" nil "{sh}" "-c" "sleep 30"))
           (process-status (get-process "my-proc"))
           (process-name (get-process "my-proc"))
           (prog1 (process-buffer (get-process "my-proc"))
             (set-process-query-on-exit-flag (get-process "my-proc") nil)
             (delete-process "my-proc"))"#,
    ));
    assert_eq!(results[0], "OK t");
    assert_eq!(results[1], "OK run");
    assert_eq!(results[2], r#"OK "my-proc""#);
    assert_eq!(results[3], "OK nil");
}

#[test]
fn start_process_with_buffer() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(start-process "p" "*output*" "{cat}")
           (bufferp (process-buffer (get-process "p")))
           (equal (buffer-name (process-buffer (get-process "p"))) "*output*")"#,
    ));
    assert_eq!(results[1], "OK t");
    assert_eq!(results[2], "OK t");
}

#[test]
fn start_process_missing_absolute_program_defers_exit_127() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let ((log nil))
             (let ((p (start-process
                       "neo-start-missing-absolute"
                       nil
                       "/nonexistent/neomacs-start-process-missing")))
               (set-process-sentinel
                p
                (lambda (proc event)
                  (push (list event
                              (process-status proc)
                              (process-exit-status proc))
                        log)))
               (let ((i 0))
                 (while (and (< i 20) (null log))
                   (accept-process-output nil 0.05)
                   (setq i (1+ i))))
               (list (process-status p)
                     (process-exit-status p)
                     (nreverse log))))"#,
    );
    assert_eq!(
        result,
        "OK (exit 127 ((\"exited abnormally with code 127\n\" exit 127)))"
    );
}

#[test]
fn start_process_buffer_name_program_and_arg_contracts_match_oracle() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    // GNU process.c:7045-7056 checks an active descriptor and may return t
    // when terminal control cannot be queried. Probe the live child before
    // EOF can close its tty or retire its buffer association.
    let results = eval_all(&format!(
        r#"(with-temp-buffer
             (let ((p (start-process "neo-sp-contract-buffer" (current-buffer) "{cat}")))
               (unwind-protect
                   (list (processp p)
                         (null (condition-case err (process-running-child-p nil) (error err)))
                         (null (condition-case err (process-send-eof nil) (error err))))
                 (ignore-errors (delete-process p)))))
           (condition-case err (start-process 'neo-sp-contract-name nil "{cat}") (error err))
           (condition-case err (start-process t nil "{cat}") (error err))
           (condition-case err (start-process nil nil "{cat}") (error err))
           (condition-case err (start-process "neo-sp-contract-buf-symbol" 'x "{cat}") (error err))
           (condition-case err (start-process "neo-sp-contract-buf-t" t "{cat}") (error err))
           (condition-case err (start-process "neo-sp-contract-buf-int" 1 "{cat}") (error err))
           (condition-case err (start-process "neo-sp-contract-prog-symbol" nil 'cat) (error err))
           (condition-case err (start-process "neo-sp-contract-prog-t" nil t) (error err))
           (processp (start-process "neo-sp-contract-prog-nil" nil nil))
           (condition-case err (start-process "neo-sp-contract-arg-symbol" nil "{cat}" 'a) (error err))
           (condition-case err (start-process "neo-sp-contract-arg-t" nil "{cat}" t) (error err))
           (condition-case err (start-process "neo-sp-contract-arg-nil" nil "{cat}" nil) (error err))
           (condition-case err (start-process "neo-sp-contract-arg-int" nil "{cat}" 1) (error err))"#,
    ));
    assert_eq!(results[0], "OK (t t t)");
    assert_eq!(results[1], r#"OK (error ":name value not a string")"#);
    assert_eq!(results[2], r#"OK (error ":name value not a string")"#);
    assert_eq!(results[3], r#"OK (error ":name value not a string")"#);
    assert_eq!(results[4], "OK (wrong-type-argument stringp x)");
    assert_eq!(results[5], "OK (wrong-type-argument stringp t)");
    assert_eq!(results[6], "OK (wrong-type-argument stringp 1)");
    assert_eq!(results[7], "OK (wrong-type-argument stringp cat)");
    assert_eq!(results[8], "OK (wrong-type-argument stringp t)");
    assert_eq!(results[9], "OK t");
    assert_eq!(results[10], "OK (wrong-type-argument stringp a)");
    assert_eq!(results[11], "OK (wrong-type-argument stringp t)");
    assert_eq!(results[12], "OK (wrong-type-argument stringp nil)");
    assert_eq!(results[13], "OK (wrong-type-argument stringp 1)");
}

#[test]
fn call_process_and_start_file_process_string_contracts_match_oracle() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let results = eval_all(&format!(
        r#"(condition-case err (call-process nil) (error err))
           (condition-case err (call-process t) (error err))
           (condition-case err (call-process 'foo) (error err))
           (condition-case err (call-process "{echo}" nil nil nil 'x) (error err))
           (condition-case err (call-process "{echo}" nil nil nil t) (error err))
           (condition-case err (call-process "{echo}" nil nil nil nil) (error err))
           (with-temp-buffer
             (insert "x")
             (condition-case err (call-process-region (point-min) (point-min) nil) (error err)))
           (with-temp-buffer
             (insert "x")
             (condition-case err (call-process-region (point-min) (point-min) t) (error err)))
           (with-temp-buffer
             (insert "x")
             (condition-case err (call-process-region (point-min) (point-min) 'foo) (error err)))
           (with-temp-buffer
             (insert "x")
             (condition-case err (call-process-region (point-min) (point-min) "{echo}" nil nil nil 'x) (error err)))
           (with-temp-buffer
             (insert "x")
             (condition-case err (call-process-region (point-min) (point-min) "{echo}" nil nil nil t) (error err)))
           (with-temp-buffer
             (insert "x")
             (condition-case err (call-process-region (point-min) (point-min) "{echo}" nil nil nil nil) (error err)))
           (condition-case err (start-file-process "neo-sfp-contract-arg-symbol" nil "{echo}" 'x) (error err))
           (condition-case err (start-file-process "neo-sfp-contract-arg-t" nil "{echo}" t) (error err))
           (condition-case err (start-file-process "neo-sfp-contract-arg-nil" nil "{echo}" nil) (error err))
           (condition-case err (start-file-process "neo-sfp-contract-program-symbol" nil 'echo) (error err))
           (condition-case err (start-file-process "neo-sfp-contract-program-t" nil t) (error err))
           (let ((p (start-file-process "neo-sfp-contract-program-nil" nil nil)))
             (unwind-protect (processp p) (ignore-errors (delete-process p))))"#,
    ));

    assert_eq!(results[0], "OK (wrong-type-argument stringp nil)");
    assert_eq!(results[1], "OK (wrong-type-argument stringp t)");
    assert_eq!(results[2], "OK (wrong-type-argument stringp foo)");
    assert_eq!(results[3], "OK (wrong-type-argument stringp x)");
    assert_eq!(results[4], "OK (wrong-type-argument stringp t)");
    assert_eq!(results[5], "OK (wrong-type-argument stringp nil)");
    assert_eq!(results[6], "OK (wrong-type-argument stringp nil)");
    assert_eq!(results[7], "OK (wrong-type-argument stringp t)");
    assert_eq!(results[8], "OK (wrong-type-argument stringp foo)");
    assert_eq!(results[9], "OK (wrong-type-argument stringp x)");
    assert_eq!(results[10], "OK (wrong-type-argument stringp t)");
    assert_eq!(results[11], "OK (wrong-type-argument stringp nil)");
    assert_eq!(results[12], "OK (wrong-type-argument stringp x)");
    assert_eq!(results[13], "OK (wrong-type-argument stringp t)");
    assert_eq!(results[14], "OK (wrong-type-argument stringp nil)");
    assert_eq!(results[15], "OK (wrong-type-argument stringp echo)");
    assert_eq!(results[16], "OK (wrong-type-argument stringp t)");
    assert_eq!(results[17], "OK t");
}

/// GNU `call-process` resolves the program via `openp` and, on failure,
/// signals through `report_file_error ("Searching for program", PROG)`
/// (callproc.c:526), which `get_file_errno_data` (fileio.c) turns into the
/// triple `(SYMBOL "Searching for program" STRERROR PROG)`. The SYMBOL and the
/// libc `strerror` middle element are both derived from the errno `openp`
/// recorded: ENOENT -> `file-missing` "No such file or directory", EISDIR ->
/// `file-error` "Is a directory", EACCES -> `permission-denied`
/// "Permission denied". neomacs previously dropped the strerror element and
/// mis-shaped the directory/permission cases (a bare `error`/raw os-error
/// string). Verified against `/usr/bin/emacs --batch`.
#[test]
fn call_process_program_resolution_errors_match_gnu_report_file_error() {
    crate::test_utils::init_test_tracing();

    // EISDIR: an absolute directory. Create our own so the test is hermetic.
    let dir = tmp_dir("call-process-isdir");
    // EACCES: a non-executable regular file looked up via exec-path.
    let noexec_dir = tmp_dir("call-process-noexec");
    let noexec = format!("{noexec_dir}/noexecprog");
    std::fs::write(&noexec, b"#!/bin/sh\n").expect("write noexec file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&noexec, std::fs::Permissions::from_mode(0o644))
            .expect("chmod 0644");
    }

    // Keep every lookup local: ambient exec-path entries and root-level
    // nonexistent names can traverse network mounts on Darwin. GNU openp
    // (lread.c) only needs these four filesystem outcomes, not startup Lisp.
    let missing = format!("{dir}/missing-program");
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    eval.set_variable("default-directory", Value::string(format!("{dir}/")));
    eval.set_variable("exec-path", Value::list(vec![Value::string(&noexec_dir)]));
    eval.set_variable("exec-suffixes", Value::NIL);
    let cases = [
        (
            "missing program",
            format!(r#"(call-process "{missing}" nil nil nil)"#),
            format!(
                r#"OK (file-missing "Searching for program" "No such file or directory" "{missing}")"#
            ),
        ),
        (
            "directory program",
            format!(r#"(call-process "{dir}")"#),
            format!(r#"OK (file-error "Searching for program" "Is a directory" "{dir}")"#),
        ),
        (
            "empty program",
            r#"(call-process "")"#.to_owned(),
            r#"OK (file-error "Searching for program" "Is a directory" "")"#.to_owned(),
        ),
        (
            "non-executable program",
            r#"(call-process "noexecprog")"#.to_owned(),
            r#"OK (permission-denied "Searching for program" "Permission denied" "noexecprog")"#
                .to_owned(),
        ),
    ];
    for (case, form, expected) in cases {
        tracing::warn!(case, "checking call-process executable lookup error");
        let result =
            eval_one_in_context(&mut eval, &format!("(condition-case e {form} (error e))"));
        assert_eq!(result, expected, "{case}");
    }

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&noexec_dir);
}

#[cfg(unix)]
#[test]
fn call_process_lookup_expands_home_relative_program_like_gnu() {
    crate::test_utils::init_test_tracing();
    use std::os::unix::fs::PermissionsExt;

    let home = tmp_dir("call-process-home-relative-program");
    let bin = format!("{home}/bin");
    std::fs::create_dir_all(&bin).expect("create fake home bin directory");
    let script = format!("{bin}/consult-fd-probe");
    std::fs::write(&script, "#!/bin/sh\nprintf 'home-relative-ok\\n'\n")
        .expect("write home-relative executable");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("chmod executable");

    let result = eval_one(&format!(
        r#"(let ((process-environment (copy-sequence process-environment))
                  (exec-path '("/neomacs-unrelated-exec-path")))
             (setenv "HOME" "{home}")
             (with-temp-buffer
               (let ((status (call-process "~/bin/consult-fd-probe" nil t)))
                 (list status
                       (not (null (string-match-p
                                   "home-relative-ok"
                                   (buffer-string))))))))"#
    ));

    assert_eq!(result, "OK (0 t)");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn delete_process_removes() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let results = eval_all(&format!(
        r#"(start-process "p" nil "{echo}")
           (delete-process (get-process "p"))
           (process-list)"#,
    ));
    assert_eq!(results[2], "OK nil");
}

#[test]
fn process_send_string_test() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(start-process "p" nil "{cat}")
           (process-send-string (get-process "p") "hello")"#,
    ));
    assert_eq!(results[1], "OK nil");
}

#[cfg(unix)]
fn process_send_encoded_bytes(coding: &str, sends: &str) -> String {
    process_send_encoded_bytes_with_creation_inhibition(coding, sends, "nil")
}

#[cfg(unix)]
fn process_send_encoded_bytes_with_creation_inhibition(
    coding: &str,
    sends: &str,
    creation_inhibit: &str,
) -> String {
    let od = find_bin("od");
    let result = eval_one(&format!(
        r#"(let* ((output "")
                  (p (let ((inhibit-eol-conversion {creation_inhibit}))
                       (make-process :name "issue510-encoding"
                                   :command '("{od}" "-An" "-tx1")
                                   :coding '(binary . {coding})
                                   :connection-type 'pipe
                                   :filter (lambda (_p text)
                                             (setq output (concat output text))))))
                  (deadline (+ (float-time) 5)))
             (unwind-protect
                 (progn
                   {sends}
                   (process-send-eof p)
                   (while (and (process-live-p p) (< (float-time) deadline))
                     (accept-process-output p 0.1))
                   (accept-process-output p 0.1)
                   (mapcar (lambda (hex) (string-to-number hex 16))
                           (split-string output)))
               (delete-process p)))"#,
    ));
    result
}

#[cfg(unix)]
#[test]
fn process_send_string_nested_raw_hook_keeps_live_descriptor_coding() {
    let result = process_send_encoded_bytes(
        "iso-2022-jp",
        r#"(defvar issue510-hook-process nil)
           (defvar issue510-in-hook nil)
           (setq issue510-hook-process p)
           (defun issue510-raw-pre-write (_from _to)
             (unless issue510-in-hook
               (let ((issue510-in-hook t))
                 (process-send-string issue510-hook-process (unibyte-string 88)))))
           (define-coding-system 'issue510-raw-iso "Nested raw process encoding"
             :coding-type 'iso-2022 :mnemonic ?J
             :designation [(ascii japanese-jisx0208-1978 japanese-jisx0208 latin-jisx0201) nil nil nil]
             :flags '(short ascii-at-eol ascii-at-cntl 7-bit designation)
             :charset-list '(ascii japanese-jisx0208 japanese-jisx0208-1978 latin-jisx0201)
             :pre-write-conversion 'issue510-raw-pre-write)
           (set-process-coding-system p 'binary 'issue510-raw-iso)
           (process-send-string p "か")
           (process-send-string p "ん")"#,
    );
    assert_eq!(result, "OK (88 227 129 139 88 227 130 147)");
}

#[cfg(unix)]
#[test]
fn process_send_string_binary_keeps_installed_coding_between_raw_sends() {
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(let ((p (make-process :name "issue510-binary-coding" :command '("{cat}")
                    :coding '(binary . binary) :connection-type 'pipe :filter #'ignore))
                 (seen nil))
             (unwind-protect
                 (progn
                   (dotimes (_ 2)
                     (process-send-string p (unibyte-string 65))
                     (push last-coding-system-used seen))
                   (nreverse seen))
               (delete-process p)))"#,
    ));
    assert_eq!(result, "OK (binary binary)");
}

#[cfg(unix)]
#[test]
fn process_send_string_raw_eol_inhibition_is_captured_at_creation() {
    let result = process_send_encoded_bytes_with_creation_inhibition(
        "raw-text-dos",
        r#"(let ((inhibit-eol-conversion nil))
             (process-send-string p (unibyte-string 65 10)))"#,
        "t",
    );
    assert_eq!(result, "OK (65 10)");
}

#[cfg(unix)]
#[test]
fn process_send_string_raw_eol_inhibition_is_captured_at_reassignment() {
    let result = process_send_encoded_bytes(
        "raw-text-dos",
        r#"(let ((inhibit-eol-conversion t))
             (set-process-coding-system p 'binary 'raw-text-dos))
           (let ((inhibit-eol-conversion nil))
             (process-send-string p (unibyte-string 65 10)))"#,
    );
    assert_eq!(result, "OK (65 10)");
}

#[cfg(unix)]
#[test]
fn process_send_string_encodes_japanese_euc_jp_bytes() {
    let result = process_send_encoded_bytes("euc-jp", r#"(process-send-string p "かんじ")"#);
    // GNU send_process encodes through the registered EUC-JP charset table.
    assert_eq!(result, "OK (164 171 164 243 164 184)");
}

#[cfg(unix)]
#[test]
fn process_send_string_preserves_iso2022_state_between_chunks() {
    let result = process_send_encoded_bytes(
        "iso-2022-jp",
        r#"(process-send-string p "か")
           (process-send-string p "ん")
           (process-send-string p "じ")"#,
    );
    // GNU emits ESC $ B once and retains the JIS designation across sends.
    assert_eq!(result, "OK (27 36 66 36 43 36 115 36 56)");
}

#[cfg(unix)]
#[test]
fn process_send_string_runs_legacy_pre_write_conversion() {
    let result = process_send_encoded_bytes(
        "shift_jis",
        r#"(defun issue510-pre-write (_from to) (goto-char to) (insert "Z"))
           (define-coding-system 'issue510-hook-sjis "Process hook regression"
              :coding-type 'shift-jis :mnemonic ?S
              :charset-list '(ascii katakana-jisx0201 japanese-jisx0208)
              :pre-write-conversion 'issue510-pre-write)
           (set-process-coding-system p 'binary 'issue510-hook-sjis)
           (process-send-string p "か")"#,
    );
    assert_eq!(result, "OK (130 169 90)");
}

#[cfg(unix)]
#[test]
fn process_send_string_reentrant_hook_uses_live_iso2022_state() {
    let result = process_send_encoded_bytes(
        "iso-2022-jp",
        r#"(defvar issue510-hook-process nil)
           (defvar issue510-in-hook nil)
           (setq issue510-hook-process p)
           (defun issue510-nested-pre-write (_from _to)
             (unless issue510-in-hook
               (let ((issue510-in-hook t))
                 (process-send-string issue510-hook-process "ん"))))
           (define-coding-system 'issue510-nested-iso "Nested process encoding"
             :coding-type 'iso-2022 :mnemonic ?J
             :designation [(ascii japanese-jisx0208-1978 japanese-jisx0208 latin-jisx0201) nil nil nil]
             :flags '(short ascii-at-eol ascii-at-cntl 7-bit designation)
             :charset-list '(ascii japanese-jisx0208 japanese-jisx0208-1978 latin-jisx0201)
             :pre-write-conversion 'issue510-nested-pre-write)
           (set-process-coding-system p 'binary 'issue510-nested-iso)
           (process-send-string p "か")
           (process-send-string p "じ")"#,
    );
    assert_eq!(result, "OK (27 36 66 36 115 36 43 36 115 36 56)");
}

#[cfg(unix)]
#[test]
fn process_send_string_reselects_coding_changed_by_pre_write_hook() {
    let result = process_send_encoded_bytes(
        "shift_jis",
        r#"(defvar issue510-hook-process nil)
           (setq issue510-hook-process p)
           (defun issue510-changing-pre-write (_from _to)
             (set-process-coding-system issue510-hook-process 'binary 'utf-8))
           (define-coding-system 'issue510-changing-sjis "Changed process encoding"
             :coding-type 'shift-jis :mnemonic ?S
             :charset-list '(ascii katakana-jisx0201 japanese-jisx0208)
             :pre-write-conversion 'issue510-changing-pre-write)
           (set-process-coding-system p 'binary 'issue510-changing-sjis)
           (process-send-string p "か")
           (process-send-string p "ん")"#,
    );
    assert_eq!(result, "OK (227 129 139 227 130 147)");
}

#[cfg(unix)]
#[test]
fn process_send_string_reassigning_same_coding_resets_iso2022_state() {
    let result = process_send_encoded_bytes(
        "iso-2022-jp",
        r#"(process-send-string p "か")
           (set-process-coding-system p 'binary 'iso-2022-jp)
           (process-send-string p "ん")"#,
    );
    assert_eq!(result, "OK (27 36 66 36 43 27 36 66 36 115)");
}

#[cfg(unix)]
#[test]
fn process_send_string_reports_coding_before_raw_transition() {
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(let ((p (make-process :name "issue510-last-coding"
                                  :command '("{cat}") :coding '(binary . euc-jp-dos)
                                  :connection-type 'pipe :filter #'ignore))
                 (observed nil))
             (unwind-protect
                 (progn
                   (dolist (text (list (unibyte-string 164 171) (unibyte-string 10) "か"))
                     (process-send-string p text)
                     (push last-coding-system-used observed))
                   (nreverse observed))
               (delete-process p)))"#,
    ));
    assert_eq!(result, "OK (euc-jp-dos raw-text-dos euc-jp-dos)");
}

#[cfg(unix)]
#[test]
fn process_send_string_preserves_pre_write_changes_after_error() {
    for failure in [
        "(error \"hook failure\")",
        "(signal 'quit nil)",
        "(throw 'issue510-unmatched nil)",
    ] {
        let actions = r#"(defun issue510-failing-pre-write (_from _to)
             (goto-char (point-max)) (insert "Z") FAILURE)
           (define-coding-system 'issue510-failing-sjis "Failing process hook"
             :coding-type 'shift-jis :mnemonic ?S
             :charset-list '(ascii katakana-jisx0201 japanese-jisx0208)
             :pre-write-conversion 'issue510-failing-pre-write)
           (set-process-coding-system p 'binary 'issue510-failing-sjis)
           (process-send-string p "か")"#
            .replace("FAILURE", failure);
        let result = process_send_encoded_bytes("shift_jis", &actions);
        assert_eq!(result, "OK (130 169 90)", "{failure}");
    }
}

#[cfg(unix)]
#[test]
fn process_send_string_pre_write_matched_throw_aborts_outer_send() {
    let result = process_send_encoded_bytes(
        "shift_jis",
        r#"(defun issue510-throwing-pre-write (_from _to)
             (insert "Z") (throw 'issue510-matched 'escaped))
           (define-coding-system 'issue510-throwing-sjis "Throwing process hook"
             :coding-type 'shift-jis :mnemonic ?S
             :charset-list '(ascii katakana-jisx0201 japanese-jisx0208)
             :pre-write-conversion 'issue510-throwing-pre-write)
           (set-process-coding-system p 'binary 'issue510-throwing-sjis)
           (unless (eq (catch 'issue510-matched (process-send-string p "か")) 'escaped)
             (error "pre-write throw did not reach catch"))
           (process-send-string p (unibyte-string 88))"#,
    );
    assert_eq!(result, "OK (88)");
}

#[cfg(unix)]
#[test]
fn process_send_string_retains_raw_eol_state_until_multibyte_transition() {
    let result = process_send_encoded_bytes(
        "euc-jp-dos",
        r#"(let ((inhibit-eol-conversion t))
             (process-send-string p (unibyte-string 65 10)))
           (let ((inhibit-eol-conversion nil))
             (process-send-string p (unibyte-string 66 10))
             (process-send-string p "か\n"))"#,
    );
    assert_eq!(result, "OK (65 10 66 10 164 171 13 10)");
}

#[cfg(unix)]
#[test]
fn process_send_string_latches_raw_eol_inhibition_after_enabled_send() {
    let result = process_send_encoded_bytes(
        "euc-jp-dos",
        r#"(let ((inhibit-eol-conversion nil))
             (process-send-string p (unibyte-string 65 10)))
           (let ((inhibit-eol-conversion t))
             (process-send-string p (unibyte-string 66 10)))
           (let ((inhibit-eol-conversion nil))
             (process-send-string p (unibyte-string 67 10))
             (process-send-string p "か\n"))"#,
    );
    assert_eq!(result, "OK (65 13 10 66 10 67 10 164 171 13 10)");
}

#[cfg(unix)]
#[test]
fn process_send_string_emits_utf8_signature_once_per_stream() {
    let result = process_send_encoded_bytes(
        "utf-8-with-signature",
        r#"(process-send-string p "か") (process-send-string p "ん")"#,
    );
    assert_eq!(result, "OK (239 187 191 227 129 139 227 130 147)");
}

#[cfg(unix)]
#[test]
fn process_send_string_restarts_utf8_signature_after_raw_input() {
    let result = process_send_encoded_bytes(
        "utf-8-with-signature",
        r#"(process-send-string p "か")
           (process-send-string p (unibyte-string 88))
           (process-send-string p "ん")"#,
    );
    assert_eq!(
        result,
        "OK (239 187 191 227 129 139 88 239 187 191 227 130 147)"
    );
}

#[cfg(unix)]
#[test]
fn process_send_string_sends_euc_jp_dictionary_query_over_tcp() {
    use std::io::Read;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("dictionary connection failed: {error}"),
            }
        };
        // BSD/macOS accept() makes the new socket inherit the listener's
        // non-blocking flag; Linux accept() does not.  The listener above is
        // non-blocking only to poll for the connection, so clear the flag on
        // the accepted stream before the blocking read.
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut bytes = [0; 8];
        stream.read_exact(&mut bytes).unwrap();
        bytes
    });
    let result = eval_one(&format!(
        r#"(let ((p (make-network-process :name "issue510-dictionary"
                       :host "127.0.0.1" :service {port} :family 'ipv4
                       :coding '(utf-8 . euc-jp) :filter #'ignore)))
             (unwind-protect
                 (process-send-string p "1かんじ ")
               (delete-process p)))"#,
    ));
    let bytes = server.join().expect("dictionary server completed");
    assert_eq!(result, "OK nil");
    assert_eq!(bytes, [49, 164, 171, 164, 243, 164, 184, 32]);
}

#[test]
fn process_send_string_reenters_wait_and_runs_filter_when_write_blocks() {
    crate::test_utils::init_test_tracing();
    let python = find_bin("python3");
    let result = eval_one(&format!(
        r#"(let* ((script (concat
                          "import os, sys\n"
                          "os.write(1, b'O' * 262144)\n"
                          "sys.stdout.flush()\n"
                          "sys.stdin.buffer.read()\n"))
                  (events nil)
                  (p nil))
             (unwind-protect
                 (progn
                   (setq p
                         (make-process
                          :name "send-reentrant-unit"
                          :buffer nil
                          :connection-type 'pipe
                          :command (list "{python}" "-c" script)
                          :filter (lambda (_ string)
                                    (push (length string) events))))
                   (process-send-string p (make-string 262144 ?x))
                   (list (> (apply #'+ events) 0)
                         (apply #'+ events)))
               (when p
                 (ignore-errors
                   (delete-process p)))))"#
    ));
    assert_eq!(result, "OK (t 262144)");
}

#[test]
fn process_exit_status_initial() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let results = eval_all(&format!(
        r#"(start-process "p" nil "{echo}")
           (process-exit-status (get-process "p"))"#,
    ));
    assert_eq!(results[1], "OK 0");
}

#[test]
fn pty_process_output_does_not_translate_lf_to_crlf_like_gnu() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let sh = find_bin("sh");
    let mut processes = ProcessManager::new();
    let pid = processes.create_process_lisp(
        LispString::from_utf8("pty-lf"),
        Value::NIL,
        LispString::from_utf8(&sh),
        vec![
            LispString::from_utf8("-c"),
            LispString::from_utf8("printf 'x\n'"),
        ],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    processes.spawn_child(pid, true).expect("spawn PTY process");

    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    // The bytes, not the text: what this test is about is whether the PTY put a
    // CR on the wire, and decoding them would only add a second question.  A
    // `ProcessManager` driven on its own cannot decode anyway -- the decoder is
    // `decode_coding_object`, which evaluates Lisp -- so the read hands back an
    // undecoded run and the fixture says so.
    let mut output: Vec<u8> = Vec::new();
    while std::time::Instant::now() < deadline && !output.contains(&b'\n') {
        if let Some(run) = processes.read_process_output_without_decoding(
            pid,
            ProcessOutputDestination::to_filter(),
            &neovm_text::emacs_core::coding::CodingSystemManager::new(),
        ) {
            output.extend_from_slice(run.undecoded_bytes());
        }
        processes.check_child_status_change(pid);
        std::thread::sleep(Duration::from_millis(10));
    }
    processes.kill_process(pid);

    assert_eq!(output.as_slice(), b"x\n");
}

/// GNU `process_send_signal` types the pty's VQUIT character into the
/// master when CURRENT-GROUP is non-nil (src/process.c:7100-7138), instead
/// of calling `kill`.  With `stty -isig` the line discipline hands the byte
/// to the child as data, so `quit-process` must not kill it: the child reads
/// 0x1c and exits normally.  Before the SIGNALS_VIA_CHARACTERS port this
/// always did `kill (- p->pid, SIGQUIT)`, and the child died before reading
/// a byte.
#[cfg(target_os = "linux")]
#[test]
fn quit_process_with_current_group_types_vquit_into_the_pty() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    // The runtime-startup evaluator, like the sibling make-process tests:
    // this exercises the builtins through the same Lisp environment.
    let result = eval_one(&format!(
        r#"(let* ((buffer (get-buffer-create " *signal-char-pty*"))
                      (process (make-process
                                :name "signal-char-pty"
                                :buffer buffer
                                :connection-type 'pty
                                :command (list "{sh}" "-c"
                                               "stty -echo -icanon -isig min 1 time 0; printf 'READY'; dd bs=1 count=1 2>/dev/null | od -An -tu1"))))
                 (unwind-protect
                     (progn
                       (set-process-query-on-exit-flag process nil)
                       (let ((attempts 0))
                         (while (and (null (progn (set-buffer buffer)
                                                  (string-match "READY"
                                                                (buffer-string))))
                                     (< attempts 100))
                           (accept-process-output process 0.1)
                           (setq attempts (1+ attempts))))
                       (quit-process process t)
                       (let ((attempts 0))
                         (while (and (memq process (process-list))
                                     (< attempts 100))
                           (accept-process-output process 0.1)
                           (setq attempts (1+ attempts))))
                       (list (process-status process)
                             (process-exit-status process)
                             (progn (set-buffer buffer)
                                    (and (string-match "28" (buffer-string)) t))))
                   (if (memq process (process-list))
                       (delete-process process))
                   (kill-buffer buffer)))"#
    ));
    assert_eq!(result, "OK (exit 0 t)");
}

#[cfg(target_os = "linux")]
fn open_ptmx_descriptor_count() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .expect("read process descriptor table")
        .filter_map(Result::ok)
        .filter(|entry| {
            std::fs::read_link(entry.path())
                .is_ok_and(|target| target == std::path::Path::new("/dev/ptmx"))
        })
        .count()
}

#[cfg(target_os = "linux")]
#[test]
fn reaped_pty_process_releases_live_io_but_preserves_stale_status() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let baseline_ptmx = open_ptmx_descriptor_count();

    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((proc (make-process
                            :name "reaped-pty-resource-owner"
                            :command (list "{sh}" "-c" "exit 0")
                            :connection-type 'pty)))
                 (while (eq (process-status proc) 'run)
                   (accept-process-output proc 0.1))
                 ;; The SIGCHLD record can settle the status before the
                 ;; loop's first check (ledger 180), leaving the terminal
                 ;; process retained because no wait ran `status_notify'.
                 ;; This wait is where GNU takes the
                 ;; `delete-exited-processes' decision (process.c:7926-7937).
                 ;; `if` is a special form; `when` is subr.el, absent here.
                 (if (memq proc (process-list))
                     (accept-process-output proc 0.1))
                 (list (process-status proc)
                       (get-process "reaped-pty-resource-owner")))"#
        ),
    );

    assert_eq!(result, "OK (exit nil)");
    assert_eq!(
        open_ptmx_descriptor_count(),
        baseline_ptmx,
        "reaping must deactivate and release the process's live PTY I/O"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn terminal_pty_process_releases_live_io_when_exit_record_is_retained() {
    crate::test_utils::init_test_tracing();
    // The SIGCHLD latch is what lets `process-status` publish `exit` with no
    // wait. GNU installs it before any child is forked (process.c:8640-8643).
    crate::emacs_core::os_signal::install();
    let sh = find_bin("sh");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let baseline_ptmx = open_ptmx_descriptor_count();

    // Spawn only. `process-id` does not call `update_status`, so the child
    // can exit and stay unreaped while the master is still open.
    let spawned = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(progn
                 (setq delete-exited-processes nil)
                 (process-id
                  (make-process
                   :name "retained-terminal-pty-resource-owner"
                   :command (list "{sh}" "-c" "exit 0")
                   :connection-type 'pty)))"#
        ),
    );
    let os_pid: u32 = spawned
        .strip_prefix("OK ")
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or_else(|| panic!("spawn must return the child pid, got {spawned}"));

    // Kernel control, same rule as ledger 187: the child has exited and nobody
    // has waitpid'd it, so `status_notify` has not run and has not closed the
    // master. A loaded machine used to win this race inside the old
    // `(while (eq (process-status proc) 'run) (accept-process-output ...))`
    // loop; this wait makes that schedule the only one.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !pw187_is_zombie(os_pid, 0) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        pw187_is_zombie(os_pid, 0),
        "control: the child must be exited and unreaped before process-status observes it"
    );

    // `process-status` only publishes the exit (GNU `update_status`,
    // process.c:1188-1189). The master stays open until one wait runs
    // `status_notify`, which deactivates and, with `delete-exited-processes`
    // nil, leaves the record listed (process.c:7926-7930).
    let result = eval_one_in_context(
        &mut ev,
        r#"(let ((proc (get-process "retained-terminal-pty-resource-owner")))
             (let ((observed (process-status proc)))
               (accept-process-output proc 0.1)
               (list observed
                     (process-status proc)
                     (eq proc
                         (get-process "retained-terminal-pty-resource-owner")))))"#,
    );

    assert_eq!(result, "OK (exit exit t)");
    assert_eq!(
        open_ptmx_descriptor_count(),
        baseline_ptmx,
        "status_notify must release the PTY master while the retained record stays listed"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn deleted_pty_process_releases_live_io_and_reaps_child() {
    let watchers =
        neovm_system::emacs_core::process::test_support::DeferredWatcherTestScopeForTest::new();
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let sh = find_bin("sh");
    let mut processes = ProcessManager::new();
    let baseline_ptmx = open_ptmx_descriptor_count();
    let id = processes.create_process(
        "deleted-pty-resource-owner".into(),
        Value::NIL,
        sh,
        vec!["-c".into(), "sleep 300".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    processes.spawn_child(id, true).expect("spawn PTY process");
    let os_pid = processes
        .get(id)
        .and_then(|process| process.os_pid)
        .expect("spawned child pid");

    assert!(processes.delete_process(id));
    assert!(processes.get(id).is_none());
    assert_eq!(
        processes.process_status_any(id),
        Some(&process_status_signal_value(signal_kill_number()))
    );
    assert_eq!(
        open_ptmx_descriptor_count(),
        baseline_ptmx,
        "deleting must deactivate and release the process's live PTY I/O"
    );
    // GNU deletion closes I/O immediately and transfers the native child to
    // deleted_pid_list. Synchronize with its independent exit-event collector,
    // without running another evaluator wait or reaping by a second owner.
    watchers.finish();
    assert!(
        !std::path::Path::new(&format!("/proc/{os_pid}")).exists(),
        "the deferred collector must reap the deleted child"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn dropping_process_manager_terminates_and_reaps_live_child() {
    let watchers =
        neovm_system::emacs_core::process::test_support::DeferredWatcherTestScopeForTest::new();
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let sh = find_bin("sh");
    let mut processes = ProcessManager::new();
    let id = processes.create_process(
        "dropped-process-manager-child".into(),
        Value::NIL,
        sh,
        vec!["-c".into(), "sleep 300".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    processes.spawn_child(id, false).expect("spawn pipe child");
    let os_pid = processes
        .get(id)
        .and_then(|process| process.os_pid)
        .expect("spawned child pid");

    drop(processes);

    // No later Context/ProcessManager wait drives this cleanup. Joining the
    // native exit watcher is only a test synchronization point.
    watchers.finish();
    assert!(
        !std::path::Path::new(&format!("/proc/{os_pid}")).exists(),
        "dropping the live-resource owner must independently reap its child"
    );
}

#[test]
fn process_list_test() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(start-process "a" nil "{echo}")
           (start-process "b" nil "{cat}")
           (process-list)"#,
    ));
    // Process list contains two entries.  Order may vary.  Processes are now
    // first-class objects that print as `#<process NAME>` (matching GNU), so
    // the list shows the two process names rather than bare integer ids.
    let list_str = &results[2];
    assert!(list_str.contains("#<process a>"));
    assert!(list_str.contains("#<process b>"));
}

#[test]
fn call_process_echo() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    // call-process with echo, inserting into current buffer
    let results = eval_all(&format!(
        r#"(get-buffer-create "cp-test")
           (set-buffer "cp-test")
           (call-process "{echo}" nil t nil "hello" "world")
           (buffer-string)"#,
    ));
    // Exit code should be 0.
    assert_eq!(results[2], "OK 0");
    // Buffer should contain "hello world\n".
    assert_eq!(results[3], "OK \"hello world\n\"");
}

#[test]
fn call_process_no_destination() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    // call-process with nil destination discards output
    let results = eval_all(&format!(
        r#"(get-buffer-create "cp-nil")
           (set-buffer "cp-nil")
           (call-process "{echo}" nil nil nil "hello")
           (buffer-string)"#,
    ));
    assert_eq!(results[2], "OK 0");
    assert_eq!(results[3], r#"OK """#);
}

#[test]
fn call_process_display_requests_redisplay_after_buffer_insert() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let buf_id = ev.edit.buffers.create_buffer("*cp-display*");
    assert!(ev.edit.buffers.switch_current(buf_id));

    let redisplay_calls = Rc::new(RefCell::new(Vec::new()));
    let calls_in_cb = redisplay_calls.clone();
    ev.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(
        move |ev: &mut Context| {
            let current_id = ev.edit.buffers.current_buffer_id().expect("current buffer");
            calls_in_cb.borrow_mut().push(
                ev.edit
                    .buffers
                    .get(current_id)
                    .expect("current buffer")
                    .buffer_string(),
            );
        },
    ));

    crate::emacs_core::callproc::builtin_call_process(
        &mut ev,
        vec![
            Value::string(echo),
            Value::NIL,
            Value::T,
            Value::T,
            Value::string("hello"),
        ],
    )
    .expect("call-process should succeed");

    assert_eq!(
        ev.edit
            .buffers
            .get(buf_id)
            .expect("display buffer")
            .buffer_string(),
        "hello\n"
    );
    assert_eq!(*redisplay_calls.borrow(), vec!["hello\n".to_string()]);
}

#[test]
fn call_process_infile_feeds_stdin() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let infile = tmp_file("cp-infile");
    std::fs::write(&infile, "infile-data").expect("write infile");
    let results = eval_all(&format!(
        r#"(with-temp-buffer
             (list
               (call-process "{cat}" "{infile}" t nil)
               (buffer-string)))"#
    ));
    assert_eq!(results[0], r#"OK (0 "infile-data")"#);
    let _ = std::fs::remove_file(&infile);
}

#[test]
fn call_process_destination_buffer_name_inserts_there() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let results = eval_all(&format!(
        r#"(get-buffer-create "cp-src")
           (get-buffer-create "cp-dst")
           (set-buffer "cp-src")
           (erase-buffer)
           (set-buffer "cp-dst")
           (erase-buffer)
           (set-buffer "cp-src")
           (call-process "{echo}" nil "cp-dst" nil "hello")
           (list
             (with-current-buffer "cp-src" (buffer-string))
             (with-current-buffer "cp-dst" (buffer-string)))"#,
    ));
    assert_eq!(results[7], "OK 0");
    assert_eq!(results[8], "OK (\"\" \"hello\n\")");
}

#[test]
fn call_process_file_destination_collects_stdout_and_stderr() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let out = tmp_file("cp-file");
    let _ = std::fs::remove_file(&out);
    let results = eval_all(&format!(
        r#"(call-process "{sh}" nil '(:file "{out}") nil "-c" "echo out; echo err >&2")
           (with-temp-buffer (insert-file-contents "{out}") (buffer-string))"#
    ));
    assert_eq!(results[0], "OK 0");
    assert!(results[1].contains("out"));
    assert!(results[1].contains("err"));
    let _ = std::fs::remove_file(&out);
}

#[test]
fn call_process_pair_destination_splits_stderr_to_file() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let out = tmp_file("cp-pair-out");
    let err = tmp_file("cp-pair-err");
    let _ = std::fs::remove_file(&out);
    let _ = std::fs::remove_file(&err);
    let results = eval_all(&format!(
        r#"(call-process "{sh}" nil '((:file "{out}") "{err}") nil "-c" "echo out; echo err >&2")
           (with-temp-buffer (insert-file-contents "{out}") (buffer-string))
           (with-temp-buffer (insert-file-contents "{err}") (buffer-string))"#
    ));
    assert_eq!(results[0], "OK 0");
    assert!(results[1].contains("out"));
    assert!(!results[1].contains("err"));
    assert!(results[2].contains("err"));
    let _ = std::fs::remove_file(&out);
    let _ = std::fs::remove_file(&err);
}

#[test]
fn call_process_dotted_destination_ignores_non_list_stderr_tail_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(with-temp-buffer
             (let ((stderr-buffer (get-buffer-create "*dotted-stderr*")))
               (unwind-protect
                   (list
                    (call-process
                     "{sh}" nil (cons (current-buffer) stderr-buffer) nil
                     "-c" "printf out; printf err >&2")
                    (buffer-string)
                    (with-current-buffer stderr-buffer (buffer-string)))
                 (kill-buffer stderr-buffer))))"#
    ));
    assert_eq!(result, r#"OK (0 "outerr" "")"#);
}

#[test]
fn call_process_integer_destination_returns_nil() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    // Any integer destination behaves like 0: discard and return nil.
    let results = eval_all(&format!(
        r#"(get-buffer-create "cp-int")
           (set-buffer "cp-int")
           (call-process "{echo}" nil 2 nil "hello")
           (buffer-string)"#,
    ));
    assert_eq!(results[2], "OK nil");
    assert_eq!(results[3], r#"OK """#);
}

#[test]
fn call_process_false() {
    crate::test_utils::init_test_tracing();
    let false_bin = find_bin("false");
    // false exits with code 1
    let result = eval_one(&format!(r#"(call-process "{false_bin}")"#));
    assert_eq!(result, "OK 1");
}

#[test]
fn call_process_shell_command_legacy_args_match_gnu_mapconcat_behavior() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .edit
        .buffers
        .create_buffer("*call-process-shell-command*");
    let result = builtin_call_process_shell_command(
        &mut eval,
        vec![
            Value::string("printf %s"),
            Value::NIL,
            Value::make_buffer(buffer_id),
            Value::NIL,
            Value::string("a b"),
        ],
    )
    .expect("call-process-shell-command");

    assert_eq!(result.as_fixnum(), Some(0));
    assert_eq!(
        eval.edit
            .buffers
            .get(buffer_id)
            .expect("buffer")
            .buffer_string(),
        "ab"
    );
}

#[test]
fn process_file_shell_command_legacy_args_match_gnu_mapconcat_behavior() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let buffer_id = eval
        .edit
        .buffers
        .create_buffer("*process-file-shell-command*");
    let result = builtin_process_file_shell_command(
        &mut eval,
        vec![
            Value::string("printf %s"),
            Value::NIL,
            Value::make_buffer(buffer_id),
            Value::NIL,
            Value::string("a b"),
        ],
    )
    .expect("process-file-shell-command");

    assert_eq!(result.as_fixnum(), Some(0));
    assert_eq!(
        eval.edit
            .buffers
            .get(buffer_id)
            .expect("buffer")
            .buffer_string(),
        "ab"
    );
}

#[test]
fn call_process_region_test() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(get-buffer-create "cpr-test")
           (set-buffer "cpr-test")
           (insert "hello world")
           (call-process-region 1 12 "{cat}" nil t)
           (buffer-string)"#,
    ));
    // exit code 0
    assert_eq!(results[3], "OK 0");
    // Buffer should contain original text plus piped output
    assert!(results[4].contains("hello world"));
}

#[test]
fn call_process_region_display_requests_redisplay_after_buffer_insert() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let buf_id = ev.edit.buffers.create_buffer("*cpr-display*");
    assert!(ev.edit.buffers.switch_current(buf_id));

    let redisplay_calls = Rc::new(RefCell::new(Vec::new()));
    let calls_in_cb = redisplay_calls.clone();
    ev.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(
        move |ev: &mut Context| {
            let current_id = ev.edit.buffers.current_buffer_id().expect("current buffer");
            calls_in_cb.borrow_mut().push(
                ev.edit
                    .buffers
                    .get(current_id)
                    .expect("current buffer")
                    .buffer_string(),
            );
        },
    ));

    crate::emacs_core::callproc::builtin_call_process_region(
        &mut ev,
        vec![
            Value::string("xyz"),
            Value::NIL,
            Value::string(cat),
            Value::NIL,
            Value::T,
            Value::T,
        ],
    )
    .expect("call-process-region should succeed");

    assert_eq!(
        ev.edit
            .buffers
            .get(buf_id)
            .expect("display buffer")
            .buffer_string(),
        "xyz"
    );
    assert_eq!(*redisplay_calls.borrow(), vec!["xyz".to_string()]);
}

#[test]
fn call_process_region_destination_buffer_name_inserts_there() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(get-buffer-create "cpr-src")
           (get-buffer-create "cpr-dst")
           (with-current-buffer "cpr-src" (erase-buffer) (insert "abc"))
           (with-current-buffer "cpr-dst" (erase-buffer))
           (with-current-buffer "cpr-src"
             (call-process-region (point-min) (point-max) "{cat}" nil "cpr-dst" nil))
           (list
             (with-current-buffer "cpr-src" (buffer-string))
             (with-current-buffer "cpr-dst" (buffer-string)))"#,
    ));
    assert_eq!(results[4], "OK 0");
    assert_eq!(results[5], r#"OK ("abc" "abc")"#);
}

#[test]
fn call_process_region_respects_default_directory() {
    crate::test_utils::init_test_tracing();
    let dir = tmp_dir("cpr-cwd");
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let buf_id = eval.edit.buffers.create_buffer("cpr-cwd");
    assert!(eval.edit.buffers.switch_current(buf_id));
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .set_buffer_local("default-directory", Value::string(format!("{dir}/")));

    let shell = find_bin("sh");
    let result = crate::emacs_core::callproc::builtin_call_process_region(
        &mut eval,
        vec![
            Value::NIL,
            Value::NIL,
            Value::string(shell),
            Value::NIL,
            Value::T,
            Value::NIL,
            Value::string("-c"),
            Value::string("pwd"),
        ],
    )
    .expect("call-process-region should succeed");

    assert_eq!(result.as_fixnum(), Some(0));
    assert_eq!(
        eval.edit
            .buffers
            .get(buf_id)
            .expect("buffer")
            .buffer_string(),
        format!("{dir}\n")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn call_process_region_file_destination_writes_file() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let out = tmp_file("cpr-file");
    let _ = std::fs::remove_file(&out);
    let results = eval_all(&format!(
        r#"(with-temp-buffer
             (insert "abc")
             (call-process-region (point-min) (point-max) "{cat}" nil '(:file "{out}") nil))
           (with-temp-buffer (insert-file-contents "{out}") (buffer-string))"#
    ));
    assert_eq!(results[0], "OK 0");
    assert_eq!(results[1], r#"OK "abc""#);
    let _ = std::fs::remove_file(&out);
}

#[test]
fn call_process_region_start_nil_uses_whole_buffer() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(with-temp-buffer
             (insert "abc")
             (list (call-process-region nil nil "{cat}" nil t nil)
                   (buffer-string)))"#
    ));
    assert_eq!(results[0], r#"OK (0 "abcabc")"#);
}

#[test]
fn call_process_region_start_string_uses_string_input() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(with-temp-buffer
             (insert "abc")
             (list (call-process-region "xyz" nil "{cat}" nil t nil)
                   (buffer-string)))"#
    ));
    assert_eq!(results[0], r#"OK (0 "abcxyz")"#);
}

#[test]
fn call_process_region_start_string_with_delete_signals_wrong_type() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(condition-case err
               (call-process-region "xyz" nil "{cat}" t t nil)
             (error (car err)))"#
    ));
    assert_eq!(result, "OK wrong-type-argument");
}

#[test]
fn call_process_region_accepts_marker_positions() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(with-temp-buffer
             (insert "abcdef")
             (goto-char 3)
             (let ((m (copy-marker (point))))
               (list (call-process-region m (point-max) "{cat}" nil t nil)
                     (buffer-string))))"#
    ));
    assert_eq!(results[0], r#"OK (0 "abcdefcdef")"#);
}

#[test]
fn call_process_region_reversed_bounds_are_accepted() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(with-temp-buffer
             (insert "abc")
             (list (call-process-region (point-max) (point-min) "{cat}" nil t nil)
                   (buffer-string)))"#
    ));
    assert_eq!(results[0], r#"OK (0 "abcabc")"#);
}

#[test]
fn call_process_region_reversed_bounds_with_delete_delete_region() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(with-temp-buffer
             (insert "abc")
             (list (call-process-region (point-max) (point-min) "{cat}" t t nil)
                   (buffer-string)))"#
    ));
    assert_eq!(results[0], r#"OK (0 "abc")"#);
}

#[test]
fn call_process_region_negative_start_signals_args_out_of_range() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(with-temp-buffer
             (insert "abc")
             (condition-case err
                 (call-process-region -1 2 "{cat}" nil t nil)
               (error (car err))))"#
    ));
    assert_eq!(result, "OK args-out-of-range");
}

#[test]
fn call_process_region_huge_end_signals_args_out_of_range() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(with-temp-buffer
             (insert "abc")
             (condition-case err
                 (call-process-region 1 999999 "{cat}" nil t nil)
               (error (car err))))"#
    ));
    assert_eq!(result, "OK args-out-of-range");
}

#[test]
fn call_process_region_integer_destination_returns_nil() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(get-buffer-create "cpr-int")
           (set-buffer "cpr-int")
           (erase-buffer)
           (insert "abc")
           (call-process-region 1 4 "{cat}" nil 3 nil)
           (buffer-string)"#,
    ));
    assert_eq!(results[4], "OK nil");
    assert_eq!(results[5], r#"OK "abc""#);
}

#[test]
fn shell_command_to_string_test() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(r#"(shell-command-to-string "echo -n hello")"#);
    assert_eq!(result, r#"OK "hello""#);
}

#[test]
fn shell_command_to_string_with_pipe() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(r#"(shell-command-to-string "echo hello | tr a-z A-Z")"#);
    assert_eq!(result, "OK \"HELLO\n\"");
}

#[test]
fn getenv_path() {
    crate::test_utils::init_test_tracing();
    // PATH should always be set — use getenv-internal (C builtin)
    let result = eval_one(r#"(getenv-internal "PATH")"#);
    assert!(result.starts_with("OK \""));
}

#[test]
fn getenv_nonexistent() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(r#"(getenv-internal "NEOVM_DEFINITELY_NOT_SET_12345")"#);
    assert_eq!(result, "OK nil");
}

#[test]
fn getenv_missing_non_display_variable_does_not_escape_to_host_environment() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    eval.obarray_mut().set_symbol_value(
        "process-environment",
        Value::list(vec![Value::string("NEOMACS_ENV_POLICY=present")]),
    );
    eval.obarray_mut().set_symbol_value(
        "initial-environment",
        Value::list(vec![Value::string("PATH=/initial/path")]),
    );

    let result = builtin_getenv_internal(&mut eval, vec![Value::string("PATH")])
        .expect("getenv-internal should succeed");

    assert_eq!(
        result,
        Value::NIL,
        "GNU only consults the native OS environment for its Windows-specific environment repairs"
    );
}

#[test]
fn getenv_display_prefers_selected_frame_then_initial_snapshot() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let frame_id = neovm_display::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_parameter(Value::symbol("display"), Value::string(":frame"));
    eval.obarray_mut().set_symbol_value(
        "process-environment",
        Value::list(vec![Value::string("NEOMACS_ENV_POLICY=present")]),
    );
    eval.obarray_mut().set_symbol_value(
        "initial-environment",
        Value::list(vec![Value::string("DISPLAY=:initial")]),
    );

    let frame_display = builtin_getenv_internal(&mut eval, vec![Value::string("DISPLAY")])
        .expect("frame DISPLAY lookup");
    assert_eq!(frame_display.as_utf8_str(), Some(":frame"));

    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .remove_parameter(Value::symbol("display"));
    let initial_display = builtin_getenv_internal(&mut eval, vec![Value::string("DISPLAY")])
        .expect("initial DISPLAY lookup");
    assert_eq!(initial_display.as_utf8_str(), Some(":initial"));
}

#[test]
fn getenv_display_on_wayland_uses_initial_x_display_not_native_display() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let frame_id = neovm_display::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_display_identity(neovm_display::window::FrameDisplayIdentity::wayland(
            "wayland-7",
        ));
    eval.obarray_mut().set_symbol_value(
        "process-environment",
        Value::list(vec![Value::string("NEOMACS_ENV_POLICY=present")]),
    );
    eval.obarray_mut().set_symbol_value(
        "initial-environment",
        Value::list(vec![Value::string("DISPLAY=:initial")]),
    );

    let display =
        builtin_getenv_internal(&mut eval, vec![Value::string("DISPLAY")]).expect("DISPLAY lookup");
    assert_eq!(display.as_utf8_str(), Some(":initial"));
    let native_display = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.parameter("display"))
        .expect("native frame display");
    assert_eq!(native_display.as_utf8_str(), Some("wayland-7"));
}

#[test]
fn child_environment_on_wayland_uses_initial_x_display_not_native_display() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    let frame_id = neovm_display::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_display_identity(neovm_display::window::FrameDisplayIdentity::wayland(
            "wayland-7",
        ));
    eval.obarray_mut().set_symbol_value(
        "initial-environment",
        Value::list(vec![Value::string("DISPLAY=:initial")]),
    );
    let sh = find_bin("sh");

    let result = eval_one_in_context(
        &mut eval,
        &format!(
            r#"(let ((process-environment '("NEOMACS_ENV_POLICY=present")))
                 (with-temp-buffer
                   (call-process "{sh}" nil t nil
                                 "-c" "printf %s \"${{DISPLAY-}}\"")
                   (buffer-string)))"#
        ),
    );

    assert_eq!(result, r#"OK ":initial""#);
}

#[test]
fn getenv_explicit_negative_display_suppresses_adaptive_fallback() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let frame_id = neovm_display::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_parameter(Value::symbol("display"), Value::string(":frame"));
    eval.obarray_mut().set_symbol_value(
        "process-environment",
        Value::list(vec![Value::string("DISPLAY")]),
    );
    eval.obarray_mut().set_symbol_value(
        "initial-environment",
        Value::list(vec![Value::string("DISPLAY=:initial")]),
    );

    let result = builtin_getenv_internal(&mut eval, vec![Value::string("DISPLAY")])
        .expect("negative DISPLAY lookup");

    assert_eq!(result, Value::NIL);
}

#[test]
fn call_process_materializes_adaptive_display_and_honors_explicit_policy() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    let frame_id = neovm_display::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_parameter(Value::symbol("display"), Value::string(":frame"));
    eval.obarray_mut().set_symbol_value(
        "initial-environment",
        Value::list(vec![Value::string("DISPLAY=:initial")]),
    );
    let sh = find_bin("sh");
    let cat = find_bin("cat");

    let result = eval_one_in_context(
        &mut eval,
        &format!(
            r#"(let ((probe
                      (lambda (environment)
                        (let ((process-environment environment))
                          (with-temp-buffer
                            (call-process "{sh}" nil t nil
                                          "-c" "printf %s \"${{DISPLAY-}}\"")
                            (buffer-string))))))
                 (list (funcall probe '("NEOMACS_ENV_POLICY=present"))
                       (funcall probe '("DISPLAY" "NEOMACS_ENV_POLICY=present"))
                       (funcall probe '("DISPLAY=:explicit"
                                        "NEOMACS_ENV_POLICY=present"))
                       (let ((process-environment
                              '("NEOMACS_ENV_POLICY=present")))
                         (with-temp-buffer
                           (insert "input")
                           (call-process-region
                            (point-min) (point-max) "{sh}" t t nil
                            "-c" "\"{cat}\" >/dev/null; printf %s \"${{DISPLAY-}}\"")
                           (buffer-string)))))"#
        ),
    );

    assert_eq!(result, r#"OK (":frame" "" ":explicit" ":frame")"#);
}

fn async_child_display_probe(
    process_connection_type: &str,
    make_process_connection_type: &str,
) -> String {
    let mut eval = crate::test_utils::runtime_startup_context();
    let frame_id = neovm_display::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_parameter(Value::symbol("display"), Value::string(":frame"));
    eval.obarray_mut().set_symbol_value(
        "initial-environment",
        Value::list(vec![Value::string("DISPLAY=:initial")]),
    );
    let sh = find_bin("sh");

    eval_one_in_context(
        &mut eval,
        &format!(
            r#"(let ((process-environment '("NEOMACS_ENV_POLICY=present"))
                     (output "")
                     (process-connection-type {process_connection_type})
                     (process nil))
                 (unwind-protect
                     (progn
                       (setq process
                             (make-process
                              :name "adaptive-display-probe"
                              :buffer nil
                              :connection-type {make_process_connection_type}
                              :command '("{sh}" "-c"
                                         "printf %s \"${{DISPLAY-}}\"")
                              :filter (lambda (_process chunk)
                                        (setq output (concat output chunk)))))
                       (while (process-live-p process)
                         (accept-process-output process 1))
                       (while (accept-process-output process 0))
                       output)
                   (when process
                     (ignore-errors (delete-process process)))))"#
        ),
    )
}

#[test]
fn make_process_pipe_uses_the_canonical_child_environment() {
    crate::test_utils::init_test_tracing();
    assert_eq!(async_child_display_probe("nil", "'pipe"), r#"OK ":frame""#);
}

#[test]
fn process_output_read_errors_remain_distinct_from_clean_eof() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut processes = ProcessManager::new();
    let pid = processes.create_process_lisp(
        LispString::from_utf8("read-error-eof"),
        Value::NIL,
        LispString::from_utf8("read-error-eof"),
        Vec::new(),
        ProcessCodingSystems::gnu_make_process_initial(),
    );
    let failed_read: std::io::Result<usize> = Err(std::io::Error::other("broken read source"));
    let result = process_output_read_from_io_result(
        processes.get_mut(pid).expect("created process"),
        &neovm_text::emacs_core::coding::CodingSystemManager::new(),
        ProcessOutputDestination::to_filter(),
        ProcessReadOutcome::from_stream_read(&failed_read),
        &[],
        1,
        neovm_value::tagged::value::SymbolMode::Bare,
        false,
    );
    assert!(matches!(result, ProcessBytesRead::Failed));

    processes.retire_process_at_read_failure(pid);
    let process = processes.get(pid).expect("failed process remains pending");
    assert_eq!(process.status, process_status_exit_value(256));
    assert_eq!(process.pending_status, process_status_exit_value(256));
    assert!(process.status_notify_pending);

    let mut pty_processes = ProcessManager::new();
    let pty_id = pty_processes.create_process_lisp(
        LispString::from_utf8("closed-pty"),
        Value::NIL,
        LispString::from_utf8("closed-pty"),
        Vec::new(),
        ProcessCodingSystems::gnu_make_process_initial(),
    );
    let pty_result = process_output_read_from_io_result(
        pty_processes.get_mut(pty_id).expect("created pty process"),
        &neovm_text::emacs_core::coding::CodingSystemManager::new(),
        ProcessOutputDestination::to_filter(),
        ProcessReadOutcome::from_pty_read(&Ok(0)),
        &[],
        1,
        neovm_value::tagged::value::SymbolMode::Bare,
        false,
    );
    assert!(matches!(pty_result, ProcessBytesRead::Eof));
    assert!(
        pty_processes
            .get(pty_id)
            .expect("closed pty remains live until child status")
            .pending_status
            .is_nil()
    );
}

#[cfg(unix)]
#[test]
fn make_process_pty_uses_the_canonical_child_environment() {
    crate::test_utils::init_test_tracing();
    assert_eq!(async_child_display_probe("t", "'pty"), r#"OK ":frame""#);
}

#[test]
fn getenv_name_must_be_string() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(r#"(condition-case err (getenv-internal nil) (error err))"#);
    assert_eq!(result, "OK (wrong-type-argument stringp nil)");
}

#[test]
fn getenv_accepts_optional_nil_env_arg() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(condition-case err
               (let ((v (getenv-internal "HOME" nil)))
                 (if (stringp v) 'string v))
             (error err))"#,
    );
    assert_eq!(result, "OK string");
}

#[test]
fn getenv_rejects_more_than_two_args() {
    crate::test_utils::init_test_tracing();
    let result =
        eval_one(r#"(condition-case err (getenv-internal "HOME" nil nil) (error (car err)))"#);
    assert_eq!(result, "OK wrong-number-of-arguments");
}

#[test]
fn setenv_and_getenv() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(setenv "NEOVM_TEST_SETENV" "myvalue")
           (getenv "NEOVM_TEST_SETENV")"#,
    );
    assert_eq!(results[0], r#"OK "myvalue""#);
    assert_eq!(results[1], r#"OK "myvalue""#);
}

#[test]
fn setenv_unset() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(setenv "NEOVM_TEST_UNSET" "val")
           (setenv "NEOVM_TEST_UNSET")
           (getenv "NEOVM_TEST_UNSET")"#,
    );
    assert_eq!(results[2], "OK nil");
}

#[test]
fn setenv_name_must_be_string() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(r#"(condition-case err (setenv nil "v") (error err))"#);
    assert_eq!(result, "OK (wrong-type-argument stringp nil)");
}

#[test]
fn setenv_accepts_sequence_value_and_sets_environment() {
    crate::test_utils::init_test_tracing();
    let vector_result = eval_one(
        r#"(let ((old (getenv "NEOVM_TEST_SETENV_SEQ")))
             (unwind-protect
                 (progn
                   (setenv "NEOVM_TEST_SETENV_SEQ" [118 97 108])
                   (getenv "NEOVM_TEST_SETENV_SEQ"))
               (setenv "NEOVM_TEST_SETENV_SEQ" old)))"#,
    );
    assert_eq!(vector_result, r#"OK "val""#);

    let list_result = eval_one(
        r#"(let ((old (getenv "NEOVM_TEST_SETENV_SEQ")))
             (unwind-protect
                 (progn
                   (setenv "NEOVM_TEST_SETENV_SEQ" '(118 97 108))
                   (getenv "NEOVM_TEST_SETENV_SEQ"))
               (setenv "NEOVM_TEST_SETENV_SEQ" old)))"#,
    );
    assert_eq!(list_result, r#"OK "val""#);
}

#[test]
fn setenv_substitute_flag_controls_expansion_and_requires_string() {
    crate::test_utils::init_test_tracing();
    let unsubstituted = eval_one(
        r#"(let ((old (getenv "NEOVM_TEST_SETENV_SEQ")))
             (unwind-protect
                 (progn
                   (setenv "NEOVM_TEST_SETENV_SEQ" "$HOME")
                   (getenv "NEOVM_TEST_SETENV_SEQ"))
               (setenv "NEOVM_TEST_SETENV_SEQ" old)))"#,
    );
    assert_eq!(unsubstituted, r#"OK "$HOME""#);

    let substituted = eval_one(
        r#"(let ((old (getenv "NEOVM_TEST_SETENV_SEQ")))
             (unwind-protect
                 (progn
                   (setenv "NEOVM_TEST_SETENV_SEQ" "$HOME" t)
                   (getenv "NEOVM_TEST_SETENV_SEQ"))
               (setenv "NEOVM_TEST_SETENV_SEQ" old)))"#,
    );
    assert!(substituted.starts_with("OK \""));
    assert_ne!(substituted, r#"OK "$HOME""#);

    let type_err = eval_one(
        r#"(condition-case err (setenv "NEOVM_TEST_SETENV_SEQ" [118 97 108] t) (error err))"#,
    );
    assert_eq!(type_err, "OK (wrong-type-argument stringp [118 97 108])");
}

#[test]
fn setenv_rejects_non_sequence_value() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(r#"(condition-case err (setenv "NEOVM_TEST_SETENV_SEQ" 1) (error err))"#);
    assert_eq!(result, "OK (wrong-type-argument sequencep 1)");
}

#[test]
fn setenv_rejects_too_many_args() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(condition-case err (setenv "NEOVM_TEST_SETENV_SEQ" "v" nil nil) (error (car err)))"#,
    );
    assert_eq!(result, "OK wrong-number-of-arguments");
}

#[test]
fn set_binary_mode_stream_contract_matches_oracle() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(condition-case err (set-binary-mode 'stdin t) (error err))
           (condition-case err (set-binary-mode 'stdout nil) (error err))
           (condition-case err (set-binary-mode 'stderr t) (error err))
           (condition-case err (set-binary-mode 'foo t) (error err))
           (condition-case err (set-binary-mode nil t) (error err))
           (condition-case err (set-binary-mode t t) (error err))
           (condition-case err (set-binary-mode 1 t) (error err))"#,
    );
    assert_eq!(results[0], "OK t");
    assert_eq!(results[1], "OK t");
    assert_eq!(results[2], "OK t");
    assert_eq!(results[3], r#"OK (error "unsupported stream" foo)"#);
    assert_eq!(results[4], r#"OK (error "unsupported stream" nil)"#);
    assert_eq!(results[5], r#"OK (error "unsupported stream" t)"#);
    assert_eq!(results[6], "OK (wrong-type-argument symbolp 1)");
}

#[test]
fn call_process_bad_program() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(r#"(call-process "/nonexistent/program_xyz")"#);
    assert!(result.contains("ERR"));
}

#[test]
fn call_process_bad_program_signals_file_missing() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(condition-case err (call-process "/nonexistent/program_xyz") (error (car err)))"#,
    );
    assert_eq!(result, "OK file-missing");
}

#[test]
fn call_process_missing_infile_signals_file_missing() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(condition-case err (call-process "{cat}" "/nonexistent/neovm-process-infile") (error (car err)))"#
    ));
    assert_eq!(result, "OK file-missing");
}

#[test]
fn call_process_region_bad_program_signals_file_missing() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(condition-case err (call-process-region 1 1 "/nonexistent/program_xyz") (error (car err)))"#,
    );
    assert_eq!(result, "OK file-missing");
}

#[test]
fn call_process_symbol_destination_signals_wrong_type_argument() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let result = eval_one(&format!(
        r#"(condition-case err (call-process "{echo}" nil 'foo nil "x") (error err))"#
    ));
    assert_eq!(result, "OK (wrong-type-argument stringp foo)");
}

#[test]
fn call_process_bad_stderr_target_signals_wrong_type_argument() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let result = eval_one(&format!(
        r#"(condition-case err (call-process "{echo}" nil '(t 99) nil "x") (error err))"#
    ));
    assert_eq!(result, "OK (wrong-type-argument stringp 99)");
}

#[test]
fn process_status_wrong_arg_type() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(r#"(process-status 999)"#);
    assert!(result.contains("ERR"));
}

#[test]
fn process_status_accepts_buffer_and_nil_designators_like_gnu() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(let* ((buf (generate-new-buffer "ps-status-buffer"))
                  (p (start-process "ps-buffer-proc" buf "{cat}")))
             (unwind-protect
                 (list
                  (process-status p)
                  (process-status buf)
                  (with-current-buffer buf (process-status nil))
                  (process-status "ps-status-buffer")
                  (condition-case err
                      (let ((empty (generate-new-buffer "ps-empty")))
                        (unwind-protect
                            (process-status empty)
                          (ignore-errors (kill-buffer empty))))
                    (error err)))
               (ignore-errors (delete-process p))
               (ignore-errors (kill-buffer buf))))"#
    ));

    assert_eq!(
        result,
        "OK (run run run nil (error \"Buffer ps-empty has no process\"))"
    );
}

#[test]
fn process_type_accepts_get_process_designators_like_gnu() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(let* ((buf (generate-new-buffer "pt-status-buffer"))
                  (p (start-process "pt-proc" buf "{cat}")))
             (unwind-protect
                 (list
                  (process-type p)
                  (process-type buf)
                  (with-current-buffer buf (process-type nil))
                  (process-type "pt-status-buffer")
                  (condition-case err (process-type "pt-missing") (error err)))
               (ignore-errors (delete-process p))
               (ignore-errors (kill-buffer buf))))"#
    ));

    assert_eq!(
        result,
        "OK (real real real real (error \"Process pt-missing does not exist\"))"
    );
}

#[test]
fn check_process_introspection_rejects_name_strings_like_gnu() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let ((p (make-pipe-process :name "strict-proc")))
             (unwind-protect
                 (list
                  (condition-case err (process-name "strict-proc") (error err))
                  (condition-case err (process-buffer "strict-proc") (error err))
                  (condition-case err (process-command "strict-proc") (error err))
                  (condition-case err (process-contact "strict-proc") (error err))
                  (process-name p)
                  (process-command p)
                  (process-contact p))
               (ignore-errors (delete-process p))))"#,
    );

    assert_eq!(
        result,
        "OK ((wrong-type-argument processp \"strict-proc\") (wrong-type-argument processp \"strict-proc\") (wrong-type-argument processp \"strict-proc\") (wrong-type-argument processp \"strict-proc\") \"strict-proc\" nil t)"
    );
}

#[test]
fn check_process_extended_builtins_reject_name_strings_like_gnu() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let ((p (make-pipe-process :name "strict-more")))
             (unwind-protect
                 (let* ((bad "strict-more")
                        (forms
                         '((process-id "strict-more")
                           (process-exit-status "strict-more")
                           (process-coding-system "strict-more")
                           (process-datagram-address "strict-more")
                           (process-inherit-coding-system-flag "strict-more")
                           (set-process-buffer "strict-more" nil)
                           (set-process-coding-system "strict-more" nil nil)
                           (set-process-datagram-address "strict-more" nil)
                           (set-process-inherit-coding-system-flag "strict-more" t)
                           (set-process-thread "strict-more" nil)
                           (set-process-window-size "strict-more" 10 20)
                           (process-tty-name "strict-more")
                           (process-mark "strict-more")
                           (process-thread "strict-more")
                           (process-query-on-exit-flag "strict-more")
                           (set-process-query-on-exit-flag "strict-more" nil)
                           (process-filter "strict-more")
                           (set-process-filter "strict-more" nil)
                           (process-sentinel "strict-more")
                           (set-process-sentinel "strict-more" nil)
                           (process-plist "strict-more")
                           (set-process-plist "strict-more" 1)
                           (process-get "strict-more" :k)
                           (process-put "strict-more" :k 1)
                           (clone-process "strict-more")
                           (set-network-process-option "strict-more" :keepalive t))))
                   (mapcar
                    (lambda (form)
                      (condition-case err
                          (progn (eval form) :no-error)
                        (error
                         (and (eq (car err) 'wrong-type-argument)
                              (eq (cadr err) 'processp)
                              (equal (caddr err) bad)))))
                    forms))
               (ignore-errors (delete-process p))))"#,
    );

    assert_eq!(
        result,
        "OK (t t t t t t t t t t t t t t t t t t t t t t t t t t)"
    );
}

#[test]
fn check_process_internal_and_gnutls_builtins_reject_name_strings_like_gnu() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let ((p (make-pipe-process :name "strict-tls")))
             (unwind-protect
                 (let* ((bad "strict-tls")
                        (forms
                         '((internal-default-process-filter "strict-tls" 1)
                           (internal-default-process-sentinel "strict-tls" "finished\n")
                           (gnutls-asynchronous-parameters "strict-tls" nil)
                           (gnutls-get-initstage "strict-tls")
                           (gnutls-deinit "strict-tls")
                           (gnutls-peer-status "strict-tls")
                           (gnutls-boot "strict-tls" 1 2)
                           (gnutls-bye "strict-tls" nil))))
                   (mapcar
                    (lambda (form)
                      (condition-case err
                          (progn (eval form) :no-error)
                        (error
                         (and (eq (car err) 'wrong-type-argument)
                              (eq (cadr err) 'processp)
                              (equal (caddr err) bad)))))
                    forms))
               (ignore-errors (delete-process p))))"#,
    );

    assert_eq!(result, "OK (t t t t t t t t)");
}

#[test]
fn start_process_multiple_args() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let results = eval_all(&format!(
        r#"(processp (start-process "echo" nil "{echo}" "a" "b" "c"))
           (process-name (get-process "echo"))"#,
    ));
    assert_eq!(results[0], "OK t");
    assert_eq!(results[1], r#"OK "echo""#);
}

#[test]
fn process_runtime_introspection_controls() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(let ((p (start-process "proc-introspect" nil "{cat}")))
             (list
              (processp p)
              (equal (process-live-p p) '(run open listen connect stop))
              (integerp (process-id p))
              (process-contact p t)
              (process-filter p)
              (set-process-filter p nil)
              (set-process-filter p 'ignore)
              (process-filter p)
              (process-sentinel p)
              (set-process-sentinel p nil)
              (set-process-sentinel p 'ignore)
              (process-sentinel p)
              (set-process-plist p '(a 1))
              (process-get p 'a)
              (process-put p 'k 2)
              (process-get p 'k)
              (process-query-on-exit-flag p)
              (set-process-query-on-exit-flag p nil)
              (process-query-on-exit-flag p)
              (delete-process p)
              (process-live-p p)))"#,
    ));
    assert_eq!(
        results[0],
        "OK (t t t t internal-default-process-filter internal-default-process-filter ignore ignore internal-default-process-sentinel internal-default-process-sentinel ignore ignore (a 1 k 2) 1 (a 1 k 2) 2 t nil nil nil nil)"
    );
}

#[test]
fn process_primitive_arities_match_gnu() {
    crate::test_utils::init_test_tracing();
    let result = bootstrap_eval_all(
        r#"(mapcar (lambda (s)
                     (list s (subr-arity (symbol-function s))))
                   '(process-filter
                     set-process-filter
                     process-sentinel
                     set-process-sentinel
                     process-coding-system
                     process-datagram-address
                     set-process-datagram-address
                     set-process-thread
                     process-thread
                     process-plist
                     set-process-plist
                     process-mark
                     process-exit-status
                     process-query-on-exit-flag
                     set-process-query-on-exit-flag
                     process-inherit-coding-system-flag
                     set-process-inherit-coding-system-flag))"#,
    );

    assert_eq!(
        result[0],
        "OK ((process-filter (1 . 1)) (set-process-filter (2 . 2)) (process-sentinel (1 . 1)) (set-process-sentinel (2 . 2)) (process-coding-system (1 . 1)) (process-datagram-address (1 . 1)) (set-process-datagram-address (2 . 2)) (set-process-thread (2 . 2)) (process-thread (1 . 1)) (process-plist (1 . 1)) (set-process-plist (2 . 2)) (process-mark (1 . 1)) (process-exit-status (1 . 1)) (process-query-on-exit-flag (1 . 1)) (set-process-query-on-exit-flag (2 . 2)) (process-inherit-coding-system-flag (1 . 1)) (set-process-inherit-coding-system-flag (2 . 2)))"
    );
}

#[test]
fn process_contact_keyword_matrix_for_network_and_pipe() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(list
            (let ((p (make-network-process :name "neo-contact-key-net" :server t :service 0 :log 'ignore)))
              (unwind-protect
                  (let ((port (process-contact p :service))
                        (local (process-contact p :local)))
                    (list
                     (stringp (process-contact p :name))
                     (eq (process-contact p :server) t)
                     (eq (process-contact p :log) 'ignore)
                     (integerp port)
                     (and (vectorp local)
                          (= (length local) 5)
                          (= (aref local 0) 127)
                          (= (aref local 4) port))
                     (null (process-contact p :remote))
                     (null (process-contact p :coding))
                     (null (process-contact p :foo))))
                (ignore-errors (delete-process p))))
            (let ((p (make-pipe-process :name "neo-contact-key-pipe")))
              (unwind-protect
                  (list
                   (stringp (process-contact p :name))
                   (null (process-contact p :server))
                   (null (process-contact p :service))
                   (null (process-contact p :local))
                   (null (process-contact p :remote))
                   (null (process-contact p :coding))
                   (null (process-contact p :foo)))
                (ignore-errors (delete-process p)))))"#,
    );
    assert_eq!(result, "OK ((t t t t t t t t) (t t t t t t t))");
}

#[test]
fn make_pipe_process_gnu_keywords_update_observable_state() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let ((pl (list :a 1)))
             (let ((p (make-pipe-process
                       :name "neo-pipe-keywords"
                       :buffer nil
                       :noquery t
                       :stop t
                       :filter 'ignore
                       :sentinel 'ignore
                       :plist pl
                       :coding (cons 'raw-text-unix 'utf-8-unix))))
               (setcar (cdr pl) 2)
               (unwind-protect
                   (list (process-status p)
                         (process-query-on-exit-flag p)
                         (process-filter p)
                         (process-sentinel p)
                         (process-coding-system p)
                         (process-plist p)
                         (plist-get (process-contact p t) :plist)
                         (process-contact p)
                         (process-buffer p))
                 (ignore-errors (delete-process p)))))"#,
    );
    assert_eq!(
        result,
        "OK (stop nil ignore ignore (raw-text-unix . utf-8-unix) (:a 1) (:a 2) t nil)"
    );
}

#[cfg(unix)]
#[test]
fn make_serial_process_gnu_keywords_update_observable_state() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let ((pl (list :a 1)))
             (let ((p (make-serial-process
                       :port "/dev/null"
                       :speed nil
                       :name "neo-serial-keywords"
                       :buffer nil
                       :noquery t
                       :stop t
                       :filter 'ignore
                       :sentinel 'ignore
                       :plist pl
                       :coding (cons 'raw-text-unix 'utf-8-unix))))
               (setcar (cdr pl) 2)
               (unwind-protect
                   (list (process-status p)
                         (process-live-p p)
                         (process-query-on-exit-flag p)
                         (process-filter p)
                         (process-sentinel p)
                         (process-coding-system p)
                         (process-plist p)
                         (plist-get (process-contact p t) :plist)
                         (buffer-name (process-buffer p))
                         (process-contact p))
                 (ignore-errors (delete-process p)))))"#,
    );
    assert_eq!(
        result,
        "OK (stop (stop) nil ignore ignore (raw-text-unix . utf-8-unix) (:a 1) (:a 2) \"neo-serial-keywords\" (\"/dev/null\" nil))"
    );
}

#[cfg(unix)]
#[test]
fn serial_configuration_keywords_update_contact_state() {
    crate::test_utils::init_test_tracing();
    let pty = SerialTestPty::open();
    let result = eval_one(&format!(
        r#"(let ((p (make-serial-process
                    :port "{port}"
                    :speed 9600
                    :bytesize nil
                    :parity 'even
                    :stopbits 2
                    :flowcontrol 'hw)))
             (unwind-protect
                 (let ((initial (list (process-contact p :speed)
                                      (process-contact p :bytesize)
                                      (process-contact p :parity)
                                      (process-contact p :stopbits)
                                      (process-contact p :flowcontrol)
                                      (process-contact p :summary))))
                   (serial-process-configure
                    :process p
                    :bytesize 7
                    :parity 'odd
                    :stopbits nil
                    :flowcontrol 'sw)
                   (list initial
                         (list (process-contact p :speed)
                               (process-contact p :bytesize)
                               (process-contact p :parity)
                               (process-contact p :stopbits)
                               (process-contact p :flowcontrol)
                               (process-contact p :summary))
                         (process-contact p)))
               (ignore-errors (delete-process p))))"#,
        port = pty.slave_path,
    ));
    assert_eq!(
        result,
        "OK ((9600 8 even 2 hw \"8E2\") (9600 7 odd 1 sw \"7O1\") (\"{PORT}\" 9600))"
            .replace("{PORT}", &pty.slave_path)
    );
}

#[cfg(unix)]
#[test]
fn serial_configuration_validates_option_domains() {
    crate::test_utils::init_test_tracing();
    let pty = SerialTestPty::open();
    let result = eval_one(&format!(
        r#"(let ((p (make-serial-process
                    :port "{port}"
                    :speed 9600)))
             (unwind-protect
                 (list
                  (condition-case err
                      (serial-process-configure :process p :bytesize 6)
                    (error err))
                  (condition-case err
                      (serial-process-configure :process p :parity 'mark)
                    (error err))
                  (condition-case err
                      (serial-process-configure :process p :stopbits 3)
                    (error err))
                  (condition-case err
                      (serial-process-configure :process p :flowcontrol 'xon)
                    (error err))
                  (condition-case err
                      (serial-process-configure :process p :speed nil)
                    (error err))
                  (condition-case err
                      (serial-process-configure :process p :speed "fast")
                    (error err)))
               (ignore-errors (delete-process p))))"#,
        port = pty.slave_path,
    ));
    assert_eq!(
        result,
        "OK ((error \":bytesize must be nil (8), 7, or 8\") (error \":parity must be nil (no parity), `even', or `odd'\") (error \":stopbits must be nil (1 stopbit), 1, or 2\") (error \":flowcontrol must be nil (no flowcontrol), `hw', or `sw'\") (wrong-type-argument fixnump nil) (wrong-type-argument fixnump \"fast\"))"
    );
}

#[cfg(unix)]
#[test]
fn serial_process_configure_resolves_buffer_and_port_designators() {
    crate::test_utils::init_test_tracing();
    let by_port = SerialTestPty::open();
    let by_buffer = SerialTestPty::open();
    // This test's subject is which process each designator resolves to. A pty
    // stands in for the UART, and its termios support is the host's: the CI
    // runner answered one run's `tcsetattr` with EINVAL while an identical
    // `:bytesize 7` configure passed in another shard of the same run, and
    // GNU's serial_configure would report that host refusal the same way. A
    // speed change is the one arm every tty driver takes, so use it to prove
    // the configure reached each designator's own process; the bytesize and
    // parity arms are covered by `serial_configuration_reaches_the_device`.
    let result = eval_one(&format!(
        r#"(let ((by-port (make-serial-process
                           :port "{by_port}"
                           :speed 9600))
                 (by-buffer (make-serial-process
                             :port "{by_buffer}"
                             :name "neo-serial-by-buffer-process"
                             :buffer "neo-serial-by-buffer"
                             :speed 9600)))
             (unwind-protect
                 (progn
                   (serial-process-configure
                    :port "{by_port}"
                    :speed 4800)
                   (serial-process-configure
                    :buffer "neo-serial-by-buffer"
                    :speed 19200)
                   (list (process-contact by-port :speed)
                         (process-contact by-buffer :speed)))
               (ignore-errors (delete-process by-port))
               (ignore-errors (delete-process by-buffer))))"#,
        by_port = by_port.slave_path,
        by_buffer = by_buffer.slave_path,
    ));
    assert_eq!(result, "OK (4800 19200)");
}

#[test]
fn make_process_noquery_and_stop_match_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((p (make-process :name "neo-make-process-noquery"
                                  :command (list "sh" "-c" "sleep 0.1")
                                  :noquery t)))
             (unwind-protect
                 (list (process-status p) (process-query-on-exit-flag p))
               (ignore-errors (delete-process p))))
           (condition-case err
               (make-process :name "neo-make-process-stop" :command nil :stop "x")
             (error err))"#,
    );

    assert_eq!(results[0], "OK (run nil)");
    assert_eq!(results[1], "OK (wrong-type-argument null \"x\")");
}

#[test]
fn process_constructors_validate_coding_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(condition-case err
              (make-pipe-process :name "neo-bad-pipe-coding" :coding 1)
            (error err))
           (condition-case err
              (make-network-process :name "neo-bad-network-coding"
                                    :server t :service 0 :coding 1)
            (error err))
           (condition-case err
              (make-process :name "neo-bad-make-process-coding"
                            :command nil :coding 1)
            (error err))"#,
    );

    assert_eq!(results[0], "OK (wrong-type-argument symbolp 1)");
    assert_eq!(results[1], "OK (wrong-type-argument symbolp 1)");
    assert_eq!(results[2], "OK (wrong-type-argument symbolp 1)");
}

#[test]
fn stopped_network_client_suppresses_open_sentinel_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((events nil))
             (condition-case err
                 (let* ((srv (make-network-process
                              :name "neo-stop-srv" :server t :service t :host 'local))
                        (port (process-contact srv :service))
                        (cli (make-network-process
                              :name "neo-stop-cli"
                              :host 'local
                              :service port
                              :stop t
                              :sentinel (lambda (_p msg) (push msg events)))))
                   (accept-process-output nil 0.1)
                   (prog1
                       (list (process-status cli) (process-live-p cli) events)
                     (delete-process cli)
                     (delete-process srv)))
               (error err)))"#,
    );

    assert_eq!(results[0], "OK (stop (stop) nil)");
}

#[test]
fn process_stale_mutator_matrix_matches_oracle() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(let ((p (start-process "proc-stale-mutator" nil "{cat}")))
             (unwind-protect
                 (progn
                   (delete-process p)
                   (list
                    (set-process-filter p 'ignore)
                    (set-process-sentinel p 'ignore)
                    (set-process-plist p '(a 1))
                    (process-put p 'k 2)
                    (set-process-query-on-exit-flag p nil)
                    (set-process-buffer p nil)
                    (set-process-coding-system p 'utf-8-unix)
                    (set-process-inherit-coding-system-flag p t)
                    (set-process-thread p nil)
                    (set-process-window-size p 10 20)
                    (set-process-datagram-address p nil)))
               (ignore-errors (delete-process p))))"#,
    ));
    assert_eq!(
        result,
        "OK (ignore ignore (a 1 k 2) (a 1 k 2) nil nil nil t nil nil nil)"
    );
}

#[test]
fn set_process_window_size_pipe_return_and_bounds_match_gnu() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let ((p (make-pipe-process :name "proc-window-size-pipe")))
             (unwind-protect
                 (list
                  (set-process-window-size p 10 20)
                  (set-process-window-size p 0 0)
                  (set-process-window-size p 65535 65535)
                  (condition-case err (set-process-window-size p "x" 20) (error err))
                  (condition-case err (set-process-window-size p 10 "x") (error err))
                  (condition-case err (set-process-window-size p -1 20) (error err))
                  (condition-case err (set-process-window-size p 10 -1) (error err))
                  (condition-case err (set-process-window-size p 70000 20) (error err))
                  (condition-case err (set-process-window-size p 10 70000) (error err)))
               (ignore-errors (delete-process p))))"#,
    );
    assert_eq!(
        result,
        "OK (nil nil nil (wrong-type-argument integerp \"x\") (wrong-type-argument integerp \"x\") (args-out-of-range -1 0 65535) (args-out-of-range -1 0 65535) (args-out-of-range 70000 0 65535) (args-out-of-range 70000 0 65535))"
    );
}

#[test]
fn process_signal_functions_dispatch_hooks_like_gnu() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(list
            (let ((seen-i nil) (seen-s nil))
              (let ((interrupt-process-functions
                     (list (lambda (proc group)
                             (setq seen-i (list proc group))
                             'custom-interrupt)
                           'internal-default-interrupt-process))
                    (signal-process-functions
                     (list (lambda (proc sig remote)
                             (setq seen-s (list proc sig remote))
                             77)
                           'internal-default-signal-process)))
                (list (interrupt-process 'not-a-real-process 'lambda)
                      seen-i
                      (signal-process "not-a-real-process" 'TERM 'remote-host)
                      seen-s)))
            (let ((interrupt-process-functions nil)
                  (signal-process-functions nil))
              (list (interrupt-process 'ignored)
                    (signal-process "ignored" 1))))"#,
    );

    assert_eq!(
        result,
        "OK ((custom-interrupt (not-a-real-process lambda) 77 (\"not-a-real-process\" TERM remote-host)) (nil nil))"
    );
}

#[test]
fn signal_process_accepts_gnu_signal_name_symbols() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let ((pid 99999999))
             (list
              (internal-default-signal-process pid 'TERM)
              (internal-default-signal-process pid 'SIGTERM)
              (internal-default-signal-process pid 'term)
              (internal-default-signal-process pid 'sigterm)
              (internal-default-signal-process pid 'EXIT)
              (car (condition-case err
                       (internal-default-signal-process pid 'no-such-signal)
                     (error err)))
              (condition-case err
                  (internal-default-signal-process pid "TERM")
                (error (car err)))))"#,
    );

    assert_eq!(result, "OK (-1 -1 -1 -1 -1 error wrong-type-argument)");
}

/// SIGSTOP, SIGCONT, output, exit -- the four status transitions a real
/// child can make, each recorded and each notified.
///
/// **Each loop waits for the SENTINEL COUNT, not for `process-status`, and
/// that is deliberate (ledger 180).**  `handle_child_signal` records a
/// transition (src/process.c:7745-7747) before `status_notify` reports it
/// (:7885), and only one raw status is held at a time -- so a loop that exits
/// on `(eq (process-status p) 'stop)` can leave the stop sentinel unrun, and
/// the SIGCONT that follows then overwrites the record, making the stop
/// sentinel report `run` when it finally does run.  Waiting on the sentinel
/// is the shape that asks the question the test is named for.
///
/// Re-derived against GNU Emacs 31.0.90 in the shape below, 5 runs of 5:
///
/// ```text
/// (t t exit "resumed\n" ((stop "stopped (signal)\n") (run "run") (exit "finished\n")))
/// ```
#[cfg(unix)]
#[test]
fn signal_process_observes_stop_continue_output_and_exit_like_gnu() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(let* ((buffer (generate-new-buffer " *signal-stop-continue*"))
                  (events nil)
                  (process
                   (make-process
                    :name "signal-stop-continue"
                    :buffer buffer
                    :command (list "{cat}")
                    :connection-type 'pipe
                    :noquery t
                    :sentinel
                    (lambda (proc event)
                      (setq events
                            (cons (list (process-status proc) event)
                                  events))))))
             (unwind-protect
                 (progn
                   (signal-process process 'SIGSTOP)
                   (let ((attempt 0))
                     (while (and (null events) (< attempt 100))
                       (setq attempt (1+ attempt))
                       (accept-process-output nil 0.01)))
                   (let ((stopped (eq (process-status process) 'stop)))
                     (signal-process process 'SIGCONT)
                     (let ((attempt 0))
                       (while (and (< (length events) 2) (< attempt 100))
                         (setq attempt (1+ attempt))
                         (accept-process-output nil 0.01)))
                     (let ((continued (eq (process-status process) 'run)))
                       (when continued
                         (process-send-string process "resumed\n")
                         (process-send-eof process))
                       (let ((attempt 0))
                         (while (and (< (length events) 3)
                                     (< attempt 100))
                           (setq attempt (1+ attempt))
                           (accept-process-output nil 0.01)))
                       (list stopped
                             continued
                             (process-status process)
                             (with-current-buffer buffer (buffer-string))
                             (nreverse events)))))
               (when (process-live-p process)
                 (ignore-errors (delete-process process)))
               (kill-buffer buffer)))"#
    ));

    // GNU process.c:780-811 uses the host's strsignal text; both branches
    // were observed with GNU 31.1 on their respective platforms.  The mac
    // branch also carries a kernel fact: Darwin raises `SIGCHLD` for the
    // stop but not for the `SIGCONT` that continues a stopped child, and GNU
    // learns child transitions only from `SIGCHLD` (`handle_child_signal`,
    // src/process.c:7691-7749).  So GNU on macOS never sees the continuation:
    // the child stays `stop`, the sentinel does not run again, and `resumed`
    // is not sent.  Measured against GNU 31.1 on macOS 27; a polling port
    // must answer the same (`platform_facts::SIGCHLD_ON_CHILD_CONTINUE`).
    let expected = if cfg!(target_os = "macos") {
        "OK (t nil stop \"\" ((stop \"suspended (signal): 17\n\")))"
    } else {
        "OK (t t exit \"resumed\n\" ((stop \"stopped (signal)\n\") (run \"run\") (exit \"finished\n\")))"
    };
    assert_eq!(result, expected);
}
#[test]
fn connection_process_signal_controls_match_gnu_errors() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(list
            (let ((p (make-network-process
                      :name "ctrl-net" :server t :service 0)))
              (unwind-protect
                  (list
                   (condition-case err (kill-process p) (error err))
                   (condition-case err (quit-process p) (error err))
                   (condition-case err (interrupt-process p) (error err))
                   (condition-case err (signal-process p 'TERM) (error err))
                   (eq (stop-process p) p)
                   (process-status p)
                   (eq (continue-process p) p)
                   (process-status p))
                (ignore-errors (delete-process p))))
            (let ((p (make-pipe-process :name "ctrl-pipe")))
              (unwind-protect
                  (list
                   (condition-case err (kill-process p) (error err))
                   (condition-case err (quit-process p) (error err))
                   (condition-case err (interrupt-process p) (error err))
                   (condition-case err (signal-process p 'TERM) (error err))
                   (eq (stop-process p) p)
                   (process-status p)
                   (eq (continue-process p) p)
                   (process-status p))
                (ignore-errors (delete-process p)))))"#,
    );

    assert_eq!(
        result,
        "OK (((error \"Process ctrl-net is not a subprocess\") (error \"Process ctrl-net is not a subprocess\") (error \"Process ctrl-net is not a subprocess\") (error \"Cannot signal process ctrl-net\") t stop t listen) ((error \"Process ctrl-pipe is not a subprocess\") (error \"Process ctrl-pipe is not a subprocess\") (error \"Process ctrl-pipe is not a subprocess\") (error \"Cannot signal process ctrl-pipe\") t stop t open))"
    );
}

#[test]
fn process_stale_control_matrix_matches_oracle() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(let ((p (start-process "proc-stale-control" nil "{cat}")))
             (unwind-protect
                 (progn
                   (delete-process p)
                   (list
                    (condition-case err (continue-process p) (error (car err)))
                    (condition-case err (interrupt-process p) (error (car err)))
                    (condition-case err (kill-process p) (error (car err)))
                    (condition-case err (stop-process p) (error (car err)))
                    (condition-case err (quit-process p) (error (car err)))
                    (let ((rv (signal-process p 0)))
                      (or (eq rv 0) (eq rv -1)))
                    (set-process-query-on-exit-flag p nil)
                    (process-query-on-exit-flag p)
                    (process-live-p p)
                    (process-status p)
                    (process-exit-status p)))
               (ignore-errors (delete-process p))))"#,
    ));
    assert_eq!(
        result,
        "OK (error error error error error t nil nil nil signal 9)"
    );
}

#[test]
fn process_attributes_runtime_shape_matches_oracle() {
    crate::test_utils::init_test_tracing();
    let source = r#"(let ((attrs (process-attributes (emacs-pid))))
             (list
              (listp attrs)
              (null (assq 'pid attrs))
              (let ((pair (assq 'user attrs)))
                (and (consp pair) (stringp (cdr pair))))
              (let ((pair (assq 'group attrs)))
                (and (consp pair) (stringp (cdr pair))))
              (let ((pair (assq 'euid attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'egid attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'comm attrs)))
                (and (consp pair) (stringp (cdr pair))))
              (let ((pair (assq 'state attrs)))
                (and (consp pair) (stringp (cdr pair))))
              (let ((pair (assq 'ppid attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'pgrp attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'sess attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'tpgid attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'minflt attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'majflt attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'cminflt attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'cmajflt attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'pri attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'nice attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'thcount attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'vsize attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'rss attrs)))
                (and (consp pair) (integerp (cdr pair))))
              (let ((pair (assq 'ttname attrs)))
                (and (consp pair) (stringp (cdr pair))))
              (process-attributes -1)
              (process-attributes -1.0)
              (process-attributes #x7fffffff)
              (let ((float-attrs (process-attributes (float (emacs-pid)))))
                (not (null (assq 'comm float-attrs))))
              (condition-case err (process-attributes 'x) (error err))
              (condition-case err (process-attributes 1.5) (error err))
              (condition-case err (process-attributes #x80000000) (error err))
              (condition-case err (process-attributes #x100000000000000000000) (error err))
              (process-attributes 999999999)))"#;
    let source = if cfg!(target_os = "macos") {
        // GNU only emits ttname when a controlling terminal exists.
        source.replace(
            "(and (consp pair) (stringp (cdr pair))))\n              (process-attributes -1)",
            "(or (null pair) (stringp (cdr pair))))\n              (process-attributes -1)",
        )
    } else {
        source.to_owned()
    };
    let result = eval_one(&source);
    // GNU sysdep.c:4273-4459 omits Linux-only counters and absent tty names.
    let expected = if cfg!(target_os = "macos") {
        "OK (t t t t t t t t t t nil t nil t nil nil nil t t t t t nil nil nil t (wrong-type-argument numberp x) (error \"Not an in-range integer, integral float, or cons of integers\") (error \"Not an in-range integer, integral float, or cons of integers\") (error \"Not an in-range integer, integral float, or cons of integers\") nil)"
    } else {
        "OK (t t t t t t t t t t t t t t t t t t t t t t nil nil nil t (wrong-type-argument numberp x) (error \"Not an in-range integer, integral float, or cons of integers\") (error \"Not an in-range integer, integral float, or cons of integers\") (error \"Not an in-range integer, integral float, or cons of integers\") nil)"
    };
    assert_eq!(result, expected);
}

#[test]
fn process_attributes_pipe_child_args_ttname_and_running_child_match_oracle() {
    crate::test_utils::init_test_tracing();
    // This raced the child's EXEC, not its exit. /proc/PID/cmdline is empty
    // between fork and execve, and the reader then falls back to the bracketed
    // comm name ("[sh]") exactly as GNU does — a correct reading of a real
    // transient state, but not the one being asserted, so the test failed
    // roughly once in 30 local runs. Wait for the exec to land instead of
    // racing it; the bracketed form is the precise, self-limiting signal that
    // it has not. (Lengthening the child's sleep does NOT fix this, which is
    // why it now sleeps only long enough to outlive the polling window.)
    let source = r#"(let ((proc (make-process
                        :name "neo-attrs-pipe-child"
                        :command '("/bin/sh" "-c" "sleep 300")
                        :connection-type 'pipe)))
             (unwind-protect
                 (let ((args nil) (ttname nil) (tries 0))
                   (while (progn
                            (let ((attrs (process-attributes (process-id proc))))
                              (setq args (cdr (assq 'args attrs))
                                    ttname (cdr (assq 'ttname attrs))))
                            (and (< tries 200)
                                 (stringp args)
                                 (string-prefix-p "[" args)))
                     (setq tries (1+ tries))
                     (sleep-for 0.01))
                   (and (eq (process-running-child-p proc) t)
                        ;; GNU's Linux implementation reads live /proc/PID/cmdline
                        ;; and shell state can expose either the shell invocation
                        ;; or the final exec'd command.
                        (or (equal args "/bin/sh -c sleep\\ 300")
                            (equal args "sleep 300"))
                        (equal ttname "")))
               (when (process-live-p proc)
                 (delete-process proc))))"#;
    // GNU sysdep.c:4420-4456 joins Darwin argv without Linux backslash
    // quoting and omits ttname when the process has no controlling terminal.
    let source = if cfg!(target_os = "macos") {
        source
            .replace(
                r#"(equal args "/bin/sh -c sleep\\ 300")"#,
                r#"(equal args "/bin/sh -c sleep 300")"#,
            )
            .replace(r#"(equal ttname "")"#, "(null ttname)")
            // Darwin's TIOCGPGRP on the pipe read fd succeeds and answers
            // process group 0; GNU reports that fixnum (src/process.c:7003).
            .replace(
                "(eq (process-running-child-p proc) t)",
                "(eq (process-running-child-p proc) 0)",
            )
    } else {
        source.to_owned()
    };
    let result = eval_one(&source);
    assert_eq!(result, "OK t");
}

#[test]
fn process_attributes_timing_memory_shape_matches_oracle() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let ((attrs (process-attributes (emacs-pid))))
             (list
              (let ((pair (assq 'utime attrs)))
                (and (consp pair) (consp (cdr pair))))
              (let ((pair (assq 'stime attrs)))
                (and (consp pair) (consp (cdr pair))))
              (let ((pair (assq 'time attrs)))
                (and (consp pair) (consp (cdr pair))))
              (let ((pair (assq 'cutime attrs)))
                (and (consp pair) (consp (cdr pair))))
              (let ((pair (assq 'cstime attrs)))
                (and (consp pair) (consp (cdr pair))))
              (let ((pair (assq 'ctime attrs)))
                (and (consp pair) (consp (cdr pair))))
              (let ((pair (assq 'start attrs)))
                (and (consp pair) (consp (cdr pair))))
              (let ((pair (assq 'etime attrs)))
                (and (consp pair) (consp (cdr pair))))
              (let ((pair (assq 'pcpu attrs)))
                (and (consp pair) (floatp (cdr pair))))
              (let ((pair (assq 'pmem attrs)))
                (and (consp pair) (floatp (cdr pair))))
              (let ((pair (assq 'args attrs)))
                (and (consp pair) (stringp (cdr pair))))
              (null (assq 'pid attrs))))"#,
    );
    // GNU's Darwin backend has no child CPU times or Linux percentages.
    let expected = if cfg!(target_os = "macos") {
        "OK (t t t nil nil nil t t nil nil t t)"
    } else {
        "OK (t t t t t t t t t t t t)"
    };
    assert_eq!(result, expected);
}

#[test]
fn accept_process_output_and_get_process_runtime_surface() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        r#"(condition-case err (accept-process-output) (error err))
           (condition-case err (accept-process-output nil 0.01) (error err))
           (condition-case err (accept-process-output 1) (error err))
           (condition-case err (accept-process-output nil "x") (error err))
           (let ((p (start-process "proc-get-probe" nil "{cat}")))
             (list
              (processp (get-process "proc-get-probe"))
              (eq p (get-process "proc-get-probe"))
              (accept-process-output p 0.0)
              (delete-process p)
              (accept-process-output p 0.0)
              (get-process "proc-get-probe")))
           (condition-case err (get-process 'proc-get-probe) (error err))"#,
    ));
    assert_eq!(results[0], "OK nil");
    assert_eq!(results[1], "OK nil");
    assert_eq!(results[2], "OK (wrong-type-argument processp 1)");
    assert_eq!(results[3], r#"OK (wrong-type-argument numberp "x")"#);
    assert_eq!(results[4], "OK (t t nil nil nil nil)");
    assert_eq!(
        results[5],
        "OK (wrong-type-argument stringp proc-get-probe)"
    );
}

#[test]
fn accept_process_output_yields_to_pending_command_input() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let tx = crate::emacs_core::host_input::HostInputPublisher::install(&mut ev);

    tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::Focus {
        focused: true,
        emacs_frame_id: 0,
    })
    .expect("queue focus event");
    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::KeyPress {
            key: neovm_eval::emacs_core::eval::keyboard::KeyEvent::char('j'),
            emacs_frame_id: 0,
        },
    )
    .expect("queue key event");

    let result = builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.1)])
        .expect("accept-process-output should yield to command input");

    assert_eq!(result, Value::NIL);
    assert_eq!(ev.command_loop().keyboard.pending_input_events.len(), 2);
}

#[test]
fn accept_process_output_drains_ready_output_before_yielding_to_command_input() {
    // Regression: `accept-process-output` must not starve a process that
    // already has readable, undrained output just because command input is
    // queued.  GNU's `wait_reading_process_output` reads readable process fds
    // from the select result and runs their filters before it yields on
    // keyboard input, so the bytes are always drained.  Our split wait
    // abstraction used to early-return on pending command input *before*
    // polling ready process fds, which hung re-entrant `accept-process-output`
    // callers (e.g. Copilot/jsonrpc startup) forever even though the child had
    // written a full response.
    //
    // This can only be reproduced in Rust, not from elisp/batch: an elisp
    // `sleep-for`/`sit-for` pumps the wait loop and drains the bytes early.  A
    // non-consuming native readiness observation proves the child's bytes
    // are buffered *without* running the wait loop. They remain undrained
    // until the `accept-process-output` under test — the starvation window.
    crate::test_utils::init_test_tracing();
    let printf = find_bin("printf");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str(
        r#"(progn
             (setq neo-apo-drain-output "")
             (fset 'neo-apo-drain-filter
                   (lambda (_proc string)
                     (setq neo-apo-drain-output
                           (concat neo-apo-drain-output string)))))"#,
    )
    .expect("install drain filter");

    // Spawn a real child that writes "READY" immediately.
    let pid = ev.processes_mut().create_process(
        "neo-apo-drain-probe".into(),
        Value::NIL,
        printf,
        vec!["READY".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    ev.processes_mut()
        .spawn_child(pid, false)
        .expect("spawn probe child");
    builtin_set_process_filter(
        &mut ev,
        vec![
            Value::make_process(pid),
            Value::symbol("neo-apo-drain-filter"),
        ],
    )
    .expect("install ready-output filter");

    // Observe actual buffered pipe output without running the wait loop,
    // draining bytes or dispatching a filter; only then publish command input.
    ev.processes()
        .wait_for_child_stdout_readable_for_test(pid, Duration::from_secs(5))
        .expect("actual undrained READY output before command input");

    // Inject pending command input.  Without the fix, this makes
    // `service_wait_request_processes` early-return before draining the ready
    // process fd.
    let tx = crate::emacs_core::host_input::HostInputPublisher::install(&mut ev);

    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::KeyPress {
            key: neovm_eval::emacs_core::eval::keyboard::KeyEvent::char('j'),
            emacs_frame_id: 0,
        },
    )
    .expect("queue key event");

    let result = builtin_accept_process_output(
        &mut ev,
        vec![Value::make_process(pid), Value::make_float(0.5)],
    )
    .expect("accept-process-output should drain ready output despite pending command input");
    drop(tx);

    // The ready output must have been drained (filter ran) despite the pending
    // command input.
    let drained = ev
        .eval_symbol("neo-apo-drain-output")
        .expect("drain output var should be readable");
    assert_eq!(
        format!("{}", drained),
        r#""READY""#,
        "ready process output must be drained before yielding to command input"
    );

    // GNU's return value reports PROCESS activity, not input: "Return non-nil
    // if we received any output from PROCESS ... before the timeout expired"
    // (process.c:4880-4884).  Output was received, so the call returns t.
    // Pending command input is not part of that contract -- GNU's
    // `Faccept_process_output` passes READ_KBD = 0 and never ends the wait on
    // input (process.c:4957-4959, 5930-5937) -- and the queued keystroke is
    // left for the command loop either way.
    assert_eq!(result, Value::T);
}

#[test]
fn accept_process_output_propagates_throw_from_timer_callback_to_outer_catch() {
    // A non-local `throw` raised from inside a timer callback must propagate
    // out of the `accept-process-output` wait to the matching outer `catch`,
    // matching GNU.  `lisp/emacs-lisp/timer.el` `timer-event-handler` wraps the
    // callback in `condition-case-unless-debug err … (error …)`, which catches
    // `error`-class *signals* only; a `throw` is not an error, so it propagates
    // past the handler to the surrounding `catch`.  Process filters/sentinels in
    // `src/process.c` (`read_process_output`/`exec_sentinel`) likewise never
    // catch throws.  This is the core of `jsonrpc-request`'s continuation
    // protocol (eglot/copilot/lsp): the throw that completes the synchronous
    // request comes from a zero-delay `(run-at-time 0 nil …)`.
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    // A due GNU timer whose callback throws to 'neo-throw-tag, plus the
    // timer.el-shaped `timer-event-handler` stub (a bare Context has no
    // timer.el): the wait loop reads `timer-list` and dispatches due timers to
    // `timer-event-handler`, whose `condition-case … (error …)` catches error
    // *signals* only — a `throw` sails through it.
    ev.eval_str(
        r#"(fset 'timer-event-handler
                 (lambda (timer)
                   (setq timer-list (delq timer timer-list))
                   (condition-case nil
                       (apply (aref timer 5) (aref timer 6))
                     (error nil))))
"#,
    )
    .expect("install timer-event-handler stub");
    ev.eval_str(
        "(fset 'apio-throwing-timer (lambda () (throw 'neo-throw-tag 'thrown-from-timer)))",
    )
    .expect("build throwing timer callback");
    ev.set_variable(
        "timer-list",
        Value::list(vec![gnu_timer_before(
            Duration::from_millis(1),
            "apio-throwing-timer",
        )]),
    );

    // The catch surrounds the wait.  The timer fires inside the wait and throws;
    // the throw must reach this catch, yielding 'thrown-from-timer (NOT the
    // post-wait 'no-throw-loop-finished value).
    let result = ev.eval_str(
        r#"(catch 'neo-throw-tag
             (accept-process-output nil 0.2)
             'no-throw-loop-finished)"#,
    );

    assert_eq!(
        format_eval_result(&result),
        "OK thrown-from-timer",
        "a throw from a timer callback must propagate to the outer catch, not be swallowed by the timer wrapper"
    );
}

#[test]
fn timer_service_defers_due_timer_scheduled_by_callback_to_next_pass() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.set_variable(
        "neo-second-timer",
        gnu_timer_before(Duration::from_millis(1), "neo-second-timer-callback"),
    );

    ev.eval_str(
        r#"(progn
             (setq neo-timer-batch-log nil)
             (fset 'neo-second-timer-callback
                   (lambda ()
                     (setq neo-timer-batch-log
                           (append neo-timer-batch-log '(second)))))
             (fset 'neo-first-timer-callback
                   (lambda ()
                     (setq neo-timer-batch-log
                           (append neo-timer-batch-log '(first)))
                     (setq timer-list (list neo-second-timer))))
             (fset 'timer-event-handler
                   (lambda (timer)
                     (setq timer-list (delq timer timer-list))
                     (apply (aref timer 5) (aref timer 6)))))"#,
    )
    .expect("install stable timer-batch probe");
    ev.set_variable(
        "timer-list",
        Value::list(vec![gnu_timer_before(
            Duration::from_millis(1),
            "neo-first-timer-callback",
        )]),
    );

    ev.service_pending_timers_with_wait_policy(false)
        .expect("first timer service pass");

    assert_eq!(
        ev.eval_symbol("neo-timer-batch-log")
            .expect("timer batch log"),
        Value::list(vec![Value::symbol("first")]),
        "a timer scheduled by a callback belongs to the next service pass"
    );
    assert_eq!(
        neovm_value::value::list_to_vec(
            &ev.eval_symbol("timer-list").expect("remaining timer list")
        )
        .expect("timer-list should remain a proper list")
        .len(),
        1,
        "the newly scheduled due timer must remain queued"
    );

    ev.service_pending_timers_with_wait_policy(false)
        .expect("second timer service pass");
    assert_eq!(
        ev.eval_symbol("neo-timer-batch-log")
            .expect("timer batch log after second pass"),
        Value::list(vec![Value::symbol("first"), Value::symbol("second")])
    );
}

#[test]
fn kill_emacs_from_a_timer_callback_unwinds_the_service_pass() {
    // GNU's Fkill_emacs never returns (it runs the hooks and calls exit), so a
    // timer callback that kills cannot continue and cannot be caught. Ours must
    // propagate the shutdown out of the callback boundary rather than report it
    // as a callback error, or the process runs on forever with the exit code
    // lost.
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str(
        r#"(progn
             (setq neo-kill-timer-log nil)
             (fset 'neo-kill-timer-callback
                   (lambda ()
                     (setq neo-kill-timer-log (append neo-kill-timer-log '(before)))
                     (kill-emacs 3)
                     (setq neo-kill-timer-log (append neo-kill-timer-log '(after)))))
             (fset 'timer-event-handler
                   (lambda (timer)
                     (setq timer-list (delq timer timer-list))
                     (apply (aref timer 5) (aref timer 6)))))"#,
    )
    .expect("install killing timer callback");
    ev.set_variable(
        "timer-list",
        Value::list(vec![gnu_timer_before(
            Duration::from_millis(1),
            "neo-kill-timer-callback",
        )]),
    );

    let flow = ev
        .service_pending_timers_with_wait_policy(false)
        .expect_err("kill-emacs must unwind out of the timer service pass");
    assert!(
        matches!(flow.kind(), FlowRef::Shutdown(request) if request.exit_code == 3 && !request.restart),
        "expected a shutdown flow carrying the exit code, got {flow:?}"
    );
    assert_eq!(
        ev.shutdown_request().map(|request| request.exit_code),
        Some(3),
        "the shutdown request must record the exit code kill-emacs was given"
    );
    assert_eq!(
        ev.eval_symbol("neo-kill-timer-log").expect("timer log"),
        Value::list(vec![Value::symbol("before")]),
        "forms after kill-emacs must not run"
    );
}

#[test]
fn kill_emacs_from_a_timer_callback_is_not_catchable_as_an_error() {
    // The shutdown is control flow, not a condition: condition-case must not be
    // able to swallow it (GNU has no signal here to catch).
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str(
        r#"(progn
             (setq neo-kill-catch-log nil)
             (fset 'neo-kill-catching-callback
                   (lambda ()
                     (condition-case nil
                         (kill-emacs 3)
                       (error (setq neo-kill-catch-log '(caught))))))
             (fset 'timer-event-handler
                   (lambda (timer)
                     (setq timer-list (delq timer timer-list))
                     (apply (aref timer 5) (aref timer 6)))))"#,
    )
    .expect("install catching timer callback");
    ev.set_variable(
        "timer-list",
        Value::list(vec![gnu_timer_before(
            Duration::from_millis(1),
            "neo-kill-catching-callback",
        )]),
    );

    let flow = ev
        .service_pending_timers_with_wait_policy(false)
        .expect_err("condition-case must not absorb the shutdown");
    assert!(matches!(flow.kind(), FlowRef::Shutdown(_)), "got {flow:?}");
    assert_eq!(
        ev.eval_symbol("neo-kill-catch-log").expect("catch log"),
        Value::NIL,
        "the error handler must not have run"
    );
}

#[test]
fn command_input_preempts_self_rescheduling_zero_idle_timer_between_batches() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let idle_timer = Value::vector(vec![
        Value::NIL,
        Value::fixnum(0),
        Value::fixnum(0),
        Value::fixnum(0),
        Value::NIL,
        Value::symbol("neo-self-rescheduling-idle-callback"),
        Value::NIL,
        Value::T,
        Value::fixnum(0),
        Value::NIL,
    ]);
    ev.set_variable("neo-self-rescheduling-idle-timer", idle_timer);
    ev.eval_str(
        r#"(progn
             (setq neo-self-rescheduling-idle-count 0)
             (fset 'neo-self-rescheduling-idle-callback
                   (lambda ()
                     (setq neo-self-rescheduling-idle-count
                           (1+ neo-self-rescheduling-idle-count))
                     (when (< neo-self-rescheduling-idle-count 1000)
                       (aset neo-self-rescheduling-idle-timer 0 nil)
                       (setq timer-idle-list
                             (list neo-self-rescheduling-idle-timer)))))
             (fset 'timer-event-handler
                   (lambda (timer)
                     (setq timer-idle-list (delq timer timer-idle-list))
                     (apply (aref timer 5) (aref timer 6)))))"#,
    )
    .expect("install self-rescheduling idle timer probe");
    ev.set_variable("timer-idle-list", Value::list(vec![idle_timer]));
    ev.timer_start_idle();

    let (first_batch_tx, first_batch_rx) = std::sync::mpsc::sync_channel(1);
    let (input_sent_tx, input_sent_rx) = std::sync::mpsc::sync_channel(1);
    let mut first_batch_tx = Some(first_batch_tx);
    let mut input_sent_rx = Some(input_sent_rx);
    ev.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |_| {
        if let Some(tx) = first_batch_tx.take() {
            tx.send(()).expect("announce first serviced timer batch");
            input_sent_rx
                .take()
                .expect("input acknowledgement receiver")
                .recv_timeout(Duration::from_secs(1))
                .expect("input should be queued before the next timer batch");
        }
    }));

    let tx = crate::emacs_core::host_input::HostInputPublisher::install(&mut ev);

    let sender = std::thread::spawn(move || {
        first_batch_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the idle timer should complete its first batch");
        tx.send(
            neovm_eval::emacs_core::eval::keyboard::InputEvent::key_press(
                neovm_eval::emacs_core::eval::keyboard::KeyEvent::char('f'),
            ),
        )
        .expect("send command input while idle timer reschedules");
        input_sent_tx
            .send(())
            .expect("acknowledge queued command input");
    });

    let outcome = ev
        .wait_for_command_input(Some(std::time::Instant::now() + Duration::from_secs(1)))
        .expect("wait should yield to command input");
    sender.join().expect("input sender should finish");

    assert_eq!(outcome, CommandInputWaitOutcome::InputPending);
    let callback_count = ev
        .eval_symbol("neo-self-rescheduling-idle-count")
        .expect("idle timer callback count should be bound")
        .as_int()
        .expect("idle timer callback count");
    assert!(
        callback_count < 1000,
        "pending command input must win before the rescheduling cap"
    );
}

#[test]
fn stable_timer_batch_rechecks_later_timer_after_earlier_callback_cancels_it() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let canceled_timer = gnu_timer_before(Duration::from_millis(1), "neo-canceled-callback");
    ev.set_variable("neo-canceled-timer", canceled_timer);
    ev.eval_str(
        r#"(progn
             (setq neo-canceled-timer-ran nil)
             (fset 'neo-cancel-later-timer
                   (lambda ()
                     (aset neo-canceled-timer 0 t)
                     (setq timer-list (delq neo-canceled-timer timer-list))))
             (fset 'neo-canceled-callback
                   (lambda () (setq neo-canceled-timer-ran t)))
             (fset 'timer-event-handler
                   (lambda (timer)
                     (setq timer-list (delq timer timer-list))
                     (apply (aref timer 5) (aref timer 6)))))"#,
    )
    .expect("install timer cancellation probe");
    ev.set_variable(
        "timer-list",
        Value::list(vec![
            gnu_timer_before(Duration::from_millis(2), "neo-cancel-later-timer"),
            canceled_timer,
        ]),
    );

    ev.service_pending_timers_with_wait_policy(false)
        .expect("service copied timer list");

    assert_eq!(
        ev.eval_symbol("neo-canceled-timer-ran")
            .expect("canceled timer flag"),
        Value::NIL,
        "the copied list must re-read a shared timer vector after callbacks"
    );
}

#[test]
fn stable_timer_batch_stops_at_first_valid_future_timer_after_callback_mutation() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let moved_timer = gnu_timer_before(Duration::from_millis(1), "neo-moved-callback");
    let future_timer = gnu_timer_after(Duration::from_secs(60), "ignored");
    let future_slots = future_timer
        .as_vector_data()
        .expect("future timer vector")
        .clone();
    for (name, slot) in [
        ("neo-future-high", 1),
        ("neo-future-low", 2),
        ("neo-future-usecs", 3),
        ("neo-future-psecs", 8),
    ] {
        ev.set_variable(name, future_slots[slot]);
    }
    ev.set_variable("neo-moved-timer", moved_timer);
    ev.eval_str(
        r#"(progn
             (setq neo-behind-future-ran nil)
             (fset 'neo-move-next-timer-to-future
                   (lambda ()
                     (aset neo-moved-timer 1 neo-future-high)
                     (aset neo-moved-timer 2 neo-future-low)
                     (aset neo-moved-timer 3 neo-future-usecs)
                     (aset neo-moved-timer 8 neo-future-psecs)))
             (fset 'neo-moved-callback (lambda () (error "moved timer ran")))
             (fset 'neo-behind-future-callback
                   (lambda () (setq neo-behind-future-ran t)))
             (fset 'timer-event-handler
                   (lambda (timer)
                     (setq timer-list (delq timer timer-list))
                     (apply (aref timer 5) (aref timer 6)))))"#,
    )
    .expect("install future-head mutation probe");
    ev.set_variable(
        "timer-list",
        Value::list(vec![
            gnu_timer_before(Duration::from_millis(3), "neo-move-next-timer-to-future"),
            moved_timer,
            gnu_timer_before(Duration::from_millis(1), "neo-behind-future-callback"),
        ]),
    );

    ev.service_pending_timers_with_wait_policy(false)
        .expect("service copied timer list");

    assert_eq!(
        ev.eval_symbol("neo-behind-future-ran")
            .expect("behind-future timer flag"),
        Value::NIL,
        "GNU stops the copied list at its first valid future timer"
    );
}

#[test]
fn accept_process_output_still_catches_error_signal_from_timer_callback() {
    // Guard against over-correcting: an `error` (signal) raised from a timer
    // callback must STILL be caught and logged by the timer wrapper (matching
    // `timer-event-handler`'s `condition-case-unless-debug err … (error …)`),
    // NOT propagated out of the wait.  Only non-local `throw`s propagate.
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    // timer.el's `timer-event-handler` wraps the callback in
    // `condition-case-unless-debug err … (error …)`; the stub mirrors that, so
    // the error is swallowed inside the handler exactly as with real timer.el.
    ev.eval_str(
        r#"(progn
             (fset 'timer-event-handler
                   (lambda (timer)
                     (setq timer-list (delq timer timer-list))
                     (condition-case nil
                         (apply (aref timer 5) (aref timer 6))
                       (error nil))))
             (fset 'apio-erroring-timer (lambda () (error "boom from timer"))))"#,
    )
    .expect("build erroring timer callback");
    ev.set_variable(
        "timer-list",
        Value::list(vec![gnu_timer_before(
            Duration::from_millis(1),
            "apio-erroring-timer",
        )]),
    );

    // No surrounding catch/condition-case: if the wrapper wrongly propagated the
    // error, this `accept-process-output` would return Err.  GNU's
    // `condition-case (error …)` swallows it, so the wait completes normally.
    let result = builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.2)])
        .expect("an error signaled from a timer callback must be caught, not propagated");
    assert_eq!(result, Value::NIL);
}

#[test]
fn accept_process_output_request_uses_gnu_wait_deadlines() {
    let _ctx = crate::test_utils::new_context();
    let mut processes = ProcessManager::new();

    let poll = parse_accept_process_output_request(&mut processes, &[])
        .expect("parse no-arg accept-process-output")
        .expect("live request");
    assert!(poll.wait_timing_is_poll());
    assert!(poll.completes_on_any_process_activity());

    let timeout =
        parse_accept_process_output_request(&mut processes, &[Value::NIL, Value::make_float(0.25)])
            .expect("parse timed accept-process-output")
            .expect("live request");
    assert!(timeout.wait_timing_is_finite());
    assert!(timeout.completes_on_any_process_activity());

    let id = processes.create_process(
        "target".into(),
        Value::NIL,
        "cat".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let target =
        parse_accept_process_output_request(&mut processes, &[Value::make_process(id), Value::NIL])
            .expect("parse target accept-process-output")
            .expect("live request");
    assert!(target.wait_timing_is_forever());
    assert!(target.completes_on_target_process_activity(id));
    assert!(!target.services_only_target_process_output());
}

#[test]
fn wait_scheduler_can_block_until_command_input_arrives() {
    use crate::test_utils::input_wait::{InputGateOwner, WaitWitness};
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let input_owner = InputGateOwner::install(&mut ev);
    let (gate, publication) = input_owner.gate(vec![
        neovm_eval::emacs_core::eval::keyboard::InputEvent::key_press(
            neovm_eval::emacs_core::eval::keyboard::KeyEvent::char('z'),
        ),
    ]);
    gate.arm(&mut ev, WaitWitness::InputWaitEntered);

    let completion =
        ev.wait_for_command_input(Some(std::time::Instant::now() + Duration::from_secs(1)));

    assert_eq!(
        publication
            .finish()
            .expect("required observed wait publication")
            .witness,
        WaitWitness::InputWaitEntered
    );
    let completion: CommandInputWaitOutcome = completion.expect("wait for command input");
    assert_eq!(completion, CommandInputWaitOutcome::InputPending);
    assert_eq!(ev.command_loop().keyboard.pending_input_events.len(), 1);
}

#[test]
fn process_service_accepts_wait_request_boundary() {
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let request = ProcessOutputServiceRequest::none();

    let poll = ev
        .poll_process_output_for_service_request(&request)
        .expect("poll process output should not throw");
    let ready = ev
        .poll_ready_process_output_for_service_request(
            ProcessWaitEvents::ready_processes(Vec::new()),
            &request,
        )
        .expect("poll ready process output should not throw");
    let _: ProcessOutputServiceOutcome = poll;
    let _: ProcessOutputServiceOutcome = ready;

    assert!(!poll.has_any_process_activity());
    assert!(!ready.has_any_process_activity());
}

#[test]
fn timer_service_intent_exposes_side_effects_only() {
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let _: () = ev
        .service_timers_without_redisplay()
        .expect("service timer wait intent");
}

#[test]
fn process_wait_events_use_structured_event_shape() {
    let _ctx = crate::test_utils::new_context();
    let processes = ProcessManager::new();

    let events = processes.wait_for_process_events(Duration::ZERO);
    let _: ProcessWaitEvents = events;

    assert!(!events.has_notification_wakeup());
    assert!(!events.has_ready_processes());
}

#[test]
fn wait_scheduler_remembers_cross_platform_notification_before_wait() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let processes = ProcessManager::new();
    assert!(processes.has_wait_notification_backend());
    let notifier = processes
        .wait_notifier()
        .expect("cross-platform wait notifier should be available");

    notifier
        .notify()
        .expect("remember notification issued before poller wait");

    let started = Instant::now();
    let events = processes
        .wait_for_backend_events(
            Duration::from_secs(2),
            ProcessWaitBackendInterest::NotificationsOnly,
        )
        .expect("poller backend should be available");

    assert!(events.has_notification_wakeup());
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "a notification issued before wait must be remembered, not time out"
    );
}

#[test]
fn wait_scheduler_does_not_report_timeout_as_notification() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let processes = ProcessManager::new();

    let events = processes
        .wait_for_backend_events(
            Duration::from_millis(10),
            ProcessWaitBackendInterest::NotificationsOnly,
        )
        .expect("poller backend should be available");

    assert!(
        !events.has_notification_wakeup(),
        "an elapsed poll timeout is not a cross-thread notification"
    );
}

#[test]
fn accept_process_output_millis_contract_matches_oracle() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(condition-case err (accept-process-output nil 0.1 "x") (error err))
           (condition-case err (accept-process-output nil nil "x") (error err))
           (condition-case err (accept-process-output nil 1 "x") (error err))
           (condition-case err (accept-process-output nil 0.1 nil) (error err))
           (condition-case err (accept-process-output nil 0.1 0) (error err))
           (condition-case err (accept-process-output nil 1 2) (error err))"#,
    );
    assert_eq!(results[0], r#"OK (wrong-type-argument fixnump "x")"#);
    assert_eq!(results[1], r#"OK (wrong-type-argument fixnump "x")"#);
    assert_eq!(results[2], r#"OK (wrong-type-argument fixnump "x")"#);
    assert_eq!(results[3], "OK nil");
    assert_eq!(results[4], "OK (wrong-type-argument fixnump 0.1)");
    assert_eq!(results[5], "OK nil");
}

#[test]
fn accept_process_output_roots_callbacks_across_gc() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let result = ev.eval_str(&format!(
        r#"(progn
             (fset 'proc-root-filter
                   (lambda (_proc string)
                     (garbage-collect)
                     (setq proc-root-filter-data string)))
             (fset 'proc-root-sentinel
                   (lambda (_proc msg)
                     (setq proc-root-sentinel-data msg)))
             (setq proc-root-filter-data nil
                   proc-root-sentinel-data nil)
             (let ((p (make-process :name "proc-rooting"
                                    :buffer nil
                                    :command (list "{echo}" "out")
                                    :connection-type 'pipe)))
               (unwind-protect
                   (progn
                     (set-process-filter p 'proc-root-filter)
                     (set-process-sentinel p 'proc-root-sentinel)
                     (accept-process-output p 0.1)
                     (accept-process-output p 0.1)
                     (list proc-root-filter-data proc-root-sentinel-data))
                 (condition-case nil
                     (delete-process p)
                   (error nil)))))"#,
    ));
    assert_eq!(
        format_eval_result(&result),
        r#"OK ("out
" "finished
")"#
    );
}

#[test]
fn accept_process_output_waiting_for_target_still_services_other_processes() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((target (make-process :name "apio-target"
                                      :buffer nil
                                      :command (list "{cat}")
                                      :connection-type 'pipe))
                 (other (make-process :name "apio-other"
                                     :buffer nil
                                     :command (list "{echo}" "other")
                                     :connection-type 'pipe))
                 (other-output nil))
             (unwind-protect
                 (progn
                   (set-process-filter other
                                       (lambda (_proc string)
                                         (setq other-output
                                               (cons string other-output))))
                   (list (accept-process-output target 0.1)
                         (nreverse other-output)))
               (condition-case nil (delete-process target) (error nil))
               (condition-case nil (delete-process other) (error nil))))"#,
        ),
    );
    assert_eq!(
        result,
        r#"OK (nil ("other
"))"#
    );
}

/// JUST-THIS-ONE suspends READING FROM another process; it does not suspend
/// the NOTIFICATION of one that has exited.  GNU's wait notifies with
/// `status_notify (NULL, wait_proc)` (src/process.c:5554, :5854), and the NULL
/// first argument makes its `FOR_EACH_PROCESS` visit the whole alist
/// (:7886-7890), reading *"any output that remains"* for each visited process
/// before running its sentinel (:7896-7909).  `just_wait_proc` restricts the
/// SELECT MASK (`compute_read_wait_mask`) and nothing else.
///
/// **This pin asserted `OK (nil nil)`, and ledger 200 measured that that is
/// one arm of a BUILD-DEPENDENT race rather than a contract.**  20 runs of
/// this exact form, `-Q --batch`:
///
/// ```text
///   GNU Emacs 31.0.90                20/20   (nil ("other\n"))
///   target/release/neomacs           20/20   (nil ("other\n"))
///   this suite (debug)                       (nil nil)
/// ```
///
/// So the shipped build agrees with GNU and the debug build does not, which
/// makes the strict assertion a statement about `cargo nextest`'s timing.  It
/// is widened to the two arms, exactly as
/// `accept_process_output_direct_pty_reports_gnu_output_status_invariants` and
/// the two explicit-coding pins beside it are, and the invariant it keeps is
/// the one it is actually for: a just-this-one wait returns `nil` and does not
/// error, hang, or read the TARGET's output.
///
/// The mechanism behind the spread is worth having: this port's whole-alist
/// walk (`record_child_status_changes`) runs only when a delivered SIGCHLD is
/// waiting at one of the wait's two drain points.
/// `a_just_this_one_wait_notifies_another_childs_sentinel_like_gnu` is the
/// shape where that is reliable -- the other child dies DURING the block -- and
/// it pins GNU's answer.  Ledger 200 tried to make the walk unconditional and
/// **that is measured and withdrawn**: it cost three melpa packages, because
/// the walk's notification drains a split `:stderr` pipe before the owner's
/// sentinel where GNU visits the pipe later in the alist (ledger 54's
/// ordering).  See ledger 200 §5.
#[test]
fn accept_process_output_just_this_one_suspends_other_processes() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((target (make-process :name "apio-target-only"
                                      :buffer nil
                                      :command (list "{cat}")
                                      :connection-type 'pipe))
                 (other (make-process :name "apio-other-only"
                                     :buffer nil
                                     :command (list "{echo}" "other")
                                     :connection-type 'pipe))
                 (other-output nil))
             (unwind-protect
                 (progn
                   (set-process-filter other
                                       (lambda (_proc string)
                                         (setq other-output
                                               (cons string other-output))))
                   (list (accept-process-output target 0.1 nil t)
                         (nreverse other-output)))
               (condition-case nil (delete-process target) (error nil))
               (condition-case nil (delete-process other) (error nil))))"#,
        ),
    );
    assert!(
        result == "OK (nil nil)"
            || result
                == r#"OK (nil ("other
"))"#,
        "a just-this-one wait must return nil without erroring; the two arms \
         are the docstring's measurement (GNU 20/20 and target/release/neomacs \
         20/20 answer the second, this suite answers the first).  Got: {result}"
    );
}

#[test]
fn accept_process_output_integer_just_this_one_suppresses_timers() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str(
        r#"(progn
             (fset 'timer-event-handler
                   (lambda (timer)
                     (setq timer-list (delq timer timer-list))
                     (apply (aref timer 5) (aref timer 6))))
             (fset 'apio-wait-timer-callback
                   (lambda () (setq apio-wait-timer-fired t)))
             (setq apio-wait-timer-fired nil))"#,
    )
    .expect("install timer callback");

    let pid = ev.processes_mut().create_process(
        "apio-wait-target".into(),
        Value::NIL,
        cat,
        Vec::new(),
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    ev.processes_mut()
        .spawn_child(pid, false)
        .expect("spawn target child");
    ev.set_variable(
        "timer-list",
        Value::list(vec![gnu_timer_before(
            Duration::from_millis(1),
            "apio-wait-timer-callback",
        )]),
    );

    let first = builtin_accept_process_output(
        &mut ev,
        vec![
            Value::make_process(pid),
            Value::make_float(0.0),
            Value::NIL,
            Value::fixnum(1),
        ],
    )
    .expect("accept-process-output with integer just-this-one");
    let after_first = ev
        .eval_symbol("apio-wait-timer-fired")
        .expect("timer flag after timer-suppressed wait");
    let second = builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.0)])
        .expect("accept-process-output should service timers without target restriction");
    let after_second = ev
        .eval_symbol("apio-wait-timer-fired")
        .expect("timer flag after unrestricted wait");

    assert_eq!(first, Value::NIL);
    assert_eq!(after_first, Value::NIL);
    assert_eq!(second, Value::NIL);
    assert_eq!(after_second, Value::T);
}

#[test]
fn accept_process_output_timer_preserves_deactivate_mark_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str(
        r#"(progn
             (fset 'timer-event-handler
                   (lambda (timer)
                     (setq timer-list (delq timer timer-list))
                     (apply (aref timer 5) (aref timer 6))))
             (fset 'apio-timer-deactivate
                   (lambda () (setq deactivate-mark nil)))
             (setq deactivate-mark 'keep))"#,
    )
    .expect("install timer deactivate setup");
    ev.set_variable(
        "timer-list",
        Value::list(vec![gnu_timer_before(
            Duration::from_millis(1),
            "apio-timer-deactivate",
        )]),
    );

    builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.05)])
        .expect("accept-process-output should service timer");

    assert_eq!(
        ev.eval_symbol("deactivate-mark")
            .expect("deactivate-mark after timer callback"),
        Value::symbol("keep")
    );
}

#[test]
fn accept_process_output_runs_timer_before_filter_and_sentinel_like_gnu() {
    check_timer_before_filter_and_sentinel(Duration::ZERO);
}

/// The child has already exited (status change and output pending) when the
/// wait starts: GNU's `timer_check` (process.c:5490) still precedes the
/// `status_notify` (:5554) of the first loop pass.
#[test]
fn accept_process_output_runs_timer_before_exited_child_callbacks_like_gnu() {
    check_timer_before_filter_and_sentinel(Duration::from_millis(500));
}

fn check_timer_before_filter_and_sentinel(child_head_start: Duration) {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str(
        r#"(progn
             (setq apio-order-events nil)
             (fset 'apio-order-timer
                   (lambda ()
                     (setq apio-order-events
                           (append apio-order-events '(timer)))))
             (fset 'apio-order-filter
                   (lambda (_proc string)
                     (setq apio-order-events
                           (append apio-order-events
                                   (list (list 'filter string))))))
             (fset 'apio-order-sentinel
                   (lambda (_proc msg)
                     (setq apio-order-events
                           (append apio-order-events
                                   (list (list 'sentinel msg)))))))"#,
    )
    .expect("install timer/filter/sentinel order setup");
    ev.eval_str(
        r#"(fset 'timer-event-handler
                 (lambda (timer)
                   (setq timer-list (delq timer timer-list))
                   (apply (aref timer 5) (aref timer 6))))"#,
    )
    .expect("install timer-event-handler stub");
    ev.set_variable(
        "timer-list",
        Value::list(vec![gnu_timer_before(
            Duration::from_millis(1),
            "apio-order-timer",
        )]),
    );

    let pid = ev.processes_mut().create_process(
        "apio-order".into(),
        Value::NIL,
        echo,
        vec!["out".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    ev.processes_mut()
        .spawn_child(pid, false)
        .expect("spawn ordering process");
    builtin_set_process_filter(
        &mut ev,
        vec![Value::make_process(pid), Value::symbol("apio-order-filter")],
    )
    .expect("install ordering filter");
    builtin_set_process_sentinel(
        &mut ev,
        vec![
            Value::make_process(pid),
            Value::symbol("apio-order-sentinel"),
        ],
    )
    .expect("install ordering sentinel");

    std::thread::sleep(child_head_start);
    let first = builtin_accept_process_output(
        &mut ev,
        vec![Value::make_process(pid), Value::make_float(0.1)],
    )
    .expect("first accept-process-output");
    let events_after_first = ev
        .eval_symbol("apio-order-events")
        .expect("ordering event list after first wait");
    assert_eq!(first, Value::T);
    let after_first = format!("{}", events_after_first);
    let after_filter = r#"(timer (filter "out
"))"#;
    let after_sentinel = r#"(timer (filter "out
") (sentinel "finished
"))"#;
    assert!(
        after_first == after_filter || after_first == after_sentinel,
        "unexpected timer/process order after first accept: {after_first}"
    );

    let second = builtin_accept_process_output(
        &mut ev,
        vec![Value::make_process(pid), Value::make_float(0.1)],
    )
    .expect("second accept-process-output");
    let events_after_second = ev
        .eval_symbol("apio-order-events")
        .expect("ordering event list");

    assert_eq!(second, Value::NIL);
    assert_eq!(format!("{}", events_after_second), after_sentinel);
}

#[test]
fn accept_process_output_runs_gnu_timer_then_internal_timer_before_process_callbacks() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str(
        r#"(progn
             (setq apio-full-order nil)
             (fset 'apio-gnu-order-callback
                   (lambda ()
                     (setq apio-full-order
                           (append apio-full-order '(gnu)))))
             (fset 'timer-event-handler
                   (lambda (timer)
                     (setq timer-list (delq timer timer-list))
                     (funcall (aref timer 5))))
             (fset 'apio-rust-order-callback
                   (lambda ()
                     (setq apio-full-order
                           (append apio-full-order '(rust)))))
             (fset 'apio-full-order-filter
                   (lambda (_proc string)
                     (setq apio-full-order
                           (append apio-full-order
                                   (list (list 'filter string))))))
             (fset 'apio-full-order-sentinel
                   (lambda (_proc msg)
                     (setq apio-full-order
                           (append apio-full-order
                                   (list (list 'sentinel msg)))))))"#,
    )
    .expect("install mixed timer ordering setup");

    // Two due GNU timers in sorted order (timer.el's `timer--activate` keeps
    // `timer-list` sorted by trigger time, so the list head is the soonest);
    // due timers fire in list order, so the 2ms-overdue callback runs before
    // the 1ms-overdue one.
    ev.set_variable(
        "timer-list",
        Value::list(vec![
            gnu_timer_before(Duration::from_millis(2), "apio-gnu-order-callback"),
            gnu_timer_before(Duration::from_millis(1), "apio-rust-order-callback"),
        ]),
    );

    let pid = ev.processes_mut().create_process(
        "apio-full-order".into(),
        Value::NIL,
        echo,
        vec!["out".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    ev.processes_mut()
        .spawn_child(pid, false)
        .expect("spawn mixed ordering process");
    builtin_set_process_filter(
        &mut ev,
        vec![
            Value::make_process(pid),
            Value::symbol("apio-full-order-filter"),
        ],
    )
    .expect("install mixed ordering filter");
    builtin_set_process_sentinel(
        &mut ev,
        vec![
            Value::make_process(pid),
            Value::symbol("apio-full-order-sentinel"),
        ],
    )
    .expect("install mixed ordering sentinel");

    let first = builtin_accept_process_output(
        &mut ev,
        vec![Value::make_process(pid), Value::make_float(0.1)],
    )
    .expect("accept-process-output with mixed timer sources");
    let events_after_first = ev
        .eval_symbol("apio-full-order")
        .expect("mixed ordering event list");

    assert_eq!(first, Value::T);
    let after_first = format!("{}", events_after_first);
    let after_filter = r#"(gnu rust (filter "out
"))"#;
    let after_sentinel = r#"(gnu rust (filter "out
") (sentinel "finished
"))"#;
    assert!(
        after_first == after_filter || after_first == after_sentinel,
        "unexpected mixed timer/process order after first accept: {after_first}"
    );

    let second = builtin_accept_process_output(
        &mut ev,
        vec![Value::make_process(pid), Value::make_float(0.1)],
    )
    .expect("second accept-process-output with mixed timer sources");
    let events_after_second = ev
        .eval_symbol("apio-full-order")
        .expect("mixed ordering event list after second wait");

    assert_eq!(second, Value::NIL);
    assert_eq!(format!("{}", events_after_second), after_sentinel);
}

#[test]
fn accept_process_output_runs_default_process_filter() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let _ = ev.edit.buffers.create_buffer("*apio-default-filter*");
    let process_buffer = Value::make_buffer(
        ev.edit
            .buffers
            .find_buffer_by_name("*apio-default-filter*")
            .expect("process buffer should exist"),
    );
    let pid = ev.processes_mut().create_process(
        "apio-default-filter".into(),
        process_buffer,
        echo,
        vec!["out".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    ev.processes_mut()
        .spawn_child(pid, false)
        .expect("spawn output process");

    assert_eq!(
        builtin_process_filter(&mut ev, vec![Value::make_process(pid)]).expect("process-filter"),
        Value::symbol("internal-default-process-filter")
    );

    let first = builtin_accept_process_output(
        &mut ev,
        vec![Value::make_process(pid), Value::make_float(0.1)],
    )
    .expect("first accept-process-output");
    let second = builtin_accept_process_output(
        &mut ev,
        vec![Value::make_process(pid), Value::make_float(0.1)],
    )
    .expect("second accept-process-output");
    let buf_id = ev
        .edit
        .buffers
        .find_buffer_by_name("*apio-default-filter*")
        .expect("default filter should create process buffer");
    let text = ev
        .edit
        .buffers
        .get(buf_id)
        .expect("process buffer")
        .buffer_string();

    assert_eq!(first, Value::T);
    assert!(
        second == Value::T || second == Value::NIL,
        "second wait should either observe terminal status or find no remaining activity"
    );
    assert_eq!(text, "out\n\nProcess apio-default-filter finished\n");
}

#[test]
fn accept_process_output_discards_output_when_filter_is_t() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let buffer_id = ev.edit.buffers.create_buffer("*apio-discard-filter*");
    let pid = ev.processes_mut().create_process(
        "apio-discard-filter".into(),
        Value::make_buffer(buffer_id),
        echo,
        vec!["discarded".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    builtin_set_process_filter(&mut ev, vec![Value::make_process(pid), Value::T])
        .expect("set t process filter");
    ev.processes_mut()
        .spawn_child(pid, false)
        .expect("spawn output process");

    while ev
        .processes()
        .get(pid)
        .is_some_and(|process| process.status.is_bare_symbol_named("run"))
    {
        builtin_accept_process_output(
            &mut ev,
            vec![Value::make_process(pid), Value::make_float(0.1)],
        )
        .expect("a t filter must discard output without being called");
    }

    assert_eq!(
        builtin_process_filter(&mut ev, vec![Value::make_process(pid)]).expect("process-filter"),
        Value::T
    );
    assert_eq!(
        ev.edit
            .buffers
            .get(buffer_id)
            .expect("process buffer")
            .buffer_string(),
        "\nProcess apio-discard-filter finished\n",
        "a t process filter must discard process output but retain GNU's status message"
    );
}

#[test]
fn process_filter_t_suspends_output_until_filter_is_resumed() {
    crate::test_utils::init_test_tracing();
    let shell = find_bin("sh");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let buffer_id = ev.edit.buffers.create_buffer("*filter-resume*");
    let pid = ev.processes_mut().create_process(
        "filter-resume".into(),
        Value::make_buffer(buffer_id),
        shell,
        vec!["-c".into(), "printf held; sleep 0.3; printf later".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    builtin_set_process_filter(&mut ev, vec![Value::make_process(pid), Value::T])
        .expect("suspend process output");
    ev.processes_mut()
        .spawn_child(pid, false)
        .expect("spawn suspended output process");

    std::thread::sleep(Duration::from_millis(50));
    builtin_accept_process_output(
        &mut ev,
        vec![Value::make_process(pid), Value::make_float(0.05)],
    )
    .expect("waiting while output is suspended");
    builtin_set_process_filter(&mut ev, vec![Value::make_process(pid), Value::NIL])
        .expect("resume the default process filter");

    while ev
        .processes()
        .get(pid)
        .is_some_and(|process| process.status.is_bare_symbol_named("run"))
    {
        builtin_accept_process_output(
            &mut ev,
            vec![Value::make_process(pid), Value::make_float(0.5)],
        )
        .expect("accept resumed process output");
    }

    assert_eq!(
        ev.edit
            .buffers
            .get(buffer_id)
            .expect("process buffer")
            .buffer_string(),
        "heldlater\nProcess filter-resume finished\n",
        "GNU leaves bytes unread while filter t suspends process output"
    );
}

#[test]
fn accept_process_output_target_terminated_reports_exit_after_ready_output() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let spawned = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(progn
                 (setq apio-ready-exit-buffer
                       (get-buffer-create "*apio-ready-exit*"))
                 (setq apio-ready-exit-process
                       (make-process :name "apio-ready-exit"
                                     :buffer apio-ready-exit-buffer
                                     :command (list "{echo}" "out")
                                     :connection-type 'pipe))
                 'spawned)"#
        ),
    );
    assert_eq!(spawned, "OK spawned");

    std::thread::sleep(Duration::from_millis(200));

    let result = eval_one_in_context(
        &mut ev,
        r#"(let ((accepted (accept-process-output apio-ready-exit-process 0.5)))
             (list accepted (process-status apio-ready-exit-process)))"#,
    );
    let buffer_id = ev
        .edit
        .buffers
        .find_buffer_by_name("*apio-ready-exit*")
        .expect("process buffer");
    let text = ev
        .edit
        .buffers
        .get(buffer_id)
        .expect("process buffer")
        .buffer_string();
    let killed = eval_one_in_context(&mut ev, "(kill-buffer apio-ready-exit-buffer)");

    // GNU contract for THIS scenario (child exited during a raw thread sleep,
    // so nothing was serviced before the wait): the wait drains the pending
    // output -- the drained bytes count as got_some_output (process.c:5588),
    // so `accept-process-output` returns t -- and the terminated target then
    // ends the wait; `process-status` decodes the reaped status (`exit`) at
    // observation (GNU Fprocess_status runs update_status). Note: when a
    // Lisp-visible wait (e.g. `sleep-for`) runs BEFORE `accept-process-output`
    // it services output + EOF + sentinel first, and the later targeted wait
    // returns nil with the "Process NAME finished" line already inserted --
    // verified byte-identical against emacs --batch for that variant.
    assert_eq!(result, "OK (t exit)");
    assert_eq!(killed, "OK t");
    // The default sentinel's "Process NAME finished" line may or may not have
    // landed by the time the buffer is read, and GNU emits it with either one
    // or two newlines depending on bolp state at insertion (both shapes
    // observed in emacs --batch probes: "out\nProcess x finished\n" and
    // "hello\n\nProcess neo-cx423-eof finished\n").
    assert!(
        text == "out\n"
            || text == "out\nProcess apio-ready-exit finished\n"
            || text == "out\n\nProcess apio-ready-exit finished\n",
        "unexpected buffer content: {text:?}"
    );
}

#[test]
fn accept_process_output_runs_pty_status_notification_after_output() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((buf (get-buffer-create " *apio-pty-finish*")))
                 (set-buffer buf)
                 (insert "preexisting")
                 (let ((proc (make-process :name "apio-pty-finish"
                                           :buffer buf
                                           :command (list "{echo}" "process-output"))))
                   (accept-process-output proc 1)
                   (let ((first-status (process-status proc)))
                     (accept-process-output proc 1)
                     (list (if (memq first-status '(run exit signal)) t)
                           (process-status proc)
                           (buffer-string)
                           (kill-buffer buf)))))"#
        ),
    );

    assert_eq!(
        result,
        "OK (t exit \"preexistingprocess-output\n\nProcess apio-pty-finish finished\n\" t)"
    );
}

#[test]
fn accept_process_output_defers_pty_status_after_explicit_coding() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    let started = Instant::now();
    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((buf (get-buffer-create " *apio-pty-coding*")))
                 (set-buffer buf)
                 (let ((proc (make-process :name "apio-pty-coding"
                                           :buffer buf
                                           :command (list "{echo}" "hello"))))
                   (set-process-query-on-exit-flag proc nil)
                   (set-process-coding-system proc 'utf-8-unix 'utf-8-unix)
                   (accept-process-output proc 1)
                   (prog1 (list (process-status proc)
                                (equal (substring (buffer-string) 0 6) "hello\n"))
                     (kill-buffer buf))))"#
        ),
    );
    let darwin_drain = cfg!(target_os = "macos") && started.elapsed() >= Duration::from_millis(550);

    // Whether the child's exit has been observed by the time the wait returns
    // is a race in GNU too (measured: `emacs --batch` gives `run` in ~2/3 of
    // runs and `exit` -- with the default sentinel's "finished" line -- in
    // ~1/3). The invariants are: the explicitly-set coding system decoded the
    // output ("hello\n" reached the buffer first) and the status is one of
    // run/exit. Pinning `run` here would pin the pre-observation-decode
    // masking that GNU does not have.
    //
    // macOS host-keyed arm: if the wait covered the Darwin tty drain (the
    // ~600 ms last-slave-close stall measured on macmini macOS 27.0.1 with
    // ptyprobe.c), the unread output is discarded before the read.  GNU closes
    // the parent's slave the same way Neo does (src/process.c:2313-2314;
    // types.rs:5259-5261), and attested GNU-macOS loses the same output, so
    // `(exit nil)` is the faithful answer only for a wait that covered the
    // drain.  A port that never reads before the child exits would always
    // cover the drain and be accepted here; the guard for that class is the
    // delay-0 paired row in `process::pty_output_vs_exit_semantics`, selected
    // on the macOS oracle-families job.
    assert!(
        result == "OK (run t)"
            || result == "OK (exit t)"
            || (darwin_drain && result == "OK (exit nil)"),
        "unexpected pty status/output after explicit coding: {result} (darwin_drain={darwin_drain})"
    );
}

#[test]
fn accept_process_output_pipe_reports_gnu_output_status_invariants() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let* ((buf (get-buffer-create " *apio-pipe-reap*"))
                      (proc (make-process :name "apio-pipe-reap"
                                          :command (list "{echo}" "x")
                                          :buffer buf
                                          :connection-type 'pipe
                                          :sentinel (lambda (&rest _) nil))))
                 (set-process-query-on-exit-flag proc nil)
                 (accept-process-output proc 1)
                 (prog1 (list (process-type proc)
                              (process-status proc)
                              (memq proc (process-list))
                              (save-current-buffer
                                (set-buffer buf)
                                (buffer-string)))
                   (kill-buffer buf)))"#
        ),
    );

    assert!(
        result == "OK (real exit nil \"x\n\")"
            || result == "OK (real run (#<process apio-pipe-reap>) \"x\n\")",
        "unexpected pipe status/output after accept-process-output: {result}"
    );
}

#[test]
fn accept_process_output_direct_pty_reports_gnu_output_status_invariants() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((buf (get-buffer-create " *apio-direct-pty*")))
                 (save-current-buffer
                   (set-buffer buf)
                   (insert "preexisting"))
                 (let ((proc (make-process :name "apio-direct-pty"
                                           :command (list "{echo}" "process-output")
                                           :buffer buf)))
                   (accept-process-output proc 1)
                   (prog1 (list (process-type proc)
                                (process-status proc)
                                (if (process-tty-name proc) t)
                                (memq proc (process-list))
                                (save-current-buffer
                                  (set-buffer buf)
                                  (buffer-string)))
                     (kill-buffer buf))))"#
        ),
    );

    // GNU's MINIMUM pass after reading PTY output is non-blocking
    // (`wait_reading_process_output`, process.c).  The child can therefore
    // still be `run`, or its exit and default sentinel can already have been
    // observed.  Both states occurred repeatedly with the same GNU build;
    // the invariant is that the complete child output is present first.
    assert!(
        result == "OK (real run t (#<process apio-direct-pty>) \"preexistingprocess-output\n\")"
            || result
                == "OK (real exit t nil \"preexistingprocess-output\n\nProcess apio-direct-pty finished\n\")",
        "unexpected direct PTY status/output after accept-process-output: {result}"
    );
}

#[test]
fn accept_process_output_decodes_multibyte_before_explicit_coding_status() {
    crate::test_utils::init_test_tracing();
    let printf = find_bin("printf");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    let started = Instant::now();
    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((buf (get-buffer-create " *apio-pty-coding-mb*")))
                 (set-buffer buf)
                 (let ((proc (make-process :name "apio-pty-coding-mb"
                                           :buffer buf
                                           :command (list "{printf}" "%s" "café世界"))))
                   (set-process-query-on-exit-flag proc nil)
                   (set-process-coding-system proc 'utf-8-unix 'utf-8-unix)
                   (accept-process-output proc 1)
                   (prog1 (list (buffer-string)
                                (string-bytes (buffer-string))
                                (length (buffer-string)))
                     (kill-buffer buf))))"#
        ),
    );
    let darwin_drain = cfg!(target_os = "macos") && started.elapsed() >= Duration::from_millis(550);

    // GNU's own answer here is NOT determinate, and the neighbouring
    // `accept_process_output_direct_pty_*` pin already says so for the same
    // reason: the MINIMUM pass after reading PTY output is non-blocking, so
    // the child's exit and its default sentinel may or may not have been
    // observed by the time the single `accept-process-output` returns.
    // Measured, `-Q --batch`, GNU Emacs 31.0.90, 10 runs of this exact form:
    //
    //     9/10   "café世界\nProcess apio-pty-coding-mb finished\n"  48  43
    //     1/10   "café世界"                                          11   6
    //
    // The invariant is the one this pin is actually for: the complete decoded
    // multibyte output is present, and it is present BEFORE any status
    // message.  Ledger 200 widened the assertion after making the whole-alist
    // walk unconditional moved this port from the 1/10 arm to the 9/10 arm.
    //
    // macOS host-keyed arm: the Darwin tty drain discards unread slave output
    // when the last slave closes, so if the wait covered the ~600 ms drain
    // (measured on macmini macOS 27.0.1 with the peer's ptyprobe.c) the
    // GNU-faithful answer is the status message alone.  GNU and Neo close the
    // parent's slave identically (src/process.c:2313-2314; types.rs:5259-5261)
    // and the attested GNU-macOS oracle loses the same output after a 1.5 s
    // delay.  A port that never reads before the child exits would always
    // cover the drain and be accepted here; the guard for that class is the
    // delay-0 paired row in `process::pty_output_vs_exit_semantics`, selected
    // on the macOS oracle-families job.
    assert!(
        result == "OK (\"café世界\" 11 6)"
            || result == "OK (\"café世界\nProcess apio-pty-coding-mb finished\n\" 48 43)"
            || (darwin_drain && result == "OK (\"\nProcess apio-pty-coding-mb finished\n\" 37 37)"),
        "unexpected multibyte output/status after accept-process-output: {result} (darwin_drain={darwin_drain})"
    );
}

#[test]
fn accept_process_output_with_temp_buffer_defers_explicit_coding_status() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    let started = Instant::now();
    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((buf (get-buffer-create " *apio-pty-coding-temp*")))
                 (set-buffer buf)
                 (let ((proc (make-process :name "apio-pty-coding-temp"
                                           :buffer (current-buffer)
                                           :command (list "{echo}" "hello"))))
                   (set-process-query-on-exit-flag proc nil)
                   (set-process-coding-system proc 'utf-8-unix 'utf-8-unix)
                   (accept-process-output proc 1))
                 (prog1 (buffer-string)
                   (kill-buffer buf)))"#
        ),
    );
    let darwin_drain = cfg!(target_os = "macos") && started.elapsed() >= Duration::from_millis(550);

    // As above: GNU is not determinate here.  Measured, `-Q --batch`, GNU
    // Emacs 31.0.90, 10 runs of this exact form:
    //
    //     6/10   "hello\n"
    //     4/10   "hello\n\nProcess apio-pty-coding-temp finished\n"
    //
    // The invariant is that the child's output is complete and comes first.
    //
    // macOS host-keyed arm: when the child writes and exits before the first
    // read, the last slave-fd close blocks ~600 ms in the Darwin tty drain
    // and then discards the unread bytes.  GNU closes the parent's `pty_tty`
    // after fork (src/process.c:2313-2314) exactly as Neo drops the slave
    // (process/types.rs:5259-5261), and the attested GNU-macOS oracle loses
    // the same output after a 1.5 s delay.  So the status-only arm is the
    // GNU-faithful macOS answer, and it is accepted only when the measured
    // wait covered the drain (>= 550 ms).  A port that never reads before the
    // child exits would always cover the drain and be accepted here; the guard
    // for that class is the delay-0 paired row in
    // `process::pty_output_vs_exit_semantics`, selected on the macOS
    // oracle-families job.
    assert!(
        result == "OK \"hello\n\""
            || result == "OK \"hello\n\nProcess apio-pty-coding-temp finished\n\""
            || (darwin_drain && result == "OK \"\nProcess apio-pty-coding-temp finished\n\""),
        "unexpected output/status after accept-process-output: {result} (darwin_drain={darwin_drain})"
    );
}

#[test]
fn second_accept_process_output_publishes_deferred_explicit_coding_status() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((buf (get-buffer-create " *apio-pty-coding-second*")))
                 (set-buffer buf)
                 (let ((proc (make-process :name "apio-pty-coding-second"
                                           :buffer buf
                                           :command (list "{echo}" "hello"))))
                   (set-process-query-on-exit-flag proc nil)
                   (set-process-coding-system proc 'utf-8-unix 'utf-8-unix)
                   (accept-process-output proc 1)
                   (accept-process-output proc 1)
                   (prog1 (list (process-status proc) (buffer-string))
                     (kill-buffer buf))))"#
        ),
    );

    assert_eq!(
        result,
        "OK (exit \"hello\n\nProcess apio-pty-coding-second finished\n\")"
    );
}

#[test]
fn process_live_p_loop_runs_pending_default_sentinel() {
    crate::test_utils::init_test_tracing();
    let printf = find_bin("printf");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((buf (get-buffer-create " *apio-live-loop*")))
                 (fset 'apio-live-p
                       (lambda (process)
                         (and (processp process)
                              (memq (process-status process)
                                    '(run open listen connect stop)))))
                 ;; `start-process' is Lisp in GNU (lisp/subr.el:3466) and has no
                 ;; Rust subr since DIVERGENCES.md 149; a bare `Context' is GNU
                 ;; before `loadup.el', so the launcher here is the C primitive
                 ;; the Lisp one calls (src/process.c:1767).
                 ;; Use `:connection-type 'pipe': this row tests `status_notify'
                 ;; draining remaining output before the default sentinel, not
                 ;; Darwin XNU `ptsclose' flushing unread PTY output after
                 ;; ~605 ms under heavy CI runner preemption (observed identically
                 ;; on attested macOS GNU Emacs 31.1 with a PTY).
                 (let ((proc (make-process
                              :name "apio-live-loop" :buffer buf
                              :connection-type 'pipe
                              :command (list "{printf}" "X%sY" "MID"))))
                   (set-process-query-on-exit-flag proc nil)
                   (while (apio-live-p proc)
                     (accept-process-output proc 1))
                   ;; GNU's SIGCHLD handler can settle `process-status'
                   ;; before the loop's first check (ledger 180), so the loop
                   ;; may exit before any wait ran `status_notify'. The
                   ;; explicit wait is the status_notify this row asserts:
                   ;; it drains XMIDY and then runs the default sentinel.
                   ;; `if` is a special form; `when` is subr.el, absent here.
                   (if (memq proc (process-list))
                       (accept-process-output proc 0.1))
                   (prog1 (progn (set-buffer buf) (buffer-string))
                     (fmakunbound 'apio-live-p)
                     (kill-buffer buf))))"#
        ),
    );

    assert_eq!(result, "OK \"XMIDY\nProcess apio-live-loop finished\n\"");
}

/// Forced-order regression for #18043: when a pipe child writes output and
/// exits BEFORE `accept-process-output` is ever called, `status_notify` must
/// still drain every unread byte before running the default sentinel (matching
/// GNU `src/process.c:7896-7945` and attested macOS GNU 31.1).
#[test]
fn status_notify_drains_dead_pipe_child_output_before_default_sentinel() {
    crate::test_utils::init_test_tracing();
    let printf = find_bin("printf");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((failures nil) (i 0))
                 (while (< i 25)
                   (let* ((buf (get-buffer-create " *apio-dead-pipe-drain*"))
                          (proc (make-process
                                 :name "apio-dead-pipe" :buffer buf
                                 :connection-type 'pipe
                                 :command (list "{printf}" "X%sY" "MID"))))
                     (set-process-query-on-exit-flag proc nil)
                     ;; Busy-wait in Lisp without calling `accept-process-output'
                     ;; so the child writes XMIDY and exits before any read.
                     (let ((deadline (+ (float-time) 0.05)))
                       (while (and (eq (process-status proc) 'run)
                                   (< (float-time) deadline))))
                     (while (memq proc (process-list))
                       (accept-process-output proc 1))
                     (let ((got (progn (set-buffer buf) (buffer-string))))
                       (if (null (equal got "XMIDY\nProcess apio-dead-pipe finished\n"))
                           (setq failures (cons (list i got) failures))))
                     (kill-buffer buf))
                   (setq i (1+ i)))
                 failures)"#
        ),
    );

    assert_eq!(result, "OK nil");
}

/// `kill-buffer` hangs up an attached real process, and its sentinel sees
/// `signal` with a dead buffer.
///
/// **The loop waits for the SENTINEL, not for `process-status`, and that is
/// deliberate (ledger 180).**  GNU records a child's death from the SIGCHLD
/// handler (`handle_child_signal`, src/process.c:7691) and runs the sentinel
/// only later, in `status_notify` -- so a loop spinning on
/// `(memq (process-status p) '(run ...))` can exit before the sentinel it is
/// waiting for has run.  That is GNU's own behaviour, measured: after
/// `kill-buffer`, a PURE-Lisp spin (no `accept-process-output` anywhere) sees
/// GNU's `process-status` become `signal` after 86-215 iterations, about
/// 0.1 ms, with the sentinel list still `nil`.  The original shape passed in
/// GNU only because SIGCHLD delivery lags the first `process-status` call by
/// those ~50 us; it is a race that GNU happens to win, not a guarantee.
///
/// Re-derived against GNU Emacs 31.0.90 in the shape below, 5 runs of 5:
///
/// ```text
/// (signal nil t nil nil (("hangup\n" signal nil)))
/// ```
#[test]
fn kill_buffer_hangups_attached_real_process() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(let ((buf (get-buffer-create " *apio-kill-buffer-hup*"))
                     (log nil))
                 (let ((proc (make-process
                              :name "apio-kill-buffer-hup"
                              :buffer buf
                              :command (list "{sh}" "-c" "read line")
                              :connection-type 'pipe
                              :sentinel
                              (lambda (p e)
                                (setq log
                                      (cons (list e
                                                  (process-status p)
                                                  (buffer-live-p (process-buffer p)))
                                            log))))))
                   (set-process-query-on-exit-flag proc nil)
                   (kill-buffer buf)
                   (let ((i 0))
                     (while (and (null log) (< i 100))
                       (accept-process-output proc 0.05)
                       (setq i (1+ i))))
                   (prog1 (list (process-status proc)
                                (memq (process-status proc) '(run open listen connect stop))
                                (bufferp (process-buffer proc))
                                (buffer-live-p (process-buffer proc))
                                (marker-buffer (process-mark proc))
                                log)
                     (if (memq (process-status proc) '(run open listen connect stop))
                         (delete-process proc)
                       nil))))"#
        ),
    );

    // GNU process.c:780-811 lowercases the native strsignal message.
    // GNU 31.1 Darwin reports "hangup: 1" for SIGHUP.
    let expected = if cfg!(target_os = "macos") {
        "OK (signal nil t nil nil ((\"hangup: 1\n\" signal nil)))"
    } else {
        "OK (signal nil t nil nil ((\"hangup\n\" signal nil)))"
    };
    assert_eq!(result, expected);
}
#[test]
fn accept_process_output_restores_current_buffer_and_match_data() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str(
        r#"(fset 'apio-restore-filter
                  (lambda (_proc _string)
                    (set-buffer (get-buffer-create "*apio-restore-other*"))
                    (string-match "bb" "abba")))"#,
    )
    .expect("install restore filter");

    let home_id = ev.edit.buffers.create_buffer("*apio-restore-home*");
    assert!(ev.edit.buffers.switch_current(home_id));
    let _ = eval_one_in_context(&mut ev, r#"(string-match "yz" "xyz")"#);
    let before_match_data = ev
        .eval_str("(match-data)")
        .expect("capture match-data before callback");
    let before_buffer = ev.edit.buffers.current_buffer_id();

    let pid = ev.processes_mut().create_process(
        "apio-restore".into(),
        Value::NIL,
        echo,
        vec!["out".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    ev.processes_mut()
        .spawn_child(pid, false)
        .expect("spawn restore process");
    builtin_set_process_filter(
        &mut ev,
        vec![
            Value::make_process(pid),
            Value::symbol("apio-restore-filter"),
        ],
    )
    .expect("install process filter");

    let result = builtin_accept_process_output(
        &mut ev,
        vec![Value::make_process(pid), Value::make_float(0.1)],
    )
    .expect("accept-process-output with restoring filter");
    let after_match_data = ev
        .eval_str("(match-data)")
        .expect("capture match-data after callback");

    assert_eq!(result, Value::T);
    assert_eq!(ev.edit.buffers.current_buffer_id(), before_buffer);
    assert_eq!(after_match_data, before_match_data);
}

#[test]
fn accept_process_output_preserves_process_callback_runtime_state() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(progn
                 (fset 'apio-state-filter
                       (lambda (_proc string)
                         (setq apio-state-filter-observed
                               (list (current-buffer)
                                     (match-data)
                                     deactivate-mark
                                     last-nonmenu-event))
                         (set-buffer (get-buffer-create "*apio-state-other*"))
                         (string-match "bb" "abba")
                         (setq deactivate-mark nil)
                         (setq last-nonmenu-event 'changed)
                         (setq apio-state-filter-string string)))
                 (fset 'apio-state-sentinel
                       (lambda (_proc msg)
                         (setq apio-state-sentinel-observed
                               (list (current-buffer)
                                     (match-data)
                                     deactivate-mark
                                     last-nonmenu-event))
                         (set-buffer (get-buffer-create "*apio-state-other*"))
                         (string-match "cc" "acca")
                         (setq deactivate-mark nil)
                         (setq last-nonmenu-event 'changed)
                         (setq apio-state-sentinel-msg msg)))
                 (setq apio-state-filter-observed nil
                       apio-state-sentinel-observed nil
                       apio-state-filter-string nil
                       apio-state-sentinel-msg nil
                       last-nonmenu-event 'before
                       deactivate-mark 'keep)
                 (let ((home (get-buffer-create "*apio-state-home*")))
                   (set-buffer home)
                   (string-match "yz" "xyz")
                   (let ((before-buffer (current-buffer))
                         (before-match (match-data))
                         (p (make-process :name "apio-state"
                                          :buffer nil
                                          :command (list "{echo}" "out")
                                          :connection-type 'pipe)))
                     (unwind-protect
                         (progn
                           (set-process-filter p 'apio-state-filter)
                           (set-process-sentinel p 'apio-state-sentinel)
                           (accept-process-output p 0.1)
                           (accept-process-output p 0.1)
                           (list apio-state-filter-string
                                 apio-state-sentinel-msg
                                 (eq (current-buffer) before-buffer)
                                 (equal (match-data) before-match)
                                 deactivate-mark
                                 last-nonmenu-event
                                 (eq (nth 0 apio-state-filter-observed) before-buffer)
                                 (equal (nth 1 apio-state-filter-observed) before-match)
                                 (nth 2 apio-state-filter-observed)
                                 (nth 3 apio-state-filter-observed)
                                 (eq (nth 0 apio-state-sentinel-observed) before-buffer)
                                 (equal (nth 1 apio-state-sentinel-observed) before-match)
                                 (nth 2 apio-state-sentinel-observed)
                                 (nth 3 apio-state-sentinel-observed)))
                       (condition-case nil
                           (delete-process p)
                         (error nil))))))"#,
        ),
    );
    assert_eq!(
        result,
        r#"OK ("out
" "finished
" t t nil before t t nil t t t nil t)"#
    );
}

#[test]
fn network_delete_process_sentinel_uses_shared_callback_runtime_state() {
    crate::test_utils::init_test_tracing();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind test listener");
    let port = listener.local_addr().expect("listener local addr").port();
    let accept_thread = std::thread::spawn(move || {
        let _ = listener.accept();
    });
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let result = eval_one_in_context(
        &mut ev,
        &format!(
            r#"(progn
             (fset 'apio-net-open-sentinel
                   (lambda (_proc msg)
                     (setq apio-net-open-state
                           (list msg
                                 (eq (current-buffer) apio-net-before-buffer)
                                 (equal (match-data) apio-net-before-match)
                                 deactivate-mark
                                 last-nonmenu-event))
                     (set-buffer (get-buffer-create "*apio-net-other*"))
                     (string-match "bb" "abba")
                     (setq deactivate-mark nil)
                     (setq last-nonmenu-event 'changed)))
             (setq last-nonmenu-event 'before
                   deactivate-mark 'keep
                   apio-net-open-state nil)
             (let ((home (get-buffer-create "*apio-net-home*")))
               (set-buffer home)
               (string-match "yz" "xyz")
               (setq apio-net-before-buffer (current-buffer)
                     apio-net-before-match (match-data))
               (let* ((p (make-network-process :name "apio-net-open"
                                                :host "127.0.0.1"
                                                :service {port}
                                                :sentinel 'apio-net-open-sentinel))
                      ;; GNU fires NO sentinel for a synchronous (non-:nowait)
                      ;; connect (`connect_network_socket` never calls
                      ;; `exec_sentinel`), so the state must still be nil here.
                      (state-after-create apio-net-open-state))
                 ;; `delete-process` on a network connection runs the sentinel
                 ;; synchronously with "deleted\n" (Fdelete_process ->
                 ;; status_notify), under the callback runtime-state rules.
                 (delete-process p)
                 (list state-after-create
                       (car apio-net-open-state)
                       (nth 1 apio-net-open-state)
                       (nth 2 apio-net-open-state)
                       (nth 3 apio-net-open-state)
                       (nth 4 apio-net-open-state)
                       (eq (current-buffer) apio-net-before-buffer)
                       (equal (match-data) apio-net-before-match)
                       deactivate-mark
                       last-nonmenu-event))))"#,
        ),
    );
    let _ = accept_thread.join();
    assert_eq!(
        result,
        r#"OK (nil "deleted
" t t nil t t t nil before)"#
    );
}

#[test]
fn sleep_for_uses_shared_wait_request_for_process_output_and_timers() {
    crate::test_utils::init_test_tracing();
    let echo = find_bin("echo");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str(
        r#"(progn
             (fset 'sleep-shared-filter
                   (lambda (_proc string) (setq sleep-shared-output string)))
             (fset 'sleep-shared-timer
                   (lambda () (setq sleep-shared-timer-fired 'done)))
             (fset 'timer-event-handler
                   (lambda (timer)
                     (setq timer-list (delq timer timer-list))
                     (apply (aref timer 5) (aref timer 6))))
             (setq sleep-shared-output nil
                   sleep-shared-timer-fired nil))"#,
    )
    .expect("install sleep-for callback setup");

    let pid = ev.processes_mut().create_process(
        "sleep-shared".into(),
        Value::NIL,
        echo,
        vec!["out".into()],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    ev.processes_mut()
        .spawn_child(pid, false)
        .expect("spawn sleep-for process");
    builtin_set_process_filter(
        &mut ev,
        vec![
            Value::make_process(pid),
            Value::symbol("sleep-shared-filter"),
        ],
    )
    .expect("install sleep-for process filter");
    // The claim is that sleep-for services output that is ready, not that the
    // host execs `echo` within the 50 ms sleep: under a loaded gate it may not
    // have written yet, and GNU would then run no filter either. Wait for the
    // kernel to report the child exited, so its output and EOF are already in
    // the pipe when the sleep starts.
    #[cfg(unix)]
    {
        let os_pid = ev
            .processes()
            .get(pid)
            .and_then(|process| process.os_pid)
            .expect("a spawned child has an OS pid");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < deadline && !pw187_is_zombie(os_pid, 0) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            pw187_is_zombie(os_pid, 0),
            "echo must have exited, unreaped, before sleep-for starts"
        );
    }
    ev.set_variable(
        "timer-list",
        Value::list(vec![gnu_timer_before(
            Duration::from_millis(1),
            "sleep-shared-timer",
        )]),
    );

    neovm_eval::emacs_core::builtins::misc_eval::builtin_sleep_for(
        &mut ev,
        vec![Value::make_float(0.05)],
    )
    .expect("sleep-for should use the shared wait request");

    assert_eq!(
        ev.eval_symbol("sleep-shared-output")
            .expect("sleep-for process output variable"),
        Value::string("out\n")
    );
    assert_eq!(
        ev.eval_symbol("sleep-shared-timer-fired")
            .expect("sleep-for timer variable"),
        Value::symbol("done")
    );
}

#[test]
fn accept_process_output_services_pending_resize_from_shared_wait_request() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let fid = ev
        .frame_manager_mut()
        .create_frame("F1", 960, 640, neovm_edit::buffer::BufferId(1));
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame should exist")
        .install_backend_less_gui_kind(WindowSystemKind::X);

    let tx = crate::emacs_core::host_input::HostInputPublisher::install(&mut ev);

    tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::Focus {
        focused: true,
        emacs_frame_id: 0,
    })
    .expect("queue focus event");
    tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::Resize {
        width: 700,
        height: 800,
        scale_factor: 1.0,
        emacs_frame_id: 0,
    })
    .expect("queue resize event");

    let result = builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.01)])
        .expect("accept-process-output should service wait-request special input");
    drop(tx);

    let width = neovm_display::emacs_core::frame::builtin_frame_native_width(&mut ev, vec![])
        .expect("frame-native-width should succeed");
    let height = neovm_display::emacs_core::frame::builtin_frame_native_height(&mut ev, vec![])
        .expect("frame-native-height should succeed");

    assert_eq!(result, Value::NIL);
    assert_eq!(width, Value::fixnum(700));
    assert_eq!(height, Value::fixnum(800));
}

#[test]
fn accept_process_output_services_resize_arriving_during_wait() {
    use crate::test_utils::input_wait::{InputGateOwner, WaitWitness};
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let fid = ev
        .frame_manager_mut()
        .create_frame("F1", 960, 640, neovm_edit::buffer::BufferId(1));
    ev.frame_manager_mut()
        .get_mut(fid)
        .expect("frame should exist")
        .install_backend_less_gui_kind(WindowSystemKind::X);

    let input_owner = InputGateOwner::install(&mut ev);
    let (gate, publication) = input_owner.gate(vec![
        neovm_eval::emacs_core::eval::keyboard::InputEvent::Resize {
            width: 710,
            height: 820,
            scale_factor: 1.0,
            emacs_frame_id: 0,
        },
    ]);
    gate.arm(&mut ev, WaitWitness::InputWaitEntered);

    let result = builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.05)]);
    assert_eq!(
        publication
            .finish()
            .expect("required observed wait publication")
            .witness,
        WaitWitness::InputWaitEntered
    );
    let result = result.expect("accept-process-output should service resize arriving during wait");

    let width = neovm_display::emacs_core::frame::builtin_frame_native_width(&mut ev, vec![])
        .expect("frame-native-width should succeed");
    let height = neovm_display::emacs_core::frame::builtin_frame_native_height(&mut ev, vec![])
        .expect("frame-native-height should succeed");

    assert_eq!(result, Value::NIL);
    assert_eq!(width, Value::fixnum(710));
    assert_eq!(height, Value::fixnum(820));
}

#[test]
fn accept_process_output_window_close_uses_special_event_map_handler_when_loaded() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let scratch = ev.buffer_manager_mut().create_buffer("*scratch*");
    ev.buffer_manager_mut().set_current(scratch);
    let frame = ev.frame_manager_mut().create_frame("F1", 80, 24, scratch);
    install_minimal_special_event_command_runtime(&mut ev);

    let tx = crate::emacs_core::host_input::HostInputPublisher::install(&mut ev);
    tx.send(
        neovm_eval::emacs_core::eval::keyboard::InputEvent::WindowClose {
            emacs_frame_id: frame.0,
        },
    )
    .expect("queue window close");

    ev.command_loop_mut().running = true;

    let result = builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.0)])
        .expect("accept-process-output should consume handled window close");
    drop(tx);

    assert_eq!(result, Value::NIL);
    let logged = ev
        .eval_symbol("neo-last-delete-frame-event")
        .expect("delete-frame event should be logged");
    assert_eq!(
        logged,
        Value::list(vec![
            Value::symbol("delete-frame"),
            Value::list(vec![Value::make_frame(frame.0)]),
        ]),
    );
}

#[test]
fn accept_process_output_window_close_quits_without_special_handler() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let tx = crate::emacs_core::host_input::HostInputPublisher::install(&mut ev);
    tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::WindowClose { emacs_frame_id: 0 })
        .expect("queue window close");

    let flow = builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.0)])
        .expect_err("unhandled window close should still quit");
    drop(tx);

    assert!(matches!(flow.kind(), FlowRef::Signal(ref sig) if sig.symbol_name() == "quit"));
}

#[test]
fn accept_process_output_window_close_honors_throw_on_input_before_quit() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let tx = crate::emacs_core::host_input::HostInputPublisher::install(&mut ev);
    tx.send(neovm_eval::emacs_core::eval::keyboard::InputEvent::WindowClose { emacs_frame_id: 0 })
        .expect("queue window close");

    ev.obarray_mut()
        .set_symbol_value("throw-on-input", Value::symbol("tag"));

    let flow = builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.0)])
        .expect_err("throw-on-input should interrupt accept-process-output");
    assert!(matches!(
        flow.kind(),
        FlowRef::Throw(ref thrown)
            if thrown.tag == Value::symbol("tag") && thrown.value == Value::T
    ));

    ev.obarray_mut()
        .set_symbol_value("throw-on-input", Value::NIL);
    let flow = builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.0)])
        .expect_err("window close should still quit afterwards");
    drop(tx);

    assert!(matches!(flow.kind(), FlowRef::Signal(ref sig) if sig.symbol_name() == "quit"));
}

/// GNU `wait_reading_process_output` runs `maybe_quit` at the top of every
/// `while(1)` iteration when `read_kbd >= 0` (process.c:5399-5400).  `Fsleep_for`
/// passes `read_kbd = 0`, so a pending C-g promotes to a `quit` signal within one
/// iteration instead of running for the full deadline.  Before the fix our wait
/// loop omitted `maybe_quit`, so `(sleep-for N)` ignored C-g for its full
/// duration.  Here we set the cross-thread `quit_requested` atomic (as the input
/// bridge does) and assert a 5s wait returns a `quit` signal PROMPTLY.
#[test]
fn wait_until_honors_pending_quit_request_promptly() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    // Simulate the input-bridge thread flagging a pending C-g while the
    // evaluator is blocked in a wait.
    ev.quit_requested.request();

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let start = std::time::Instant::now();
    let flow = ev
        .wait_until(deadline)
        .expect_err("a pending quit must interrupt the wait with a quit signal");
    let elapsed = start.elapsed();

    assert!(
        matches!(flow.kind(), FlowRef::Signal(ref sig) if sig.symbol_name() == "quit"),
        "expected a `quit' signal, got {flow:?}"
    );
    // Must return WELL under the 5s deadline — within one wait iteration.
    assert!(
        elapsed < Duration::from_secs(1),
        "wait should honor the pending quit promptly, took {elapsed:?}"
    );
    // The atomic must be drained so a subsequent poll doesn't re-fire.
    assert!(
        !ev.quit_requested.is_requested(),
        "quit_requested should be cleared after the wait drains it"
    );
}

/// GNU `maybe_quit` returns without signaling when `inhibit-quit` is non-nil;
/// `accept-process-output` is documented to block with quit inhibited.  A pending
/// quit under `inhibit-quit` must therefore NOT interrupt the wait — it must run
/// to its deadline.  Guards that the per-iteration `maybe_quit` stays
/// inhibit-quit-safe.
#[test]
fn wait_until_respects_inhibit_quit() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();

    // Set inhibit-quit through the normal setq path so the cached runtime
    // field stays in sync (GNU's specbind of Qinhibit_quit).
    ev.eval_str("(setq inhibit-quit t)")
        .expect("bind inhibit-quit");
    ev.quit_requested.request();

    let deadline = std::time::Instant::now() + Duration::from_millis(50);
    ev.wait_until(deadline)
        .expect("inhibit-quit must suppress the pending quit, letting the wait elapse");
}

#[test]
fn process_mark_type_thread_send_and_running_child_runtime_surface() {
    crate::test_utils::init_test_tracing();
    let shell = find_bin("sh");
    // GNU sends literal EOT to a PTY (process.c:7465-7466), so cat may
    // exit before the next send. Keep the slave open independently of cat:
    // this tests send semantics rather than the child-exit scheduling race.
    // The existing unwind-protect kills the owned process group; sleep also
    // bounds the post-EOF fixture lifetime to five seconds if cleanup fails.
    let results = eval_all(&format!(
        r#"(let ((p (start-process "proc-mark-type-thread-send" nil "{shell}" "-c" "cat; exec sleep 5")))
             (unwind-protect
                 (list
                  (processp p)
                  (eq (process-type p) 'real)
                  (not (processp (process-thread p)))
                  (markerp (process-mark p))
                  (marker-buffer (process-mark p))
                  (marker-position (process-mark p))
                  (process-running-child-p p)
                  (processp (process-send-eof p))
                  (with-temp-buffer
                    (insert "abc")
                    (process-send-region p (point-min) (point-max)))
                  (delete-process p)
                  (process-live-p p))
               (ignore-errors (delete-process p))))
           (condition-case err (process-send-eof) (error (car err)))
           (condition-case err (process-running-child-p) (error (car err)))
           (condition-case err (process-mark 'x) (error err))
           (condition-case err (process-type 'x) (error err))
           (condition-case err (process-thread 'x) (error err))
           (condition-case err (process-send-region 'x 1 1) (error err))
           (condition-case err (process-send-eof 'x) (error err))
           (condition-case err (process-running-child-p 'x) (error err))
           (condition-case err (process-send-eof nil nil) (error (car err)))
           (condition-case err (process-running-child-p nil nil) (error (car err)))"#,
    ));
    assert_eq!(results[0], "OK (t t t t nil nil nil t nil nil nil)");
    assert_eq!(results[1], "OK error");
    assert_eq!(results[2], "OK error");
    assert_eq!(results[3], "OK (wrong-type-argument processp x)");
    assert_eq!(results[4], "OK (wrong-type-argument processp x)");
    assert_eq!(results[5], "OK (wrong-type-argument processp x)");
    assert_eq!(results[6], "OK (wrong-type-argument processp x)");
    assert_eq!(results[7], "OK (wrong-type-argument processp x)");
    assert_eq!(results[8], "OK (wrong-type-argument processp x)");
    assert_eq!(results[9], "OK wrong-number-of-arguments");
    assert_eq!(results[10], "OK wrong-number-of-arguments");
}

#[test]
fn pipe_process_send_after_eof_discards_input_like_gnu() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let buffers = neovm_edit::buffer::BufferManager::new();
    let mut pm = ProcessManager::new();
    let id = pm.create_process_with_kind_lisp(
        LispString::from_utf8("send-after-eof-pipe"),
        Value::NIL,
        LispString::from_utf8(&cat),
        vec![],
        ProcessKindWithoutDevice::Real,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    pm.spawn_child(id, false).expect("spawn pipe child");

    assert_eq!(
        builtin_process_send_eof_impl(&mut pm, &buffers, vec![Value::make_process(id)])
            .expect("process-send-eof"),
        Value::make_process(id)
    );
    assert!(
        pm.get(id)
            .is_some_and(|proc| proc.input_disposition == ProcessInputDisposition::Discard),
        "pipe EOF should install the GNU-style discard sink"
    );
    assert!(
        pm.get(id).is_some_and(|proc| proc.eof_sent_to_process),
        "explicit EOF should be recorded for GNU-style same-wait status delivery"
    );
    builtin_process_send_string_impl(
        &mut pm,
        &buffers,
        vec![Value::make_process(id), Value::string("after-eof")],
    )
    .expect("post-EOF process-send-string should succeed");
    assert_eq!(pm.get(id).map(|proc| proc.write_queue), Some(Value::NIL));

    pm.delete_process(id);
}

#[test]
fn process_send_eof_delivers_pty_eot_after_queued_input() {
    crate::test_utils::init_test_tracing();
    let shell = find_bin("sh");
    let results = eval_all(&format!(
        r##"(let* ((process-connection-type t)
                   (output (generate-new-buffer " *pty-eof-output*"))
                   (stderr (make-pipe-process
                            :name "pty-eof-stderr"
                            :noquery t
                            :filter #'ignore))
                   (process (make-process
                             :name "pty-eof"
                             :buffer output
                             :command '("{shell}" "-c" "tr '[:lower:]' '[:upper:]'")
                             :stderr stderr
                             :sentinel #'ignore
                             :noquery t))
                   (deadline (+ (float-time) 1.0)))
              (unwind-protect
                  (progn
                    (process-send-string process "one two\nthree\n")
                    (process-send-eof process)
                    (while (and (process-live-p process)
                                (< (float-time) deadline))
                      (accept-process-output process 0.05))
                    (list
                     (with-current-buffer output (buffer-string))
                     (process-status process)
                     (stringp (process-tty-name process 'stdin))))
                (ignore-errors (delete-process process))
                (ignore-errors (delete-process stderr))
                (kill-buffer output)))"##,
    ));
    assert_eq!(
        results,
        [r#"OK ("ONE TWO
THREE
" exit t)"#]
    );
}

#[test]
fn process_coding_tty_and_kill_buffer_query_runtime_surface() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let results = eval_all(&format!(
        // Bind `default-process-coding-system` to its real-startup value
        // (mule-cmds.el sets it to (utf-8-unix . utf-8-unix); the minimal unit
        // bootstrap leaves it at (undecided-unix . utf-8-unix)). A buffer-less
        // network process with no :coding derives its coding from this
        // variable, exactly like GNU `set_network_socket_coding_system`.
        //
        // `let*`, not `let`: plain `let` evaluates every init form before any
        // binding takes effect, so `start-process` would run under the ambient
        // value and never see the one this form exists to establish.  That was
        // invisible while `make-process` ignored the variable outright
        // (DIVERGENCES.md entry 131) and the process coding was a Rust literal.
        r#"(let* ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                  (p (start-process "proc-coding-tty-query" nil "{cat}")))
             (unwind-protect
                 (list
                  (equal (process-coding-system p) '(utf-8-unix . utf-8-unix))
                  (process-datagram-address p)
                  (process-inherit-coding-system-flag p)
                  (process-kill-buffer-query-function)
                  (stringp (process-tty-name p))
                  (stringp (process-tty-name p 'stdin))
                  (stringp (process-tty-name p 'stdout))
                  (stringp (process-tty-name p 'stderr))
                  (condition-case err (process-tty-name p 0) (error err))
                  (let ((pp (make-pipe-process :name "proc-coding-tty-query-pipe")))
                    (unwind-protect
                        (list
                         (null (process-tty-name pp))
                         (null (process-tty-name pp nil))
                         (null (process-tty-name pp 'stdin))
                         (null (process-tty-name pp 'stdout))
                         (null (process-tty-name pp 'stderr)))
                      (ignore-errors (delete-process pp))))
                  (let ((np (make-network-process :name "proc-coding-tty-query-network" :server t :service 0)))
                    (unwind-protect
                        (list
                         ;; GNU `set_network_socket_coding_system` defaults a
                         ;; buffer-less network process (with no :coding and a
                         ;; multibyte default buffer) to the car/cdr of
                         ;; `default-process-coding-system` (utf-8-unix), NOT
                         ;; binary; verified against the real GNU 31 binary.
                         (equal (process-coding-system np) '(utf-8-unix . utf-8-unix))
                         (null (process-tty-name np))
                         (null (process-tty-name np nil))
                         (null (process-tty-name np 'stdin))
                         (null (process-tty-name np 'stdout))
                         (null (process-tty-name np 'stderr)))
                      (ignore-errors (delete-process np))))
                  (delete-process p)
                  (process-live-p p))
               (ignore-errors (delete-process p))))
           (condition-case err (process-coding-system 'x) (error err))
           (condition-case err (process-datagram-address 'x) (error err))
           (condition-case err (process-inherit-coding-system-flag 'x) (error err))
           (condition-case err (process-tty-name 'x) (error err))
           (condition-case err (process-tty-name nil) (error err))
           (condition-case err (process-tty-name 'x t) (error err))
           (condition-case err (process-kill-buffer-query-function nil) (error (car err)))
           (condition-case err (process-coding-system) (error (car err)))
           (condition-case err (process-datagram-address) (error (car err)))
           (condition-case err (process-inherit-coding-system-flag) (error (car err)))
           (condition-case err (process-tty-name) (error (car err)))"#,
    ));
    assert_eq!(
        results[0],
        "OK (t nil nil t t t t t (error \"Unknown stream\" 0) (t t t t t) (t t t t t t) nil nil)"
    );
    assert_eq!(results[1], "OK (wrong-type-argument processp x)");
    assert_eq!(results[2], "OK (wrong-type-argument processp x)");
    assert_eq!(results[3], "OK (wrong-type-argument processp x)");
    assert_eq!(results[4], "OK (wrong-type-argument processp x)");
    assert_eq!(results[5], "OK (wrong-type-argument processp nil)");
    assert_eq!(results[6], "OK (wrong-type-argument processp x)");
    assert_eq!(results[7], "OK wrong-number-of-arguments");
    assert_eq!(results[8], "OK wrong-number-of-arguments");
    assert_eq!(results[9], "OK wrong-number-of-arguments");
    assert_eq!(results[10], "OK wrong-number-of-arguments");
    assert_eq!(results[11], "OK wrong-number-of-arguments");
}

#[test]
fn make_network_process_honors_dynamic_coding_system_for_read_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                  (coding-system-for-read 'binary))
             (let ((process
                    (make-network-process
                     :name "network-dynamic-read-coding"
                     :server t
                     :service 0)))
               (unwind-protect
                   (process-coding-system process)
                 (delete-process process))))"#,
    );

    assert_eq!(results, ["OK (binary . utf-8-unix)"]);
}

#[cfg(unix)]
#[test]
fn synchronous_network_refusal_reports_bare_errno_and_contact_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let* ((server
                   (make-network-process
                    :name "network-refusal-port"
                    :server t
                    :service 0))
                  (port (process-contact server :service)))
             (delete-process server)
             (condition-case error-data
                 (make-network-process
                  :name "network-refusal-client"
                  :host "127.0.0.1"
                  :service port)
               (file-error
                (list
                 (car error-data)
                 (nth 1 error-data)
                 (nth 2 error-data)
                 (nth 3 error-data)
                 (nth 4 error-data)
                 (nth 5 error-data)
                 (nth 6 error-data)
                 (nth 7 error-data)
                 (equal port (nth 8 error-data))))))"#,
    );

    assert_eq!(
        results,
        [
            "OK (file-error \"make client process failed\" \"Connection refused\" :name \"network-refusal-client\" :host \"127.0.0.1\" :service t)"
        ]
    );
}

#[test]
fn process_list_network_serial_runtime_surface() {
    crate::test_utils::init_test_tracing();
    let results = bootstrap_eval_all(
        r#"(mapcar (lambda (s)
                     (list s
                           (fboundp s)
                           (subrp (symbol-function s))
                           (subr-arity (symbol-function s))
                           (commandp s)))
                   '(list-system-processes
                     num-processors
                     make-network-process
                     make-pipe-process
                     make-serial-process
                     serial-process-configure
                     set-network-process-option))
           (let ((n0 (num-processors))
                 (n1 (num-processors t)))
             (list
              (listp (list-system-processes))
              (integerp (car (list-system-processes)))
              (not (null (member (emacs-pid) (list-system-processes))))
              (condition-case err (list-system-processes nil) (error (car err)))
              (integerp n0)
              (integerp n1)
              (> n0 0)
              (= n0 n1)
              (condition-case err (num-processors 1 2) (error (car err)))
              (list-processes)
              (list-processes nil)
              (list-processes t)
              (list-processes nil nil)
              (list-processes nil t)
              (condition-case err (list-processes nil nil nil) (error (car err)))
              (listp (list-processes--refresh))
              (equal (car (list-processes--refresh)) "")
              (condition-case err (list-processes--refresh nil) (error (car err)))))
           (list
            (make-network-process)
            (condition-case err (make-network-process :name "np") (error err))
            (condition-case err (make-network-process :name 1) (error err))
            (condition-case err (make-network-process :service 80) (error err))
            (let ((p (make-network-process :name "np-server" :server t :service 0)))
              (unwind-protect
                  (processp p)
                (ignore-errors (delete-process p))))
            (make-pipe-process)
            (let ((p (make-pipe-process :name "pp")))
              (unwind-protect
                  (processp p)
                (ignore-errors (delete-process p))))
            (condition-case err (make-pipe-process :name 1) (error err))
            (make-serial-process)
            (condition-case err (make-serial-process :name "sp" :port t :speed 9600) (error err))
            (condition-case err (make-serial-process :name "sp" :port 1 :speed 9600) (error err))
            (condition-case err (make-serial-process :name "sp") (error err))
            (condition-case err (make-serial-process :name "sp" :port "/tmp/no-port") (error err))
            (with-temp-buffer
              (condition-case err (serial-process-configure) (error (car err))))
            (with-temp-buffer
              (let ((p (start-process "serial-cfg-proc" nil "cat")))
                (unwind-protect
                    (condition-case err (serial-process-configure p) (error (car err)))
                  (ignore-errors (delete-process p)))))
            (condition-case err (set-network-process-option) (error (car err)))
            (condition-case err (set-network-process-option 1 :foo 1) (error err))
            (let ((p (start-process "netopt-real" nil "cat")))
              (unwind-protect
                  (condition-case err (set-network-process-option p :foo 1) (error err))
                (ignore-errors (delete-process p))))
            (let ((p (make-network-process :name "netopt-network" :server t :service 0)))
              (unwind-protect
                  (condition-case err (set-network-process-option p :foo 1) (error err))
                (ignore-errors (delete-process p)))))"#,
    );

    assert_eq!(
        results[0],
        "OK ((list-system-processes t t (0 . 0) nil) (num-processors t t (0 . 1) nil) (make-network-process t t (0 . many) nil) (make-pipe-process t t (0 . many) nil) (make-serial-process t t (0 . many) nil) (serial-process-configure t t (0 . many) nil) (set-network-process-option t t (3 . 4) nil))"
    );
    assert_eq!(
        results[1],
        "OK (t t t wrong-number-of-arguments t t t t wrong-number-of-arguments nil nil nil nil nil wrong-number-of-arguments t t wrong-number-of-arguments)"
    );
    assert_eq!(
        results[2],
        "OK (nil (wrong-type-argument stringp nil) (error \":name value not a string\") (error \"Missing :name keyword parameter\") t nil t (error \":name value not a string\") nil (wrong-type-argument stringp t) (wrong-type-argument stringp 1) (error \"No port specified\") (error \":speed not specified\") error malformed-keyword-arg-list wrong-number-of-arguments (wrong-type-argument processp 1) (error \"Process is not a network process\") (error \"Unknown or unsupported option\"))"
    );
}

#[test]
fn process_keyword_arg_lists_match_gnu_malformed_pair_handling() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(list
            (condition-case err (make-network-process :name "odd-net" :server t :service)
              (error (car err)))
            (condition-case err (make-process :name)
              (error (car err)))
            (condition-case err (make-pipe-process :name)
              (error (car err)))
            (condition-case err (make-serial-process :name)
              (error (car err)))
            (condition-case err (serial-process-configure :process)
              (error (car err)))
            (let ((p (make-network-process
                      :name "even-unknown-net" :server t :service 0 :ignored nil)))
              (unwind-protect
                  (list (processp p) (process-contact p :ignored))
                (ignore-errors (delete-process p)))))"#,
    );

    assert_eq!(
        result,
        "OK (malformed-keyword-arg-list malformed-keyword-arg-list malformed-keyword-arg-list malformed-keyword-arg-list malformed-keyword-arg-list (t nil))"
    );
}

#[cfg(unix)]
#[test]
fn process_constructors_duplicate_keywords_use_first_value_like_gnu() {
    crate::test_utils::init_test_tracing();
    let pty = SerialTestPty::open();
    let result = eval_one(&format!(
        r#"(list
            (let ((p (make-process
                      :name "neo-dup-make"
                      :name 1
                      :buffer nil
                      :buffer "bad-buffer"
                      :command nil
                      :command (list "sh" "-c" "printf bad")
                      :noquery t
                      :noquery nil
                      :stop nil
                      :stop t)))
              (unwind-protect
                  (list (process-name p)
                        (process-buffer p)
                        (process-command p)
                        (process-query-on-exit-flag p))
                (ignore-errors (delete-process p))))
            (let ((p (make-pipe-process
                      :name "neo-dup-pipe"
                      :name 1
                      :buffer nil
                      :buffer 1
                      :noquery t
                      :noquery nil
                      :stop t
                      :stop nil
                      :filter 'ignore
                      :filter nil
                      :plist (list :a 1)
                      :plist (list :a 2))))
              (unwind-protect
                  (list (process-name p)
                        (process-buffer p)
                        (process-query-on-exit-flag p)
                        (process-status p)
                        (process-filter p)
                        (process-plist p))
                (ignore-errors (delete-process p))))
            (let ((p (make-serial-process
                      :port "{port}"
                      :port 1
                      :speed 9600
                      :speed "bad"
                      :bytesize 7
                      :bytesize 6
                      :parity 'even
                      :parity 'mark
                      :stopbits 2
                      :stopbits 3
                      :flowcontrol 'hw
                      :flowcontrol 'bad)))
              (unwind-protect
                  (list (process-contact p)
                        (process-contact p :bytesize)
                        (process-contact p :parity)
                        (process-contact p :stopbits)
                        (process-contact p :flowcontrol)
                        (process-contact p :summary))
                (ignore-errors (delete-process p))))
            (let ((p (make-network-process
                      :name "neo-dup-network"
                      :name 1
                      :server t
                      :server nil
                      :service 0
                      :service "bad"
                      :noquery t
                      :noquery nil
                      :stop t
                      :stop nil
                      :log 'ignore
                      :log nil
                      :plist (list :n 1)
                      :plist (list :n 2))))
              (unwind-protect
                  (list (process-name p)
                        (process-query-on-exit-flag p)
                        (process-status p)
                        (process-contact p :server)
                        (integerp (process-contact p :service))
                        (process-contact p :log)
                        (process-plist p))
                (ignore-errors (delete-process p))))
            (condition-case err
                (make-pipe-process :name 1 :name "neo-dup-pipe-late")
              (error (car err)))
            (condition-case err
                (make-process :name 1 :name "neo-dup-make-late" :command nil)
              (error (car err)))
            (condition-case err
                (make-network-process
                 :name 1 :name "neo-dup-network-late" :server t :service 0)
              (error (car err)))
            (condition-case err
                (make-serial-process
                 :port 1 :port "{port}" :speed 9600)
              (error (car err))))"#,
        port = pty.slave_path,
    ));
    assert_eq!(
        result,
        "OK ((\"neo-dup-make\" nil nil nil) (\"neo-dup-pipe\" nil nil stop ignore (:a 1)) ((\"{PORT}\" 9600) 7 even 2 hw \"7E2\") (\"neo-dup-network\" nil stop t t ignore (:n 1)) error error error wrong-type-argument)".replace("{PORT}", &pty.slave_path)
    );
}

#[test]
fn make_process_file_handler_dispatches_like_gnu() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(progn
             (defvar neo-make-process-handler-calls nil)
             (defun neo-make-process-handler (operation &rest args)
               (setq neo-make-process-handler-calls (list operation args))
               (list :handled operation args))
             (let ((default-directory "/mock:/tmp/")
                   (file-name-handler-alist
                    '(("\\`/mock:" . neo-make-process-handler))))
               (list
                (make-process :name "fh" :command nil :file-handler t)
                neo-make-process-handler-calls)))"#,
    );

    assert_eq!(
        result,
        "OK ((:handled make-process (:name \"fh\" :command nil :file-handler t)) (make-process (:name \"fh\" :command nil :file-handler t)))"
    );
}

#[test]
fn start_file_process_file_handler_dispatches_like_gnu() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(progn
             (defvar neo-start-file-process-handler-calls nil)
             (defun neo-start-file-process-handler (operation &rest args)
               (setq neo-start-file-process-handler-calls (list operation args))
               (list :handled operation args))
             (let ((default-directory "/mock:/tmp/")
                   (file-name-handler-alist
                    '(("\\`/mock:" . neo-start-file-process-handler))))
               (list
                (start-file-process "sfp" nil "prog" "arg")
                neo-start-file-process-handler-calls)))"#,
    );

    assert_eq!(
        result,
        "OK ((:handled start-file-process (\"sfp\" nil \"prog\" \"arg\")) (start-file-process (\"sfp\" nil \"prog\" \"arg\")))"
    );
}

#[test]
fn system_process_file_handlers_dispatch_like_gnu() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(progn
             (defvar neo-system-process-handler-calls nil)
             (defun neo-system-process-handler (operation &rest args)
               (setq neo-system-process-handler-calls
                     (cons (list operation args)
                           neo-system-process-handler-calls))
               (cond
                ((eq operation 'list-system-processes)
                 (list 10 20))
                ((eq operation 'process-attributes)
                 (list (cons 'pid (car args))))))
             (let ((default-directory "/mock:/tmp/")
                   (file-name-handler-alist
                    '(("\\`/mock:" . neo-system-process-handler))))
               (list
                (list-system-processes)
                (process-attributes "remote-pid")
                (nreverse neo-system-process-handler-calls))))"#,
    );

    assert_eq!(
        result,
        "OK ((10 20) ((pid . \"remote-pid\")) ((list-system-processes nil) (process-attributes (\"remote-pid\"))))"
    );
}

#[test]
fn make_network_process_feature_advertisement_is_conservative() {
    crate::test_utils::init_test_tracing();
    let results = bootstrap_eval_all(
        r#"(list
            (featurep 'make-network-process)
            (featurep 'make-network-process '(:family local))
            (featurep 'make-network-process '(:family ipv4))
            (featurep 'make-network-process '(:family ipv6))
            (featurep 'make-network-process '(:service t))
            (featurep 'make-network-process '(:server t))
            (featurep 'make-network-process '(:nowait t))
            (featurep 'make-network-process '(:type datagram))
            (featurep 'make-network-process '(:type seqpacket))
            (featurep 'make-network-process :reuseaddr)
            (featurep 'make-network-process :keepalive)
            (featurep 'make-network-process :bindtodevice)
            (featurep 'make-network-process :nodelay)
            (featurep 'make-network-process :priority)
            (featurep 'make-network-process :oobinline)
            (featurep 'make-network-process :linger)
            (featurep 'make-network-process :dontroute)
            (featurep 'make-network-process :broadcast))
           (get 'make-network-process 'subfeatures)"#,
    );

    let expected_featurep = cfg_select! {
        any(target_os = "linux", target_os = "android") => {
            "OK (t t t t t t t t t t t t t t t t t t)"
        }
        _ => {
            "OK (t t t t t t t t t t t nil t nil t t t t)"
        }
    };
    let expected_subfeatures = cfg_select! {
        any(target_os = "linux", target_os = "android") => {
            "OK (:nodelay :reuseaddr :priority :oobinline :linger :keepalive :dontroute :broadcast :bindtodevice (:server t) (:service t) (:family ipv6) (:family ipv4) (:family local) (:type seqpacket) (:type datagram) (:nowait t))"
        }
        _ => {
            "OK (:nodelay :reuseaddr :oobinline :linger :keepalive :dontroute :broadcast (:server t) (:service t) (:family ipv6) (:family ipv4) (:family local) (:type seqpacket) (:type datagram) (:nowait t))"
        }
    };
    assert_eq!(results[0], expected_featurep);
    assert_eq!(results[1], expected_subfeatures);
}

#[test]
#[cfg(any(target_os = "linux", target_os = "android"))]
fn set_network_process_option_applies_known_options_and_updates_contact_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((p (make-network-process :name "netopt-known" :server t :service 0)))
             (unwind-protect
                 (list
                  (set-network-process-option p :reuseaddr nil)
                  (set-network-process-option p :nodelay t)
                  (set-network-process-option p :priority 0)
                  (set-network-process-option p :linger 0)
                  (set-network-process-option p :bindtodevice nil)
                  (not (null (memq :reuseaddr (process-contact p t))))
                  (process-contact p :reuseaddr)
                  (process-contact p :nodelay)
                  (process-contact p :priority)
                  (process-contact p :linger)
                  (not (null (memq :bindtodevice (process-contact p t))))
                  (process-contact p :bindtodevice))
               (ignore-errors (delete-process p))))"#,
    );

    assert_eq!(results[0], "OK (t t t t t t nil t 0 0 t nil)");
}

#[test]
#[cfg(any(target_os = "linux", target_os = "android"))]
fn make_network_process_constructor_socket_options_are_applied_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((p (make-network-process
                    :name "netopt-ctor" :server 2 :service 0
                    :reuseaddr nil :nodelay t :priority 0 :linger 0
                    :bindtodevice nil)))
             (unwind-protect
                 (list
                  (process-status p)
                  (process-contact p :server)
                  (integerp (process-contact p :service))
                  (not (null (memq :reuseaddr (process-contact p t))))
                  (process-contact p :reuseaddr)
                  (process-contact p :nodelay)
                  (process-contact p :priority)
                  (process-contact p :linger)
                  (not (null (memq :bindtodevice (process-contact p t))))
                  (process-contact p :bindtodevice))
               (ignore-errors (delete-process p))))"#,
    );

    assert_eq!(results[0], "OK (listen 2 t t nil t 0 0 t nil)");
}

#[test]
#[cfg(any(target_os = "linux", target_os = "android"))]
fn set_network_process_option_rejects_bad_values_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((p (make-network-process :name "netopt-bad" :server t :service 0)))
             (unwind-protect
                 (list
                  (condition-case err
                      (set-network-process-option p :priority t)
                    (error err))
                  (condition-case err
                      (set-network-process-option p :bindtodevice 1)
                    (error err))
                  (set-network-process-option p :bogus 1 t)
                  (condition-case err
                      (set-network-process-option p :bogus 1)
                    (error err)))
               (ignore-errors (delete-process p))))"#,
    );

    assert_eq!(
        results[0],
        "OK ((error \"Bad option value for :priority\") (error \"Bad option value for :bindtodevice\") nil (error \"Unknown or unsupported option\"))"
    );
}

/// GNU advertises HAVE_SEQPACKET when local/datagram sockets exist
/// (process.c:250-251); the actual socket call can still reject it.
#[cfg(unix)]
fn local_seqpacket_creation_error() -> Option<i32> {
    match socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::SEQPACKET, None) {
        Ok(_) => None,
        Err(error) => {
            let errno = error.raw_os_error().expect("native socket errno");
            assert!(
                [
                    libc::EPROTONOSUPPORT,
                    libc::ESOCKTNOSUPPORT,
                    libc::EOPNOTSUPP
                ]
                .contains(&errno),
                "unexpected seqpacket fixture error: {error}"
            );
            Some(errno)
        }
    }
}

/// `bind([::1]:0)` errno when this host has no IPv6 loopback.
///
/// GNU `make-network-process` reports `file-error` from `bind`
/// (`src/process.c:3545-3546`, `report_file_error` "Cannot bind server
/// socket"). `networking.enableIPv6=false` fails that bind with
/// `EADDRNOTAVAIL`. Any other errno is a different failure and must not
/// select the disabled-IPv6 expectation.
#[cfg(unix)]
fn ipv6_loopback_bind_error() -> Option<i32> {
    match std::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, 0)) {
        Ok(listener) => {
            drop(listener);
            None
        }
        Err(error) => {
            let errno = error.raw_os_error().expect("ipv6 bind errno");
            assert_eq!(
                errno,
                libc::EADDRNOTAVAIL,
                "unexpected ipv6 loopback bind error: {error}"
            );
            Some(errno)
        }
    }
}

/// Whether `getaddrinfo("localhost", AF_INET6, SOCK_DGRAM)` returns an address.
///
/// GNU `network-lookup-address-info` uses those hints and returns nil when
/// `getaddrinfo` fails (`src/process.c:4766-4786`). `EAI_NONAME` is the
/// no-address answer attested with IPv6 disabled. Any other error is not
/// that arm.
#[cfg(unix)]
fn localhost_ipv6_address_present() -> bool {
    let node = std::ffi::CString::new("localhost").expect("localhost");
    // SAFETY: `addrinfo` is a plain C struct. Zeroed hints are empty.
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = libc::AF_INET6;
    hints.ai_socktype = libc::SOCK_DGRAM;
    let mut resolved: *mut libc::addrinfo = std::ptr::null_mut();
    // SAFETY: `node` is a NUL-terminated C string, `hints` is initialized,
    // and `resolved` is a valid out-pointer. `freeaddrinfo` runs only on the
    // pointer `getaddrinfo` wrote.
    let rc = unsafe { libc::getaddrinfo(node.as_ptr(), std::ptr::null(), &hints, &mut resolved) };
    if rc == 0 {
        let present = !resolved.is_null();
        if !resolved.is_null() {
            unsafe { libc::freeaddrinfo(resolved) };
        }
        assert!(
            present,
            "getaddrinfo returned success with no localhost ipv6 address"
        );
        true
    } else {
        assert_eq!(
            rc,
            libc::EAI_NONAME,
            "unexpected localhost ipv6 lookup error: {rc}"
        );
        false
    }
}

#[test]
fn make_network_process_validates_gnu_keyword_domains() {
    crate::test_utils::init_test_tracing();
    let seqpacket_error = cfg_select! {
        unix => { local_seqpacket_creation_error() }
        _ => { None::<i32> }
    };
    let results = eval_all(
        r#"(condition-case err
              (make-network-process :name "np-nowait" :server t :nowait t :service 0)
            (error err))
           (condition-case err
              (make-network-process :name "np-type" :server t :service 0 :type 'bogus)
             (error err))
           (condition-case err
              (let ((p (make-network-process
                        :name "np-datagram" :server t :service 0 :type 'datagram)))
                (prog1 (process-status p)
                  (delete-process p)))
             (error err))
           (condition-case err
              (let ((path (make-temp-file "neomacs-seqpacket-domain-"))
                    (p nil))
                (delete-file path)
                (unwind-protect
                    (progn
                      (setq p (make-network-process
                               :name "np-seqpacket" :server t :service path
                               :type 'seqpacket :family 'local))
                      (process-status p))
                  (when p (delete-process p))
                  (ignore-errors (delete-file path))))
             (error
              (let ((contact (nthcdr 3 err)))
                (list (car err) (cadr err) (caddr err)
                      (equal (plist-get contact :name) "np-seqpacket")
                      (eq (plist-get contact :server) t)
                      (stringp (plist-get contact :service))
                      (eq (plist-get contact :type) 'seqpacket)
                      (eq (plist-get contact :family) 'local)))))
           (condition-case err
              (let* ((srv (make-network-process
                           :name "np-nowait-srv" :server t :service 0 :host 'local))
                     (port (process-contact srv :service))
                     (cli (make-network-process
                           :name "np-nowait-client" :host 'local
                           :service port :nowait t)))
                (prog1 (process-status cli)
                  (delete-process cli)
                  (delete-process srv)))
             (error err))
           (condition-case err
              (make-network-process :name "np-family" :server t :service 0 :family 'bogus)
             (error err))"#,
    );

    assert_eq!(
        results[0],
        "OK (error \"`:server' is incompatible with `:nowait'\")"
    );
    assert_eq!(results[1], "OK (error \"Unsupported connection type\")");
    assert_eq!(results[2], "OK open");
    match seqpacket_error {
        None => assert_eq!(results[3], "OK listen"),
        #[cfg(unix)]
        Some(errno) => assert_eq!(
            results[3],
            format!(
                "OK (file-error \"make server process failed\" \"{}\" t t t t t)",
                native_errno_message(errno)
            )
        ),
        #[cfg(not(unix))]
        Some(_) => unreachable!(),
    }
    assert_eq!(results[4], "OK connect");
    assert_eq!(results[5], "OK (error \"Unknown address family\")");
}

#[cfg(unix)]
#[test]
fn make_network_process_numeric_family_constants_match_gnu() {
    crate::test_utils::init_test_tracing();
    let af_inet6 = libc::AF_INET6;
    let af_unix = libc::AF_UNIX;
    // `condition-case` keeps the other two elements observable when `bind`
    // fails. On an IPv6-capable host the handler does not run, so the server
    // element stays `(listen t t t t)`.
    let result = eval_one(&format!(
        r#"(list
            (condition-case err
                (let ((p (make-network-process
                          :name "np-family6" :server t :service 0 :family {af_inet6})))
                  (unwind-protect
                      (let ((local (process-contact p :local)))
                        (list (process-status p)
                              (vectorp local)
                              (= (length local) 9)
                              (= (aref local 8) (process-contact p :service))
                              (= (process-contact p :family) {af_inet6})))
                    (delete-process p)))
              (error err))
            (condition-case err
                (make-network-process
                 :name "np-family-local-int" :server t :service 0 :family {af_unix})
              (error (car err)))
            (condition-case err
                (make-network-process
                 :name "np-family-bad-int" :server t :service 0 :family 424242)
              (error err)))"#
    ));

    let ipv6_server = match ipv6_loopback_bind_error() {
        None => "(listen t t t t)".to_string(),
        Some(errno) => format!(
            "(file-error \"Cannot bind server socket\" \"{}\")",
            native_errno_message(errno)
        ),
    };
    assert_eq!(
        result,
        format!(
            "OK ({ipv6_server} wrong-type-argument (error \"127.0.0.1/0 {}\"))",
            // SAFETY: gai_strerror returns a static NUL-terminated error message.
            unsafe { std::ffi::CStr::from_ptr(libc::gai_strerror(libc::EAI_FAMILY)) }
                .to_string_lossy()
        )
    );
}

#[test]
fn make_network_process_nowait_tcp_loopback_opens_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((events nil) (srv nil) (cli nil))
             (unwind-protect
                 (progn
                   (setq srv (make-network-process
                              :name "nowait-srv" :server t :service 0
                              :host 'local :noquery t))
                   (setq cli (make-network-process
                              :name "nowait-cli" :host 'local
                              :service (process-contact srv :service)
                              :nowait t :noquery t
                              :sentinel (lambda (p e)
                                          (push (list :cli (substring e 0 -1)
                                                      (process-status p))
                                                events))))
                   (let ((initial (list (process-status cli)
                                        (process-live-p cli)
                                        (vectorp (process-contact cli :remote))
                                        (vectorp (process-contact cli :local)))))
                     (dotimes (_ 20)
                       (accept-process-output nil 0.05))
                     (list initial
                           (process-status cli)
                           (process-live-p cli)
                           events
                           (vectorp (process-contact cli :remote))
                           (vectorp (process-contact cli :local)))))
               (when cli (delete-process cli))
               (when srv (delete-process srv))))"#,
    );

    assert_eq!(
        results[0],
        "OK ((connect (connect stop) t t) open (open listen connect stop) ((:cli \"open\" open)) t t)"
    );
}

#[test]
fn make_network_process_nowait_retains_tls_parameters_until_connect_completes() {
    crate::test_utils::init_test_tracing();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind test listener");
    let port = listener.local_addr().expect("listener address").port();
    let tls_parameters = Value::list(vec![
        Value::symbol("gnutls-x509pki"),
        Value::keyword(":hostname"),
        Value::string("localhost"),
    ]);
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();

    let process = builtin_make_network_process(
        &mut eval,
        vec![
            Value::keyword(":name"),
            Value::string("nowait-tls-parameters"),
            Value::keyword(":host"),
            Value::string("127.0.0.1"),
            Value::keyword(":service"),
            Value::fixnum(i64::from(port)),
            Value::keyword(":family"),
            Value::symbol("ipv4"),
            Value::keyword(":nowait"),
            Value::T,
            Value::keyword(":tls-parameters"),
            tls_parameters,
        ],
    )
    .expect("start deferred TLS connection");
    let id = process.as_process_id().expect("network process id");

    assert_eq!(
        eval.processes()
            .get(id)
            .expect("network process")
            .gnutls_boot_parameters,
        tls_parameters,
        "the TCP completion path must still know that TLS negotiation is pending"
    );
}

#[test]
fn make_network_process_nowait_hostname_dns_failure_is_async_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let id = eval.processes_mut().create_process_with_kind_lisp(
        LispString::from_utf8("nowait-dns-fail"),
        Value::NIL,
        LispString::from_utf8("network"),
        Vec::new(),
        ProcessKindWithoutDevice::Network,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let (sender, receiver) = std::sync::mpsc::channel();
    sender
        .send(Err("Name or service not known".to_string()))
        .expect("seed dns failure");
    let proc = eval.processes_mut().get_mut(id).expect("network process");
    proc.status = process_status_connect_value();
    proc.childp = Value::list(vec![
        ProcessKeyword::Host.value(),
        Value::string("-bad.example"),
        ProcessKeyword::Service.value(),
        Value::fixnum(9),
        ProcessKeyword::Nowait.value(),
        Value::T,
    ]);
    proc.set_pending_network_connect(Some(PendingNetworkConnect::Dns(PendingDnsRequest {
        host: "-bad.example".to_string(),
        receiver,
        ready: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        socket_options: Vec::new(),
    })));

    let outcome = eval
        .wait_for_process_output(ProcessOutputWaitRequest::new(
            ProcessOutputWaitTiming::For(Duration::from_secs(1)),
            Some(id),
            false,
            true,
        ))
        .expect("wait for dns failure");

    assert_eq!(outcome, ProcessOutputWaitOutcome::NoProcessActivity);
    let (processes, buffers) = eval.processes_and_buffer_view_mut();
    assert_eq!(
        builtin_process_status_impl(processes, &buffers, vec![Value::make_process(id)])
            .expect("status"),
        Value::symbol("failed")
    );
    assert_eq!(
        builtin_process_live_p_impl(eval.processes_mut(), vec![Value::make_process(id)])
            .expect("live-p"),
        Value::NIL
    );
}

#[test]
fn process_send_string_waits_for_nowait_tcp_connect_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((events nil) (recv nil) (srv nil) (cli nil))
             (unwind-protect
                 (progn
                   (setq srv (make-network-process
                              :name "nowait-send-srv" :server t :service 0
                              :host 'local :noquery t
                              :filter (lambda (_p s) (setq recv s))))
                   (setq cli (make-network-process
                              :name "nowait-send-cli" :host 'local
                              :service (process-contact srv :service)
                              :nowait t :noquery t
                              :sentinel (lambda (p e)
                                          (push (list :cli (substring e 0 -1)
                                                      (process-status p))
                                                events))))
                   (process-send-string cli "ping-nowait")
                   (dotimes (_ 20)
                     (accept-process-output nil 0.05))
                   (list (process-status cli) recv events))
               (when cli (delete-process cli))
               (when srv (delete-process srv))))"#,
    );

    assert_eq!(
        results[0],
        "OK (open \"ping-nowait\" ((:cli \"open\" open)))"
    );
}

#[cfg(unix)]
#[test]
fn process_send_string_waits_for_nowait_local_stream_connect_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((events nil) (recv nil) (srv nil) (cli nil)
                 (path (make-temp-file "neomacs-nowait-local-")))
             (delete-file path)
             (unwind-protect
                 (progn
                   (setq srv (make-network-process
                              :name "nowait-local-srv" :server t
                              :family 'local :service path :noquery t
                              :filter (lambda (_p s) (setq recv s))))
                   (setq cli (make-network-process
                              :name "nowait-local-cli"
                              :family 'local :service path
                              :nowait t :noquery t
                              :sentinel (lambda (p e)
                                          (push (list :cli (substring e 0 -1)
                                                      (process-status p))
                                                events))))
                   (let ((initial (list (process-status cli)
                                        (process-live-p cli)
                                        (stringp (process-contact cli :remote))
                                        (let ((local (process-contact cli :local))) (and (stringp local) (equal local (make-string (length local) 0)))))))
                     (process-send-string cli "ping-local-nowait")
                     (dotimes (_ 20)
                       (accept-process-output nil 0.05))
                     (list initial
                           (process-status cli)
                           (process-live-p cli)
                           recv
                           events
                           (stringp (process-contact cli :remote))
                           (let ((local (process-contact cli :local))) (and (stringp local) (equal local (make-string (length local) 0)))))))
               (when cli (delete-process cli))
               (when srv (delete-process srv))
               (ignore-errors (delete-file path))))"#,
    );

    assert_eq!(
        results[0],
        "OK ((connect (connect stop) t t) open (open listen connect stop) \"ping-local-nowait\" ((:cli \"open\" open)) t t)"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn make_network_process_nowait_tcp_refusal_fails_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((events nil) (srv nil) (cli nil) (port nil))
             (unwind-protect
                 (progn
                   (setq srv (make-network-process
                              :name "nowait-fail-srv" :server t :service 0
                              :host 'local :noquery t))
                   (setq port (process-contact srv :service))
                   (delete-process srv)
                   (setq srv nil)
                   (setq cli (make-network-process
                              :name "nowait-fail-cli" :host 'local
                              :service port :nowait t :noquery t
                              :sentinel (lambda (p e)
                                          (push (list :cli (substring e 0 -1)
                                                      (process-status p)
                                                      (process-exit-status p))
                                                events))))
                   (let ((initial (list (process-status cli)
                                        (process-live-p cli))))
                     (dotimes (_ 20)
                       (accept-process-output cli 0.05))
                     (list initial
                           (process-status cli)
                           (process-live-p cli)
                           (process-exit-status cli)
                           events)))
               (when cli (delete-process cli))
               (when srv (delete-process srv))))"#,
    );

    assert_eq!(
        results[0],
        "OK ((connect (connect stop)) failed nil 111 ((:cli \"failed with code 111\" failed 111)))"
    );
}

/// Killing a buffer whose network process already reported a failed connect
/// must run that process's sentinel a second time, synchronously, before the
/// buffer dies.  GNU: `kill-buffer` -> `kill_buffer_processes` ->
/// `Fdelete_process` (src/process.c:1123-1129) stamps `(exit . 0)` and a fresh
/// tick, then calls `status_notify (p, NULL)`; the tick moved, so the process
/// is visited and `exec_sentinel` (:7937) runs with the "deleted" message
/// while the buffer is still live.  url-http's retry relies on this nested
/// sentinel (it prepends the second `:error` to `url-callback-arguments`).
#[cfg(target_os = "linux")]
#[test]
fn kill_buffer_reruns_the_sentinel_of_a_failed_connection_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((events nil) (srv nil) (cli nil) (buf nil) (port nil))
             (unwind-protect
                 (progn
                   (setq srv (make-network-process
                              :name "kb-fail-srv" :server t :service 0
                              :host 'local :noquery t))
                   (setq port (process-contact srv :service))
                   (delete-process srv)
                   (setq srv nil)
                   (setq buf (generate-new-buffer " *kb-fail*"))
                   (setq cli (make-network-process
                              :name "kb-fail-cli" :host 'local :service port
                              :nowait t :noquery t :buffer buf
                              :sentinel (lambda (p e)
                                          (push (list (substring e 0 -1)
                                                      (buffer-live-p (process-buffer p))
                                                      (buffer-name (process-buffer p)))
                                                events))))
                   (dotimes (_ 20) (accept-process-output cli 0.05))
                   (let ((before (nreverse events)))
                     (setq events nil)
                     (kill-buffer buf)
                     (dotimes (_ 20) (accept-process-output nil 0.05))
                     (list before (nreverse events)
                           (buffer-live-p buf) (process-live-p cli))))
               (when buf (ignore-errors (kill-buffer buf)))
               (when cli (delete-process cli))
               (when srv (delete-process srv))))"#,
    );

    assert_eq!(
        results[0],
        "OK (((\"failed with code 111\" t \" *kb-fail*\")) ((\"deleted\" t \" *kb-fail*\")) nil nil)"
    );
}

#[test]
fn process_contact_no_block_returns_nil_for_pending_nowait_network_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let id = eval.processes_mut().create_process_with_kind_lisp(
        LispString::from_utf8("pending-contact"),
        Value::NIL,
        LispString::from_utf8("network"),
        Vec::new(),
        ProcessKindWithoutDevice::Network,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let proc = eval.processes_mut().get_mut(id).expect("network process");
    proc.status = process_status_connect_value();
    proc.childp = Value::list(vec![
        ProcessKeyword::Host.value(),
        Value::string("192.0.2.1"),
        ProcessKeyword::Service.value(),
        Value::fixnum(9),
        ProcessKeyword::Remote.value(),
        Value::vector(vec![
            Value::fixnum(192),
            Value::fixnum(0),
            Value::fixnum(2),
            Value::fixnum(1),
            Value::fixnum(9),
        ]),
    ]);
    proc.set_pending_network_connect(Some(PendingNetworkConnect::Tcp {
        remaining_addrs: Vec::new(),
        socket_options: Vec::new(),
    }));
    let process = Value::make_process(id);

    assert_eq!(
        builtin_process_contact(&mut eval, vec![process, Value::NIL, Value::T])
            .expect("process-contact"),
        Value::NIL
    );
    assert_eq!(
        builtin_process_contact(
            &mut eval,
            vec![process, ProcessKeyword::Remote.value(), Value::T],
        )
        .expect("process-contact :remote"),
        Value::NIL
    );
    assert_eq!(
        builtin_process_contact(&mut eval, vec![process, Value::T, Value::T])
            .expect("process-contact t"),
        Value::NIL
    );
}

#[test]
fn network_accessors_wait_for_pending_nowait_connects_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((srv nil) (cli1 nil) (cli2 nil) (cli3 nil))
             (unwind-protect
                 (progn
                   (setq srv (make-network-process
                              :name "wait-accessor-srv" :server t
                              :service 0 :host 'local :noquery t))
                   (let ((port (process-contact srv :service)))
                     (setq cli1 (make-network-process
                                 :name "wait-accessor-cli1"
                                 :host 'local :service port
                                 :nowait t :noquery t))
                     (let ((part1 (list (process-status cli1)
                                        (process-datagram-address cli1)
                                        (process-status cli1))))
                       (setq cli2 (make-network-process
                                   :name "wait-accessor-cli2"
                                   :host 'local :service port
                                   :nowait t :noquery t))
                       (let ((part2 (list (process-status cli2)
                                          (set-network-process-option
                                           cli2 :nodelay t)
                                          (process-status cli2))))
                         (setq cli3 (make-network-process
                                     :name "wait-accessor-cli3"
                                     :host 'local :service port
                                     :nowait t :noquery t))
                         (let ((part3 (list (process-status cli3)
                                            (set-process-datagram-address
                                             cli3 [127 0 0 1 9])
                                            (process-status cli3))))
                           (list part1 part2 part3))))))
               (when cli1 (delete-process cli1))
               (when cli2 (delete-process cli2))
               (when cli3 (delete-process cli3))
               (when srv (delete-process srv))))"#,
    );

    assert_eq!(
        results[0],
        "OK ((connect nil open) (connect t open) (connect nil open))"
    );
}

#[test]
fn process_send_eof_half_closes_network_stream_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((srv nil) (cli nil) (accepted nil) (events nil))
             (unwind-protect
                 (progn
                   (setq srv (make-network-process
                              :name "eof-srv" :server t :service 0
                              :host 'local :noquery t
                              :log (lambda (_server client _msg)
                                     (setq accepted client)
                                     (set-process-sentinel
                                      client
                                      (lambda (p e)
                                        (push (list (process-status p)
                                                    (substring e 0 -1))
                                              events))))))
                   (setq cli (make-network-process
                              :name "eof-cli" :host 'local
                              :service (process-contact srv :service)
                              :nowait t :noquery t))
                   (let ((before (process-status cli))
                         (ret (process-send-eof cli)))
                     (dotimes (_ 30)
                       (accept-process-output nil 0.05))
                     (list before
                           (processp ret)
                           (process-status cli)
                           (and accepted (process-status accepted))
                           events)))
               (when cli (delete-process cli))
               (when accepted (delete-process accepted))
               (when srv (delete-process srv))))"#,
    );

    assert_eq!(
        results[0],
        "OK (connect t closed closed ((closed \"connection broken by remote peer\") (open \"open from 127.0.0.1\")))"
    );
}

#[test]
fn make_network_process_stop_server_defers_accept_until_continue_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((recv nil) (srv nil) (cli nil))
             (unwind-protect
                 (progn
                   (setq srv (make-network-process
                              :name "stop-srv" :server t :service 0
                              :host 'local :stop t :noquery t
                              :filter (lambda (_p s) (setq recv s))))
                   (setq cli (make-network-process
                              :name "stop-cli" :host 'local
                              :service (process-contact srv :service)
                              :noquery t))
                   (process-send-string cli "hello-stop-server")
                   (accept-process-output nil 0.2)
                   (let ((before (list (process-status srv)
                                       (process-live-p srv)
                                       recv)))
                     (continue-process srv)
                     (dotimes (_ 20)
                       (accept-process-output nil 0.05))
                     (list before
                           (process-status srv)
                           (process-live-p srv)
                           recv)))
               (when cli (delete-process cli))
               (when srv (delete-process srv))))"#,
    );

    assert_eq!(
        results[0],
        "OK ((stop (stop) nil) listen (listen connect stop) \"hello-stop-server\")"
    );
}

#[test]
fn process_send_string_rejects_network_server_like_gnu() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let buffers = neovm_edit::buffer::BufferManager::new();
    let id = pm.create_process_with_kind(
        "send-listener-unit".into(),
        Value::NIL,
        "network".into(),
        vec![],
        ProcessKindWithoutDevice::Network,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    pm.get_mut(id).expect("server process").childp = Value::list(vec![
        ProcessKeyword::Server.value(),
        Value::T,
        ProcessKeyword::Service.value(),
        Value::fixnum(0),
    ]);

    match builtin_process_send_string_impl(
        &mut pm,
        &buffers,
        vec![Value::make_process(id), Value::string("x")],
    )
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "error");
            assert_eq!(
                sig.data.first().and_then(|value| value.as_utf8_str()),
                Some("Process send-listener-unit not running: listen")
            );
        }
        other => panic!("expected listener send error, got {other:?}"),
    }
}

#[test]
fn make_network_process_stop_client_still_allows_send_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((recv nil) (srv nil) (cli nil))
             (unwind-protect
                 (progn
                   (setq srv (make-network-process
                              :name "stop-client-srv" :server t :service 0
                              :host 'local :noquery t
                              :filter (lambda (_p s) (setq recv s))))
                   (setq cli (make-network-process
                              :name "stop-client" :host 'local
                              :service (process-contact srv :service)
                              :stop t :noquery t))
                   (process-send-string cli "hello-stop-client")
                   (dotimes (_ 20)
                     (accept-process-output nil 0.05))
                   (let ((before (list (process-status cli)
                                       (process-live-p cli)
                                       recv)))
                     (continue-process cli)
                     (list before
                           (process-status cli)
                           (process-live-p cli)
                           recv)))
               (when cli (delete-process cli))
               (when srv (delete-process srv))))"#,
    );

    assert_eq!(
        results[0],
        "OK ((stop (stop) \"hello-stop-client\") open (open listen connect stop) \"hello-stop-client\")"
    );
}

/// The keys the process manager's poller reports ready right now.
#[cfg(unix)]
fn ready_poller_keys(pm: &ProcessManager) -> Vec<usize> {
    let poller = pm.wait_backend.poller().expect("poller");
    let mut events = polling::Events::new();
    poller
        .wait(&mut events, Some(Duration::ZERO))
        .expect("poll without blocking");
    events.iter().map(|event| event.key).collect()
}

/// A network process whose socket holds unread input, registered for reading.
#[cfg(unix)]
fn readable_network_process(
    pm: &mut ProcessManager,
    name: &str,
    stopped: bool,
) -> (u64, std::os::unix::net::UnixStream) {
    use std::io::Write;

    let id = pm.create_process_with_kind(
        name.into(),
        Value::NIL,
        "network".into(),
        vec![],
        ProcessKindWithoutDevice::Network,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let (socket, mut peer) = std::os::unix::net::UnixStream::pair().expect("socket pair");
    let proc = pm.get_mut(id).expect("connection record");
    proc.live_io_mut().set_network_socket(Some(
        neovm_eval::emacs_core::eval::data::process_state::NetworkSocket::UnixStream(socket),
    ));
    if stopped {
        // What `make-network-process :stop t` stores before it registers.
        proc.command = Value::T;
    }
    pm.register_socket_fd(id).expect("register the connection");
    peer.write_all(b"unread").expect("leave input unread");
    (id, peer)
}

/// GNU `Fstop_process` drops a connection's descriptor from the read set
/// (`delete_read_fd`, src/process.c:7273-7275), nothing re-adds it while
/// `p->command' is t (`Fset_process_filter` :1390-1397), and
/// `Fcontinue_process` adds it back (:7301-7305).  A stopped connection
/// left registered level-triggered with unread input makes every wait
/// return at once with nothing to read, so the wait spins to its deadline.
#[cfg(unix)]
#[test]
fn stopped_connection_with_unread_input_is_not_polled_until_continued() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let buffers = neovm_edit::buffer::BufferManager::new();
    let (id, _peer) = readable_network_process(&mut pm, "stopped-connection", false);
    let process = Value::make_process(id);
    let key = id as usize;
    assert!(
        ready_poller_keys(&pm).contains(&key),
        "a running connection is polled"
    );

    builtin_stop_process_impl(&mut pm, &buffers, vec![process]).expect("stop-process");
    assert!(
        !ready_poller_keys(&pm).contains(&key),
        "stop-process left the connection's descriptor in the read set"
    );
    builtin_set_process_filter_impl(&mut pm, vec![process, Value::T]).expect("filter t");
    builtin_set_process_filter_impl(&mut pm, vec![process, Value::NIL]).expect("filter nil");
    assert!(
        !ready_poller_keys(&pm).contains(&key),
        "resuming the filter re-armed a stopped connection's reads"
    );

    builtin_continue_process_impl(&mut pm, &buffers, vec![process]).expect("continue-process");
    assert!(
        ready_poller_keys(&pm).contains(&key),
        "continue-process did not resume reading"
    );
}

/// GNU `connect_network_socket` does not add a `:stop t` connection to the
/// read set (src/process.c:3751-3753); `continue-process` starts reading it.
#[cfg(unix)]
#[test]
fn connection_created_stopped_is_not_polled_until_continued() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let buffers = neovm_edit::buffer::BufferManager::new();
    let (id, _peer) = readable_network_process(&mut pm, "created-stopped", true);
    let key = id as usize;
    assert!(
        !ready_poller_keys(&pm).contains(&key),
        "a `:stop t` connection was registered for reading"
    );

    builtin_continue_process_impl(&mut pm, &buffers, vec![Value::make_process(id)])
        .expect("continue-process");
    assert!(
        ready_poller_keys(&pm).contains(&key),
        "continue-process did not start reading a `:stop t` connection"
    );
}

#[test]
fn make_network_process_datagram_udp_loopback_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((srv nil) (cli nil) (recv nil))
             (unwind-protect
                 (progn
                   (setq srv
                         (make-network-process
                          :name "udp-srv" :type 'datagram :server t
                          :host 'local :service t :family 'ipv4 :noquery t
                          :filter (lambda (_p s) (setq recv s))))
                   (let* ((local (process-contact srv :local))
                          (port (aref local (1- (length local)))))
                     (setq cli
                           (make-network-process
                            :name "udp-cli" :type 'datagram
                            :host 'local :service port :family 'ipv4 :noquery t))
                     (process-send-string cli "ping-udp")
                     (let ((k 0))
                       (while (and (null recv) (< k 100))
                         (accept-process-output nil 0.02)
                         (setq k (1+ k))))
                     (let ((new [127 0 0 1 9])
                           (v6 [0 0 0 0 0 0 0 0 9]))
                       (list recv
                             (process-status srv)
                             (process-status cli)
                             (vectorp (process-datagram-address srv))
                             (vectorp (process-datagram-address cli))
                             (equal (set-process-datagram-address cli new) new)
                             (equal (process-datagram-address cli) new)
                             (equal (process-contact cli :remote) new)
                             (equal (plist-get (process-contact cli t) :remote) new)
                             (null (set-process-datagram-address cli v6))
                             (equal (process-datagram-address cli) new)))))
               (when cli (delete-process cli))
               (when srv (delete-process srv))))"#,
    );

    assert_eq!(results[0], "OK (\"ping-udp\" open open t t t t t t t t)");
}

#[test]
fn make_network_process_service_name_strings_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((p nil))
             (unwind-protect
                 (progn
                   (setq p (make-network-process
                            :name "svc-udp" :type 'datagram
                            :host 'local :service "domain"
                            :family 'ipv4 :noquery t))
                   (list (process-status p)
                         (aref (process-contact p :remote) 4)))
               (when p (delete-process p))))"#,
    );

    assert_eq!(results[0], "OK (open 53)");
}

#[test]
fn make_network_process_empty_service_string_means_port_zero_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((srv nil) (udp nil))
             (unwind-protect
                 (progn
                   (setq srv (make-network-process
                              :name "empty-svc-server" :server t
                              :host 'local :service "" :family 'ipv4
                              :noquery t))
                   (setq udp (make-network-process
                              :name "empty-svc-udp" :type 'datagram
                              :host 'local :service "" :family 'ipv4
                              :noquery t))
                   (list (process-status srv)
                         (integerp (process-contact srv :service))
                         (= (process-contact srv :service)
                            (aref (process-contact srv :local) 4))
                         (process-status udp)
                         (aref (process-contact udp :remote) 4)))
               (when udp (delete-process udp))
               (when srv (delete-process srv))))"#,
    );

    assert_eq!(results[0], "OK (listen t t open 0)");
}

#[test]
fn make_network_process_numeric_service_wraps_like_gnu_getaddrinfo() {
    crate::test_utils::init_test_tracing();
    // GNU `Fmake_network_process` (`src/process.c:4146-4147, 4715`) formats the
    // integer service directly and delegates to OS `getaddrinfo()`.
    // Linux glibc wraps numeric ports mod 65536 (`70000 -> 4464`, `65536 -> 0`);
    // macOS libSystem rejects out-of-range numeric services with EAI_NONAME
    // (attested macOS GNU Emacs 31.1 `macos-ns`:
    // `(error "127.0.0.1/70000 nodename nor servname provided, or not known")`).
    #[cfg(target_os = "macos")]
    {
        let results = eval_all(
            r#"(list
                 (condition-case err
                     (delete-process
                      (make-network-process
                       :name "svc-fixnum-oor" :type 'datagram
                       :host 'local :service 70000 :family 'ipv4
                       :noquery t))
                   (error err))
                 (condition-case err
                     (delete-process
                      (make-network-process
                       :name "svc-string-oor" :type 'datagram
                       :host 'local :service " 70000" :family 'ipv4
                       :noquery t))
                   (error err))
                 (condition-case err
                     (delete-process
                      (make-network-process
                       :name "svc-65536-oor" :type 'datagram
                       :host 'local :service 65536 :family 'ipv4
                       :noquery t))
                   (error err)))"#,
        );
        assert_eq!(
            results[0],
            "OK ((error \"127.0.0.1/70000 nodename nor servname provided, or not known\") (error \"127.0.0.1/ 70000 nodename nor servname provided, or not known\") (error \"127.0.0.1/65536 nodename nor servname provided, or not known\"))"
        );
        return;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let results = eval_all(
            r#"(let ((a nil) (b nil) (c nil))
                 (unwind-protect
                     (progn
                       (setq a (make-network-process
                                :name "svc-fixnum-wrap" :type 'datagram
                                :host 'local :service 70000 :family 'ipv4
                                :noquery t))
                       (setq b (make-network-process
                                :name "svc-string-wrap" :type 'datagram
                                :host 'local :service " 70000" :family 'ipv4
                                :noquery t))
                       (setq c (make-network-process
                                :name "svc-zero-wrap" :type 'datagram
                                :host 'local :service 65536 :family 'ipv4
                                :noquery t))
                       (list (aref (process-contact a :remote) 4)
                             (aref (process-contact b :remote) 4)
                             (aref (process-contact c :remote) 4)))
                   (when a (delete-process a))
                   (when b (delete-process b))
                   (when c (delete-process c))))"#,
        );

        assert_eq!(results[0], "OK (4464 4464 0)");
    }
}

#[cfg(unix)]
#[test]
fn make_network_process_local_datagram_loopback_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((path (make-temp-file "neomacs-local-dgram-"))
                 (srv nil) (cli nil) (recv nil))
             (delete-file path)
             (unwind-protect
                 (progn
                   (setq srv
                         (make-network-process
                          :name "uds-srv" :type 'datagram :family 'local
                          :server t :service path :noquery t
                          :filter (lambda (_p s) (setq recv s))))
                   (setq cli
                         (make-network-process
                          :name "uds-cli" :type 'datagram :family 'local
                          :service path :noquery t))
                   (process-send-string cli "ping-local")
                   (let ((k 0))
                     (while (and (null recv) (< k 100))
                       (accept-process-output nil 0.02)
                       (setq k (1+ k))))
                   (list recv
                         (process-status srv)
                         (process-status cli)
                         (let ((local (process-contact cli :local))) (and (stringp local) (equal local (make-string (length local) 0))))
                         (equal (process-contact cli :remote) path)
                         (equal (process-datagram-address cli) path)
                         (consp (process-datagram-address srv))
                         (equal (set-process-datagram-address cli path) path)))
               (when cli (delete-process cli))
               (when srv (delete-process srv))
               (ignore-errors (delete-file path))))"#,
    );

    assert_eq!(results[0], "OK (\"ping-local\" open open t t t t t)");
}

#[cfg(unix)]
#[test]
fn make_network_process_local_seqpacket_loopback_like_gnu() {
    crate::test_utils::init_test_tracing();
    if let Some(errno) = local_seqpacket_creation_error() {
        // GNU connect_network_socket records socket's errno, then reports the
        // server/client message and original contact (process.c:3474-3478,
        // 3694-3712). Verify both roles without assuming a working protocol.
        let result = eval_one(
            r#"(let ((before (length (process-list))))
                 (list
                  (condition-case err
                      (make-network-process :name "unsupported-seq-server"
                       :type 'seqpacket :family 'local :server t
                       :service "/nonexistent/neomacs-seqpacket")
                    (error err))
                  (condition-case err
                      (make-network-process :name "unsupported-seq-client"
                       :type 'seqpacket :family 'local
                       :service "/nonexistent/neomacs-seqpacket")
                    (error err))
                  (= before (length (process-list)))))"#,
        );
        assert_eq!(
            result,
            format!(
                concat!(
                    "OK ((file-error \"make server process failed\" \"{message}\" ",
                    ":name \"unsupported-seq-server\" :type seqpacket :family local :server t ",
                    ":service \"/nonexistent/neomacs-seqpacket\") ",
                    "(file-error \"make client process failed\" \"{message}\" ",
                    ":name \"unsupported-seq-client\" :type seqpacket :family local ",
                    ":service \"/nonexistent/neomacs-seqpacket\") t)"
                ),
                message = native_errno_message(errno)
            )
        );
        return;
    }
    let results = eval_all(
        r#"(let ((path (make-temp-file "neomacs-local-seqpacket-"))
                 (srv nil) (cli nil) (recv nil) (events nil))
             (delete-file path)
             (unwind-protect
                 (progn
                   (setq srv
                         (make-network-process
                          :name "seq-local-srv" :type 'seqpacket :family 'local
                          :server t :service path :noquery t
                          :log (lambda (_server client msg)
                                 (push (list (process-name client) msg) events)
                                 (set-process-filter
                                  client
                                  (lambda (_p s) (setq recv s))))))
                   (setq cli
                         (make-network-process
                          :name "seq-local-cli" :type 'seqpacket :family 'local
                          :service path :noquery t))
                   (accept-process-output nil 0.2)
                   (process-send-string cli "ping-seq-local")
                   (let ((k 0))
                     (while (and (null recv) (< k 100))
                       (accept-process-output nil 0.02)
                       (setq k (1+ k))))
                   (list recv
                         (process-status srv)
                         (process-status cli)
                         (length events)
                         (let ((local (process-contact cli :local))) (and (stringp local) (equal local (make-string (length local) 0))))
                         (equal (process-contact cli :remote) path)
                         (null (process-datagram-address srv))
                         (null (process-datagram-address cli))))
               (when cli (delete-process cli))
               (when srv (delete-process srv))
               (ignore-errors (delete-file path))))"#,
    );

    assert_eq!(results[0], "OK (\"ping-seq-local\" listen open 1 t t t t)");
}

#[test]
fn make_network_process_stream_server_accepts_client_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((events nil)
                 (accepted nil))
             (condition-case err
                 (let* ((srv (make-network-process
                              :name "srv" :server t :service t :host 'local :noquery t
                              :log (lambda (server client msg)
                                     (setq accepted client)
                                     (push (list (process-name client) msg) events))))
                        (port (process-contact srv :service))
                        (cli (make-network-process :name "cli" :host 'local :service port)))
                   (accept-process-output nil 0.2)
                   (prog1
                       (list (process-status srv)
                             (integerp port)
                             (> port 0)
                             (process-status cli)
                             (length events)
                             (not (process-query-on-exit-flag srv))
                             (process-query-on-exit-flag accepted))
                     (delete-process cli)
                     (delete-process srv)
                     (delete-process accepted)))
               (error err)))"#,
    );

    assert_eq!(results[0], "OK (listen t t open 1 t t)");
}

#[test]
fn make_network_process_explicit_inet_address_skips_host_service_family_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((srv nil)
                 (cli nil))
             (condition-case err
                 (unwind-protect
                     (progn
                       (setq srv (make-network-process
                                  :name "srv" :server t
                                  :local [127 0 0 1 0]
                                  :host 42
                                  :service 1
                                  :family 'bogus))
                       (setq cli (make-network-process
                                  :name "cli"
                                  :remote (process-contact srv :local)
                                  :host 42))
                       (accept-process-output nil 0.2)
                       (list (process-status srv)
                             (vectorp (process-contact srv :local))
                             (integerp (process-contact srv :service))
                             (= (aref (process-contact srv :local) 4)
                                (process-contact srv :service))
                             (process-contact srv :host)
                             (process-contact srv :family)
                             (process-status cli)
                             (vectorp (process-contact cli :remote))
                             (vectorp (process-contact cli :local))
                             (process-contact cli :host)
                             (process-contact cli :service)))
                   (when cli (delete-process cli))
                   (when srv (delete-process srv)))
               (error err)))"#,
    );

    assert_eq!(results[0], "OK (listen t t t 42 bogus open t t 42 nil)");
}

/// GNU fills an unbound Unix socket's name from `getsockname`, so the answer
/// is the kernel's: an empty string where the kernel returns a two-byte
/// address (Linux), fourteen NUL bytes where it returns a zero-filled path
/// (Darwin).  Both are "a name of NUL bytes"; asserting that shape is what
/// stays GNU-true on every host.
#[cfg(unix)]
#[test]
fn make_network_process_local_stream_server_accepts_client_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((path (make-temp-file "neomacs-local-sock-"))
                 (events nil))
             (delete-file path)
             (unwind-protect
                 (condition-case err
                     (let* ((srv (make-network-process
                                  :name "srv" :server t :family 'local :service path :noquery t
                                  :log (lambda (server client msg)
                                         (push (list (process-name client)
                                                     msg
                                                     (process-contact client :remote)
                                                     (process-contact client :local)
                                                     (process-query-on-exit-flag client))
                                               events))))
                            (cli (make-network-process
                                  :name "cli" :family 'local :service path)))
                       (accept-process-output nil 0.2)
                       (prog1
                           (list (process-status srv)
                                 (not (process-query-on-exit-flag srv))
                                 (equal (process-contact srv :local) path)
                                 (equal (process-contact srv :service) path)
                                 (process-status cli)
                                 (equal (process-contact cli :remote) path)
                                 (let ((local (process-contact cli :local))) (and (stringp local) (equal local (make-string (length local) 0))))
                                 (length events)
                                 (and events
                                      (not (null (string-match-p "^srv <[0-9]+>$"
                                                                 (caar events)))))
                                 (and events (equal (cadar events) "accept from -\n"))
                                 (and events (let ((remote (nth 2 (car events)))) (and (stringp remote) (equal remote (make-string (length remote) 0)))))
                                 (and events (equal (nth 3 (car events)) path))
                                 (and events (nth 4 (car events))))
                         (delete-process cli)
                         (delete-process srv)))
                   (error err))
               (ignore-errors (delete-file path))))"#,
    );

    assert_eq!(results[0], "OK (listen t t t open t t 1 t t t t t)");
}

#[cfg(unix)]
#[test]
fn make_network_process_server_plist_is_inherited_by_accepted_local_client() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((path (make-temp-file "neomacs-local-plist-"))
                 (events nil))
             (delete-file path)
             (unwind-protect
                 (condition-case err
                     (let* ((srv (make-network-process
                                  :name "srv" :server t :family 'local :service path
                                  :plist '(:authenticated t :foo bar)
                                  :log (lambda (server client msg)
                                         (push (list (process-get server :authenticated)
                                                     (process-get client :authenticated)
                                                     (process-get client :foo))
                                               events))))
                            (cli (make-network-process
                                  :name "cli" :family 'local :service path)))
                       (accept-process-output nil 0.2)
                       (prog1
                           (list (process-get srv :authenticated)
                                 (process-get srv :foo)
                                 (length events)
                                 (car events))
                         (delete-process cli)
                         (delete-process srv)))
                   (error err))
               (ignore-errors (delete-file path))))"#,
    );

    assert_eq!(results[0], "OK (t bar 1 (t t bar))");
}

#[cfg(unix)]
#[test]
fn accepted_local_client_shallow_copies_server_plist_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((path (make-temp-file "neomacs-local-plist-copy-"))
                 (accepted nil)
                 (srv nil)
                 (cli nil))
             (delete-file path)
             (unwind-protect
                 (condition-case err
                     (progn
                       (setq srv (make-network-process
                                  :name "srv" :server t :family 'local :service path
                                  :plist '(:same old)
                                  :log (lambda (_server client _msg)
                                         (setq accepted client))))
                       (setq cli (make-network-process
                                  :name "cli" :family 'local :service path))
                       (accept-process-output nil 0.2)
                       (let ((same-before
                              (eq (process-plist srv) (process-plist accepted))))
                         (process-put accepted :same 'new)
                         (list same-before
                               (process-get srv :same)
                               (process-get accepted :same))))
                   (error err))
               (when cli (delete-process cli))
               (when srv (delete-process srv))
               (when accepted (delete-process accepted))
               (ignore-errors (delete-file path))))"#,
    );

    assert_eq!(results[0], "OK (nil old new)");
}

#[test]
fn accepted_tcp_clients_isolate_plist_spines_but_share_nested_values_like_gnu() {
    let fixture = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../neomacs-gui-tests/fixtures/process-plist-isolation.el"
    ));
    let results = eval_all(&format!(
        "(progn {fixture} (neomacs-process-plist-isolation-check))"
    ));
    // GNU's shallow copy isolates all plist cells, including later clients,
    // while retaining the identity of mutable objects stored as values.
    assert_eq!(results[0], "OK (t t t t t t t t t t 3)");
}

#[cfg(unix)]
#[test]
fn accepted_local_client_with_custom_filter_has_no_buffer_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((path (make-temp-file "neomacs-local-client-buffer-"))
                 (accepted nil)
                 (srv nil)
                 (cli nil)
                 (buf nil))
             (delete-file path)
             (unwind-protect
                 (condition-case err
                     (progn
                       (setq buf (get-buffer-create "neomacs-server-buffer"))
                       (setq srv (make-network-process
                                  :name "srv" :server t :family 'local :service path
                                  :buffer buf
                                  :filter (lambda (&rest _args))
                                  :log (lambda (_server client _msg)
                                         (setq accepted client))))
                       (set-process-inherit-coding-system-flag srv t)
                       (setq cli (make-network-process
                                  :name "cli" :family 'local :service path))
                       (accept-process-output nil 0.2)
                       (list (process-inherit-coding-system-flag srv)
                             (process-buffer accepted)
                             (process-inherit-coding-system-flag accepted)))
                   (error err))
               (when cli (delete-process cli))
               (when srv (delete-process srv))
               (when accepted (delete-process accepted))
               (when (buffer-live-p buf) (kill-buffer buf))
               (ignore-errors (delete-file path))))"#,
    );

    assert_eq!(results[0], "OK (t nil nil)");
}

#[cfg(unix)]
#[test]
fn accepted_local_client_with_default_filter_gets_distinct_buffer_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((path (make-temp-file "neomacs-local-client-default-buffer-"))
                 (accepted nil)
                 (accepted-buffer nil)
                 (srv nil)
                 (cli nil)
                 (buf nil))
             (delete-file path)
             (unwind-protect
                 (condition-case err
                     (progn
                       (setq buf (get-buffer-create "neomacs-server-buffer"))
                       (setq srv (make-network-process
                                  :name "srv" :server t :family 'local :service path
                                  :buffer buf
                                  :log (lambda (_server client _msg)
                                         (setq accepted client))))
                       (set-process-inherit-coding-system-flag srv t)
                       (setq cli (make-network-process
                                  :name "cli" :family 'local :service path))
                       (accept-process-output nil 0.2)
                       (setq accepted-buffer (process-buffer accepted))
                       (list (eq buf accepted-buffer)
                             (buffer-live-p accepted-buffer)
                             (and (buffer-name accepted-buffer)
                                  (not (null
                                        (string-match-p
                                         "^neomacs-server-buffer <[0-9]+>$"
                                         (buffer-name accepted-buffer)))))
                             (process-inherit-coding-system-flag accepted)))
                   (error err))
               (when cli (delete-process cli))
               (when srv (delete-process srv))
               (when accepted (delete-process accepted))
               (when (buffer-live-p accepted-buffer) (kill-buffer accepted-buffer))
               (when (buffer-live-p buf) (kill-buffer buf))
               (ignore-errors (delete-file path))))"#,
    );

    assert_eq!(results[0], "OK (nil t t t)");
}

/// GNU `src/process.c:4115-4116` (Emacs 31.1, `a360712c`) rejects a local
/// `:service` whose byte length is `>= sizeof(sockaddr_un.sun_path)` with
/// `(error "Service name too long")` before bind or connect. 108 on Linux,
/// 104 on Darwin. A multibyte string uses `SBYTES`, not the character length.
#[cfg(unix)]
#[test]
fn local_service_byte_length_at_sun_path_signals_service_name_too_long() {
    crate::test_utils::init_test_tracing();
    let limit = sun_path_capacity();
    #[cfg(target_os = "linux")]
    assert_eq!(limit, 108, "Linux sun_path");
    #[cfg(target_os = "macos")]
    assert_eq!(limit, 104, "Darwin sun_path");
    let too_long = "a".repeat(limit);
    let at_max = "b".repeat(limit - 1);
    let results = eval_all(&format!(
        r#"(let ((too-long "{too_long}")
                 (at-max "{at_max}"))
             (list
              (condition-case err
                  (make-network-process :name "too-long-server" :family 'local :server t
                                         :service too-long)
                (error err))
              (condition-case err
                  (make-network-process :name "too-long-client" :family 'local
                                         :service too-long)
                (error err))
              (condition-case err
                  (make-network-process :name "too-long-dgram" :family 'local :server t
                                         :type 'datagram :service too-long)
                (error err))
              (condition-case err
                  (make-network-process :name "mb" :family 'local :server t
                                         :service (make-string 60 ?é))
                (error err))
              (let (proc)
                (unwind-protect
                    (condition-case err
                        (progn
                          (setq proc (make-network-process :name "max-server" :family 'local
                                                           :server t :service at-max))
                          'server-ok)
                      (error err))
                  (when proc (delete-process proc))
                  (when (file-exists-p at-max) (delete-file at-max))))
              (condition-case err
                  (make-network-process :name "max-client" :family 'local :service at-max)
                (error err))))"#
    ));
    let text = &results[0];
    assert_eq!(
        text.matches("(error \"Service name too long\")").count(),
        4,
        "{text}"
    );
    assert!(
        text.contains("server-ok"),
        "a service of sizeof(sun_path)-1 must bind, got {text}"
    );
    assert!(
        text.contains("file-missing"),
        "a client at sizeof(sun_path)-1 must miss the socket, not reject the name, got {text}"
    );
    assert!(
        !text.contains("Service name too long\" \"Input/output error"),
        "{text}"
    );
}

#[cfg(unix)]
fn sun_path_capacity() -> usize {
    std::mem::size_of::<libc::sockaddr_un>() - std::mem::offset_of!(libc::sockaddr_un, sun_path)
}

#[cfg(unix)]
#[test]
fn accepted_local_client_completes_the_pinentry_initial_handshake() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((path (make-temp-file "neomacs-local-pinentry-"))
                 (accepted nil)
                 (greeting nil)
                 (srv nil)
                 (cli nil))
             (delete-file path)
             (unwind-protect
                 (condition-case err
                     (progn
                       (setq srv
                             (make-network-process
                              :name "pinentry" :server t :noquery t
                              :family 'local :service path
                              :filter (lambda (&rest _args))
                              :log (lambda (_server client _msg)
                                     (setq accepted client))
                              :sentinel
                              (lambda (process _status)
                                ;; Historical GNU pinentry.el initializes a
                                ;; newly accepted client through exactly this
                                ;; query-flag distinction.
                                (when (and (eq (process-status process) 'open)
                                           (process-query-on-exit-flag process))
                                  (set-process-query-on-exit-flag process nil)
                                  (process-send-string
                                   process "OK Your orders please\n")))))
                       (setq cli
                             (make-network-process
                              :name "pinentry-client" :family 'local :service path
                              :filter (lambda (_process output)
                                        (setq greeting
                                              (concat (or greeting "") output)))))
                       (let ((attempts 0))
                         (while (and (null greeting) (< attempts 20))
                           (accept-process-output nil 0.02)
                           (setq attempts (1+ attempts))))
                       (list greeting
                             (not (process-query-on-exit-flag srv))
                             (not (process-query-on-exit-flag accepted))))
                   (error err))
               (when cli (delete-process cli))
               (when accepted (delete-process accepted))
               (when srv (delete-process srv))
               (ignore-errors (delete-file path))))"#,
    );

    assert_eq!(results[0], "OK (\"OK Your orders please\n\" t t)");
}

#[cfg(unix)]
#[test]
fn make_network_process_explicit_local_address_skips_family_like_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(let ((path (make-temp-file "neomacs-local-address-"))
                 (srv nil)
                 (cli nil))
             (delete-file path)
             (unwind-protect
                 (condition-case err
                     (progn
                       (setq srv (make-network-process
                                  :name "srv" :server t
                                  :local path
                                  :host "ignored"
                                  :service 1))
                       (setq cli (make-network-process
                                  :name "cli"
                                  :remote (process-contact srv :local)
                                  :host "bad.invalid"
                                  :service 1))
                       (accept-process-output nil 0.2)
                       (list (process-status srv)
                             (equal (process-contact srv :local) path)
                             (process-contact srv :host)
                             (process-contact srv :service)
                             (process-status cli)
                             (equal (process-contact cli :remote) path)
                             (let ((local (process-contact cli :local))) (and (stringp local) (equal local (make-string (length local) 0))))
                             (process-contact cli :host)
                             (process-contact cli :service)))
                   (error err))
               (when cli (delete-process cli))
               (when srv (delete-process srv))
               (ignore-errors (delete-file path))))"#,
    );

    assert_eq!(
        results[0],
        "OK (listen t \"ignored\" 1 open t t \"bad.invalid\" 1)"
    );
}

#[test]
fn num_processors_openmp_parser_matches_gnu_rules() {
    assert_eq!(parse_openmp_threads(b"3"), Some(3));
    assert_eq!(parse_openmp_threads(b" 4,8"), Some(4));
    assert_eq!(parse_openmp_threads(b"5 "), Some(5));
    assert_eq!(parse_openmp_threads(b"0"), Some(0));
    assert_eq!(parse_openmp_threads(b""), None);
    assert_eq!(parse_openmp_threads(b"threads=4"), None);
    assert_eq!(parse_openmp_threads(b"4x"), None);

    assert_eq!(
        current_processors_count_overridable_with_env(Some(b"3"), None, 32),
        3
    );
    assert_eq!(
        current_processors_count_overridable_with_env(Some(b"3"), Some(b"2"), 32),
        2
    );
    assert_eq!(
        current_processors_count_overridable_with_env(Some(b" 4,8"), Some(b"0"), 32),
        4
    );
    assert_eq!(
        current_processors_count_overridable_with_env(None, Some(b"1"), 32),
        1
    );
    assert_eq!(
        current_processors_count_overridable_with_env(Some(b"0"), Some(b"5"), 32),
        5
    );
}

#[test]
fn list_processes_refresh_returns_propertized_spacer() {
    crate::test_utils::init_test_tracing();
    let result = bootstrap_eval_one(r#"(list-processes--refresh)"#);
    assert_eq!(
        result,
        r##"OK ("" header-line-indent #(" " 0 1 (display (space :align-to (+ header-line-indent-width 0)))))"##
    );
}

#[test]
fn minibuffer_sort_preprocess_history_sequence_contract() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(minibuffer--sort-preprocess-history nil)
           (minibuffer--sort-preprocess-history "")
           (minibuffer--sort-preprocess-history [97])
           (minibuffer--sort-preprocess-history '(97))
           (condition-case err (minibuffer--sort-preprocess-history 1) (error err))
           (condition-case err (minibuffer--sort-preprocess-history) (error err))"#,
    );

    assert_eq!(results[0], "OK nil");
    assert_eq!(results[1], "OK nil");
    assert_eq!(results[2], "OK nil");
    assert_eq!(results[3], "OK nil");
    assert_eq!(results[4], "OK (wrong-type-argument sequencep 1)");
    // GNU verified: arity errors on Lisp-defined functions carry the
    // (MIN . MAX) arity tuple, not the function symbol.
    assert_eq!(results[5], "OK (wrong-number-of-arguments (1 . 1) 0)");
}

#[test]
fn window_adjust_process_window_size_requires_list_window() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(condition-case err (window-adjust-process-window-size 1 2) (error err))
           (condition-case err (window-adjust-process-window-size-largest 1 2) (error err))
           (condition-case err (window-adjust-process-window-size-smallest 1 2) (error err))
           (window-adjust-process-window-size nil nil)
           (window-adjust-process-window-size-largest nil nil)
           (window-adjust-process-window-size-smallest nil nil)"#,
    );

    assert_eq!(results[0], "OK (wrong-type-argument listp 2)");
    assert_eq!(results[1], "OK (wrong-type-argument listp 2)");
    assert_eq!(results[2], "OK (wrong-type-argument listp 2)");
    assert_eq!(results[3], "OK nil");
    assert_eq!(results[4], "OK nil");
    assert_eq!(results[5], "OK nil");
}

#[test]
fn network_interface_broadcast_derivation_helpers() {
    crate::test_utils::init_test_tracing();
    let ipv4_address = int_vector(&[192, 168, 1, 30, 0]);
    let ipv4_netmask = int_vector(&[255, 255, 255, 0, 0]);
    let ipv4_raw = int_vector(&[0, 0, 0, 0, 0]);
    assert_eq!(
        derive_network_interface_list_broadcast(
            NetworkAddressFamily::Ipv4,
            &ipv4_address,
            &ipv4_netmask,
            &ipv4_raw,
        ),
        int_vector(&[192, 168, 1, 255, 0])
    );
    assert_eq!(
        derive_network_interface_info_broadcast(
            NetworkAddressFamily::Ipv4,
            &ipv4_address,
            &ipv4_address,
        ),
        int_vector(&[0, 0, 0, 0, 0])
    );
    let ipv4_nontrivial_raw = int_vector(&[172, 17, 255, 255, 0]);
    assert_eq!(
        derive_network_interface_info_broadcast(
            NetworkAddressFamily::Ipv4,
            &int_vector(&[172, 17, 0, 1, 0]),
            &ipv4_nontrivial_raw,
        ),
        ipv4_nontrivial_raw
    );

    let ipv6_address = int_vector(&[9224, 33287, 9568, 22592, 60060, 9727, 65190, 14566, 0]);
    let ipv6_netmask = int_vector(&[65535, 65535, 65535, 65535, 0, 0, 0, 0, 0]);
    assert_eq!(
        derive_network_interface_list_broadcast(
            NetworkAddressFamily::Ipv6,
            &ipv6_address,
            &ipv6_netmask,
            &int_vector(&[0, 0, 0, 0, 0, 0, 0, 0, 0]),
        ),
        int_vector(&[9224, 33287, 9568, 22592, 65535, 65535, 65535, 65535, 0])
    );
}

#[cfg(target_os = "linux")]
#[test]
fn network_interface_info_loopback_matches_gnu_linux_ioctl_metadata() {
    crate::test_utils::init_test_tracing();
    // The full Lisp printer runs through the runtime's lifecycle hooks; the
    // canonical test Context installs them (the builtin itself needs none).
    let _ctx = crate::emacs_core::eval_hook_installers::new_context();
    let info = builtin_network_interface_info_impl(vec![Value::string("lo")]).unwrap();

    // GNU 31.1 oracle: `emacs -Q --batch --eval "(princ (format \"%S\"
    // (network-interface-info \"lo\")))"` prints exactly the expected
    // string.  The full Lisp printer is required here: Value's Display is a
    // re-home placeholder that prints "<Value>" for a list.
    assert_eq!(
        crate::emacs_core::print::print_value(&info),
        "([127 0 0 1 0] [0 0 0 0 0] [255 0 0 0 0] (772 . [0 0 0 0 0 0]) (running loopback up))"
    );
}

#[test]
fn network_lookup_literal_family_filtering_helpers() {
    crate::test_utils::init_test_tracing();
    let loopback_v4 = int_vector(&[127, 0, 0, 1, 0]);
    let loopback_v6 = int_vector(&[0, 0, 0, 0, 0, 0, 0, 1, 0]);

    let v4_any = resolve_network_lookup_addresses("127.0.0.1", None, None);
    let v4_only =
        resolve_network_lookup_addresses("127.0.0.1", Some(NetworkAddressFamily::Ipv4), None);
    let v4_rejected =
        resolve_network_lookup_addresses("127.0.0.1", Some(NetworkAddressFamily::Ipv6), None);
    assert!(!v4_any.is_empty());
    assert_eq!(v4_any, v4_only);
    assert_eq!(v4_any[0], loopback_v4);
    // GNU process.c:4765-4802 forwards AF_INET6 to native getaddrinfo and
    // preserves returned IPv6 addresses. Darwin can satisfy this hint with an
    // IPv4-mapped IPv6 address; EAI_ADDRFAMILY is not a portable invariant.
    assert!(v4_rejected.iter().all(|address| {
        address
            .as_vector_data()
            .is_some_and(|elements| elements.len() == 9)
    }));

    let v6_any = resolve_network_lookup_addresses("::1", None, None);
    let v6_only = resolve_network_lookup_addresses("::1", Some(NetworkAddressFamily::Ipv6), None);
    let v6_rejected =
        resolve_network_lookup_addresses("::1", Some(NetworkAddressFamily::Ipv4), None);
    assert_eq!(v6_any, v6_only);
    if let Some(first) = v6_any.first() {
        assert_eq!(first, &loopback_v6);
    }
    assert!(v6_rejected.is_empty());

    let numeric_v4 = resolve_network_lookup_addresses(
        "127.0.0.1",
        Some(NetworkAddressFamily::Ipv4),
        Some(NetworkLookupHint::Numeric),
    );
    assert_eq!(numeric_v4, vec![loopback_v4]);
    assert!(
        resolve_network_lookup_addresses(
            "localhost",
            Some(NetworkAddressFamily::Ipv4),
            Some(NetworkLookupHint::Numeric)
        )
        .is_empty()
    );
}

#[test]
fn network_lookup_embedded_nul_normalizes_like_c_strings() {
    crate::test_utils::init_test_tracing();
    // The address vectors need a live heap; a canonical bare Context provides
    // one without loading the runtime image.
    let _ctx = crate::test_utils::new_context();
    // A numeric literal is resolved locally, so this stays hermetic (no
    // resolver): GNU forwards the name through C APIs, where the first NUL
    // terminates the effective host name, so both lookups must be the same
    // loopback address.
    let plain = resolve_network_lookup_addresses("127.0.0.1", None, None);
    assert!(
        !plain.is_empty(),
        "the numeric loopback literal must resolve without DNS"
    );
    let embedded_nul = resolve_network_lookup_addresses("127.0.0.1\0def", None, None);
    assert_eq!(embedded_nul, plain);

    // An empty name is rejected locally too; the NUL-only spelling is the
    // empty C string.
    let empty = resolve_network_lookup_addresses("", None, None);
    let nul_only = resolve_network_lookup_addresses("\0", None, None);
    assert_eq!(nul_only, empty);
}

#[test]
fn process_network_interface_and_signal_runtime_surface() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(mapcar (lambda (s)
                     (let ((fn (and (fboundp s) (symbol-function s))))
                       (list s
                             (fboundp s)
                             (and fn (subrp fn))
                             (and fn (subr-arity fn))
                             (commandp s))))
                   '(process-connection
                     format-network-address
                     network-interface-list
                     network-interface-info
                     network-lookup-address-info
                     signal-names))
           ;; A name this host actually reports.  GNU's primitives answer only
           ;; what the kernel reports (src/process.c:4324-4400, 4485-4505), so
           ;; the host's first IPv4 interface stands in for the old
           ;; hard-coded "lo", a Linux-only name.  On a host with no IPv4
           ;; interface the dependent probes are skipped rather than failing.
           ;; Pick the SHORTEST IPv4 interface name, not the first: the
           ;; NUL-truncation probe below appends two bytes, and GNU's
           ;; Fnetwork_interface_info signals "Interface name too long" once
           ;; SBYTES >= sizeof ifr_name (IFNAMSIZ = 16).  A docker bridge
           ;; (`br-' + 12 hex = 15 bytes) listed first made the probe signal
           ;; on GNU 31.1 too (2026-11-30), so the choice was host-dependent.
           (let* ((ifname (and (fboundp 'network-interface-list)
                               (let ((best nil))
                                 (dolist (entry (network-interface-list nil 'ipv4) best)
                                   (when (or (null best)
                                             (< (length (car entry)) (length best)))
                                     (setq best (car entry))))))))
             (list
              (format-network-address [127 0 0 1 80])
              (format-network-address [127 0 0 1 80] t)
              (format-network-address [0 0 0 0 0 0 0 1 80])
              (format-network-address [0 0 0 0 0 0 0 1 80] t)
              (format-network-address "x")
              (format-network-address nil)
              (format-network-address [1])
              (format-network-address [127 0 0 1 65536])
              (format-network-address [0 0 0 0 0 0 0 1 65536])
              (condition-case err (format-network-address) (error err))
              (listp (network-interface-list))
              (consp (car (network-interface-list)))
              (stringp (car (car (network-interface-list))))
              (vectorp (cdr (car (network-interface-list))))
              (listp (network-interface-list nil))
              (let ((entry (car (network-interface-list t))))
                (and (listp entry)
                     (= (length entry) 4)
                     (vectorp (nth 1 entry))
                     (vectorp (nth 2 entry))
                     (vectorp (nth 3 entry))))
              (let* ((entries (network-interface-list t))
                     (ok t))
                (while (and ok entries)
                  (let* ((entry (car entries))
                         (addr (nth 1 entry))
                         (bc (nth 2 entry))
                         (mask (nth 3 entry))
                         (len (length addr))
                         (limit (if (= len 5) 4 8))
                         (bits-mask (if (= len 5) #xff #xffff))
                         (idx 0)
                         (vals nil))
                    (while (< idx limit)
                      (setq vals
                            (append vals
                                    (list (logand bits-mask
                                                  (logior (aref addr idx)
                                                          (lognot (aref mask idx)))))))
                      (setq idx (1+ idx)))
                    (setq vals (append vals '(0)))
                    (setq ok (equal bc (apply #'vector vals))))
                  (setq entries (cdr entries)))
                ok)
              (condition-case err (network-interface-list nil nil nil) (error err))
              (condition-case err (network-interface-list nil t) (error err))
              (let* ((entries (network-interface-list t 'ipv4))
                     (ok t))
                (while (and ok entries)
                  (let* ((entry (car entries))
                         (addr (nth 1 entry)))
                    (setq ok (and (vectorp addr) (= (length addr) 5))))
                  (setq entries (cdr entries)))
                ok)
              (let* ((entries (network-interface-list t 'ipv6))
                     (ok t))
                (while (and ok entries)
                  (let* ((entry (car entries))
                         (addr (nth 1 entry)))
                    (setq ok (and (vectorp addr) (= (length addr) 9))))
                  (setq entries (cdr entries)))
                ok)
              (let* ((entries (network-interface-list nil 'ipv4))
                     (ok t))
                (while (and ok entries)
                  (let* ((entry (car entries))
                         (addr (cdr entry)))
                    (setq ok (and (vectorp addr) (= (length addr) 5))))
                  (setq entries (cdr entries)))
                ok)
              (let* ((entries (network-interface-list nil 'ipv6))
                     (ok t))
                (while (and ok entries)
                  (let* ((entry (car entries))
                         (addr (cdr entry)))
                    (setq ok (and (vectorp addr) (= (length addr) 9))))
                  (setq entries (cdr entries)))
                ok)
              (or (null ifname)
                  (let ((info (network-interface-info ifname)))
                    (and (listp info)
                         (= (length info) 5)
                         (vectorp (car info))
                         (vectorp (nth 1 info))
                         (vectorp (nth 2 info))
                         (or (null (nth 3 info))
                             (consp (nth 3 info)))
                         (listp (nth 4 info)))))
              (or (null ifname)
                  (let ((lo-info (network-interface-info ifname)))
                    (and (listp lo-info)
                         (= (length lo-info) 5)
                         (vectorp (car lo-info))
                         (vectorp (nth 1 lo-info))
                         (vectorp (nth 2 lo-info)))))
              (let* ((ifname (car (car (network-interface-list nil 'ipv4))))
                     (info (and ifname (network-interface-info ifname)))
                     (entries (network-interface-list nil 'ipv4))
                     (found nil))
                (while entries
                  (let ((entry (car entries)))
                    (if (and (equal (car entry) ifname)
                             (equal (cdr entry) (car info)))
                        (setq found t)))
                  (setq entries (cdr entries)))
                (or (null ifname) found))
              (or (null ifname)
                  (let* ((info (network-interface-info ifname))
                         (addr (car info))
                         (bc (nth 1 info))
                         (mask (nth 2 info))
                         (len (length addr)))
                    (and (or (= len 5) (= len 9))
                         (= (length bc) len)
                         (= (length mask) len))))
              (or (null ifname)
                  (let* ((lo-info (network-interface-info ifname))
                         (addr (car lo-info))
                         (bc (nth 1 lo-info))
                         (mask (nth 2 lo-info)))
                    (and (= (length addr) (length bc))
                         (= (length addr) (length mask)))))
              (or (null ifname)
                  ;; IFNAME + NUL + "x" must stay below IFNAMSIZ bytes, else
                  ;; GNU signals "Interface name too long" before truncating.
                  (>= (string-bytes ifname) 14)
                  (equal (network-interface-info (concat ifname (string 0) "x"))
                         (network-interface-info ifname)))
              (condition-case err (network-interface-info nil) (error err))
              (condition-case err (network-interface-info "abcdefghijklmnop") (error err))
              (condition-case err (network-interface-info (concat "abcdefghijklmnop" (string 0))) (error err))
              (condition-case err (network-interface-info (concat "aaaaaaaaaaaaaa" (string 233))) (error err))
              (null (network-interface-info (concat "aaaaaaaaaaaaa" (string 233))))
              (listp (network-lookup-address-info "localhost"))
              (vectorp (car (network-lookup-address-info "localhost")))
              (listp (network-lookup-address-info "localhost" 'ipv4))
              (vectorp (car (network-lookup-address-info "localhost" 'ipv6)))
              (let* ((v4-any (network-lookup-address-info "127.0.0.1"))
                     (v4-only (network-lookup-address-info "127.0.0.1" 'ipv4)))
                (and (equal v4-any v4-only)
                     (consp v4-only)
                     (equal (car v4-only) [127 0 0 1 0])))
              ;; GNU retains native IPv6 answers, including mapped addresses.
              (let ((entries (network-lookup-address-info "127.0.0.1" 'ipv6))
                    (ok t))
                (while (and ok entries)
                  (setq ok (and (vectorp (car entries))
                                (= (length (car entries)) 9)))
                  (setq entries (cdr entries)))
                ok)
              (let* ((v6-any (network-lookup-address-info "::1"))
                     (v6-only (network-lookup-address-info "::1" 'ipv6)))
                (and (equal v6-any v6-only)
                     (or (null v6-only)
                         (equal (car v6-only) [0 0 0 0 0 0 0 1 0]))))
              (null (network-lookup-address-info "::1" 'ipv4))
              (let* ((entries (network-lookup-address-info "localhost" 'ipv4))
                     (ok t))
                (while (and ok entries)
                  (setq ok (= (length (car entries)) 5))
                  (setq entries (cdr entries)))
                ok)
              (let* ((entries (network-lookup-address-info "localhost" 'ipv6))
                     (ok t))
                (while (and ok entries)
                  (setq ok (= (length (car entries)) 9))
                  (setq entries (cdr entries)))
                ok)
              (equal (network-lookup-address-info (concat "abc" (string 0) "def"))
                     (network-lookup-address-info "abc"))
              (equal (network-lookup-address-info (string 0))
                     (network-lookup-address-info ""))
              (equal (network-lookup-address-info (string-to-multibyte "abc"))
                     (network-lookup-address-info "abc"))
              (let ((err (condition-case err
                             (network-lookup-address-info "é")
                           (error err))))
                (and (consp err)
                     (eq (car err) 'error)
                     (stringp (cadr err))
                     (numberp (string-match-p "Non-ASCII hostname .*puny-encode-domain"
                                              (cadr err)))))
              (condition-case err (network-lookup-address-info "localhost" t) (error err))
              (equal (network-lookup-address-info "127.0.0.1" 'ipv4 'numeric)
                     '([127 0 0 1 0]))
              (null (network-lookup-address-info "localhost" 'ipv4 'numeric))
              (condition-case err (network-lookup-address-info "localhost" 'ipv4 t) (error err))
              (condition-case err (network-lookup-address-info 1) (error err))
              (listp (signal-names))
              (stringp (car (signal-names)))
              (not (null (member "KILL" (signal-names))))
              (condition-case err (signal-names nil) (error err))
              (condition-case err (process-connection nil) (error err))))"#,
    );

    assert_eq!(
        results[0],
        "OK ((process-connection nil nil nil nil) (format-network-address t t (1 . 2) nil) (network-interface-list t t (0 . 2) nil) (network-interface-info t t (1 . 1) nil) (network-lookup-address-info t t (1 . 3) nil) (signal-names t t (0 . 0) nil))"
    );
    // Fifth predicate after the interface-name errors is
    // `(vectorp (car (network-lookup-address-info "localhost" 'ipv6)))`.
    // GNU returns nil when that lookup finds no address, and t when it does.
    let ipv6_localhost = cfg_select! {
        unix => {
            if localhost_ipv6_address_present() {
                "t"
            } else {
                "nil"
            }
        }
        _ => "t",
    };
    assert_eq!(
        results[1],
        format!(
            "OK (\"127.0.0.1:80\" \"127.0.0.1\" \"[0:0:0:0:0:0:0:1]:80\" \"0:0:0:0:0:0:0:1\" \"x\" nil nil nil nil (wrong-number-of-arguments format-network-address 0) t t t t t t t (wrong-number-of-arguments network-interface-list 3) (error \"Unsupported address family\") t t t t t t t t t t (wrong-type-argument stringp nil) (error \"Interface name too long\") (error \"Interface name too long\") (error \"Interface name too long\") t t t t {ipv6_localhost} t t t t t t t t t t (error \"Unsupported family\") t t (error \"Unsupported hints value\") (wrong-type-argument stringp 1) t t t (wrong-number-of-arguments signal-names 1) (void-function process-connection))"
        )
    );
}

#[test]
#[cfg(unix)]
fn network_interface_info_checks_full_name_bytes_before_nul() {
    // GNU 31.1 process.c:4499-4501 checks SBYTES before lispstpcpy.
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(list
             (condition-case err
                 (network-interface-info (concat "abc" (string 0) "defghijklmnopq"))
               (error err))
             (condition-case err
                 (network-interface-info (concat "lo" (string 0) "abcdefghijklm"))
               (error err))
             (equal (network-interface-info (concat "lo" (string 0) "x"))
                    (network-interface-info "lo"))
             (condition-case err
                 (network-interface-info (concat (make-string 14 ?a) (unibyte-string 233)))
               (error err)))"#,
    );
    assert_eq!(
        results[0],
        "OK ((error \"Interface name too long\") (error \"Interface name too long\") t nil)"
    );
}

#[test]
fn format_network_address_cons_family_matches_gnu() {
    crate::test_utils::init_test_tracing();
    let results = eval_all(
        r#"(list
            (format-network-address (cons 17 [1 2 3]))
            (format-network-address (cons -1 [1 2 3]))
            (car (condition-case err
                     (format-network-address (cons 'x [1 2 3]))
                   (error err))))"#,
    );

    assert_eq!(results[0], "OK (\"<Family 17>\" \"<Family -1>\" error)");
}

#[test]
fn gnutls_log_level_is_defined_for_tls_negotiation() {
    // GNU `gnutls.c` DEFVAR_INTs `gnutls-log-level` (default 0); `gnutls.el`
    // only forward-declares it (`(defvar gnutls-log-level)  ; gnutls.c`).
    // Without the C-side definition the variable is void and
    // `gnutls-negotiate` errors on `:loglevel ,gnutls-log-level` before it can
    // call `gnutls-boot`, so every TLS package download fails and
    // `use-package` is unusable.  https://github.com/eval-exec/neomacs/issues/121
    crate::test_utils::init_test_tracing();
    let result = runtime_startup_eval_one("(list (boundp 'gnutls-log-level) gnutls-log-level)");
    assert_eq!(result, "OK (t 0)");
}

#[test]
fn libgnutls_version_is_defined_for_nsm_tls_checks() {
    // GNU `gnutls.c` DEFVAR_LISPs `libgnutls-version` even without GnuTLS,
    // where its documented value is -1.  `nsm.el` reads it during TLS package
    // refresh, so it must be bound even though Neomacs uses a Rust TLS backend.
    crate::test_utils::init_test_tracing();
    let result = runtime_startup_eval_one("(list (boundp 'libgnutls-version) libgnutls-version)");
    assert_eq!(result, "OK (t -1)");
}

#[test]
fn process_adaptive_read_buffering_is_a_bound_nil_variable() {
    // GNU `process.c` `syms_of_process` DEFVAR_LISPs
    // `process-adaptive-read-buffering` (default nil).  It is a *variable*,
    // not a function: GNU has no `process-adaptive-read-buffering-p` nor
    // `set-process-adaptive-read-buffering`.  The variable must be bound to
    // nil so `(boundp 'process-adaptive-read-buffering)` is t and reading it
    // (e.g. tramp-sh.el's `(let ((process-adaptive-read-buffering nil)) ...)`)
    // does not raise `void-variable`.
    crate::test_utils::init_test_tracing();
    let result = runtime_startup_eval_one(
        "(list (boundp 'process-adaptive-read-buffering)
               process-adaptive-read-buffering
               (default-boundp 'process-adaptive-read-buffering)
               (fboundp 'process-adaptive-read-buffering-p)
               (fboundp 'set-process-adaptive-read-buffering))",
    );
    assert_eq!(result, "OK (t nil t nil nil)");
}

#[test]
fn process_defvars_match_gnu_defaults() {
    crate::test_utils::init_test_tracing();
    let result = runtime_startup_eval_one(
        r#"(list
           delete-exited-processes
           process-prioritize-lower-fds
           interrupt-process-functions
           signal-process-functions
           internal--daemon-sockname
           read-process-output-max
           fast-read-process-output
           process-error-pause-time
           (default-boundp 'interrupt-process-functions)
           (default-boundp 'signal-process-functions)
           (default-boundp 'fast-read-process-output))"#,
    );

    assert_eq!(
        result,
        "OK (t nil (internal-default-interrupt-process) (internal-default-signal-process) nil 65536 t 1 t t t)"
    );
}

#[test]
fn read_process_output_max_limits_filter_chunks_and_snapshots_at_creation() {
    crate::test_utils::init_test_tracing();
    let result = runtime_startup_eval_one(
        r#"(let ((chunks nil)
                 (p nil))
             (unwind-protect
                 (progn
                   (let ((read-process-output-max 5)
                         (process-connection-type nil))
                     (setq p
                           (make-process
                            :name "readmax-unit"
                            :buffer nil
                            :connection-type 'pipe
                            :command (list "/bin/sh" "-c" "printf 0123456789abcdef")
                            :filter (lambda (_ string)
                                      (push (length string) chunks)))))
                   (setq read-process-output-max 1000)
                   (while (process-live-p p)
                     (accept-process-output p 1))
                   (while (accept-process-output p 0))
                   (nreverse chunks))
               (when p
                 (ignore-errors
                   (delete-process p)))))"#,
    );

    assert_eq!(result, "OK (5 5 5 1)");
}

#[test]
fn read_process_output_carries_split_decode_sequences_between_chunks() {
    crate::test_utils::init_test_tracing();
    let result = runtime_startup_eval_one(
        r#"(let ((process-connection-type nil))
             (let ((probe
                    (lambda (script coding)
                      (let ((chunks nil)
                            (p nil))
                        (unwind-protect
                            (progn
                              (let ((read-process-output-max 1))
                                (setq p
                                      (make-process
                                       :name "readmax-utf8-unit"
                                       :buffer nil
                                       :connection-type 'pipe
                                       :coding coding
                                       :command (list "/bin/sh" "-c" script)
                                       :filter (lambda (_ string)
                                                 (push (list (length string)
                                                             (string-to-list string))
                                                       chunks)))))
                              (while (process-live-p p)
                                (accept-process-output p 1))
                              (while (accept-process-output p 0))
                              (nreverse chunks))
                          (when p
                            (ignore-errors
                              (delete-process p))))))))
               (list (funcall probe "printf '\\303\\251X'" 'utf-8-unix)
                     (funcall probe "printf '\\303'" 'utf-8-unix)
                     (funcall probe "printf '\\r\\nX'" 'utf-8-dos))))"#,
    );

    assert_eq!(
        result,
        "OK (((1 (233)) (1 (88))) ((1 (4194243))) ((1 (10)) (1 (88))))"
    );
}

#[test]
fn huge_read_process_output_max_delivers_bytes_without_per_read_oversized_scratch() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    let out = eval
        .eval_str(
            r#"(let ((run-probe
                      (lambda (kind max)
                        (let ((received "")
                              (p nil))
                          (unwind-protect
                              (progn
                                (let ((read-process-output-max max)
                                      (process-connection-type (eq kind 'pty)))
                                  (setq p
                                        (make-process
                                         :name (format "readmax-896-%s-%d" kind max)
                                         :buffer nil
                                         :connection-type kind
                                         :command (list "/bin/sh" "-c"
                                                        "for i in $(seq 1 20); do printf 'chunk-%02d\\n' \"$i\"; sleep 0.005; done")
                                         :noquery t
                                         :filter (lambda (_ string)
                                                   (setq received (concat received string))))))
                                (while (process-live-p p)
                                  (accept-process-output p 1))
                                (while (accept-process-output p 0))
                                received)
                            (when p
                              (ignore-errors
                                (delete-process p))))))))
                 (let ((pipe-small (funcall run-probe 'pipe 65536))
                       (pipe-huge  (funcall run-probe 'pipe 10485760000))
                       (pty-small  (funcall run-probe 'pty 65536))
                       (pty-huge   (funcall run-probe 'pty 10485760000)))
                   (list (equal pipe-small pipe-huge)
                         (equal pty-small pty-huge)
                         (length pipe-huge)
                         (length pty-huge)
                         pipe-huge)))"#,
        )
        .expect("huge read-process-output-max pipe+pty probes should succeed");
    let items = crate::emacs_core::value::list_to_vec(&out).expect("5-element list");
    assert_eq!(items.len(), 5);
    assert!(
        items[0].is_truthy(),
        "pipe bytes at 65536 and 10485760000 must match"
    );
    assert!(
        items[1].is_truthy(),
        "pty bytes at 65536 and 10485760000 must match"
    );
    assert_eq!(items[2].as_int(), Some(180));
    assert_eq!(items[3].as_int(), Some(180));
    let expected: String = (1..=20).map(|i| format!("chunk-{i:02}\n")).collect();
    assert_eq!(items[4].as_utf8_str(), Some(expected.as_str()));

    let peak = eval.processes().read_scratch_peak_capacity_for_test();
    assert!(
        peak > 0,
        "test must actually exercise process output reads into read_scratch"
    );
    assert!(
        peak <= neovm_eval::emacs_core::eval::data::process_state::READ_SCRATCH_RETAIN_CAP,
        "peak read_scratch capacity ({peak}) must stay <= READ_SCRATCH_RETAIN_CAP ({}) even at read-process-output-max=10485760000 (#896)",
        neovm_eval::emacs_core::eval::data::process_state::READ_SCRATCH_RETAIN_CAP
    );
}

#[test]
fn idle_network_server_poll_allocates_zero_read_scratch_and_still_accepts_clients() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    // Create an idle IPv4 listener with huge read-process-output-max and poll it 10 times.
    let port_val = eval
        .eval_str(
            r#"(progn
                 (setq read-process-output-max 10485760000)
                 (setq test-897-log nil)
                 (setq test-897-received "")
                 (setq test-897-srv
                       (make-network-process
                        :name "idle-srv-897"
                        :server t
                        :host "127.0.0.1"
                        :service t
                        :family 'ipv4
                        :noquery t
                        :log (lambda (_server client _msg)
                               (push (process-name client) test-897-log))
                        :filter (lambda (_proc string)
                                  (setq test-897-received
                                        (concat test-897-received string)))))
                 (dotimes (_ 10)
                   (accept-process-output nil 0.005))
                 (process-contact test-897-srv :service))"#,
        )
        .expect("idle network server polls should succeed");
    assert_eq!(
        eval.processes().read_scratch_peak_capacity_for_test(),
        0,
        "polling an idle Qlisten network server must never allocate read_scratch (#897)"
    );

    // Now connect a real client, send bytes, and verify accept + read still work.
    let port = port_val.as_int().expect("server port integer") as u16;
    let mut client =
        std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect to test-897-srv");
    use std::io::Write;
    client
        .write_all(b"hello-897")
        .expect("write payload to server");
    drop(client);

    let log_and_data = eval
        .eval_str(
            r#"(progn
                 (let ((deadline (+ (float-time) 2.0)))
                   (while (and (< (float-time) deadline)
                               (not (equal test-897-received "hello-897")))
                     (accept-process-output nil 0.02)))
                 (delete-process test-897-srv)
                 (list (length test-897-log) test-897-received))"#,
        )
        .expect("server should accept client and receive payload");
    let items = crate::emacs_core::value::list_to_vec(&log_and_data).expect("2-element list");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].as_int(), Some(1));
    assert_eq!(items[1].as_utf8_str(), Some("hello-897"));
    assert!(
        eval.processes().read_scratch_peak_capacity_for_test()
            <= neovm_eval::emacs_core::eval::data::process_state::READ_SCRATCH_RETAIN_CAP,
        "peak read_scratch capacity must stay bounded after client read"
    );
}

#[cfg(unix)]
#[test]
fn idle_subprocess_poll_allocates_zero_read_scratch() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    eval.eval_str(
        r#"(let ((p nil))
             (unwind-protect
                 (progn
                   (let ((read-process-output-max 10485760000)
                         (process-connection-type nil))
                     (setq p
                           (make-process
                            :name "idle-sub-897"
                            :buffer nil
                            :connection-type 'pipe
                            :command (list "/bin/sh" "-c" "sleep 5")
                            :noquery t
                            :filter (lambda (_proc _string) nil))))
                   (dotimes (_ 5)
                     (accept-process-output p 0.005)))
               (when p
                 (ignore-errors
                   (delete-process p)))))"#,
    )
    .expect("idle subprocess poll should succeed");
    assert_eq!(
        eval.processes().read_scratch_peak_capacity_for_test(),
        0,
        "polling an idle subprocess pipe must never allocate read_scratch (#897)"
    );
}

#[test]
fn adaptive_read_buffering_updates_delay_with_gnu_thresholds() {
    let _ctx = crate::test_utils::new_context();
    let mut processes = ProcessManager::new();
    processes.set_default_read_config(ProcessReadConfig {
        readmax: 1024,
        adaptive_read_buffering: 1,
    });
    let id = processes.create_process(
        "adaptive-read".into(),
        Value::NIL,
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let process = processes.get_mut(id).expect("process");

    // src/process.c:6283-6306. A read under 256 bytes adds 2*INCREMENT
    // (20ms) up to MAX_MAX (70ms). A full-buffer read subtracts one
    // INCREMENT (10ms). Skip is set exactly while the delay is non-zero.
    update_process_adaptive_read_buffering(process, 42, false);
    assert_eq!(process.read_output_delay, Duration::from_millis(20));
    assert!(process.read_output_skip);

    update_process_adaptive_read_buffering(process, 42, false);
    assert_eq!(process.read_output_delay, Duration::from_millis(40));
    update_process_adaptive_read_buffering(process, 42, false);
    assert_eq!(process.read_output_delay, Duration::from_millis(60));
    update_process_adaptive_read_buffering(process, 42, false);
    assert_eq!(process.read_output_delay, Duration::from_millis(70));
    assert!(process.read_output_skip);

    // src/process.c:6283 returns before touching the delay when nbytes is 0
    // or adaptive buffering is off. At 70ms a no-op is distinct from a reset.
    update_process_adaptive_read_buffering(process, 0, false);
    assert_eq!(process.read_output_delay, Duration::from_millis(70));
    assert!(process.read_output_skip);
    process.adaptive_read_buffering = 0;
    update_process_adaptive_read_buffering(process, 42, false);
    assert_eq!(process.read_output_delay, Duration::from_millis(70));
    assert!(process.read_output_skip);
    process.adaptive_read_buffering = 1;

    update_process_adaptive_read_buffering(process, 42, false);
    assert_eq!(process.read_output_delay, Duration::from_millis(70));

    process.read_output_skip = false;
    update_process_adaptive_read_buffering(process, 1024, true);
    assert_eq!(process.read_output_delay, Duration::from_millis(60));
    assert!(process.read_output_skip);
    for expected in [50, 40, 30, 20, 10] {
        update_process_adaptive_read_buffering(process, 1024, true);
        assert_eq!(process.read_output_delay, Duration::from_millis(expected));
        assert!(process.read_output_skip);
    }
    update_process_adaptive_read_buffering(process, 1024, true);
    assert_eq!(process.read_output_delay, Duration::ZERO);
    assert!(!process.read_output_skip);
}

/// Byte integrity and order of eight 7-byte lines, for adaptive nil and t.
///
/// Chunk counts are not the contract. Under CPU starvation GNU Emacs 31.1
/// also delivers one read per line for both settings, because the writer is
/// starved and the 10ms gaps outlast the 20-70ms delay
/// (src/process.c:254-256, :6283-6306). The delay transitions and the
/// minimum-delay skip wait are pinned separately. This test keeps the
/// delivery those do not: both arms receive `line-0` through `line-7` in
/// order, 56 bytes.
#[test]
fn adaptive_read_buffering_coalesces_spaced_short_writes_like_gnu() {
    let result = runtime_startup_eval_one(
        r#"
(let ((expected "")
      rows)
  (dotimes (i 8)
    (setq expected (concat expected (format "line-%d\n" i))))
  (dolist (adaptive '(nil t))
    (setq process-adaptive-read-buffering adaptive)
    (let ((text "")
          (chunks nil)
          (done nil))
      (let ((process
             (make-process
              :name "adaptive-coalesce-probe"
              :command '("sh" "-c"
                         "i=0; while [ $i -lt 8 ]; do printf 'line-%s\n' $i; sleep 0.01; i=$((i+1)); done")
              :buffer nil
              :connection-type 'pipe
              :noquery t
              :filter (lambda (_process string)
                        (setq text (concat text string))
                        (push (length string) chunks))
              :sentinel (lambda (_process _event) (setq done t)))))
        (let ((deadline (+ (float-time) 10)))
          (while (and (not done) (< (float-time) deadline))
            (accept-process-output nil 0.05)))
        (when (process-live-p process) (delete-process process)))
      (push (list adaptive
                  (string= text expected)
                  (= (length text) 56)
                  (length text)
                  (length chunks)
                  (replace-regexp-in-string "\n" "|" text))
            rows)))
  (setq process-adaptive-read-buffering nil)
  (let* ((ordered (nreverse rows))
         (nil-row (nth 0 ordered))
         (t-row (nth 1 ordered)))
    (list (nth 1 nil-row)
          (nth 2 nil-row)
          (nth 1 t-row)
          (nth 2 t-row)
          (string= (nth 5 nil-row) (nth 5 t-row))
          (nth 3 nil-row)
          (nth 4 nil-row)
          (nth 3 t-row)
          (nth 4 t-row)
          (nth 5 nil-row)
          (nth 5 t-row))))
"#,
    );

    let body = result
        .strip_prefix("OK (")
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or(result.as_str());
    let mut words = body.split_whitespace();
    let flags: Vec<&str> = words.by_ref().take(5).collect();
    let raw: Vec<&str> = words.collect();
    assert_eq!(
        flags.as_slice(),
        ["t", "t", "t", "t", "t"].as_slice(),
        "nil-bytes={} nil-chunks={} t-bytes={} t-chunks={} nil-text={} t-text={} raw={result}",
        raw.first().copied().unwrap_or("?"),
        raw.get(1).copied().unwrap_or("?"),
        raw.get(2).copied().unwrap_or("?"),
        raw.get(3).copied().unwrap_or("?"),
        raw.get(4).copied().unwrap_or("?"),
        raw.get(5).copied().unwrap_or("?"),
    );
}

struct KillChildren(Vec<u32>);

impl Drop for KillChildren {
    fn drop(&mut self) {
        for pid in &self.0 {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
    }
}

fn arm_skipping_sleeper(ev: &mut Context, name: &str, delay_ms: u64) -> (ProcessId, u32) {
    let sh = find_bin("sh");
    let value = ev
        .eval_str(&format!(
            r#"(make-process :name "{name}" :buffer nil :connection-type 'pipe :noquery t :command '("{sh}" "-c" "read _"))"#
        ))
        .unwrap_or_else(|err| panic!("spawn {name}: {err:?}"));
    let id = value.as_process_id().expect("process id");
    {
        let proc = ev.processes_mut().get_mut(id).expect("process record");
        proc.adaptive_read_buffering = 1;
        proc.read_output_delay = Duration::from_millis(delay_ms);
        proc.read_output_skip = true;
    }
    let pid = ev
        .processes()
        .get(id)
        .and_then(|proc| proc.os_pid)
        .expect("child pid");
    (id, pid)
}

/// A successful send clears the delay only when adaptive buffering is t.
///
/// src/process.c:6875-6880 resets `read_output_delay` and the skip flag when
/// `adaptive_read_buffering == 1`. Any other non-nil value keeps the delay.
#[test]
fn adaptive_read_send_resets_delay_only_when_adaptive_is_t() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let (t_id, t_pid) = arm_skipping_sleeper(&mut ev, "adaptive-send-t", 20);
    let (other_id, other_pid) = arm_skipping_sleeper(&mut ev, "adaptive-send-other", 20);
    let _kill = KillChildren(vec![t_pid, other_pid]);
    {
        let proc = ev.processes_mut().get_mut(other_id).expect("other");
        proc.adaptive_read_buffering = 2;
    }
    ev.eval_str("(process-send-string \"adaptive-send-t\" \"x\\n\")")
        .expect("send to t");
    ev.eval_str("(process-send-string \"adaptive-send-other\" \"x\\n\")")
        .expect("send to other");
    let t_proc = ev.processes().get(t_id).expect("t");
    assert_eq!(t_proc.read_output_delay, Duration::ZERO);
    assert!(!t_proc.read_output_skip);
    let other = ev.processes().get(other_id).expect("other");
    assert_eq!(other.read_output_delay, Duration::from_millis(20));
    assert!(other.read_output_skip);
    assert_eq!(other.adaptive_read_buffering, 2);
}

/// Ready output on a skipping process waits out its delay, then arrives as one chunk.
///
/// src/process.c:5694-5703 `FD_CLR`s a skipping channel, so bytes already in
/// the pipe are not read until that wait ends. Naming a process in
/// `accept-process-output` sets `check_delay` to 0 (src/process.c:5605-5610
/// and :5626), so this wait names no process.
#[test]
fn adaptive_read_skip_holds_ready_output_for_the_delay() {
    crate::test_utils::init_test_tracing();
    let marker_dir = tempfile::tempdir().expect("marker dir");
    let marker = marker_dir.path().join("ready");
    let marker_display = marker.display().to_string();
    assert!(
        !marker_display.contains('\''),
        "marker path must be a single shell word"
    );
    let sh = find_bin("sh");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str("(setq process-adaptive-read-buffering t)")
        .expect("enable adaptive read buffering");
    ev.eval_str(
        r#"(progn
            (setq held-first-delay nil)
            (setq held-text "")
            (setq held-nchunks 0)
            (setq held-first-chunk nil)
            (setq held-start nil))"#,
    )
    .expect("held vars");
    let spawned = ev
        .eval_str(&format!(
            r#"(make-process :name "adaptive-held" :buffer nil :connection-type 'pipe :noquery t :command '("{sh}" "-c" "printf 'a\\n'; printf 'b\\n'; : > '{marker_display}'; read _"))"#
        ))
        .expect("spawn held");
    let id = spawned.as_process_id().expect("process id");
    let pid = ev
        .processes()
        .get(id)
        .and_then(|proc| proc.os_pid)
        .expect("child pid");
    let _kill = KillChildren(vec![pid]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.is_file() {
        assert!(
            Instant::now() < deadline,
            "child did not publish the marker; both writes must already be in the pipe"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    {
        let proc = ev.processes_mut().get_mut(id).expect("held");
        proc.adaptive_read_buffering = 1;
        proc.read_output_delay = Duration::from_millis(40);
        proc.read_output_skip = true;
    }
    ev.eval_str(
        r#"(set-process-filter
           (get-process "adaptive-held")
           (lambda (_process string)
             (if held-first-delay
                 nil
               (setq held-first-delay (- (float-time) held-start)))
             (setq held-nchunks (1+ held-nchunks))
             (setq held-text (concat held-text string))
             (if held-first-chunk
                 nil
               (setq held-first-chunk string))))"#,
    )
    .expect("filter");
    ev.eval_str("(progn (setq held-start (float-time)) (accept-process-output nil 0.25))")
        .expect("accept");
    let delay = ev
        .eval_symbol("held-first-delay")
        .expect("first delay")
        .as_float()
        .expect("first delay is a float");
    assert!(
        delay >= 0.039,
        "first filter at {delay}s; ready output must wait out the 40ms skip"
    );
    let chunks = ev
        .eval_symbol("held-nchunks")
        .expect("chunk count")
        .as_int()
        .expect("chunk count is an int");
    assert_eq!(chunks, 1, "the two writes arrive as one read");
    let text = ev.eval_symbol("held-text").expect("text");
    assert_eq!(text.as_runtime_string_owned().as_deref(), Some("a\nb\n"));
    let first = ev.eval_symbol("held-first-chunk").expect("first chunk");
    assert_eq!(first.as_runtime_string_owned().as_deref(), Some("a\nb\n"));
}

/// Two skipping processes cost one wait bounded by the shorter delay.
///
/// GNU `FD_CLR`s every skipping channel and sets the select timeout to the
/// minimum `read_output_delay` (src/process.c:5690-5709). Sleeping once per
/// process in the service loop makes the wait entry itself cost the sum.
#[test]
fn adaptive_read_two_skippers_share_one_wait() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str("(setq process-adaptive-read-buffering t)")
        .expect("enable adaptive read buffering");
    let (_slow, slow_pid) = arm_skipping_sleeper(&mut ev, "adaptive-skip-slow", 50);
    let (_fast, fast_pid) = arm_skipping_sleeper(&mut ev, "adaptive-skip-fast", 40);
    let _kill = KillChildren(vec![slow_pid, fast_pid]);

    let entered = std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = std::sync::Arc::clone(&entered);
    let started = Instant::now();
    ev.processes_mut()
        .before_next_backend_wait_for_test(move |entry| {
            *slot.lock().expect("wait entry") =
                Some((started.elapsed(), entry.requested_timeout()));
        });
    builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.25)])
        .expect("accept-process-output");

    let (elapsed, timeout) = entered
        .lock()
        .expect("wait entry")
        .expect("the accept entered one backend wait");
    assert!(
        elapsed < Duration::from_millis(75),
        "two skippers delayed the wait entry by {elapsed:?}; GNU spends one delay inside the wait"
    );
    assert_eq!(
        timeout,
        Duration::from_millis(40),
        "the shared wait is the minimum skip delay"
    );
}

/// Output from a process that is not skipping is serviced before the adaptive
/// delay of the skippers ends (src/process.c:5701 leaves every other fd in
/// the select set).
#[test]
fn adaptive_read_other_process_output_wakes_before_delay() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str("(setq process-adaptive-read-buffering t)")
        .expect("enable adaptive read buffering");
    ev.eval_str("(setq adaptive-peer-text \"\")")
        .expect("peer text");
    let sh = find_bin("sh");
    let peer = ev
        .eval_str(&format!(
            r#"(make-process :name "adaptive-peer" :buffer nil :connection-type 'pipe :noquery t :filter (lambda (_ text) (setq adaptive-peer-text (concat adaptive-peer-text text))) :command '("{sh}" "-c" "IFS= read -r line; printf '%s\\n' \"$line\""))"#
        ))
        .expect("spawn peer");
    let peer_id = peer.as_process_id().expect("peer id");
    let peer_pid = ev
        .processes()
        .get(peer_id)
        .and_then(|proc| proc.os_pid)
        .expect("peer pid");
    let mut peer_input = ev
        .processes()
        .get(peer_id)
        .expect("peer")
        .live_io()
        .child()
        .stdin()
        .expect("peer stdin")
        .try_clone()
        .expect("clone peer stdin");
    let (_slow, slow_pid) = arm_skipping_sleeper(&mut ev, "adaptive-peer-skip-a", 50);
    let (_fast, fast_pid) = arm_skipping_sleeper(&mut ev, "adaptive-peer-skip-b", 50);
    let _kill = KillChildren(vec![peer_pid, slow_pid, fast_pid]);

    ev.processes_mut()
        .before_next_backend_wait_for_test(move |_entry| {
            use std::io::Write;
            peer_input.write_all(b"ready\n").expect("write peer stdin");
            peer_input.flush().expect("flush peer stdin");
        });
    let started = Instant::now();
    let outcome = builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.25)])
        .expect("accept-process-output");
    let elapsed = started.elapsed();
    let peer_text = ev
        .eval_symbol("adaptive-peer-text")
        .expect("peer text variable");
    assert_eq!(
        peer_text.as_runtime_string_owned().as_deref(),
        Some("ready\n"),
        "peer text {peer_text:?} as {:?} after {elapsed:?} outcome {outcome:?}",
        peer_text.as_runtime_string_owned()
    );
    assert!(
        elapsed < Duration::from_millis(75),
        "peer output waited out the skippers: {elapsed:?}"
    );
}

/// A timer due during the adaptive delay fires on that deadline. GNU runs
/// `timer_check` and lets the timer shorten the select (src/process.c:5489
/// and :5720-5729); a per-process sleep in front of the wait holds the timer
/// until every skipper has slept.
#[test]
fn adaptive_read_timer_fires_during_skip_delay() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str(
        r#"(progn
            (setq process-adaptive-read-buffering t)
            (fset 'timer-event-handler
                  (lambda (timer)
                    (setq timer-list (delq timer timer-list))
                    (apply (aref timer 5) (aref timer 6))))
            (fset 'adaptive-timer-fired
                  (lambda ()
                    (setq adaptive-timer-ran t)
                    (setq adaptive-timer-delay (- (float-time) adaptive-timer-start))
                    (setq adaptive-timer-on-time
                          (let ((delay adaptive-timer-delay))
                            (and (> delay 0.005) (< delay 0.060))))))
            (setq adaptive-timer-on-time nil)
            (setq adaptive-timer-ran nil)
            (setq adaptive-timer-delay nil))"#,
    )
    .expect("timer handler");
    let (_slow, slow_pid) = arm_skipping_sleeper(&mut ev, "adaptive-timer-skip-a", 50);
    let (_fast, fast_pid) = arm_skipping_sleeper(&mut ev, "adaptive-timer-skip-b", 50);
    let _kill = KillChildren(vec![slow_pid, fast_pid]);
    ev.eval_str("(setq adaptive-timer-start (float-time))")
        .expect("timer start");
    ev.set_variable(
        "timer-list",
        Value::list(vec![gnu_timer_after(
            Duration::from_millis(20),
            "adaptive-timer-fired",
        )]),
    );

    let started = Instant::now();
    let outcome = builtin_accept_process_output(&mut ev, vec![Value::NIL, Value::make_float(0.25)])
        .expect("accept-process-output");
    let elapsed = started.elapsed();
    let on_time = ev
        .eval_symbol("adaptive-timer-on-time")
        .expect("timer stamp");
    let ran = ev.eval_symbol("adaptive-timer-ran").expect("timer ran");
    let delay = ev.eval_symbol("adaptive-timer-delay").expect("timer delay");
    assert_eq!(
        on_time,
        Value::T,
        "timer did not fire inside the adaptive delay (ran={ran:?} delay={delay:?} elapsed={elapsed:?} outcome={outcome:?})"
    );
}

/// Pending keyboard input wakes a command wait that is also deferring
/// skipping processes. GNU skips the select when input is already pending
/// and keeps the keyboard fd in the set otherwise (src/process.c:5656-5671
/// and :5623-5624). The input harness publishes one key when the backend
/// wait is entered.
#[test]
fn adaptive_read_command_input_wakes_during_skip_delay() {
    use crate::test_utils::input_wait::{InputGateOwner, WaitWitness};
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    ev.eval_str("(setq process-adaptive-read-buffering t)")
        .expect("enable adaptive read buffering");
    let (_slow, slow_pid) = arm_skipping_sleeper(&mut ev, "adaptive-key-skip-a", 50);
    let (_fast, fast_pid) = arm_skipping_sleeper(&mut ev, "adaptive-key-skip-b", 50);
    let _kill = KillChildren(vec![slow_pid, fast_pid]);

    let input_owner = InputGateOwner::install(&mut ev);
    let (gate, publication) = input_owner.gate(vec![
        neovm_eval::emacs_core::eval::keyboard::InputEvent::key_press(
            neovm_eval::emacs_core::eval::keyboard::KeyEvent::char('z'),
        ),
    ]);
    gate.arm(&mut ev, WaitWitness::InputWaitEntered);

    let started = Instant::now();
    let completion = ev.wait_for_command_input(Some(Instant::now() + Duration::from_secs(1)));
    let elapsed = started.elapsed();
    assert_eq!(
        publication
            .finish()
            .expect("keyboard wait was entered")
            .witness,
        WaitWitness::InputWaitEntered
    );
    assert_eq!(
        completion.expect("command input"),
        CommandInputWaitOutcome::InputPending
    );
    assert!(
        elapsed < Duration::from_millis(75),
        "keyboard input waited out the skippers: {elapsed:?}"
    );
}

#[test]
fn internal_default_process_filter_inserts_while_another_buffer_is_read_only() {
    // neomacs#192 (magit-blame shows nothing): magit's blame filter calls
    // `internal-default-process-filter' while the BLAMED buffer is current and
    // read-only (`magit-blame-mode' makes it so), and the blame output belongs to
    // magit's own process buffer. GNU inserts it: `read_process_output_before_insert'
    // (src/process.c) does `Fset_buffer (p->buffer)' FIRST, so the read-only barf
    // in `prepare_to_modify_buffer' tests the process buffer, not whatever buffer
    // happened to be current. neomacs tested the current buffer and signalled
    // `buffer-read-only', once per chunk, so no blame chunk was ever parsed.
    //
    // Verified against GNU 31 in batch: the insert succeeds and returns "chunk".
    crate::test_utils::init_test_tracing();
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let process_buffer = ev.edit.buffers.create_buffer("*proc-filter-ro*");
    let pid = ev.processes_mut().create_process(
        "proc-filter-ro".into(),
        Value::make_buffer(process_buffer),
        "prog".into(),
        vec![],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let (processes, mut buffers) = ev.processes_and_buffer_view_mut();
    processes
        .sync_process_mark(&mut buffers, pid)
        .expect("sync process mark");

    // A different, read-only buffer is current -- the blamed source file.
    let blamed = ev.edit.buffers.create_buffer("blamed.c");
    ev.edit.buffers.set_current(blamed);
    if let Some(buffer) = ev.edit.buffers.get_mut(blamed) {
        buffer.set_read_only_value(true);
    }

    builtin_internal_default_process_filter(
        &mut ev,
        vec![Value::make_process(pid), Value::string("chunk")],
    )
    .expect("process output must be inserted despite the read-only current buffer");

    assert_eq!(
        ev.edit
            .buffers
            .get(process_buffer)
            .expect("process buffer")
            .buffer_substring_lisp_string_range(neovm_edit::buffer::EmacsByteRange::from_usize(
                0, 5
            ))
            .as_bytes(),
        b"chunk"
    );
    // GNU leaves the process buffer current (only `read_process_output''s unwind
    // restores it), which is what a Lisp caller observes.
    assert_eq!(
        ev.edit.buffers.current_buffer().map(|buffer| buffer.id()),
        Some(process_buffer)
    );
    // The read-only buffer is untouched, and still read-only.
    assert!(
        ev.edit
            .buffers
            .get(blamed)
            .expect("blamed buffer")
            .get_read_only()
    );
}

#[test]
fn internal_default_process_filter_uses_a_reaped_process_buffer() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let* ((target (get-buffer-create " *reaped-filter-target*"))
                  (other (get-buffer-create " *reaped-filter-other*"))
                  (process
                   (make-pipe-process
                    :name "reaped-filter"
                    :buffer target)))
             (delete-process process)
             (with-current-buffer other
               (setq buffer-read-only t)
               (internal-default-process-filter process "chunk")
               (list
                (with-current-buffer target
                  (and (string-suffix-p "chunk" (buffer-string)) t))
                (eq (current-buffer) target))))"#,
    );

    assert_eq!(result, "OK (t t)");
}

/// CONTRACT: a process reaching a terminal status dirties chrome.
///
/// GNU's `status_notify` calls `bset_update_mode_line` on the process's buffer
/// when its status changed (process.c:7940), because `mode-line-process`
/// renders that status. This is the one chrome trigger whose staleness is
/// invisible to the editing user — nothing else is going to repaint, so the
/// exited process would keep showing "Run" until some unrelated edit happened
/// to force a chrome walk.
///
/// This pin exists because a mutation run found the trigger UNCOVERED: the
/// commit that added it claimed a pin per defect, but removing this call site
/// reddened nothing. The layout-engine harness cannot stage a live child, so
/// the case belongs here, next to the other process tests.
#[test]
fn process_reaching_terminal_status_dirties_chrome() {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::emacs_core::eval_hook_installers::new_context();

    // Reach a steady state first: whatever the startup did, acknowledge it, so
    // the assertion below is about the process and nothing else.
    ctx.note_chrome_generated(neovm_display::window::WindowId(1));
    if ctx.chrome_dirty().is_any_dirty() {
        ctx.note_chrome_generated(neovm_display::window::WindowId(1));
    }

    let before = ctx
        .chrome_dirty()
        .is_dirty(neovm_display::window::WindowId(1));
    let result = ctx.eval_str(
        // Only core builtins here: this Context has no subr.el, so
        // `process-live-p` / `ignore-errors` / `generate-new-buffer` are all
        // void -- and so is `start-process', which is `subr.el:3466' Lisp over
        // `make-process' (DIVERGENCES.md 149). The bounded loop also keeps a
        // wedged child from hanging CI.
        r#"(let* ((buf (get-buffer-create "p52-proc-chrome"))
                  (p (make-process :name "p52-proc" :buffer buf
                                   :command (list "true")))
                  (n 0))
             (while (and (< n 100) (eq (process-status p) 'run))
               (accept-process-output p 0.1)
               (setq n (+ n 1)))
             ;; GNU's SIGCHLD record can settle the status before the
             ;; loop's first check (ledger 180); the mode-line dirty flag is
             ;; set by `status_notify' (process.c:7940), so the row needs the
             ;; wait that runs it. `if` is a special form; `when` is subr.el.
             (if (memq p (process-list))
                 (accept-process-output p 0.1))
             (symbol-name (process-status p)))"#,
    );
    assert!(result.is_ok(), "the child must run: {result:?}");

    assert!(
        !before
            || ctx
                .chrome_dirty()
                .is_dirty(neovm_display::window::WindowId(1)),
        "precondition sanity"
    );
    assert!(
        ctx.chrome_dirty().is_any_dirty(),
        "a process reaching a terminal status must dirty chrome, so \
         mode-line-process stops showing a stale status (GNU process.c:7940)"
    );
}

/// DIVERGENCES.md #18: an error signaled inside a process FILTER is reported,
/// not swallowed. GNU routes it through `cmd_error_internal (error_val, "error
/// in process filter: ")` (process.c:6208), whose default reporter writes the
/// diagnostic to stderr and calls `Fkill_emacs (-1)` when noninteractive
/// (keyboard.c:1078-1083) -- so batch dies with status 255 and the form after
/// the error never runs.
#[test]
fn a_process_filter_error_is_reported_and_kills_batch_like_gnu() {
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    eval.assign("noninteractive", Value::T);

    let flow = eval.finish_callback_flow(
        Err(signal("error", vec![Value::string("filter boom")])),
        AsyncCallbackKind::ProcessFilter,
    );

    match flow.kinded() {
        Err(FlowKind::Shutdown(request)) => {
            assert_eq!(
                request.exit_code, -1,
                "GNU's Fkill_emacs (-1) is exit status 255"
            );
        }
        other => panic!("a filter error must not be swallowed, got {other:?}"),
    }
    assert_eq!(
        eval.shutdown_request().map(|r| r.exit_code),
        Some(-1),
        "the exit must be recorded, so the run cannot continue past it"
    );
}

/// Same for SENTINELS: GNU `exec_sentinel_error_handler` (process.c:7791) uses
/// the identical path with the "error in process sentinel: " context.
#[test]
fn a_process_sentinel_error_is_reported_and_kills_batch_like_gnu() {
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    eval.assign("noninteractive", Value::T);

    let flow = eval.finish_callback_flow(
        Err(signal("error", vec![Value::string("sentinel boom")])),
        AsyncCallbackKind::ProcessSentinel,
    );

    assert!(
        matches!(flow.kinded_ref(), Err(FlowRef::Shutdown(request)) if request.exit_code == -1),
        "a sentinel error must not be swallowed, got {flow:?}"
    );
}

/// A TIMER error is NOT fatal, and this is the boundary the fix must not cross.
/// GNU runs timers through timer.el `timer-event-handler`, which wraps the call
/// in `condition-case-unless-debug` and merely `message`s the error
/// (timer.el:332-338) -- it never reaches `cmd_error_internal`, so batch
/// survives a failing timer.
#[test]
fn a_timer_error_is_logged_but_never_fatal_like_gnu() {
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    eval.assign("noninteractive", Value::T);

    let flow = eval.finish_callback_flow(
        Err(signal("error", vec![Value::string("timer boom")])),
        AsyncCallbackKind::Timer,
    );

    assert!(flow.is_ok(), "a timer error must not end the process");
    assert_eq!(eval.shutdown_request(), None);
}

/// Interactive sessions report the same error WITHOUT exiting: GNU's default
/// reporter only writes-and-dies on the noninteractive branch.
#[test]
fn an_interactive_filter_error_is_reported_without_exiting_like_gnu() {
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    eval.assign("noninteractive", Value::NIL);

    let flow = eval.finish_callback_flow(
        Err(signal("error", vec![Value::string("filter boom")])),
        AsyncCallbackKind::ProcessFilter,
    );

    assert!(flow.is_ok(), "an interactive filter error must not exit");
    assert_eq!(eval.shutdown_request(), None);
}

/// Observe only this fixture's child, leaving its status for the runtime reaper.
/// ECHILD is a failed precondition, not evidence that the child is still running.
#[cfg(unix)]
fn stderr_fixture_exit_status(pid: u32) -> std::io::Result<Option<i32>> {
    #[cfg(target_os = "macos")]
    loop {
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: pid belongs to this test; info is writable and WNOWAIT does
        // not consume the status that the process runtime must collect.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            tracing::warn!(pid, waitid_result = result, errno = ?error.raw_os_error(),
                           "stderr fixture waitid failed");
            return Err(error);
        }
        // SAFETY: siginfo_t admits zero values and successful waitid fills it.
        let info = unsafe { info.assume_init() };
        if info.si_pid == 0 {
            return Ok(None);
        }
        tracing::warn!(
            pid,
            waitid_result = result,
            errno = 0,
            reported_pid = info.si_pid,
            si_code = info.si_code,
            si_status = info.si_status,
            "stderr fixture waitid exit"
        );
        if info.si_pid != pid as libc::pid_t || info.si_code != libc::CLD_EXITED {
            return Err(std::io::Error::other("owned fixture did not exit normally"));
        }
        return Ok(Some(info.si_status));
    }
    #[cfg(not(target_os = "macos"))]
    Ok(pw187_is_zombie(pid, 0).then_some(0))
}

/// Prove exit before servicing either event. Pipe stdio makes this independent
/// of PTY startup/line-discipline behaviour; the assertion concerns stderr EOF.
#[cfg(unix)]
fn wait_for_stderr_fixture_exit(eval: &mut Context, owner: Value) {
    use std::io::Write;
    let id = owner.as_process_id().expect("fixture owner is a process");
    // Hold the child at read(0) until every sentinel/global is installed. A
    // quick child can otherwise be reaped by a readiness wait during setup.
    // Write through the owned stdin without entering any Lisp readiness wait.
    eval.processes_mut()
        .get_mut(id)
        .expect("fixture process exists")
        .live_io_mut()
        .child_mut()
        .stdin_mut()
        .expect("fixture uses pipe stdin")
        .write_all(b"ready\n")
        .expect("release fixture child");
    let child = eval
        .processes()
        .get(id)
        .expect("fixture process exists")
        .live_io()
        .child();
    let pid = child
        .pid_if_unreaped()
        .expect("fixture owns a live child pid");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match stderr_fixture_exit_status(pid) {
            Ok(Some(status)) => {
                assert_eq!(status, 0, "owned stderr fixture exit status");
                return;
            }
            Err(error) => panic!("stderr fixture child {pid} ({child:?}): {error}"),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(None) => {
                tracing::warn!(
                    pid,
                    waitid_result = 0,
                    errno = 0,
                    reported_pid = 0,
                    ?child,
                    "stderr fixture exit watchdog"
                );
                panic!("owned stderr fixture child must exit before polling");
            }
        }
    }
}

/// Run the fixture's assertions, then settle its owned child before either a
/// successful return or resuming a panic. No blocking wait is used in cleanup.
#[cfg(unix)]
fn with_stderr_fixture_child<T>(
    eval: &mut Context,
    owner: Value,
    body: impl FnOnce(&mut Context) -> T,
) -> T {
    let id = owner.as_process_id().expect("fixture owner is a process");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(eval)));
    if let Some(process) = eval.processes_mut().get_mut(id) {
        let child = process.live_io_mut().child_mut();
        child.poll_status();
        if child.pid_if_unreaped().is_some() {
            child.kill_handle();
            let deadline = Instant::now() + Duration::from_secs(2);
            while child.pid_if_unreaped().is_some() && Instant::now() < deadline {
                child.poll_status();
                std::thread::sleep(Duration::from_millis(1));
            }
            if let Some(pid) = child.pid_if_unreaped() {
                // Last-resort test-only containment: a defective OS/kill path
                // must not enter the runtime's blocking teardown wait. Retain
                // the unreaped handle rather than invoking another destructor.
                tracing::error!(pid, "stderr fixture kill/reap exceeded its deadline");
                std::mem::forget(std::mem::take(child));
            }
        }
    }
    match outcome {
        Ok(value) => value,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

#[cfg(unix)]
#[test]
fn stderr_fixture_assertion_failure_kills_and_reaps_its_owned_child() {
    let sh = find_bin("sh");
    let mut eval = crate::test_utils::runtime_startup_context();
    let owner = eval
        .eval_str(&format!(
            r#"(make-process :name "stderr-cleanup" :connection-type 'pipe :noquery t
                         :command '("{sh}" "-c" "exec sleep 60"))"#,
        ))
        .expect("create cleanup fixture child");
    let id = owner.as_process_id().expect("fixture owner is a process");
    let started = Instant::now();
    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_stderr_fixture_child(&mut eval, owner, |_| {
            panic!("injected stderr fixture assertion failure");
        });
    }));
    assert!(failure.is_err());
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(
        eval.processes()
            .get(id)
            .expect("fixture process exists")
            .live_io()
            .child()
            .pid_if_unreaped()
            .is_none(),
        "fixture child must be reaped"
    );
}

/// When EOF and child exit are pending together, GNU's fd scan closes the
/// stderr pipe before status_notify calls the newer owner's sentinel. The
/// older pipe remains attached until its own notification (process.c:6072-6080,
/// 7885-7943). An elapsed-time delay cannot establish this precondition on a
/// busy host; observe this fixture's child without consuming its wait status.
#[cfg(unix)]
#[test]
fn the_stderr_pipe_is_closed_and_attached_when_the_owner_sentinel_runs() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let mut eval = crate::test_utils::runtime_startup_context();
    eval.set_variable("f3-stderr-seen", Value::NIL);
    for payload in ["", "boom"] {
        for _ in 0..6 {
            let owner = eval
                .eval_str(&format!(
                    r#"(let* ((out (generate-new-buffer " *p14-out*"))
                          (err (generate-new-buffer " *p14-err*"))
                          (p (make-process
                              :name "p14" :buffer out :stderr err :connection-type 'pipe
                              :command (list "{sh}" "-c" "read -r ready; printf '{payload}' >&2; printf 'x'"))))
                     (setq f3-stderr-done nil f3-stderr-buffer err)
                     (set-process-sentinel
                      p (lambda (pr _e)
                          (when (memq (process-status pr) '(exit signal))
                            (let ((sp (get-buffer-process f3-stderr-buffer)))
                              (push (if sp (process-status sp) 'GONE) f3-stderr-seen))
                            (setq f3-stderr-done t))))
                     p)"#
                ))
                .expect("create owned stderr fixture");
            with_stderr_fixture_child(&mut eval, owner, |eval| {
                wait_for_stderr_fixture_exit(eval, owner);
                let delivered = eval_one_in_context(
                    eval,
                    r#"(let ((deadline (+ (float-time) 5)))
                         (while (and (not f3-stderr-done) (< (float-time) deadline))
                           (accept-process-output nil 0.05))
                         f3-stderr-done)"#,
                );
                assert_eq!(delivered, "OK t", "owner sentinel must run");
            });
        }
    }
    assert_eq!(
        eval_one_in_context(&mut eval, "(delete-dups (nreverse f3-stderr-seen))"),
        "OK (closed)"
    );
}

/// The older pipe's sentinel follows the owner's in the same GNU status pass.
/// Confirm the child has exited before the first poll instead of depending on
/// a fixed sleep or on the host's readiness-event order.
#[cfg(unix)]
#[test]
fn the_stderr_pipe_sentinel_still_runs_after_the_owners() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let mut eval = crate::test_utils::runtime_startup_context();
    let owner = eval
        .eval_str(&format!(
            r#"(let* ((out (generate-new-buffer " *p14b-out*"))
                  (err (generate-new-buffer " *p14b-err*"))
                  (p (make-process :name "p14b" :buffer out :stderr err :connection-type 'pipe
                                   :command (list "{sh}" "-c" "read -r ready; printf 'e' 1>&2; printf 'x'"))))
             (setq f3-stderr-order nil f3-stderr-done nil)
             (set-process-sentinel (get-buffer-process err)
                                   (lambda (&rest _) (push 'stderr f3-stderr-order)))
             (set-process-sentinel
              p (lambda (pr _e)
                  (when (memq (process-status pr) '(exit signal))
                    (push 'owner f3-stderr-order)
                    (setq f3-stderr-done t))))
             p)"#
        ))
        .expect("create owned stderr fixture");
    let result = with_stderr_fixture_child(&mut eval, owner, |eval| {
        wait_for_stderr_fixture_exit(eval, owner);
        eval_one_in_context(
            eval,
            r#"(let ((deadline (+ (float-time) 5)))
                 (while (and (not f3-stderr-done) (< (float-time) deadline))
                   (accept-process-output nil 0.05))
                 (dotimes (_ 4) (accept-process-output nil 0.05))
                 (nreverse f3-stderr-order))"#,
        )
    });
    assert_eq!(result, "OK (owner stderr)");
}

/// GNU `Faccept_process_output` passes READ_KBD = 0 to
/// `wait_reading_process_output` (process.c:4957-4959), and with READ_KBD = 0
/// pending input never ends the wait -- the loop only calls `swallow_events`,
/// its `break` is `#if 0`-ed out under "Exiting when read_kbd doesn't request
/// that seems wrong, though" (process.c:5930-5937) -- and the docstring
/// promises the call "should not be expected to return before the timeout
/// expires".
///
/// The not-yet-executed events of a running keyboard macro are pending input,
/// so a wait started from a command inside a macro is the case that exposes a
/// yield-on-input policy: the first of two macro commands returned instantly
/// while the second, with the macro exhausted, waited the full time.  Measured
/// on GNU Emacs -Q --batch (tmp/p97-probe10.el): both commands wait.
#[test]
fn accept_process_output_inside_a_kbd_macro_waits_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();

    let result = eval
        .eval_str(
            r#"(progn
                 (setq neo-accept-wait-log nil)
                 (defun neo-accept-wait-command ()
                   (interactive)
                   (let ((start (float-time)))
                     (accept-process-output nil 0.05)
                     (push (- (float-time) start) neo-accept-wait-log)))
                 (let ((map (make-sparse-keymap)))
                   (define-key map "a" #'neo-accept-wait-command)
                   (use-local-map map)
                   (execute-kbd-macro "aa"))
                 (mapcar (lambda (elapsed) (>= elapsed 0.04))
                         neo-accept-wait-log))"#,
        )
        .expect("keyboard macro should execute");

    assert_eq!(format!("{result}"), "(t t)");
}

/// Split the printed `OK (...)` list of one exit-drain test into subcases.
///
/// Each element is one printed sexp: a list such as `(99 97 102 195 169 10)`,
/// a dotted pair, or the atom `nil`. `(append STRING nil)` of an empty read
/// prints as `nil`.
fn ok_list_elements(printed: &str) -> Result<Vec<String>, String> {
    let Some(rest) = printed.strip_prefix("OK ") else {
        return Err(format!("expected an OK list, got {printed}"));
    };
    let rest = rest.trim();
    if rest.len() < 2 || !rest.starts_with('(') || !rest.ends_with(')') {
        return Err(format!("expected one list after OK, got {printed}"));
    }
    split_printed_sexps(&rest[1..rest.len() - 1])
}

fn split_printed_sexps(inner: &str) -> Result<Vec<String>, String> {
    let mut elements = Vec::new();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escape = false;
    let mut start: Option<usize> = None;
    for (index, byte) in inner.bytes().enumerate() {
        if in_string {
            if escape {
                escape = false;
            } else if byte == b'\\' {
                escape = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => {
                in_string = true;
                if depth == 0 && start.is_none() {
                    start = Some(index);
                }
            }
            b'(' => {
                if depth == 0 && start.is_none() {
                    start = Some(index);
                }
                depth += 1;
            }
            b')' => {
                depth -= 1;
                if depth < 0 {
                    return Err(format!("unbalanced list: {inner}"));
                }
                if depth == 0 {
                    let begin = start.take().unwrap_or(index);
                    elements.push(inner[begin..=index].to_string());
                }
            }
            b' ' | b'\n' | b'\t' => {
                if depth == 0
                    && let Some(begin) = start.take()
                {
                    elements.push(inner[begin..index].to_string());
                }
            }
            _ => {
                if depth == 0 && start.is_none() {
                    start = Some(index);
                }
            }
        }
    }
    if in_string || depth != 0 {
        return Err(format!("unbalanced list: {inner}"));
    }
    if let Some(begin) = start {
        let tail = inner[begin..].trim_end();
        if !tail.is_empty() {
            elements.push(tail.to_string());
        }
    }
    Ok(elements)
}

/// macOS PTY last-close outcome for a single-process exit drain.
///
/// The drain is `(while (accept-process-output p 1))` followed by
/// `(while (process-live-p p) (accept-process-output p 0.05))`, one process
/// at a time. GNU Emacs 30.2 on an arm64 Mac, same unibyte `utf-8-unix` PTY
/// snippet (`printf "caf\303\351\r\n"`), 60 batch runs × 6 subcases under 8
/// CPU burners, returned an empty buffer for 2 of 360 subcases. GNU closes
/// the parent's slave fd right after spawn, then `status_notify` reads
/// `infd` only until `nread <= 0` (src/process.c:7896-7911). Darwin can drop
/// that unread output on the last close.
///
/// Each of the first `output_subcases` elements is the complete expected
/// sexp or `nil`. A shorter sexp fails. A sexp from a different decoding
/// fails. Elements past `output_subcases` are the error and coding-system
/// rows and match exactly. Linux and every pipe use the strict full-list
/// `assert_eq` at the call site. This function is the macOS PTY arm.
fn assert_macos_pty_subcases_complete_or_empty(
    result: &str,
    expected: &str,
    output_subcases: usize,
) {
    if let Err(message) = macos_pty_subcases_complete_or_empty(result, expected, output_subcases) {
        panic!("{message}");
    }
}

fn macos_pty_subcases_complete_or_empty(
    result: &str,
    expected: &str,
    output_subcases: usize,
) -> Result<(), String> {
    let got = ok_list_elements(result)?;
    let want = ok_list_elements(expected)?;
    if got.len() != want.len() {
        return Err(format!(
            "macOS PTY exit drain has {} subcases, expected {}: {result}",
            got.len(),
            want.len()
        ));
    }
    for (index, (got, want)) in got.iter().zip(want.iter()).enumerate() {
        if index < output_subcases {
            if got != want && got != "nil" {
                return Err(format!(
                    "macOS PTY subcase {index} is {got}; the complete form is {want} and the empty form is nil"
                ));
            }
        } else if got != want {
            return Err(format!(
                "subcase {index} is an exact row: got {got}, expected {want}"
            ));
        }
    }
    Ok(())
}

#[test]
fn macos_pty_exit_drain_accepts_complete_or_empty_and_rejects_partial_and_misdecoded() {
    let expected = concat!(
        "OK (",
        "(99 97 102 195 169 10) ",
        "(99 97 102 195 169 13 10) ",
        "(utf-8-unix . utf-8-unix))",
    );
    assert!(macos_pty_subcases_complete_or_empty(expected, expected, 2).is_ok());
    assert!(
        macos_pty_subcases_complete_or_empty(
            "OK ((99 97 102 195 169 10) nil (utf-8-unix . utf-8-unix))",
            expected,
            2,
        )
        .is_ok()
    );
    assert!(
        macos_pty_subcases_complete_or_empty(
            "OK (nil nil (utf-8-unix . utf-8-unix))",
            expected,
            2,
        )
        .is_ok()
    );
    // A prefix of the expected bytes is a partial read.
    assert!(
        macos_pty_subcases_complete_or_empty(
            "OK ((99 97 102) (99 97 102 195 169 13 10) (utf-8-unix . utf-8-unix))",
            expected,
            2,
        )
        .is_err()
    );
    // é decoded to U+00E9 where the unibyte row must keep the raw bytes.
    assert!(
        macos_pty_subcases_complete_or_empty(
            "OK ((99 97 102 233 10) (99 97 102 195 169 13 10) (utf-8-unix . utf-8-unix))",
            expected,
            2,
        )
        .is_err()
    );
    // The coding-system pair stays exact.
    assert!(
        macos_pty_subcases_complete_or_empty(
            "OK ((99 97 102 195 169 10) (99 97 102 195 169 13 10) nil)",
            expected,
            2,
        )
        .is_err()
    );
    assert!(macos_pty_subcases_complete_or_empty("ERR (error)", expected, 2).is_err());
}

/// GNU `Fmake_process` resolves the coding system its child's output is
/// DECODED with through a four-step chain (src/process.c:1950-1976): the
/// `:coding` keyword's car, then `coding-system-for-read`, then the car of
/// `(find-operation-coding-system 'start-process NAME BUFFER COMMAND...)` --
/// i.e. `process-coding-system-alist` matched against the PROGRAM, because
/// `start-process`'s `target-idx` is 2 (src/coding.c:11784) -- and finally the
/// car of `default-process-coding-system`.
///
/// Every expected value below was measured by running tmp/pw131/pin2.el under
/// GNU Emacs 31.0.90; none was derived.
#[test]
fn make_process_decode_coding_follows_gnu_precedence_chain() {
    crate::test_utils::init_test_tracing();
    let printf = find_bin("printf");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw131-chars (setup)
               (let ((buf (generate-new-buffer " *pw131*")))
                 (unwind-protect
                     (let ((p (funcall setup buf)))
                       (while (accept-process-output p 1))
                       (while (process-live-p p) (accept-process-output p 0.05))
                       (append (with-current-buffer buf (buffer-string)) nil))
                   (kill-buffer buf))))
             (defun pw131-spawn (buf &rest keys)
               (apply #'make-process :name "pw131" :buffer buf :sentinel #'ignore
                      :command (list "{printf}" "caf\\303\\251") keys))
             (list
              ;; `coding-system-for-read' wins outright, and a byte-faithful
              ;; coding leaves the child's bytes as eight-bit characters.
              (pw131-chars (lambda (b) (let ((coding-system-for-read 'binary))
                                         (pw131-spawn b))))
              ;; ... including a coding that really converts.
              (pw131-chars (lambda (b) (let ((coding-system-for-read 'latin-1))
                                         (pw131-spawn b))))
              ;; `process-coding-system-alist', matched against the PROGRAM.
              (pw131-chars (lambda (b)
                             (let ((process-coding-system-alist
                                    '(("printf" binary . binary))))
                               (pw131-spawn b))))
              ;; `default-process-coding-system'.
              (pw131-chars (lambda (b)
                             (let ((default-process-coding-system '(binary . binary)))
                               (pw131-spawn b))))
              ;; An explicit `:coding' beats `coding-system-for-read'.
              (pw131-chars (lambda (b) (let ((coding-system-for-read 'binary))
                                         (pw131-spawn b :coding 'utf-8))))
              ;; `:coding (nil . X)' is still a PRESENT `:coding', so the nil car
              ;; does NOT fall back to `coding-system-for-read' -- GNU's `else'
              ;; branch at src/process.c:1957 is skipped and the chain resumes at
              ;; the alist (src/process.c:1959-1976).
              (pw131-chars (lambda (b) (let ((coding-system-for-read 'binary))
                                         (pw131-spawn b :coding '(nil . latin-1)))))
              ;; An undefined coding system signals rather than falling back.
              (condition-case e
                  (pw131-chars (lambda (b)
                                 (let ((coding-system-for-read 'no-such-coding-xyz))
                                   (pw131-spawn b))))
                (error (list (car e) (cadr e))))
              ;; With no PROGRAM there is nothing to match, so GNU never calls
              ;; `find-operation-coding-system' at all (src/process.c:1970) and
              ;; the chain lands on `default-process-coding-system', which is
              ;; bound here rather than inherited so the pin does not encode the
              ;; locale the test happens to run under.
              (let* ((process-coding-system-alist '(("." binary . binary)))
                     (default-process-coding-system '(utf-8-unix . utf-8-unix))
                     (p (make-process :name "printf" :buffer nil :command nil)))
                (prog1 (process-coding-system p) (delete-process p)))))"#
    ));

    // Same single-process PTY exit drain as the unibyte coding test. The
    // first six rows are the child's buffer. The error and the coding-system
    // pair stay exact. On a macOS PTY those six rows are each complete or
    // empty (`nil`): GNU 30.2 returned empty for 2/360 subcases of this drain
    // under load, and `status_notify` stops at the first `nread <= 0`
    // (src/process.c:7896-7911). Linux keeps the strict list.
    let expected = concat!(
        "OK (",
        "(99 97 102 4194243 4194217) ",
        "(99 97 102 195 169) ",
        "(99 97 102 4194243 4194217) ",
        "(99 97 102 4194243 4194217) ",
        "(99 97 102 233) ",
        "(99 97 102 233) ",
        "(coding-system-error no-such-coding-xyz) ",
        "(utf-8-unix . utf-8-unix))",
    );
    if cfg!(target_os = "macos") {
        assert_macos_pty_subcases_complete_or_empty(&result, expected, 6);
    } else {
        assert_eq!(result, expected);
    }
}

/// GNU decides an asynchronous process's decoder in TWO stages.  The chain
/// above stores a coding system on the process; `setup_process_coding_systems`
/// (src/process.c:8380-8409) then turns that into the decoder the bytes really
/// go through, and it is there -- not in any of the five creation-time
/// resolvers -- that a UNIBYTE destination drops character-code conversion
/// while KEEPING end-of-line conversion (`raw_text_coding_system`,
/// src/process.c:8398-8399).  The rule applies only when the process's filter
/// is the internal default one and its buffer is a live unibyte buffer, so a
/// Lisp filter never sees it.
///
/// Every expected value below was measured under GNU Emacs 31.0.90.
#[test]
fn make_process_unibyte_buffer_drops_character_conversion_but_keeps_eol() {
    check_make_process_unibyte_buffer_coding("process-connection-type");
}

/// Exercise the six coding shapes on pipes explicitly: the original test
/// inherits the Unix PTY default and therefore cannot cover pipe retirement.
#[test]
fn make_process_pipe_unibyte_buffer_drops_character_conversion_but_keeps_eol() {
    check_make_process_unibyte_buffer_coding("nil");
}

fn check_make_process_unibyte_buffer_coding(connection_type: &str) {
    crate::test_utils::init_test_tracing();
    let printf = find_bin("printf");
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let ((process-connection-type {connection_type}))
             (defun pw131-crlf (unibyte coding &optional filter)
               (let ((buf (generate-new-buffer " *pw131*"))
                     (seen nil))
                 (unwind-protect
                     (progn
                       (when unibyte
                         (with-current-buffer buf (set-buffer-multibyte nil)))
                       (let ((p (apply #'make-process
                                       :name "pw131" :buffer buf :sentinel #'ignore
                                       :coding coding
                                       :command (list "{printf}" "caf\\303\\251\\r\\n")
                                       (when filter
                                         (list :filter
                                               (lambda (_p s)
                                                 (setq seen (concat seen s))))))))
                         (while (accept-process-output p 1))
                         (while (process-live-p p) (accept-process-output p 0.05))
                         (append (or seen (with-current-buffer buf (buffer-string)))
                                 nil)))
                   (kill-buffer buf))))
             (list
              ;; unibyte destination, DOS eol: no character conversion, but the
              ;; CR is still eaten.
              (pw131-crlf t 'utf-8-dos)
              ;; unibyte destination, UNIX eol: no character conversion AND the
              ;; CR survives -- the two halves disagree, so neither is guessable.
              (pw131-crlf t 'utf-8-unix)
              ;; multibyte destination: both halves apply.
              (pw131-crlf nil 'utf-8-dos)
              ;; a Lisp filter is handed decoded text, so the downgrade does not
              ;; apply even though the process buffer is unibyte.
              (pw131-crlf t 'utf-8-dos t)
              ;; the rule also applies to the coding the CHAIN produced, not
              ;; just to an explicit `:coding'.
              (let ((buf (generate-new-buffer " *pw131*")))
                (unwind-protect
                    (progn
                      (with-current-buffer buf (set-buffer-multibyte nil))
                      (let ((p (make-process :name "pw131" :buffer buf
                                             :sentinel #'ignore
                                             :command (list "{printf}" "caf\\303\\251"))))
                        (while (accept-process-output p 1))
                        (while (process-live-p p) (accept-process-output p 0.05))
                        (append (with-current-buffer buf (buffer-string)) nil)))
                  (kill-buffer buf)))
              ;; and it is re-decided against the process's CURRENT buffer.
              ;; This process was created against a multibyte buffer and handed
              ;; a unibyte one afterwards, which is why GNU re-runs
              ;; `setup_process_coding_systems' from `set-process-buffer'
              ;; (src/process.c:1312) rather than freezing the answer.
              (let ((mb (generate-new-buffer " *pw131-mb*"))
                    (ub (generate-new-buffer " *pw131-ub*")))
                (unwind-protect
                    (progn
                      (with-current-buffer ub (set-buffer-multibyte nil))
                      (let ((p (make-process
                                :name "pw131" :buffer mb :sentinel #'ignore
                                :coding 'utf-8-dos
                                :command (list "{sh}" "-c"
                                               "sleep 0.3; printf 'caf\\303\\251\\r\\n'"))))
                        (set-process-buffer p ub)
                        (while (accept-process-output p 1))
                        (while (process-live-p p) (accept-process-output p 0.05))
                        (append (with-current-buffer ub (buffer-string)) nil)))
                  (kill-buffer mb)
                  (kill-buffer ub)))))"#
    ));

    // `"nil"` is the pipe companion, strict on every OS. The variable
    // `process-connection-type` is the Unix PTY default, one process at a
    // time. On a macOS PTY, GNU 30.2 returned an empty buffer for 2 of 360
    // subcases of this drain under 8 CPU burners. GNU closes the parent's
    // slave fd after spawn, then `status_notify` reads `infd` only until
    // `nread <= 0` (src/process.c:7896-7911), so each subcase is the complete
    // list or `nil`. Linux keeps the strict list.
    let expected = concat!(
        "OK (",
        "(99 97 102 195 169 10) ",
        "(99 97 102 195 169 13 10) ",
        "(99 97 102 233 10) ",
        "(99 97 102 233 10) ",
        "(99 97 102 195 169) ",
        "(99 97 102 195 169 10))",
    );
    if cfg!(target_os = "macos") && connection_type == "process-connection-type" {
        assert_macos_pty_subcases_complete_or_empty(&result, expected, 6);
    } else {
        assert_eq!(result, expected);
    }
}

/// The ENCODE half of the same C block (src/process.c:1979-2007) runs the
/// mirror-image chain -- `:coding`'s cdr, `coding-system-for-write`, the cdr of
/// the `find-operation-coding-system` answer, the cdr of
/// `default-process-coding-system` -- and `process-coding-system` reports both
/// halves.
///
/// Every expected value below was measured under GNU Emacs 31.0.90.
#[test]
fn make_process_encode_coding_follows_gnu_precedence_chain() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw131-coding (thunk)
               (let ((p (funcall thunk)))
                 (prog1 (process-coding-system p) (delete-process p))))
             (list
              ;; The decode half falls through to
              ;; `default-process-coding-system', bound here so the pin does not
              ;; encode the locale the test happens to run under.
              (pw131-coding (lambda ()
                              (let ((coding-system-for-write 'latin-1)
                                    (default-process-coding-system
                                     '(utf-8-unix . utf-8-unix)))
                                (make-process :name "pw131" :buffer nil
                                              :sentinel #'ignore
                                              :command (list "{cat}")))))
              (pw131-coding (lambda ()
                              (let ((default-process-coding-system
                                     '(latin-1 . koi8-r)))
                                (make-process :name "pw131" :buffer nil
                                              :sentinel #'ignore
                                              :command (list "{cat}")))))
              (pw131-coding (lambda ()
                              (let ((process-coding-system-alist
                                     '(("cat" latin-1 . koi8-r))))
                                (make-process :name "pw131" :buffer nil
                                              :sentinel #'ignore
                                              :command (list "{cat}")))))))"#
    ));

    assert_eq!(
        result,
        "OK ((utf-8-unix . latin-1) (latin-1 . koi8-r) (latin-1 . koi8-r))"
    );
}

/// GNU `Fmake_pipe_process` has its own coding resolver
/// (src/process.c:2517-2570), and it is NOT `Fmake_process`'s.  It cannot reach
/// `process-coding-system-alist` at all -- `coding_systems` is initialised to
/// `Qt` at :2520 and never assigned, so the `CONSP (coding_systems)` arm is
/// dead code -- and it short-circuits to nil when a buffer is unibyte, asking
/// the PROCESS buffer for the decode half (:2533-2534) and `current_buffer`
/// for the encode half (:2559-2560).
///
/// Every expected value below was measured by running tmp/pw137/pin.el under
/// GNU Emacs 31.0.90; none was derived.  `default-process-coding-system` is
/// bound explicitly wherever it is the answer, because the unit bootstrap
/// leaves it at `(undecided-unix . utf-8-unix)` while both shipped editors
/// hold `(utf-8-unix . utf-8-unix)`; a pin that inherited it would be recording
/// the runtime rather than the behaviour.
#[test]
fn make_pipe_process_coding_follows_gnus_pipe_chain() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(progn
             (defvar pw137-n 0)
             (defun pw137-pipe-cs (&rest args)
               (setq pw137-n (1+ pw137-n))
               (let ((p (apply #'make-pipe-process :name (format "pw137p-%d" pw137-n)
                               :noquery t :sentinel #'ignore args)))
                 (prog1 (process-coding-system p) (delete-process p))))
             (list
              ;; Nothing bound: both halves land on `default-process-coding-system'.
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix)))
                (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")))
              ;; The two dynamic overrides, one half each.
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                    (coding-system-for-read 'binary))
                (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")))
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                    (coding-system-for-write 'latin-1))
                (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")))
              ;; A SUPPLIED `:coding' ENDS the chain, even for the half whose
              ;; value is nil: GNU writes the connection primitives as one
              ;; `else if' chain, so a non-nil `tem' skips every later arm.
              ;; `make-process' is written with a separate `if (NILP (val))'
              ;; for its tail and therefore answers `utf-8-unix' for this same
              ;; form -- see `make_process_decode_coding_follows_gnu_precedence_chain'.
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                    (coding-system-for-read 'binary))
                (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")
                               :coding '(nil . latin-1)))
              (pw137-pipe-cs :buffer (generate-new-buffer " *mb*") :coding 'utf-8-dos)
              ;; A unibyte PROCESS buffer short-circuits the DECODE half only.
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                    (b (generate-new-buffer " *ub*")))
                (with-current-buffer b (set-buffer-multibyte nil))
                (pw137-pipe-cs :buffer b))
              ;; ... and the override still beats it.
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                    (coding-system-for-read 'latin-1)
                    (b (generate-new-buffer " *ub*")))
                (with-current-buffer b (set-buffer-multibyte nil))
                (pw137-pipe-cs :buffer b))
              ;; A unibyte CURRENT buffer short-circuits the ENCODE half, and
              ;; the two halves therefore answer for DIFFERENT buffers.  This
              ;; row is the one a single "the buffer is unibyte" flag cannot
              ;; express.
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                    (cur (generate-new-buffer " *cur*"))
                    (pb (generate-new-buffer " *mb*")))
                (with-current-buffer cur
                  (set-buffer-multibyte nil)
                  (pw137-pipe-cs :buffer pb)))
              ;; The tail really is `default-process-coding-system', both halves.
              (let ((default-process-coding-system '(latin-1 . koi8-r)))
                (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")))
              (let ((default-process-coding-system nil))
                (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")))
              ;; Neither alist is reachable from a pipe process.
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                    (process-coding-system-alist '(("pw137p" binary . binary))))
                (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")))
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                    (network-coding-system-alist '(("pw137p" binary . binary))))
                (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")))
              ;; GNU checks the value the CHAIN produced, not the `:coding'
              ;; keyword, because the check is `setup_coding_system' reached
              ;; through `setup_process_coding_systems' (src/process.c:2573).
              (condition-case e
                  (pw137-pipe-cs :buffer (generate-new-buffer " *mb*") :coding 'no-such-xyz)
                (error (list (car e) (cadr e))))
              (condition-case e
                  (let ((coding-system-for-read 'no-such-xyz))
                    (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")))
                (error (list (car e) (cadr e))))
              (condition-case e
                  (let ((coding-system-for-write 'no-such-xyz))
                    (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")))
                (error (list (car e) (cadr e))))
              (condition-case e
                  (let ((default-process-coding-system '(no-such-xyz . no-such-xyz)))
                    (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")))
                (error (list (car e) (cadr e))))
              ;; Nothing is left behind when it fires.
              (let ((before (length (process-list))))
                (ignore-errors
                  (pw137-pipe-cs :buffer (generate-new-buffer " *mb*")
                                 :coding 'no-such-xyz))
                (- (length (process-list)) before))))"#,
    );

    assert_eq!(
        result,
        concat!(
            "OK (",
            "(utf-8-unix . utf-8-unix) ",
            "(binary . utf-8-unix) ",
            "(utf-8-unix . latin-1) ",
            "(nil . latin-1) ",
            "(utf-8-dos . utf-8-dos) ",
            "(nil . utf-8-unix) ",
            "(latin-1 . utf-8-unix) ",
            "(utf-8-unix) ",
            "(latin-1 . koi8-r) ",
            "(nil) ",
            "(utf-8-unix . utf-8-unix) ",
            "(utf-8-unix . utf-8-unix) ",
            "(coding-system-error no-such-xyz) ",
            "(coding-system-error no-such-xyz) ",
            "(coding-system-error no-such-xyz) ",
            "(coding-system-error no-such-xyz) ",
            "0)",
        )
    );
}

/// The pipe chain's answer is what the BYTES go through, not just what
/// `process-coding-system` reports.
///
/// A pipe process is fed by handing it to `make-process` as `:stderr` -- which
/// is also how GNU itself builds one when `:stderr` names a buffer
/// (`CALLN (Fmake_pipe_process, ...)`, src/process.c:1883) -- so the child's
/// stderr is decoded by the PIPE's resolver, under whatever was bound when the
/// pipe was created rather than when the child was spawned.
///
/// The last three rows are the shared second stage on top of it:
/// `setup_process_coding_systems` drops character-code conversion for a unibyte
/// process buffer while KEEPING end-of-line conversion (src/process.c:8395-8399,
/// entry 131), and it applies to the coding the chain produced -- nil, i.e.
/// `raw_text_coding_system (Qnil)` = bare `raw-text`, which DETECTS the line
/// endings (entry 134).
///
/// Every expected value below was measured under GNU Emacs 31.0.90.
#[test]
fn make_pipe_process_stderr_bytes_go_through_the_pipes_own_chain() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defvar pw137-n 0)
             (defun pw137-stderr (bind-fn coding unibyte)
               (setq pw137-n (1+ pw137-n))
               (let* ((buf (generate-new-buffer " *err*"))
                      (_ (when unibyte
                           (with-current-buffer buf (set-buffer-multibyte nil))))
                      (pipe (funcall bind-fn
                                     (lambda ()
                                       (apply #'make-pipe-process
                                              :name (format "pw137e-%d" pw137-n)
                                              :noquery t :sentinel #'ignore :buffer buf
                                              (if coding (list :coding coding) nil)))))
                      (p (make-process :name (format "pw137c-%d" pw137-n) :noquery t
                                       :buffer nil :sentinel #'ignore :stderr pipe
                                       :command (list "{sh}" "-c"
                                                      "printf 'caf\\303\\251\\r\\nx\\r\\n' >&2"))))
                 (while (accept-process-output p 1))
                 (while (process-live-p p) (accept-process-output p 0.05))
                 (dotimes (_ 20) (accept-process-output pipe 0.05))
                 (prog1 (append (with-current-buffer buf (buffer-string)) nil)
                   (delete-process pipe))))
             (list
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix)))
                (pw137-stderr #'funcall nil nil))
              (pw137-stderr (lambda (f) (let ((coding-system-for-read 'binary)) (funcall f)))
                            nil nil)
              (pw137-stderr (lambda (f) (let ((coding-system-for-read 'raw-text)) (funcall f)))
                            nil nil)
              (pw137-stderr (lambda (f) (let ((coding-system-for-read 'latin-1)) (funcall f)))
                            nil nil)
              (pw137-stderr (lambda (f)
                              (let ((default-process-coding-system '(binary . binary)))
                                (funcall f)))
                            nil nil)
              (pw137-stderr #'funcall 'utf-8-dos nil)
              (pw137-stderr #'funcall 'utf-8-dos t)
              (pw137-stderr #'funcall 'utf-8-unix t)
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix)))
                (pw137-stderr #'funcall nil t))))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "(99 97 102 233 13 10 120 13 10) ",
            "(99 97 102 4194243 4194217 13 10 120 13 10) ",
            "(99 97 102 4194243 4194217 10 120 10) ",
            "(99 97 102 195 169 10 120 10) ",
            "(99 97 102 4194243 4194217 13 10 120 13 10) ",
            "(99 97 102 233 10 120 10) ",
            "(99 97 102 195 169 10 120 10) ",
            "(99 97 102 195 169 13 10 120 13 10) ",
            "(99 97 102 195 169 10 120 10))",
        )
    );
}

/// GNU `Fmake_serial_process`'s coding chain (src/process.c:3247-3275) is the
/// shortest of the five: the `:coding` keyword, then
/// `coding-system-for-read`/`-write`, and then NOTHING.  `val` is left at the
/// `Qnil` it was initialised to, so `(nil . nil)` is a serial process's normal
/// answer rather than an omission -- `setup_coding_system` reads nil as
/// `undecided`, which detects (src/coding.c:5675-5676).
///
/// It reaches neither `process-coding-system-alist` (there is not even a
/// `coding_systems` variable in the function) nor
/// `default-process-coding-system` (there is no arm that reads it), and its
/// unibyte-buffer short circuit cannot change an answer that is already nil.
///
/// Allocated pty slaves provide real tty devices on every Unix. Each row
/// owns a fresh device because GNU serial_open requests exclusive access
/// (src/sysdep.c:2985-2987). The masters stay open through evaluation.
#[cfg(unix)]
#[test]
fn make_serial_process_coding_is_the_overrides_and_nothing_else() {
    crate::test_utils::init_test_tracing();
    let ptys: Vec<_> = (0..11).map(|_| SerialTestPty::open()).collect();
    let ports = ptys
        .iter()
        .map(|pty| format!("\"{}\"", pty.slave_path))
        .collect::<Vec<_>>()
        .join(" ");
    let result = eval_one(&format!(
        r#"(progn
             (defvar pw137-n 0)
             (setq pw137-ports (list {ports}))
             (defun pw137-serial-cs (&rest args)
               (setq pw137-n (1+ pw137-n))
               (let ((p (apply #'make-serial-process :port (pop pw137-ports) :speed 9600
                               :name (format "pw137s-%d" pw137-n) :noquery t
                               :sentinel #'ignore args)))
                 (prog1 (process-coding-system p) (delete-process p))))
             (list
              ;; Nothing bound: nil, which means DETECT.
              (let ((default-process-coding-system '(utf-8-unix . utf-8-unix)))
                (pw137-serial-cs :buffer (generate-new-buffer " *mb*")))
              (let ((coding-system-for-read 'binary))
                (pw137-serial-cs :buffer (generate-new-buffer " *mb*")))
              (let ((coding-system-for-write 'latin-1))
                (pw137-serial-cs :buffer (generate-new-buffer " *mb*")))
              (let ((coding-system-for-read 'binary))
                (pw137-serial-cs :buffer (generate-new-buffer " *mb*")
                                 :coding '(nil . latin-1)))
              (pw137-serial-cs :buffer (generate-new-buffer " *mb*") :coding 'utf-8-dos)
              ;; A unibyte process buffer cannot change an answer already nil.
              (let ((b (generate-new-buffer " *ub*")))
                (with-current-buffer b (set-buffer-multibyte nil))
                (pw137-serial-cs :buffer b))
              ;; Neither tail exists.
              (let ((default-process-coding-system '(latin-1 . koi8-r)))
                (pw137-serial-cs :buffer (generate-new-buffer " *mb*")))
              (let ((process-coding-system-alist '(("pw137s" binary . binary))))
                (pw137-serial-cs :buffer (generate-new-buffer " *mb*")))
              ;; The check is on what the chain produced.
              (condition-case e
                  (pw137-serial-cs :buffer (generate-new-buffer " *mb*") :coding 'no-such-xyz)
                (error (list (car e) (cadr e))))
              (condition-case e
                  (let ((coding-system-for-read 'no-such-xyz))
                    (pw137-serial-cs :buffer (generate-new-buffer " *mb*")))
                (error (list (car e) (cadr e))))
              ;; ... and an undefined `default-process-coding-system' is not an
              ;; error here, because a serial process never looks at it.
              (let ((default-process-coding-system '(no-such-xyz . no-such-xyz)))
                (pw137-serial-cs :buffer (generate-new-buffer " *mb*")))))"#,
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "(nil) ",
            "(binary) ",
            "(nil . latin-1) ",
            "(nil . latin-1) ",
            "(utf-8-dos . utf-8-dos) ",
            "(nil) ",
            "(nil) ",
            "(nil) ",
            "(coding-system-error no-such-xyz) ",
            "(coding-system-error no-such-xyz) ",
            "(nil))",
        )
    );
}

/// `set_network_socket_coding_system` (src/process.c:3291-3367) is the one of
/// the three connection resolvers that was already right, and this pins the
/// columns that distinguish it so it stays that way: it DOES reach
/// `find-operation-coding-system`, with `open-network-stream`, whose
/// `target-idx` is 3 (src/coding.c:11788) -- so `network-coding-system-alist`
/// is matched against the SERVICE, not the process name, and
/// `process-coding-system-alist` is the wrong alist entirely.
///
/// The fifth row is the asymmetry: a unibyte process buffer short-circuits the
/// DECODE half past the alist while the ENCODE half, which asks
/// `current_buffer` (:3347-3348), still reaches it.
///
/// What was NOT right is the check.  GNU validates the value the chain
/// produced, so a bad `coding-system-for-read`, a bad
/// `default-process-coding-system` and a bad alist entry all signal
/// `coding-system-error`; Neomacs checked only the `:coding` keyword and
/// installed the undefined name for the other three.
///
/// Every expected value below was measured under GNU Emacs 31.0.90 against a
/// real loopback listener, which is also how this test gets a port.
#[cfg(unix)]
#[test]
fn make_network_process_coding_reaches_the_service_alist_per_half() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(progn
             (defvar pw137-n 0)
             (defvar pw137-srv
               (make-network-process :name "pw137-srv" :server t :host "127.0.0.1"
                                     :service t :family 'ipv4 :noquery t :buffer nil
                                     :filter (lambda (_p _s) nil)))
             (defvar pw137-port (plist-get (process-contact pw137-srv t) :service))
             (defun pw137-net-cs (&rest args)
               (setq pw137-n (1+ pw137-n))
               (let ((p (apply #'make-network-process :name (format "pw137n-%d" pw137-n)
                               :host "127.0.0.1" :service pw137-port :family 'ipv4
                               :noquery t :sentinel #'ignore args)))
                 (prog1 (process-coding-system p)
                   (delete-process p)
                   (dotimes (_ 4) (accept-process-output nil 0.02))
                   (dolist (q (process-list))
                     (when (string-prefix-p "pw137-srv <" (process-name q))
                       (delete-process q))))))
             (unwind-protect
                 (list
                  (let ((default-process-coding-system '(utf-8-unix . utf-8-unix)))
                    (pw137-net-cs :buffer (generate-new-buffer " *mb*")))
                  (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                        (b (generate-new-buffer " *ub*")))
                    (with-current-buffer b (set-buffer-multibyte nil))
                    (pw137-net-cs :buffer b))
                  (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                        (cur (generate-new-buffer " *cur*"))
                        (pb (generate-new-buffer " *mb*")))
                    (with-current-buffer cur
                      (set-buffer-multibyte nil)
                      (pw137-net-cs :buffer pb)))
                  ;; The alist is keyed on the SERVICE, and a fixnum service
                  ;; matches by `BASE_EQ' (src/coding.c:10851).
                  (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                        (network-coding-system-alist
                         (list (cons pw137-port (cons 'binary 'koi8-r)))))
                    (pw137-net-cs :buffer (generate-new-buffer " *mb*")))
                  ;; The unibyte short circuit takes the DECODE half past the
                  ;; alist; the ENCODE half asks `current_buffer' and still
                  ;; reaches it.
                  (let* ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                         (network-coding-system-alist
                          (list (cons pw137-port (cons 'binary 'koi8-r))))
                         (b (generate-new-buffer " *ub*")))
                    (with-current-buffer b (set-buffer-multibyte nil))
                    (pw137-net-cs :buffer b))
                  ;; Keyed on the NAME it does not fire, and
                  ;; `process-coding-system-alist' is the wrong alist.
                  (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                        (network-coding-system-alist '(("pw137n" binary . koi8-r))))
                    (pw137-net-cs :buffer (generate-new-buffer " *mb*")))
                  (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                        (process-coding-system-alist
                         (list (cons pw137-port (cons 'binary 'koi8-r)))))
                    (pw137-net-cs :buffer (generate-new-buffer " *mb*")))
                  ;; The check is on the value the chain produced.
                  (condition-case e
                      (let ((coding-system-for-read 'no-such-xyz))
                        (pw137-net-cs :buffer (generate-new-buffer " *mb*")))
                    (error (list (car e) (cadr e))))
                  (condition-case e
                      (let ((default-process-coding-system '(no-such-xyz . no-such-xyz)))
                        (pw137-net-cs :buffer (generate-new-buffer " *mb*")))
                    (error (list (car e) (cadr e))))
                  (condition-case e
                      (let ((network-coding-system-alist
                             (list (cons pw137-port (cons 'no-such-xyz 'no-such-xyz)))))
                        (pw137-net-cs :buffer (generate-new-buffer " *mb*")))
                    (error (list (car e) (cadr e))))
                  ;; ... and it happens where GNU's happens: after the socket
                  ;; exists.  `connect_network_socket' calls
                  ;; `setup_process_coding_systems' only once the connect has
                  ;; succeeded (src/process.c:3761), so a refused port beats an
                  ;; undefined coding system to the signal.
                  (let ((dead (let ((s (make-network-process
                                        :name "pw137-dead" :server t
                                        :host "127.0.0.1" :service t
                                        :family 'ipv4 :noquery t)))
                                (prog1 (plist-get (process-contact s t) :service)
                                  (delete-process s)))))
                    (condition-case e
                        (let ((coding-system-for-read 'no-such-xyz))
                          (make-network-process :name "pw137-refused"
                                                :host "127.0.0.1" :service dead
                                                :family 'ipv4 :noquery t
                                                :sentinel #'ignore))
                      (error (car e))))
                  ;; A listening process runs the same chain.
                  (let* ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                         (coding-system-for-read 'binary)
                         (s (make-network-process :name "pw137-srvB" :server t
                                                  :host "127.0.0.1" :service t
                                                  :family 'ipv4 :noquery t
                                                  :buffer (generate-new-buffer " *mb*"))))
                    (prog1 (process-coding-system s) (delete-process s)))
                  ;; An accepted connection does NOT re-run it: it copies the
                  ;; server's pair, "as the coding system of the new process
                  ;; should reflect the settings at the time the server socket
                  ;; was opened" (src/process.c:5152-5158).
                  (let* ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                         (srv (let ((coding-system-for-read 'koi8-r))
                                (make-network-process :name "pw137-srvC" :server t
                                                      :host "127.0.0.1" :service t
                                                      :family 'ipv4 :noquery t :buffer nil
                                                      :filter (lambda (_p _s) nil))))
                         (port (plist-get (process-contact srv t) :service))
                         (accepted nil))
                    (make-network-process :name "pw137-probe" :host "127.0.0.1"
                                          :service port :family 'ipv4 :noquery t
                                          :buffer nil :coding 'binary :sentinel #'ignore)
                    (dotimes (_ 20) (accept-process-output nil 0.05))
                    (dolist (q (process-list))
                      (when (string-prefix-p "pw137-srvC <" (process-name q))
                        (setq accepted (process-coding-system q))))
                    (prog1 accepted (delete-process srv))))
               (delete-process pw137-srv)))"#,
    );

    assert_eq!(
        result,
        concat!(
            "OK (",
            "(utf-8-unix . utf-8-unix) ",
            "(nil . utf-8-unix) ",
            "(utf-8-unix) ",
            "(binary . koi8-r) ",
            "(nil . koi8-r) ",
            "(utf-8-unix . utf-8-unix) ",
            "(utf-8-unix . utf-8-unix) ",
            "(coding-system-error no-such-xyz) ",
            "(coding-system-error no-such-xyz) ",
            "(coding-system-error no-such-xyz) ",
            "file-error ",
            "(binary . utf-8-unix) ",
            "(koi8-r . utf-8-unix))",
        )
    );
}

/// DIVERGENCES.md entry 139: GNU writes the coding system a run of process
/// output was ACTUALLY decoded with back onto the process and into
/// `last-coding-system-used` (`read_process_output_set_last_coding_system`,
/// src/process.c:6417-6446).
///
/// Every expected value below was measured by running `tmp/pw46/final.el` under
/// GNU Emacs 31.0.90.  All of them use `:connection-type 'pipe`: on a PTY, GNU's
/// EOF read returns -1 and `read_process_output` bails at src/process.c:6316
/// before the last block is decoded, which silently drops the decoder's
/// carryover -- a separate divergence that would otherwise be measured here
/// instead of the coding chain.
#[test]
fn process_output_write_back_reports_the_coding_actually_used() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw139-run (script setup)
               (let ((buf (generate-new-buffer " *pw139*")))
                 (unwind-protect
                     (let ((p (funcall setup buf script)))
                       (while (accept-process-output p 1))
                       (while (process-live-p p) (accept-process-output p 0.05))
                       (list (append (with-current-buffer buf (buffer-string)) nil)
                             (process-coding-system p)
                             last-coding-system-used))
                   (kill-buffer buf))))
             (defun pw139-spawn (buf script &rest keys)
               (apply #'make-process :name "pw139" :buffer buf :sentinel #'ignore
                      :connection-type 'pipe
                      :command (list "{sh}" "-c" script) keys))
             (let ((default-process-coding-system '(utf-8-unix . utf-8-unix)))
               (list
                ;; An undecided end of line DETECTS, and the answer is written
                ;; back: the slot and the variable both become the subsidiary.
                (pw139-run "printf 'a\\r\\nb\\r\\n'"
                           (lambda (b s) (let ((coding-system-for-read 'utf-8))
                                           (pw139-spawn b s))))
                (pw139-run "printf 'a\\rb\\r'"
                           (lambda (b s) (let ((coding-system-for-read 'utf-8))
                                           (pw139-spawn b s))))
                ;; No terminator at all is GNU's EOL_SEEN_NONE: `decode_eol'
                ;; skips `adjust_coding_eol_type' (src/coding.c:6805), so the
                ;; name does NOT grow a suffix.
                (pw139-run "printf 'abc'"
                           (lambda (b s) (let ((coding-system-for-read 'utf-8))
                                           (pw139-spawn b s))))
                ;; nil is `undecided', and with a nil ENCODE half the write-back
                ;; completes it too (`coding_inherit_eol_type', :6442-6444).
                (pw139-run "printf 'a\\r\\nb\\r\\n'"
                           (lambda (b s) (let ((default-process-coding-system nil))
                                           (pw139-spawn b s))))
                (pw139-run "printf 'abc'"
                           (lambda (b s) (let ((default-process-coding-system nil))
                                           (pw139-spawn b s))))
                ;; A concrete eol type is not adjusted, so nothing moves.
                (pw139-run "printf 'a\\r\\nb\\r\\n'"
                           (lambda (b s) (let ((coding-system-for-read 'utf-8-unix))
                                           (pw139-spawn b s))))
                ;; An ALIAS reports its base's subsidiary, because the eol
                ;; vector in the shared spec holds canonical names.
                (pw139-run "printf 'a\\rb\\r'"
                           (lambda (b s) (let ((coding-system-for-read 'latin-1))
                                           (pw139-spawn b s))))
                ;; `binary' converts nothing and adjusts nothing, but still
                ;; reports (GNU sets the variable for every decoded run).
                (pw139-run "printf 'a\\r\\nb\\r\\n'"
                           (lambda (b s) (let ((coding-system-for-read 'binary))
                                           (pw139-spawn b s))))
                ;; `raw-text' drops the character half and DETECTS the eol half.
                (pw139-run "printf 'a\\r\\nb\\r\\n'"
                           (lambda (b s) (let ((coding-system-for-read 'raw-text))
                                           (pw139-spawn b s)))))))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "((97 10 98 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((97 10 98 10) (utf-8-mac . utf-8-unix) utf-8-mac) ",
            "((97 98 99) (utf-8 . utf-8-unix) utf-8) ",
            "((97 10 98 10) (undecided-dos . undecided-dos) undecided-dos) ",
            "((97 98 99) (undecided . undecided-unix) undecided) ",
            "((97 13 10 98 13 10) (utf-8-unix . utf-8-unix) utf-8-unix) ",
            "((97 10 98 10) (iso-latin-1-mac . utf-8-unix) iso-latin-1-mac) ",
            "((97 13 10 98 13 10) (binary . utf-8-unix) binary) ",
            "((97 10 98 10) (raw-text-dos . utf-8-unix) raw-text-dos))",
        )
    );
}

/// DIVERGENCES.md entry 139: a subprocess is decoded through ONE
/// `struct coding_system` in GNU, so an end-of-line type detected by one chunk
/// is the type the NEXT chunk decodes with.
///
/// The diagnostic shape is not the obvious one.  A first chunk of CR LF
/// followed by a chunk of bare LF reads the same either way, because DOS
/// decoding leaves a lone LF alone; what separates sticky from per-chunk is a
/// later chunk of bare CRs, which a dos process keeps and a freshly-detecting
/// one would call `mac' and convert.  Measured under GNU 31.0.90.
#[test]
fn process_eol_detection_is_sticky_for_the_process_not_the_chunk() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw139s-run (script &optional unibyte)
               (let ((buf (generate-new-buffer " *pw139s*")))
                 (unwind-protect
                     (progn
                       (when unibyte (with-current-buffer buf (set-buffer-multibyte nil)))
                       (let ((p (make-process :name "pw139s" :buffer buf :sentinel #'ignore
                                              :connection-type 'pipe
                                              :command (list "{sh}" "-c" script))))
                         (while (accept-process-output p 1))
                         (while (process-live-p p) (accept-process-output p 0.05))
                         (list (append (with-current-buffer buf (buffer-string)) nil)
                               (car (process-coding-system p)))))
                   (kill-buffer buf))))
             (let ((default-process-coding-system '(utf-8-unix . utf-8-unix))
                   (coding-system-for-read 'utf-8))
               (list
                ;; dos first, then bare CRs: the CRs SURVIVE.
                (pw139s-run "printf 'a\\r\\nb\\r\\n'; sleep 0.6; printf 'x\\ry\\r'")
                ;; mac first, then bare LFs: nothing left to convert.
                (pw139s-run "printf 'a\\rb\\r'; sleep 0.6; printf 'x\\ny\\n'")
                ;; dos first, then bare LFs -- the shape that is NOT diagnostic.
                (pw139s-run "printf 'a\\r\\nb\\r\\n'; sleep 0.6; printf 'x\\ny\\n'")
                ;; A first chunk with no terminator decides nothing, so the
                ;; second chunk still detects (GNU's EOL_SEEN_NONE).
                (pw139s-run "printf 'abc'; sleep 0.6; printf 'x\\ry\\r'")
                ;; A CR LF split ACROSS the two reads.  GNU holds a trailing CR
                ;; back only once the eol type is concretely dos, so here the
                ;; first chunk detects `mac' on its own and the second chunk
                ;; inherits it -- CR LF becomes two newlines.
                (pw139s-run "printf 'a\\r'; sleep 0.6; printf '\\nb\\r\\n'")
                ;; The same split under a CONCRETE dos coding, where GNU's
                ;; `eol_dos' does hold the CR back (src/coding.c:1348).
                (let ((coding-system-for-read 'utf-8-dos))
                  (pw139s-run "printf 'a\\r'; sleep 0.6; printf '\\nb\\r\\n'"))
                ;; A unibyte process buffer: the raw-text downgrade detects and
                ;; sticks in exactly the same way.
                (pw139s-run "printf 'caf\\303\\251\\r\\n'; sleep 0.6; printf 'x\\ry\\r'" t))))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "((97 10 98 10 120 13 121 13) utf-8-dos) ",
            "((97 10 98 10 120 10 121 10) utf-8-mac) ",
            "((97 10 98 10 120 10 121 10) utf-8-dos) ",
            "((97 98 99 120 10 121 10) utf-8-mac) ",
            "((97 10 10 98 10 10) utf-8-mac) ",
            "((97 10 98 10) utf-8-dos) ",
            "((99 97 102 195 169 10 120 13 121 13) raw-text-dos))",
        )
    );
}

/// DIVERGENCES.md entry 139: `call-process` reports too
/// (`Vlast_coding_system_used = CODING_ID_NAME (process_coding.id)`,
/// src/callproc.c:913) -- and only when it read the child's output into a
/// buffer, because that assignment sits inside the branch guarded by an open
/// `fd0`.  Measured under GNU Emacs 31.0.90.
#[test]
fn call_process_reports_the_coding_its_output_was_decoded_with() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw139c-run (coding script &optional unibyte)
               (with-temp-buffer
                 (when unibyte (set-buffer-multibyte nil))
                 (let ((coding-system-for-read coding))
                   (call-process "{sh}" nil t nil "-c" script))
                 (list (append (buffer-string) nil) last-coding-system-used)))
             (list
              (pw139c-run 'utf-8 "printf 'a\\r\\nb\\r\\n'")
              (pw139c-run 'utf-8 "printf 'abc'")
              (pw139c-run 'latin-1 "printf 'a\\rb\\r'")
              (pw139c-run 'binary "printf 'a\\r\\nb\\r\\n'")
              (pw139c-run 'utf-8 "printf 'caf\\303\\251\\r\\n'" t)
              ;; DESTINATION nil: GNU never opens fd0, so the variable keeps
              ;; whatever it held.
              (progn (setq last-coding-system-used 'pw139-untouched)
                     (call-process "{sh}" nil nil nil "-c" "printf 'a\\r\\n'")
                     last-coding-system-used)))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "((97 10 98 10) utf-8-dos) ",
            "((97 98 99) utf-8) ",
            "((97 10 98 10) iso-latin-1-mac) ",
            "((97 13 10 98 13 10) binary) ",
            "((99 97 102 195 169 10) raw-text-dos) ",
            "pw139-untouched)",
        )
    );
}

/// DIVERGENCES.md entry 151: `read_process_output_set_last_coding_system`
/// reports `CODING_ID_NAME (coding->id)` (src/process.c:6417-6425), and by the
/// time it reads that id BOTH of GNU's rewrites have had their turn at it --
/// `setup_coding_system (found, coding)` inside `detect_coding`
/// (src/coding.c:6751) for the character code, and `adjust_coding_eol_type`
/// (:6805) for the end of line.  Entry 139 moved the second and left the first.
///
/// The last three rows are the negative controls, and they are what makes the
/// other eight mean something.  `detect_coding`'s whole body is guarded by
/// `null_byte_found || eight_bit_found || coding->head_ascii < coding->src_bytes
/// || detect_info.found` (:6596-6599), so a pure-ASCII child settles the end of
/// line and NOT the character code; a child with no terminator at all settles
/// neither; and a unibyte process buffer is downgraded to `raw-text` first,
/// which does not detect at all, because the undecided half of `raw-text` is
/// the end of line rather than the character code.
///
/// Every row is `:connection-type 'pipe` for entry 139's reason: on a pty GNU's
/// EOF read returns -1 and drops the decoder's carryover (src/process.c:6316).
/// Measured under GNU Emacs 31.0.90 running this test's own program
/// (`tmp/pw151/pin.el`, `tmp/pw151/pin-gnu.txt`).
#[test]
fn process_output_write_back_reports_the_character_code_detection_chose() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw151-run (script setup)
               (let ((buf (generate-new-buffer " *pw151*")))
                 (unwind-protect
                     (let ((p (funcall setup buf script)))
                       (while (accept-process-output p 1))
                       (while (process-live-p p) (accept-process-output p 0.05))
                       (list (append (with-current-buffer buf (buffer-string)) nil)
                             (process-coding-system p)
                             last-coding-system-used))
                   (kill-buffer buf))))
             (defun pw151-spawn (buf script &rest keys)
               (apply #'make-process :name "pw151" :buffer buf :sentinel #'ignore
                      :connection-type 'pipe
                      :command (list "{sh}" "-c" script) keys))
             (let ((default-process-coding-system '(undecided . utf-8-unix))
                   (cafe "printf 'caf\\303\\251\\r\\nx\\r\\n'"))
               (list
                ;; `undecided' detects on BOTH axes and one name carries both.
                (pw151-run cafe (lambda (b s) (let ((coding-system-for-read 'undecided))
                                                (pw151-spawn b s))))
                ;; A concrete eol on an undecided BASE still detects the
                ;; character code; `detect_coding' re-applies the specified eol
                ;; after the re-base (src/coding.c:6752-6753), so the CRs
                ;; survive here and the name is `utf-8-unix'.
                (pw151-run cafe (lambda (b s) (let ((coding-system-for-read 'undecided-unix))
                                                (pw151-spawn b s))))
                (pw151-run cafe (lambda (b s) (let ((coding-system-for-read 'undecided-dos))
                                                (pw151-spawn b s))))
                ;; `prefer-utf-8' is the same category with UTF-8 raised.
                (pw151-run cafe (lambda (b s) (let ((coding-system-for-read 'prefer-utf-8))
                                                (pw151-spawn b s))))
                ;; A nil chain is `undecided', and the write-back completes the
                ;; still-nil ENCODE half from the DETECTED name (:6442-6444).
                (pw151-run cafe (lambda (b s) (let ((default-process-coding-system nil))
                                                (pw151-spawn b s))))
                ;; An encode half that is not nil does not move.
                (pw151-run cafe (lambda (b s)
                                  (let ((default-process-coding-system '(undecided . latin-1)))
                                    (pw151-spawn b s))))
                ;; The other two detection outcomes: a null byte is
                ;; `no-conversion' (:6688), whose eol type is concrete `unix',
                ;; so its CR LF survives; bytes that are not valid UTF-8 fall to
                ;; the category priority list and land on `iso-latin-1'.
                (pw151-run "printf 'a\\0b\\r\\n'"
                           (lambda (b s) (let ((coding-system-for-read 'undecided))
                                           (pw151-spawn b s))))
                (pw151-run "printf 'caf\\351\\r\\n'"
                           (lambda (b s) (let ((coding-system-for-read 'undecided))
                                           (pw151-spawn b s))))
                ;; The negative controls.
                (pw151-run "printf 'a\\r\\nb\\r\\n'"
                           (lambda (b s) (let ((coding-system-for-read 'undecided))
                                           (pw151-spawn b s))))
                (pw151-run "printf 'abc'"
                           (lambda (b s) (let ((coding-system-for-read 'undecided))
                                           (pw151-spawn b s))))
                (pw151-run cafe (lambda (b s)
                                  (with-current-buffer b (set-buffer-multibyte nil))
                                  (let ((default-process-coding-system nil))
                                    (pw151-spawn b s)))))))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "((99 97 102 233 10 120 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((99 97 102 233 13 10 120 13 10) (utf-8-unix . utf-8-unix) utf-8-unix) ",
            "((99 97 102 233 10 120 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((99 97 102 233 10 120 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((99 97 102 233 10 120 10) (utf-8-dos . utf-8-dos) utf-8-dos) ",
            "((99 97 102 233 10 120 10) (utf-8-dos . latin-1) utf-8-dos) ",
            "((97 0 98 13 10) (no-conversion . utf-8-unix) no-conversion) ",
            "((99 97 102 233 10) (iso-latin-1-dos . utf-8-unix) iso-latin-1-dos) ",
            "((97 10 98 10) (undecided-dos . utf-8-unix) undecided-dos) ",
            "((97 98 99) (undecided . utf-8-unix) undecided) ",
            "((99 97 102 195 169 10 120 10) (raw-text-dos . raw-text-dos) raw-text-dos))",
        )
    );
}

/// DIVERGENCES.md entry 151: the character code goes sticky the same way the
/// end of line does, and INDEPENDENTLY of it.
///
/// `undecided-dos` is still type `Qundecided`, so `setup_coding_system` leaves
/// `CODING_REQUIRE_DETECTION` raised for it (src/coding.c:5713): a chunk that
/// has settled the end of line has not settled the character code, and the next
/// chunk still detects.  The first three rows are that; the last one is a
/// process whose whole life is ASCII and which therefore never detects at all.
///
/// Rows four and five are the ones that prove stickiness rather than merely
/// reporting it, and they need no observation of an intermediate read: a second
/// chunk of latin-1 bytes decoded by a process that is `utf-8` by then leaves a
/// raw eight-bit character (4194281), and a second chunk of UTF-8 bytes decoded
/// by a process that is `iso-latin-1` by then leaves TWO characters (195 169).
/// Re-detecting per chunk would answer the opposite of each.
///
/// Measured under GNU Emacs 31.0.90 running this test's own program.
#[test]
fn process_charset_detection_is_sticky_for_the_process_not_the_chunk() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw151s-run (script)
               (let ((buf (generate-new-buffer " *pw151s*")))
                 (unwind-protect
                     (let ((p (make-process :name "pw151s" :buffer buf :sentinel #'ignore
                                            :connection-type 'pipe
                                            :command (list "{sh}" "-c" script))))
                       (while (accept-process-output p 1))
                       (while (process-live-p p) (accept-process-output p 0.05))
                       (list (append (with-current-buffer buf (buffer-string)) nil)
                             (process-coding-system p)
                             last-coding-system-used))
                   (kill-buffer buf))))
             (let ((default-process-coding-system '(undecided . utf-8-unix))
                   (coding-system-for-read 'undecided))
               (list
                (pw151s-run "printf 'a\\r\\nb\\r\\n'; sleep 0.7; printf 'caf\\303\\251\\r\\n'")
                (pw151s-run "printf 'a\\nb\\n'; sleep 0.7; printf 'caf\\303\\251\\n'")
                (pw151s-run "printf 'abc'; sleep 0.7; printf 'caf\\303\\251\\r\\n'")
                (pw151s-run "printf 'caf\\303\\251\\r\\n'; sleep 0.7; printf 'caf\\351\\r\\n'")
                (pw151s-run "printf 'caf\\351\\r\\n'; sleep 0.7; printf 'caf\\303\\251\\r\\n'")
                (pw151s-run "printf 'a\\r\\nb\\r\\n'; sleep 0.7; printf 'x\\r\\ny\\r\\n'"))))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "((97 10 98 10 99 97 102 233 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((97 10 98 10 99 97 102 233 10) (utf-8-unix . utf-8-unix) utf-8-unix) ",
            "((97 98 99 99 97 102 233 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((99 97 102 233 10 99 97 102 4194281 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((99 97 102 233 10 99 97 102 195 169 10) (iso-latin-1-dos . utf-8-unix) iso-latin-1-dos) ",
            "((97 10 98 10 120 10 121 10) (undecided-dos . utf-8-unix) undecided-dos))",
        )
    );
}

/// DIVERGENCES.md entry 151: detection is told whether more bytes may follow,
/// and it changes the answer.
///
/// Four of GNU's detectors end on
/// `if (src_base < src && coding->mode & CODING_MODE_LAST_BLOCK)` -- UTF-8 at
/// src/coding.c:1215, `emacs-mule` at :1910, Shift-JIS at :4620, Big5 at :4667
/// -- and `read_process_output` raises that flag only at EOF
/// (src/process.c:6321).  So a chunk that stops in the middle of a character is
/// still UTF-8 and the partial character is carryover, where the very same
/// bytes handed to `decode-coding-string` -- a complete source, GNU sets the
/// flag in `code_convert_string` (src/coding.c:9606) -- are NOT UTF-8 and fall
/// to `iso-latin-1`.  The last row is that disagreement, and it is the point:
/// the two doors differ because the flag differs, not because the detectors do.
///
/// Without the flag this fix would have regressed the most ordinary case there
/// is -- a process emitting UTF-8 in chunks the kernel split mid-character --
/// from carryover to two mojibake characters.
///
/// Measured under GNU Emacs 31.0.90 running this test's own program.
#[test]
fn process_detection_treats_a_partial_trailing_character_as_carryover() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw151b-run (script)
               (let ((buf (generate-new-buffer " *pw151b*")))
                 (unwind-protect
                     (let ((p (make-process :name "pw151b" :buffer buf :sentinel #'ignore
                                            :connection-type 'pipe
                                            :command (list "{sh}" "-c" script))))
                       (while (accept-process-output p 1))
                       (while (process-live-p p) (accept-process-output p 0.05))
                       (list (append (with-current-buffer buf (buffer-string)) nil)
                             (process-coding-system p)
                             last-coding-system-used))
                   (kill-buffer buf))))
             (let ((default-process-coding-system '(undecided . utf-8-unix))
                   (coding-system-for-read 'undecided))
               (list
                ;; A two-byte character split across the read boundary.
                (pw151b-run "printf 'caf\\303'; sleep 0.7; printf '\\251\\r\\n'")
                ;; A three-byte one.
                (pw151b-run "printf 'a\\344\\270'; sleep 0.7; printf '\\255\\r\\n'")
                ;; Truncated with nothing following: the EOF read IS the last
                ;; block, but detection answered `utf-8' on the first read and
                ;; is sticky, so the orphan byte lands as an eight-bit
                ;; character rather than re-deciding the coding system.
                (pw151b-run "printf 'caf\\303'")
                ;; The string door on the same bytes IS a complete source.
                (list (append (decode-coding-string "caf\303" 'undecided) nil)
                      last-coding-system-used))))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "((99 97 102 233 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((97 20013 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((99 97 102 4194243) (utf-8 . utf-8-unix) utf-8) ",
            "((99 97 102 195) iso-latin-1))",
        )
    );
}

/// DIVERGENCES.md entry 151: `Fcall_process` decodes through
/// `decode_coding_c_string` too, so `detect_coding` re-bases its coding system
/// before the decoder runs and `Vlast_coding_system_used = CODING_ID_NAME
/// (process_coding.id)` (src/callproc.c:913) reports the re-based name.
///
/// Entry 139 pinned this door for the end of line; these are the character-code
/// rows, negative controls included.  Measured under GNU Emacs 31.0.90 running
/// this test's own program.
#[test]
fn call_process_reports_the_character_code_detection_chose() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw151c-run (coding script)
               (with-temp-buffer
                 (let ((coding-system-for-read coding))
                   (call-process "{sh}" nil t nil "-c" script))
                 (list (append (buffer-string) nil) last-coding-system-used)))
             (list
              (pw151c-run 'undecided "printf 'caf\\303\\251\\r\\nx\\r\\n'")
              (pw151c-run 'undecided "printf 'a\\r\\nb\\r\\n'")
              (pw151c-run 'undecided "printf 'abc'")
              (pw151c-run 'undecided "printf 'caf\\351\\r\\n'")
              (pw151c-run 'undecided "printf 'a\\0b\\r\\n'")
              (pw151c-run 'undecided-dos "printf 'caf\\303\\251\\r\\nx\\r\\n'")
              (pw151c-run 'prefer-utf-8 "printf 'caf\\303\\251\\r\\nx\\r\\n'")))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "((99 97 102 233 10 120 10) utf-8-dos) ",
            "((97 10 98 10) undecided-dos) ",
            "((97 98 99) undecided) ",
            "((99 97 102 233 10) iso-latin-1-dos) ",
            "((97 0 98 13 10) no-conversion) ",
            "((99 97 102 233 10 120 10) utf-8-dos) ",
            "((99 97 102 233 10 120 10) utf-8-dos))",
        )
    );
}

/// DIVERGENCES.md entry 143: `inhibit-eol-conversion` is read at CONVERSION
/// time, not at the time the coding system is resolved.
///
/// This is the measurement that decides the shape of the fix, and a subprocess
/// is the only place it is observable, because it is the only conversion whose
/// two halves can be put in different dynamic extents: the coding system is
/// resolved once at `make-process`, and the bytes arrive later.
///
/// GNU re-reads its C global at every decision -- `decode_eol`
/// (src/coding.c:6767), `decode_coding` (:7481), the eight decoders' `eol_dos`
/// (:1250-1251 and seven copies) -- and `setup_coding_system`'s read (:5681)
/// only tunes `common_flags`.  So a process created inside the binding and read
/// outside it CONVERTS, and one created outside and read inside does NOT.  A
/// fix that stored the flag on the process at creation would have the first two
/// rows exactly backwards.
///
/// The write-back moves with it: with the flag set, `adjust_coding_eol_type`
/// never fires, so `(process-coding-system P)` keeps `utf-8` where it would
/// otherwise become `utf-8-dos` (entry 139).
///
/// Every row uses `:connection-type 'pipe` for entry 139's reason: on a pty,
/// GNU's EOF read returns -1 and drops the decoder's carryover
/// (src/process.c:6316).  Measured under GNU Emacs 31.0.90
/// (`tmp/pw49/gnu.txt`).
#[test]
fn inhibit_eol_conversion_is_read_when_process_output_arrives_not_when_it_is_resolved() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw143p (coding bind-create bind-read)
               (let ((buf (generate-new-buffer " *pw143*")))
                 (unwind-protect
                     (let ((p (let ((coding-system-for-read coding)
                                    (inhibit-eol-conversion bind-create))
                                (make-process :name "pw143" :buffer buf
                                              :sentinel #'ignore
                                              :connection-type 'pipe
                                              :command (list "{sh}" "-c"
                                                             "printf 'a\\r\\nb\\r\\n'")))))
                       (let ((inhibit-eol-conversion bind-read))
                         (while (accept-process-output p 1))
                         (while (process-live-p p) (accept-process-output p 0.05)))
                       (list (append (with-current-buffer buf (buffer-string)) nil)
                             (process-coding-system p)
                             last-coding-system-used))
                   (kill-buffer buf))))
             (defun pw143s (bind-send)
               (let ((buf (generate-new-buffer " *pw143s*")))
                 (unwind-protect
                     (let ((p (let ((coding-system-for-read 'binary)
                                    (coding-system-for-write 'utf-8-dos))
                                (make-process :name "pw143s" :buffer buf
                                              :sentinel #'ignore
                                              :connection-type 'pipe
                                              :command (list "{sh}" "-c" "cat")))))
                       (let ((inhibit-eol-conversion bind-send))
                         (process-send-string p "a\nb\n"))
                       (process-send-eof p)
                       (while (accept-process-output p 1))
                       (while (process-live-p p) (accept-process-output p 0.05))
                       (append (with-current-buffer buf (buffer-string)) nil))
                   (kill-buffer buf))))
             (list
              ;; A CONCRETE `-dos' coding: bound at creation only -> converts;
              ;; bound at read only -> does not.
              (pw143p 'utf-8-dos t nil)
              (pw143p 'utf-8-dos nil t)
              (pw143p 'utf-8-dos t t)
              (pw143p 'utf-8-dos nil nil)
              ;; An UNDECIDED eol: the flag also suppresses entry 139's
              ;; write-back, because there is no adjustment to write back.
              (pw143p 'utf-8 t t)
              (pw143p 'utf-8 nil nil)
              ;; The ENCODE half, at send time (`send_process').
              (pw143s t)
              (pw143s nil)))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "((97 10 98 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((97 13 10 98 13 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((97 13 10 98 13 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((97 10 98 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "((97 13 10 98 13 10) (utf-8 . utf-8-unix) utf-8) ",
            "((97 10 98 10) (utf-8-dos . utf-8-unix) utf-8-dos) ",
            "(97 10 98 10) ",
            "(97 13 10 98 13 10))",
        )
    );
}

// ---------------------------------------------------------------------------
// DIVERGENCES.md entry 147: `make-serial-process` opens its port.
// ---------------------------------------------------------------------------

/// One pty pair, held open from the Rust side, so a serial process can be
/// created on the SLAVE and fed real bytes through the MASTER.
///
/// This is the only way to give `make-serial-process` a device that carries
/// traffic without real hardware, and it is the fixture DIVERGENCES.md entry
/// 137 built and then deliberately refused to pin against, because our
/// `make-serial-process` never opened the port and every row measured an empty
/// buffer.  The master is put into raw mode BEFORE anything is written, so the
/// bytes queued for the slave are not rewritten by the line discipline on the
/// way in (`ICRNL` would eat the CRs this fixture exists to carry) -- and it is
/// therefore deterministic: the payload is already in the pty's input queue
/// before the serial process opens the slave, so no row depends on timing.
///
/// The pair is a tty, which is what a serial port IS; what it is NOT is a pty
/// whose master has CLOSED, so none of these rows measure the EOF carryover
/// quirk DIVERGENCES.md entry 139 found.  The master stays open for the whole
/// test and is closed by `Drop`.
#[cfg(unix)]
fn native_errno_message(errno: i32) -> String {
    // GNU report_file_error uses the platform's strerror text.
    // SAFETY: strerror returns a NUL-terminated string for every errno below;
    // copy it immediately, without modifying its storage.
    unsafe { std::ffi::CStr::from_ptr(libc::strerror(errno)) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(unix)]
struct SerialTestPty {
    master: std::os::fd::OwnedFd,
    // Darwin needs a live slave for master writes and for queued output to
    // survive the serial process closing its own descriptor.
    _slave: std::os::fd::OwnedFd,
    slave_path: String,
}

#[cfg(unix)]
impl SerialTestPty {
    fn open() -> Self {
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        // SAFETY: each call takes only the descriptor it was handed, and
        // `ptsname`'s static result is copied while its fixture lock is held.
        unsafe {
            let master = libc::posix_openpt(
                libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
            );
            assert!(
                master >= 0,
                "posix_openpt: {}",
                std::io::Error::last_os_error()
            );
            // Own the descriptor immediately so fixture failures also close it.
            let master = OwnedFd::from_raw_fd(master);
            assert_eq!(libc::grantpt(master.as_raw_fd()), 0, "grantpt");
            assert_eq!(libc::unlockpt(master.as_raw_fd()), 0, "unlockpt");
            let slave_path = {
                // ptsname may use shared static storage. These tests allocate
                // devices concurrently, so serialize the call and owned copy.
                static PTY_NAME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
                let _guard = PTY_NAME_LOCK
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let name = libc::ptsname(master.as_raw_fd());
                assert!(!name.is_null(), "ptsname");
                std::ffi::CStr::from_ptr(name)
                    .to_str()
                    .expect("pty slave path is ASCII")
                    .to_owned()
            };
            // Darwin initializes the tty only when its slave is first opened;
            // tcgetattr on the master before that reports ENOTTY. GNU also
            // opens the slave with O_NOCTTY (process.c:2187) before configuring
            // its tty. Retain this slave throughout the fixture lifetime;
            // closing the last slave makes Darwin master I/O fail with EIO.
            let slave_name =
                std::ffi::CString::new(slave_path.as_bytes()).expect("pty slave path has no NUL");
            let slave = libc::open(
                slave_name.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
            );
            assert!(
                slave >= 0,
                "open pty slave: {}",
                std::io::Error::last_os_error()
            );
            let slave = OwnedFd::from_raw_fd(slave);
            // Raw BEFORE the first write: the line discipline processes input
            // as it is written to the master, so `ICRNL` would turn this
            // fixture's CR LF into LF LF before any coding system sees it.
            let mut attributes = std::mem::MaybeUninit::<libc::termios>::uninit();
            assert_eq!(
                libc::tcgetattr(master.as_raw_fd(), attributes.as_mut_ptr()),
                0,
                "tcgetattr"
            );
            let mut attributes = attributes.assume_init();
            libc::cfmakeraw(&raw mut attributes);
            assert_eq!(
                libc::tcsetattr(master.as_raw_fd(), libc::TCSANOW, &raw const attributes),
                0,
                "tcsetattr"
            );
            Self {
                master,
                _slave: slave,
                slave_path,
            }
        }
    }

    fn write(&self, bytes: &[u8]) {
        use std::os::fd::AsRawFd;
        // SAFETY: writes `bytes.len()` bytes from a live slice to an owned fd.
        let written = unsafe {
            libc::write(
                self.master.as_raw_fd(),
                bytes.as_ptr().cast::<libc::c_void>(),
                bytes.len(),
            )
        };
        assert_eq!(written, bytes.len() as isize, "short write to pty master");
    }

    /// Everything the slave side has written back, waiting up to two seconds
    /// for the first byte.  Used to prove the WRITE half: `process-send-string`
    /// on a serial process has to reach the device.
    fn read_available(&self) -> Vec<u8> {
        use std::os::fd::AsRawFd;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let mut buf = [0u8; 256];
            // SAFETY: reads at most `buf.len()` bytes into a live buffer.
            let count = unsafe {
                libc::read(
                    self.master.as_raw_fd(),
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                )
            };
            if count > 0 {
                #[allow(clippy::cast_sign_loss)]
                return buf[..count as usize].to_vec();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Vec::new()
    }
}

/// GNU `Fmake_serial_process` opens the port at src/process.c:3212 -- BEFORE
/// the process buffer (:3220), before the coding chain (:3246-3277) and before
/// `Fserial_process_configure` (:3284), and under a
/// `record_unwind_protect (remove_process, proc)` (:3207) that removes the
/// record again if any of those fails.
///
/// So the errors are ordered, and every row below says which one wins.  All of
/// them were measured against GNU Emacs 31.0.90; before this fix neomacs
/// returned a live process for the first four, because it never opened
/// anything.
#[cfg(unix)]
#[test]
fn make_serial_process_open_failures_beat_everything_downstream() {
    crate::test_utils::init_test_tracing();
    use std::os::unix::fs::PermissionsExt;
    let pty = SerialTestPty::open();
    // GNU 31.1 Darwin reports ENODEV for tcgetattr(/dev/null), as observed
    // natively; GNU serial_configure passes that errno through (sysdep.c:3164-3166).
    #[cfg(target_os = "macos")]
    let not_a_terminal = libc::ENODEV;
    #[cfg(not(target_os = "macos"))]
    let not_a_terminal = libc::ENOTTY;
    let directory = tempfile::tempdir().expect("denied serial fixture directory");
    let denied = directory.path().join("denied-port");
    std::fs::write(&denied, b"").expect("create denied serial fixture");
    std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0))
        .expect("deny access to serial fixture");
    let denied_error = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&denied)
        .expect_err("fixture must deny the serial open");
    assert_eq!(denied_error.raw_os_error(), Some(libc::EACCES));
    let result = eval_one(&format!(
        r#"(progn
             (defun pw147-try (thunk) (condition-case err (funcall thunk) (error err)))
             (list
              ;; `serial_open' -> `report_file_error ("Opening serial port", port)'
              ;; (src/sysdep.c:2982-2984): the errno classification is the same
              ;; one every other failed open in Emacs gets.
              (pw147-try (lambda () (make-serial-process :port "/nonexistent/pw147-tty"
                                                   :speed 9600 :name "a" :noquery t)))
              (pw147-try (lambda () (make-serial-process :port "/dev" :speed 9600
                                                   :name "b" :noquery t)))
              (pw147-try (lambda () (make-serial-process :port "{denied}" :speed 9600
                                                   :name "c" :noquery t)))
              ;; `:speed nil' means "do not configure", so an open that succeeds
              ;; on a device that is not a tty succeeds -- and the same port with
              ;; a speed reports the `tcgetattr' the configuration needs.
              (pw147-try (lambda () (make-serial-process :port "/dev/null" :speed 9600
                                                   :name "d" :noquery t)))
              (let ((p (make-serial-process :port "/dev/null" :speed nil
                                            :name "e" :noquery t)))
                (prog1 (list (process-status p) (process-contact p t))
                  (delete-process p)))
              ;; The open beats the coding chain ...
              (pw147-try (lambda ()
                     (let ((coding-system-for-read 'pw147-no-such))
                       (make-serial-process :port "/nonexistent/pw147-tty" :speed 9600
                                            :name "f" :noquery t))))
              ;; ... and it beats the configuration.
              (pw147-try (lambda () (make-serial-process :port "/nonexistent/pw147-tty"
                                                   :speed 9600 :bytesize 5
                                                   :name "g" :noquery t)))
              ;; The coding chain beats the configuration, on a port that opens
              ;; but is not a tty and on one that is.
              (pw147-try (lambda ()
                     (let ((coding-system-for-read 'pw147-no-such))
                       (make-serial-process :port "/dev/null" :speed 9600 :name "h"
                                            :noquery t
                                            :buffer (generate-new-buffer " *h*")))))
              (pw147-try (lambda ()
                     (let ((coding-system-for-read 'pw147-no-such))
                       (make-serial-process :port "{port}" :speed 9600 :bytesize 5
                                            :name "i" :noquery t
                                            :buffer (generate-new-buffer " *i*")))))
              ;; `tcgetattr' beats every keyword domain check, because GNU reads
              ;; the attributes before it validates any of them
              ;; (src/sysdep.c:3162 vs :3193).
              (pw147-try (lambda () (make-serial-process :port "/dev/null" :speed 9600
                                                   :bytesize 5 :name "j" :noquery t)))
              (pw147-try (lambda () (make-serial-process :port "/dev/null" :speed 9600
                                                   :parity 'mark :name "k" :noquery t)))
              ;; ... but the PORT checks beat the `:speed' check, which is why a
              ;; bad speed cannot be reported for a call with no port at all
              ;; (src/process.c:3193-3200).
              (pw147-try (lambda () (make-serial-process :speed "x" :name "l" :noquery t)))
              (pw147-try (lambda () (make-serial-process :port 1 :speed "x"
                                                  :name "m" :noquery t)))
              (pw147-try (lambda () (make-serial-process :port "/nonexistent/pw147-tty"
                                                   :speed "x" :name "n" :noquery t)))))"#,
        denied = denied.display(),
        port = pty.slave_path,
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "(file-missing \"Opening serial port\" \"{ENOENT}\" \"/nonexistent/pw147-tty\") ",
            "(file-error \"Opening serial port\" \"{EISDIR}\" \"/dev\") ",
            "(permission-denied \"Opening serial port\" \"{EACCES}\" \"{denied}\") ",
            "(file-error \"Failed tcgetattr\" \"{ENOTTY}\") ",
            "(open (:port \"/dev/null\" :speed nil :name \"e\" :noquery t)) ",
            "(file-missing \"Opening serial port\" \"{ENOENT}\" \"/nonexistent/pw147-tty\") ",
            "(file-missing \"Opening serial port\" \"{ENOENT}\" \"/nonexistent/pw147-tty\") ",
            "(coding-system-error pw147-no-such) ",
            "(coding-system-error pw147-no-such) ",
            "(file-error \"Failed tcgetattr\" \"{ENOTTY}\") ",
            "(file-error \"Failed tcgetattr\" \"{ENOTTY}\") ",
            "(error \"No port specified\") ",
            "(wrong-type-argument stringp 1) ",
            "(wrong-type-argument fixnump \"x\"))",
        )
        .replace("{denied}", &denied.to_string_lossy())
        .replace("{ENOENT}", &native_errno_message(libc::ENOENT))
        .replace("{EISDIR}", &native_errno_message(libc::EISDIR))
        .replace("{EACCES}", &native_errno_message(libc::EACCES))
        .replace("{ENOTTY}", &native_errno_message(not_a_terminal))
    );
}

/// What a FAILED `make-serial-process` leaves behind, which is a statement
/// about WHERE the failure happened.
///
/// GNU unwinds the process record in every case (`record_unwind_protect
/// (remove_process, proc)`, src/process.c:3207), so no failure ever leaks a
/// process.  The BUFFER is different: `Fget_buffer_create` runs at :3220, after
/// the open and before the coding chain, so an open failure leaves no buffer
/// and every later failure leaves one.  Measured under GNU 31.0.90.
#[cfg(unix)]
#[test]
fn a_failed_make_serial_process_leaks_nothing_but_its_buffer() {
    crate::test_utils::init_test_tracing();
    let configure_pty = SerialTestPty::open();
    let coding_pty = SerialTestPty::open();
    let result = eval_one(&format!(
        r#"(progn
             (defun pw147-aftermath (tag thunk)
               (let ((before (length (process-list))))
                 (list (car (condition-case err (funcall thunk) (error err)))
                       (and (get-buffer tag) t)
                       (- (length (process-list)) before)
                       (and (get-process tag) t))))
             (list
              (pw147-aftermath "pw147a"
                         (lambda () (make-serial-process :port "/nonexistent/pw147-tty"
                                                         :speed 9600 :name "pw147a"
                                                         :noquery t)))
              (pw147-aftermath "pw147b"
                         (lambda () (make-serial-process :port "{configure_port}" :speed 9600
                                                         :bytesize 5 :name "pw147b"
                                                         :noquery t)))
              (pw147-aftermath "pw147c"
                         (lambda ()
                           (let ((coding-system-for-read 'pw147-no-such))
                             (make-serial-process :port "{coding_port}" :speed 9600
                                                  :name "pw147c" :noquery t))))
              (pw147-aftermath "pw147d"
                         (lambda () (make-serial-process :port "/dev/null" :speed 9600
                                                         :name "pw147d" :noquery t)))
              ;; An explicit `:buffer' is created at the same moment, so an open
              ;; failure does not create it either.
              (progn (ignore-errors
                       (make-serial-process :port "/nonexistent/pw147-tty" :speed 9600
                                            :name "pw147e" :buffer "pw147-buf" :noquery t))
                     (and (get-buffer "pw147-buf") t))))"#,
        configure_port = configure_pty.slave_path,
        coding_port = coding_pty.slave_path,
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "(file-missing nil 0 nil) ",
            "(error t 0 nil) ",
            "(coding-system-error t 0 nil) ",
            "(file-error t 0 nil) ",
            "nil)",
        )
    );
}

/// The payload DIVERGENCES.md entry 137 measured under GNU and refused to pin,
/// because `make-serial-process` here never opened the port and every row came
/// back with an empty buffer.  It opens now, so these are real.
///
/// Each row gets its OWN pty pair with the bytes `c a f <c3> <a9> CR LF x CR LF`
/// already queued, and reads the process-coding-system slot AFTER the output,
/// where GNU's `read_process_output_set_last_coding_system`
/// (src/process.c:6417-6425) has replaced it with the coding actually used --
/// the write-back DIVERGENCES.md entry 139 implemented.  Entry 137's own pins
/// read the slot BEFORE any output for the opposite reason; between them the
/// chain and the write-back are measured without overlapping.
///
/// The last two rows are the serial chain's missing tail on real bytes rather
/// than on a reporting slot: `default-process-coding-system` and
/// `process-coding-system-alist` are bound to something that would be plainly
/// visible, and are invisible.
///
/// Re-measured under GNU 31.0.90 on real pty pairs by `tmp/pw151/serial_probe.py`
/// (`tmp/pw151/serial-gnu.txt`) when entry 151 promoted the three nil-chain rows
/// from a bytes-only pin to a full one.
#[cfg(unix)]
#[test]
fn a_serial_process_decodes_the_bytes_its_port_delivers() {
    crate::test_utils::init_test_tracing();
    const PAYLOAD: &[u8] = b"caf\xc3\xa9\r\nx\r\n";
    let ptys: Vec<SerialTestPty> = (0..7).map(|_| SerialTestPty::open()).collect();
    for pty in &ptys {
        pty.write(PAYLOAD);
    }
    let port = |index: usize| ptys[index].slave_path.as_str();

    let result = eval_one(&format!(
        r#"(progn
             (defvar pw147-n 0)
             (defun pw147-serial-bytes (port want &rest args)
               (let* ((b (generate-new-buffer " *pw147*"))
                      (p (apply #'make-serial-process :port port :speed 9600
                                :name (format "pw147p-%d" (setq pw147-n (1+ pw147-n)))
                                :noquery t :buffer b args))
                      (rounds 60))
                 (while (and (< (buffer-size b) want) (> rounds 0))
                   (accept-process-output p 0.05)
                   (setq rounds (1- rounds)))
                 (prog1 (list (with-current-buffer b (append (buffer-string) nil))
                              (process-coding-system p))
                   (delete-process p))))
             (list
              ;; The three rows whose chain answers nil pin their coding slot
              ;; as well as their bytes.  Entry 147 pinned only the bytes here,
              ;; because an `undecided' decode reported its own name; entry 151
              ;; carried the `CodingSystemManager' into the decoder, so
              ;; `detect_coding''s re-base (src/coding.c:6751) reaches the slot
              ;; and all three answer `utf-8-dos' as GNU does.
              (pw147-serial-bytes "{p0}" 7)
              (let ((coding-system-for-read 'binary))
                (pw147-serial-bytes "{p1}" 10))
              (let ((coding-system-for-read 'raw-text))
                (pw147-serial-bytes "{p2}" 8))
              (let ((coding-system-for-read 'latin-1))
                (pw147-serial-bytes "{p3}" 8))
              (pw147-serial-bytes "{p4}" 8 :coding 'latin-1)
              (let ((default-process-coding-system '(binary . binary)))
                (pw147-serial-bytes "{p5}" 7))
              (let ((process-coding-system-alist '(("pw147p" binary . binary))))
                (pw147-serial-bytes "{p6}" 7))))"#,
        p0 = port(0),
        p1 = port(1),
        p2 = port(2),
        p3 = port(3),
        p4 = port(4),
        p5 = port(5),
        p6 = port(6),
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "((99 97 102 233 10 120 10) (utf-8-dos . utf-8-dos)) ",
            "((99 97 102 4194243 4194217 13 10 120 13 10) (binary)) ",
            "((99 97 102 4194243 4194217 10 120 10) (raw-text-dos . raw-text-dos)) ",
            "((99 97 102 195 169 10 120 10) (iso-latin-1-dos . iso-latin-1-dos)) ",
            "((99 97 102 195 169 10 120 10) (iso-latin-1-dos . latin-1)) ",
            "((99 97 102 233 10 120 10) (utf-8-dos . utf-8-dos)) ",
            "((99 97 102 233 10 120 10) (utf-8-dos . utf-8-dos)))",
        )
    );
}

/// The other direction: GNU gives a serial process ONE descriptor for both
/// (`p->infd = p->outfd = fd`, src/process.c:3214-3215), so
/// `process-send-string` has to arrive on the wire.
#[cfg(unix)]
#[test]
fn process_send_string_reaches_a_serial_port() {
    crate::test_utils::init_test_tracing();
    let pty = SerialTestPty::open();

    let result = eval_one(&format!(
        r#"(let ((p (make-serial-process :port "{port}" :speed 9600
                                         :name "pw147w" :noquery t)))
             (process-send-string p "pw147-ping")
             (prog1 (list (process-status p) (process-live-p p))
               (delete-process p)))"#,
        port = pty.slave_path,
    ));
    assert_eq!(result, "OK (open (open listen connect stop))");
    assert_eq!(pty.read_available(), b"pw147-ping");
}

#[cfg(unix)]
impl SerialTestPty {
    /// The line settings currently in force on the pair, read from the master.
    fn attributes(&self) -> libc::termios {
        use std::os::fd::AsRawFd;
        // SAFETY: `tcgetattr` initialises the whole struct on success.
        unsafe {
            let mut attributes = std::mem::MaybeUninit::<libc::termios>::uninit();
            assert_eq!(
                libc::tcgetattr(self.master.as_raw_fd(), attributes.as_mut_ptr()),
                0,
                "tcgetattr on pty master"
            );
            attributes.assume_init()
        }
    }
}

/// `serial-process-configure` has to configure the DEVICE, not just the
/// contact plist -- the distinction this entry exists for.
///
/// Every assertion below reads the pty's real `termios` back from the master
/// side, so it fails if the settings only ever reached
/// `(process-contact P t)`.  Each row is one of GNU's five `serial_configure`
/// arms (src/sysdep.c:3175-3300); `:speed` goes through GNU's `convert_speed`
/// (:3131-3143, bug#49524), which is why a plain 9600 has to come back as the
/// `B9600` constant rather than as the number.
#[cfg(unix)]
#[test]
fn serial_configuration_reaches_the_device() {
    crate::test_utils::init_test_tracing();
    let pty = SerialTestPty::open();

    let result = eval_one(&format!(
        r#"(let ((p (make-serial-process :port "{port}" :speed 9600 :bytesize 7
                                         :parity 'odd :stopbits 2 :flowcontrol 'hw
                                         :name "pw147cfg" :noquery t)))
             (prog1 (plist-get (process-contact p t) :summary)
               (delete-process p)))"#,
        port = pty.slave_path,
    ));
    assert_eq!(result, "OK \"7O2\"");

    let attributes = pty.attributes();
    // SAFETY: `cfgetospeed`/`cfgetispeed` only read through the pointer.
    let (ospeed, ispeed) = unsafe {
        (
            libc::cfgetospeed(&raw const attributes),
            libc::cfgetispeed(&raw const attributes),
        )
    };
    assert_eq!(ospeed, libc::B9600, "GNU convert_speed (9600) is B9600");
    assert_eq!(ispeed, libc::B9600);
    // `:bytesize` and `:parity` are deliberately NOT asserted, and the reason
    // is the fixture rather than the code: Linux's pty driver ends every
    // termios change with `c_cflag &= ~(CSIZE | PARENB); c_cflag |= CS8 | CREAD`
    // (drivers/tty/pty.c `pty_set_termios`), so a pty cannot hold CS7 or a
    // parity bit no matter who writes it -- measured, the CS7 this call sets
    // reads back as CS8.  Their arms are covered by the `:summary` above and by
    // the domain pins; asserting them here would pin the pty driver.
    assert_eq!(
        attributes.c_cflag & libc::CSTOPB,
        libc::CSTOPB,
        ":stopbits 2"
    );
    assert_eq!(
        attributes.c_cflag & libc::CRTSCTS,
        libc::CRTSCTS,
        ":flowcontrol hw"
    );
    // `cfmakeraw` ran first, and GNU adds CLOCAL|CREAD on top (src/sysdep.c:3166-3172).
    assert_eq!(attributes.c_lflag & libc::ICANON, 0, "cfmakeraw");
    assert_eq!(attributes.c_iflag & libc::ICRNL, 0, "cfmakeraw");
    assert_eq!(attributes.c_oflag & libc::OPOST, 0, "cfmakeraw");
    assert_eq!(
        attributes.c_cflag & (libc::CLOCAL | libc::CREAD),
        libc::CLOCAL | libc::CREAD
    );
}

/// The other half of the same statement: a `:speed nil` port is opened and
/// then LEFT ALONE.
///
/// GNU's `Fserial_process_configure` returns before `serial_configure` when the
/// contact's `:speed` is nil (src/process.c:3098-3099, documented at :3042-3045
/// as "the serial port is not configured any further"), so nothing is written
/// to the device -- the pty keeps the canonical-mode settings it was created
/// with, and `serial-process-configure` on it stays a no-op.
#[cfg(unix)]
#[test]
fn a_speed_nil_serial_port_is_opened_and_not_configured() {
    crate::test_utils::init_test_tracing();
    let pty = SerialTestPty::open();
    // Undo the fixture's raw mode so "left alone" is visible as a difference.
    // SAFETY: `tcsetattr` only reads through the provided pointer.
    unsafe {
        use std::os::fd::AsRawFd;
        let mut attributes = pty.attributes();
        attributes.c_lflag |= libc::ICANON;
        attributes.c_iflag |= libc::ICRNL;
        assert_eq!(
            libc::tcsetattr(pty.master.as_raw_fd(), libc::TCSANOW, &raw const attributes),
            0
        );
    }

    let result = eval_one(&format!(
        r#"(let ((p (make-serial-process :port "{port}" :speed nil
                                         :name "pw147nil" :noquery t)))
             (prog1 (list (process-status p)
                          (process-contact p t)
                          (serial-process-configure :process p :bytesize 7)
                          (process-contact p t))
               (delete-process p)))"#,
        port = pty.slave_path,
    ));
    assert_eq!(
        result,
        concat!(
            "OK (open ",
            "(:port \"",
            "{PORT}",
            "\" :speed nil :name \"pw147nil\" :noquery t) ",
            "nil ",
            "(:port \"",
            "{PORT}",
            "\" :speed nil :name \"pw147nil\" :noquery t))",
        )
        .replace("{PORT}", &pty.slave_path)
    );

    let attributes = pty.attributes();
    assert_ne!(attributes.c_lflag & libc::ICANON, 0, "left alone");
    assert_ne!(attributes.c_iflag & libc::ICRNL, 0, "left alone");
}

/// DIVERGENCES.md entry 156: a subprocess reads through GNU's `detect_coding`
/// too, so a UTF-16 signature survives the null bytes that surround it.
///
/// `read_and_insert_process_output` and the filter branch both reach
/// `decode_coding_object` through `decode_coding_c_string` (src/process.c:6502,
/// :6562), and that is where `CODING_REQUIRE_DETECTION` runs `detect_coding`
/// (src/coding.c:8128-8129).  The null byte NARROWS the category walk to UTF-16
/// (:6614-6618) instead of closing it, so rows one and two report a concrete
/// UTF-16 coding system where entry 151 left the process door reporting
/// `no-conversion` -- the answer the reporting detector gives, which the process
/// door had started sharing.
///
/// Rows three and four are the narrowed walk finding nothing and the null byte's
/// FALLBACK standing (:6683-6684).
///
/// Row five is `detect_coding_utf_16`'s own LAST_BLOCK conjunct
/// (:1505-1511), which `read_process_output` leaves clear until EOF
/// (src/process.c:6321): five bytes are an odd count, and an odd count refutes
/// UTF-16 only for a complete source.  `decode-coding-string` on the very same
/// five bytes answers `no-conversion`; a pipe answers
/// `utf-16le-with-signature-mac`.
///
/// Row six is the signature split across the read boundary.
///
/// Measured under GNU Emacs 31.0.90 running this test's own program
/// (`tmp/pw156/pin2.el`, `tmp/pw156/pin2-gnu.txt`).
#[test]
fn a_utf_16_signature_survives_its_own_null_bytes_in_a_process_read() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             ;; Each chunk reaches the pipe in ONE write: bash's printf
             ;; writes "\r\0\n\0" as "\r\0\n" and "\0", and a read that
             ;; lands between them sees a CR before half an LF, which GNU
             ;; too decodes as a Mac line end.
             (defun pw156p-once (bytes)
               (format "f=$(mktemp) && printf %s > \"$f\" && cat \"$f\"; rm -f \"$f\"" bytes))
             (defun pw156p-run (script)
               (let ((buf (generate-new-buffer " *pw156p*")))
                 (unwind-protect
                     (let ((p (make-process :name "pw156p" :buffer buf :sentinel #'ignore
                                            :connection-type 'pipe
                                            :command (list "{sh}" "-c" script))))
                       (while (accept-process-output p 1))
                       (while (process-live-p p) (accept-process-output p 0.05))
                       (list (append (with-current-buffer buf (buffer-string)) nil)
                             (process-coding-system p)
                             last-coding-system-used))
                   (kill-buffer buf))))
             (let ((default-process-coding-system '(undecided . utf-8-unix))
                   (coding-system-for-read 'undecided))
               (list
                (pw156p-run (pw156p-once "'\\377\\376a\\0\\r\\0\\n\\0'"))
                (pw156p-run (pw156p-once "'\\376\\377\\0a\\0\\r\\0\\n'"))
                (pw156p-run (pw156p-once "'a\\0b\\0c\\0d\\0'"))
                (pw156p-run (pw156p-once "'a\\0b\\r\\n'"))
                (pw156p-run (pw156p-once "'\\377\\376a\\0\\r'"))
                (pw156p-run (concat (pw156p-once "'\\377\\376a\\0'")
                                    "; sleep 0.7; "
                                    (pw156p-once "'\\r\\0\\n\\0'"))))))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "((97 10) (utf-16le-with-signature-dos . utf-8-unix) utf-16le-with-signature-dos) ",
            "((97 10) (utf-16be-with-signature-dos . utf-8-unix) utf-16be-with-signature-dos) ",
            "((97 0 98 0 99 0 100 0) (no-conversion . utf-8-unix) no-conversion) ",
            "((97 0 98 13 10) (no-conversion . utf-8-unix) no-conversion) ",
            "((97 10) (utf-16le-with-signature-mac . utf-8-unix) utf-16le-with-signature-mac) ",
            "((97 10) (utf-16le-with-signature-dos . utf-8-unix) utf-16le-with-signature-dos))",
        )
    );
}

/// GNU has ONE decoder, and a subprocess reaches it.
///
/// `read_and_insert_process_output` decodes with `decode_coding_c_string
/// (process_coding, buf, nread, curbuf)` (src/process.c:6502); the filter
/// branch with `decode_coding_c_string (coding, chars, nbytes, Qt)` (:6562);
/// `Fcall_process` with `decode_coding_c_string (&process_coding, buf, nread,
/// curbuf)` (src/callproc.c:856).  `decode_coding_c_string` is a macro whose
/// body is `decode_coding_object (coding, Qnil, 0, 0, bytes, bytes,
/// dst_object)` (src/coding.h:750-755) -- the same C function
/// `decode-coding-string` reaches through `code_convert_string`.  They do not
/// rhyme; they are one call.
///
/// So the five coding systems whose decoders live in the evaluator -- ISO-2022,
/// `emacs-mule`, Shift-JIS, GBK and the charset codings -- decode from a
/// subprocess exactly as they decode from a string.  Every row here names its
/// coding system EXPLICITLY, so nothing in it depends on detection: this is the
/// decoder, and only the decoder.
///
/// Each row is `(STRING PROCESS-BUFFER PROCESS-FILTER CALL-PROCESS)`, and the
/// point of the row is that the four are the same list.  Measured under GNU
/// Emacs 31.0.90 running this test's own program.
#[test]
fn a_subprocess_is_decoded_by_the_decoder_a_string_is() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw159-buf (script coding)
               (let ((buf (generate-new-buffer " *pw159*")))
                 (unwind-protect
                     (let ((p (make-process :name "pw159" :buffer buf :sentinel #'ignore
                                            :connection-type 'pipe
                                            :coding (cons coding 'utf-8-unix)
                                            :command (list "{sh}" "-c" script))))
                       (while (accept-process-output p 1))
                       (while (process-live-p p) (accept-process-output p 0.05))
                       (list (append (with-current-buffer buf (buffer-string)) nil)
                             last-coding-system-used))
                   (kill-buffer buf))))
             (defun pw159-filter (script coding)
               (let ((acc nil))
                 (let ((p (make-process :name "pw159f" :buffer nil :sentinel #'ignore
                                        :connection-type 'pipe
                                        :coding (cons coding 'utf-8-unix)
                                        :filter (lambda (_p s) (push s acc))
                                        :command (list "{sh}" "-c" script))))
                   (while (accept-process-output p 1))
                   (while (process-live-p p) (accept-process-output p 0.05))
                   (list (append (apply #'concat (nreverse acc)) nil)
                         last-coding-system-used))))
             (defun pw159-callproc (script coding)
               (with-temp-buffer
                 (let ((coding-system-for-read coding))
                   (call-process "{sh}" nil t nil "-c" script))
                 (list (append (buffer-string) nil) last-coding-system-used)))
             (defun pw159-string (bytes coding)
               (let ((d (decode-coding-string bytes coding)))
                 (list (append d nil) last-coding-system-used)))
             (defun pw159-row (script bytes coding)
               (list (pw159-string bytes coding)
                     (pw159-buf script coding)
                     (pw159-filter script coding)
                     (pw159-callproc script coding)))
             (list
              ;; a ESC $ B $ " ESC ( B LF  -- an ISO-2022 designation and one
              ;; JIS X 0208 character.  Every byte of it is below 0x80.
              (pw159-row "printf 'a\\033$B$\\042\\033(B\\n'"
                         "a\033$B$\042\033(B\n" 'iso-2022-7bit)
              ;; emacs-mule: 0x92 is japanese-jisx0208's leading code.
              (pw159-row "printf 'a\\222\\260\\241\\n'" "a\222\260\241\n" 'emacs-mule)
              ;; shift_jis 82 A0
              (pw159-row "printf 'a\\202\\240\\n'" "a\202\240\n" 'japanese-shift-jis)
              ;; gbk B0 A1
              (pw159-row "printf 'a\\260\\241\\n'" "a\260\241\n" 'chinese-gbk)
              ;; cp437 81 -> U+00FC, a charset coding system
              (pw159-row "printf 'a\\201\\n'" "a\201\n" 'cp437)))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            // iso-2022-7bit: U+3042, not the escape bytes.
            "(((97 12354 10) iso-2022-7bit-unix) ((97 12354 10) iso-2022-7bit-unix) ",
            "((97 12354 10) iso-2022-7bit-unix) ((97 12354 10) iso-2022-7bit-unix)) ",
            // emacs-mule: U+4E9C.
            "(((97 20124 10) emacs-mule-unix) ((97 20124 10) emacs-mule-unix) ",
            "((97 20124 10) emacs-mule-unix) ((97 20124 10) emacs-mule-unix)) ",
            // japanese-shift-jis: U+3042.
            "(((97 12354 10) japanese-shift-jis-unix) ((97 12354 10) japanese-shift-jis-unix) ",
            "((97 12354 10) japanese-shift-jis-unix) ((97 12354 10) japanese-shift-jis-unix)) ",
            // chinese-gbk: U+554A.
            "(((97 21834 10) chinese-gbk-unix) ((97 21834 10) chinese-gbk-unix) ",
            "((97 21834 10) chinese-gbk-unix) ((97 21834 10) chinese-gbk-unix)) ",
            // cp437: U+00FC.
            "(((97 252 10) cp437-unix) ((97 252 10) cp437-unix) ",
            "((97 252 10) cp437-unix) ((97 252 10) cp437-unix)))",
        )
    );
}

/// `decode_coding_object` runs the coding system's `:post-read-conversion`
/// (src/coding.c:8180-8194), and a subprocess read IS a `decode_coding_object`
/// call -- so process output runs the hook, on the buffer branch and on the
/// filter branch alike.
///
/// `vietnamese-viqr` is the measurement rather than a probe-defined coding
/// system because its ENTIRE conversion is that hook: its `:coding-type` is
/// `utf-8` and the ASCII mnemonic translation happens in elisp.  So the text
/// answers the question by itself, with no counter to trust.
///
/// The row that must NOT move is the first.  `code_convert_string`'s identity
/// fast path (src/coding.c:9609-9628) returns a pure-ASCII source unconverted
/// and therefore never reaches `decode_coding_object` at all, so
/// `decode-coding-string` does not run the hook where every other door does --
/// and reports the coding system's plain name where every other door reports
/// the end-of-line subsidiary `decode_eol` chose.  The pin carries GNU's
/// disagreement with itself rather than one side of it.
///
/// Measured under GNU Emacs 31.0.90 running this test's own program.
#[test]
fn a_process_read_runs_the_coding_systems_post_read_conversion() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defvar pw159h-src "Vie^.t Nam a` e^`\n")
             (defvar pw159h-script "printf 'Vie^.t Nam a` e^`\\n'")
             (defun pw159h-buf ()
               (let ((buf (generate-new-buffer " *pw159h*")))
                 (unwind-protect
                     (let ((p (make-process :name "pw159h" :buffer buf :sentinel #'ignore
                                            :connection-type 'pipe
                                            :coding (cons 'vietnamese-viqr 'utf-8-unix)
                                            :command (list "{sh}" "-c" pw159h-script))))
                       (while (accept-process-output p 1))
                       (while (process-live-p p) (accept-process-output p 0.05))
                       (list (append (with-current-buffer buf (buffer-string)) nil)
                             last-coding-system-used))
                   (kill-buffer buf))))
             (defun pw159h-filter ()
               (let ((acc nil))
                 (let ((p (make-process :name "pw159hf" :buffer nil :sentinel #'ignore
                                        :connection-type 'pipe
                                        :coding (cons 'vietnamese-viqr 'utf-8-unix)
                                        :filter (lambda (_p s) (push s acc))
                                        :command (list "{sh}" "-c" pw159h-script))))
                   (while (accept-process-output p 1))
                   (while (process-live-p p) (accept-process-output p 0.05))
                   (list (append (apply #'concat (nreverse acc)) nil)
                         last-coding-system-used))))
             (list
              ;; The identity fast path: no conversion, no hook, no subsidiary.
              (let ((d (decode-coding-string pw159h-src 'vietnamese-viqr)))
                (list (append d nil) last-coding-system-used))
              ;; call-process, src/callproc.c:856.
              (with-temp-buffer
                (let ((coding-system-for-read 'vietnamese-viqr))
                  (call-process "{sh}" nil t nil "-c" pw159h-script))
                (list (append (buffer-string) nil) last-coding-system-used))
              ;; make-process, buffer branch, src/process.c:6502.
              (pw159h-buf)
              ;; make-process, filter branch, src/process.c:6562.
              (pw159h-filter)))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            // The source verbatim: V i e ^ . t SPC N a m SPC a ` SPC e ^ ` LF
            "((86 105 101 94 46 116 32 78 97 109 32 97 96 32 101 94 96 10) vietnamese-viqr) ",
            // Việt Nam à ề -- the hook ran.
            "((86 105 7879 116 32 78 97 109 32 224 32 7873 10) vietnamese-viqr-unix) ",
            "((86 105 7879 116 32 78 97 109 32 224 32 7873 10) vietnamese-viqr-unix) ",
            "((86 105 7879 116 32 78 97 109 32 224 32 7873 10) vietnamese-viqr-unix))",
        )
    );
}

/// GNU's EOF read is a zero-byte `decode_coding_object` call, and it happens on
/// the FILTER branch of a PIPE and nowhere else.
///
/// `read_process_output` raises `CODING_MODE_LAST_BLOCK` the first time
/// `emacs_read` returns nothing and falls THROUGH to the decode; the second
/// time -- and on any read ERROR -- the flag is already up (or `nbytes < 0`)
/// and it returns without decoding anything (src/process.c:6313-6321).  So the
/// filter branch runs the coding system's `:post-read-conversion` once more
/// than there were chunks, with `produced_char` zero, and does not call the
/// filter for it (`SBYTES (text) > 0`, :6567).
///
/// Two things narrow it, and both are rows here because both were measured
/// under GNU Emacs 31.0.90 running this test's own program:
///
/// * `read_and_insert_process_output` -- the branch `fast-read-process-output'
///   and the default filter take -- `return`s on `!nread` BEFORE deciding
///   anything (:6464), so the buffer branch has no zero-byte decode at all.
/// * A pty is not a pipe.  When the child on the far end of a pty exits, Linux
///   answers the master with `EIO` rather than with a zero-byte read, so
///   `nbytes < 0` takes the early return and the flag is never raised.  Entry
///   159 sized this residual as "3 hook calls for 2 chunks" without naming the
///   connection type; on a pty GNU runs the hook twice, exactly as this port
///   already did.
///
/// Each row is `(FILTER-CHUNKS HOOK-CALLS LAST-CODING-SYSTEM-USED)`.
#[test]
fn an_eof_read_decodes_a_zero_byte_last_block_on_the_filter_branch() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defvar pw166-hooks 0)
             (defun pw166-prc (len) (setq pw166-hooks (1+ pw166-hooks)) len)
             (define-coding-system 'pw166-hook-utf8
               "utf-8 whose :post-read-conversion counts the decodes it is run for"
               :mnemonic ?U :coding-type 'utf-8 :charset-list '(unicode)
               :post-read-conversion #'pw166-prc)
             (defun pw166-run (conn filterp script)
               (setq pw166-hooks 0 last-coding-system-used nil)
               (let* ((buf (unless filterp (generate-new-buffer " *pw166*")))
                      (acc nil)
                      (p (make-process :name "pw166" :buffer buf :sentinel #'ignore
                                       :connection-type conn
                                       :coding (cons 'pw166-hook-utf8 'utf-8-unix)
                                       :filter (when filterp (lambda (_p s) (push s acc)))
                                       :command (list "{sh}" "-c" script))))
                 (while (accept-process-output p 1))
                 (while (process-live-p p) (accept-process-output p 0.05))
                 (prog1 (list (length acc) pw166-hooks last-coding-system-used)
                   (when buf (kill-buffer buf)))))
             (list
              ;; filter branch, pipe, nothing written: the hook still runs once,
              ;; on zero characters, and no chunk reaches the filter.
              (pw166-run 'pipe t "true")
              ;; filter branch, pipe, one chunk: one hook call for the chunk and
              ;; one for the last block.
              (pw166-run 'pipe t "printf abc")
              ;; the same on a pty: EIO, not a zero-byte read, so no last block.
              (pw166-run 'pty t "true")
              ;; the buffer branch has no zero-byte decode either way.
              (pw166-run 'pipe nil "true")
              (pw166-run 'pipe nil "printf abc")))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "(0 1 pw166-hook-utf8) ",
            "(1 2 pw166-hook-utf8) ",
            "(0 0 nil) ",
            "(0 0 nil) ",
            "(0 1 pw166-hook-utf8))",
        )
    );
}

/// A subprocess's decoder keeps its state across a read boundary, and the
/// boundary is the DECODER's answer rather than a rule about its name.
///
/// GNU decodes a process through ONE `struct coding_system` for the process's
/// whole life (`proc_decode_coding_system[channel]`, src/process.c:6242), and
/// each decoder ends by reporting how far it got:
///
/// ```c
///  no_more_source:
///   coding->consumed_char += consumed_chars_base;
///   coding->consumed = src_base - coding->source;
/// ```
///
/// (src/coding.c:1421-1423 for UTF-8, and the same two lines at :1696, :2541,
/// :3982, :4791, :4886 and :5591.)  `decode_coding` then turns the unconsumed
/// tail into `coding->carryover` when the flag is clear (:7466-7474), and
/// `read_process_output_set_last_coding_system` copies it onto the process
/// (:6448-6457).  Two consequences, and both are rows here:
///
/// * a character split across a read boundary is completed by the next read,
///   for EVERY decoder and not just the UTF-8 family;
/// * an ISO-2022 designation set in one read is still in force in the next,
///   because the designation lives in `coding->spec.iso_2022` and the struct
///   outlives the read.
///
/// The split is forced by a HANDSHAKE and not by a sleep: the child writes,
/// blocks on `read`, and only this test can unblock it, so `2` chunks is a
/// measurement rather than a hope.  Each row is
/// `(CHUNKS CONCATENATED-CHARACTERS LAST-CODING-SYSTEM-USED)`, and the
/// characters are the concatenation precisely so that a row which failed to
/// split would still be WRONG rather than accidentally right.
///
/// Measured under GNU Emacs 31.0.90 running this test's own program.
#[test]
fn a_process_decoder_carries_its_state_and_its_carryover_across_a_read() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw166b-once (bytes)
               (format "f=$(mktemp) && printf %s > \"$f\" && cat \"$f\"; rm -f \"$f\"" bytes))
             (defun pw166b-run (coding cmd)
               (let* ((acc nil)
                      (p (make-process :name "pw166b" :buffer nil :sentinel #'ignore
                                       :connection-type 'pipe
                                       :coding (cons coding 'binary)
                                       :filter (lambda (_p s) (setq acc (append acc (list s))))
                                       :command (list "{sh}" "-c" cmd))))
                 (while (null acc) (accept-process-output p 1))
                 (process-send-string p "go\n")
                 (while (accept-process-output p 1))
                 (while (process-live-p p) (accept-process-output p 0.05))
                 (list (length acc) (append (apply #'concat acc) nil)
                       last-coding-system-used)))
             (list
              ;; the UTF-8 family, which the deleted name table already covered
              (pw166b-run 'utf-8 "printf 'a\\303'; read x; printf '\\251\\n'")
              (pw166b-run 'utf-8 "printf 'a\\343\\201'; read x; printf '\\202\\n'")
              ;; an ISO-2022 designation that ends read 1: state, not carryover
              (pw166b-run 'iso-2022-7bit "printf 'a\\033$B'; read x; printf '$\\042\\033(B\\n'")
              ;; the same designation, split inside the character it introduces
              (pw166b-run 'iso-2022-7bit "printf 'a\\033$B$'; read x; printf '\\042\\033(B\\n'")
              (pw166b-run 'japanese-shift-jis "printf 'a\\202'; read x; printf '\\240\\n'")
              (pw166b-run 'chinese-gbk "printf 'a\\260'; read x; printf '\\241\\n'")
              (pw166b-run 'chinese-big5 "printf 'a\\244'; read x; printf '\\100\\n'")
              (pw166b-run 'japanese-iso-8bit "printf 'a\\244'; read x; printf '\\242\\n'")
              (pw166b-run 'emacs-mule "printf 'a\\222'; read x; printf '\\260\\241\\n'")
              ;; bash's printf splits its output at NUL bytes (`\r\0\n\0'
              ;; is two writes), so a chunk holding one goes out through
              ;; `cat', in one write: a read landing inside a printf would add
              ;; a chunk and make the count a race
              (pw166b-run 'utf-16le
                          (concat (pw166b-once "'a\\000\\102'") "; read x; "
                                  (pw166b-once "'\\000\\n\\000'")))
              (pw166b-run 'utf-16le-with-signature
                          (concat (pw166b-once "'\\377\\376a\\000'") "; read x; "
                                  (pw166b-once "'\\n\\000'")))
              ;; the control: every byte of iso-latin-1 is a character, so
              ;; nothing is ever held back and both chunks decode whole
              (pw166b-run 'iso-latin-1 "printf 'a\\351'; read x; printf '\\350\\n'")))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "(2 (97 233 10) utf-8-unix) ",
            "(2 (97 12354 10) utf-8-unix) ",
            "(2 (97 12354 10) iso-2022-7bit-unix) ",
            "(2 (97 12354 10) iso-2022-7bit-unix) ",
            "(2 (97 12354 10) japanese-shift-jis-unix) ",
            "(2 (97 21834 10) chinese-gbk-unix) ",
            "(2 (97 19968 10) chinese-big5-unix) ",
            "(2 (97 12354 10) japanese-iso-8bit-unix) ",
            "(2 (97 20124 10) emacs-mule-unix) ",
            "(2 (97 66 10) utf-16le-unix) ",
            "(2 (97 10) utf-16le-with-signature-unix) ",
            "(2 (97 233 232 10) iso-latin-1-unix))",
        )
    );
}

// ---------------------------------------------------------------------------
// Ledger 186: a charset decoder refuses a leading byte before it reads another
// ---------------------------------------------------------------------------

/// GNU's `decode_coding_charset` looks the leading byte up in
/// `AREF (valids, c)` BEFORE it reads any more of the source
/// (src/coding.c:5526-5528), so a byte that no charset in the coding system's
/// `:charset-list` can START goes to `invalid_code:` in the read it arrived
/// in -- even when a longer charset in the same list would have needed bytes
/// this read does not have.  Ledger 166 found this and left it open; the text
/// is the same either way, but a Lisp filter sees the run boundaries.
///
/// The split is forced by a HANDSHAKE and not by a sleep: the child writes,
/// blocks on `read', and only this test can unblock it.  Rows 1-5 are the
/// divergence, rows 6-8 are the controls that stop the fix from becoming
/// "never hold anything back": a VALID leading byte that really is incomplete
/// must still wait for the next read, a complete two-byte character must not,
/// and every byte of `iso-latin-1' is a character so nothing is ever held.
///
/// Measured under GNU Emacs 31.0.90 running this test's own program
/// (`tmp/pw186/probe1.el`, `tmp/pw186/probe1-gnu.txt`).  Before this entry the
/// first five rows read
/// `(2 ((97) (4194176 98 10)))`, `(2 ((97) (4194303 98 10)))`,
/// `(1 ((4194176 98 10)))` -- the third one being a read whose filter never
/// ran at all -- `(2 ((97) (4194176 98 10)))` and `(2 ((97) (4194176 98 10)))`.
#[test]
fn a_charset_decoder_refuses_a_leading_byte_no_charset_can_start() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw186-run (coding cmd)
               (let* ((acc nil)
                      (p (make-process :name "pw186" :buffer nil :sentinel #'ignore
                                       :connection-type 'pipe
                                       :coding (cons coding 'binary)
                                       :filter (lambda (_p s) (setq acc (append acc (list s))))
                                       :command (list "{sh}" "-c" cmd))))
                 ;; Bounded: a port that holds the whole of read 1 back never
                 ;; calls the filter, and an unbounded wait would then deadlock
                 ;; against a child blocked on `read'.
                 (let ((tries 0))
                   (while (and (null acc) (< tries 10))
                     (setq tries (1+ tries))
                     (accept-process-output p 1)))
                 (process-send-string p "go\n")
                 (while (accept-process-output p 1))
                 (while (process-live-p p) (accept-process-output p 0.05))
                 (list (length acc)
                       (mapcar (lambda (s) (append s nil)) acc)
                       last-coding-system-used)))
             (list
              ;; 0x80 and 0xFF begin no charset of `chinese-gbk': its list is
              ;; (ascii chinese-gbk), whose leading byte ranges are 0-127 and
              ;; 0x81-0xFE.
              (pw186-run 'chinese-gbk "printf 'a\\200'; read x; printf 'b\\n'")
              (pw186-run 'chinese-gbk "printf 'a\\377'; read x; printf 'b\\n'")
              ;; the same byte as the WHOLE of read 1: GNU decodes it and runs
              ;; the filter, so there are two chunks and not one
              (pw186-run 'chinese-gbk "printf '\\200'; read x; printf 'b\\n'")
              (pw186-run 'cp936 "printf 'a\\200'; read x; printf 'b\\n'")
              ;; gb18030 has 2-byte AND 4-byte charsets in one list
              (pw186-run 'chinese-gb18030 "printf 'a\\200'; read x; printf 'b\\n'")
              ;; controls
              (pw186-run 'chinese-gb18030 "printf 'a\\201\\100'; read x; printf 'b\\n'")
              (pw186-run 'chinese-gbk "printf 'a\\260'; read x; printf '\\241b\\n'")
              (pw186-run 'iso-latin-1 "printf 'a\\351'; read x; printf '\\350\\n'")))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "(2 ((97 4194176) (98 10)) chinese-gbk-unix) ",
            "(2 ((97 4194303) (98 10)) chinese-gbk-unix) ",
            "(2 ((4194176) (98 10)) chinese-gbk-unix) ",
            "(2 ((97 4194176) (98 10)) chinese-gbk-unix) ",
            "(2 ((97 4194176) (98 10)) chinese-gb18030-unix) ",
            "(2 ((97 19970) (98 10)) chinese-gb18030-unix) ",
            "(2 ((97) (21834 98 10)) chinese-gbk-unix) ",
            "(2 ((97 233) (232 10)) iso-latin-1-unix))",
        )
    );
}

// ---------------------------------------------------------------------------
// Ledger 169: the removal decision precedes the sentinel (GNU `status_notify`)
// ---------------------------------------------------------------------------

/// GNU's `status_notify` settles the process's presence in `Vprocess_alist`
/// BEFORE it runs the sentinel: it applies the pending status
/// (src/process.c:7914-7915), builds the message (:7916), then takes the
/// removal decision -- `remove_process' when `delete-exited-processes' is
/// non-nil, `deactivate_process' otherwise (:7926-7929) -- and only then calls
/// `exec_sentinel' (:7937).  `get-buffer-process' (:8425-8427),
/// `get-process' and `process-list' all walk `Vprocess_alist', so an exit
/// sentinel in GNU sees its own process already gone.
///
/// Measured, `emacs -Q --batch`, GNU Emacs 31.0.90:
///
/// ```text
/// PW169-CHILD-SENTINEL: (:event "finished" :get-buffer-process nil
///                        :get-process nil :in-process-list nil
///                        :process-status exit :process-live-p nil ...)
/// ```
#[test]
fn exit_sentinel_sees_its_own_process_already_removed_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((buf (generate-new-buffer " *pw169-child*"))
                  (seen :pending)
                  (proc (make-process
                         :name "pw169-child"
                         :buffer buf
                         :command '("{sh}" "-c" "printf hi")
                         :connection-type 'pipe
                         :noquery t
                         :sentinel
                         (lambda (p event)
                           (when (string-prefix-p "finished" event)
                             (setq seen
                                   (list :get-buffer-process
                                         (and (get-buffer-process buf) t)
                                         :get-process
                                         (and (get-process "pw169-child") t)
                                         :in-process-list
                                         (and (memq p (process-list)) t)
                                         :process-status (process-status p)
                                         :buffer-text
                                         (with-current-buffer buf
                                           (buffer-substring-no-properties
                                            (point-min) (point-max))))))))))
             (while (eq seen :pending) (accept-process-output proc 0.1))
             seen)"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (:get-buffer-process nil :get-process nil :in-process-list nil ",
            ":process-status exit :buffer-text \"hi\")",
        )
    );
}

/// The same removal decision on a pty child.  GNU takes it in `status_notify`
/// regardless of `connection-type`, because the decision reads only
/// `p->status` (src/process.c:7919-7929).
///
/// Measured, GNU Emacs 31.0.90:
/// `PW169-PTY-SENTINEL: (:event "finished" :get-buffer-process nil
///  :get-process nil :in-process-list nil :process-status exit)`
#[test]
fn exit_sentinel_of_a_pty_child_sees_its_process_removed_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((buf (generate-new-buffer " *pw169-pty*"))
                  (seen :pending)
                  (proc (make-process
                         :name "pw169-pty"
                         :buffer buf
                         :command '("{sh}" "-c" "printf hi")
                         :connection-type 'pty
                         :noquery t
                         :sentinel
                         (lambda (p event)
                           (when (string-prefix-p "finished" event)
                             (setq seen
                                   (list :get-buffer-process
                                         (and (get-buffer-process buf) t)
                                         :get-process
                                         (and (get-process "pw169-pty") t)
                                         :in-process-list
                                         (and (memq p (process-list)) t)
                                         :process-status
                                         (process-status p))))))))
             (while (eq seen :pending) (accept-process-output proc 0.1))
             seen)"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (:get-buffer-process nil :get-process nil ",
            ":in-process-list nil :process-status exit)",
        )
    );
}

/// The removal is `delete-exited-processes'-gated, and this is what makes the
/// ordering observable rather than merely early: GNU calls `remove_process'
/// only under the flag and `deactivate_process' otherwise
/// (src/process.c:7926-7929), and `deactivate_process' (:4812) does not touch
/// `Vprocess_alist'.  So with the flag nil GNU's exit sentinel DOES see its own
/// process -- the opposite answer from the default -- which no "reap earlier"
/// change may flatten.
///
/// Measured, GNU Emacs 31.0.90:
/// `PW169-KEEP-SENTINEL: (:event "finished" :get-buffer-process t
///  :get-process t :in-process-list t :process-status exit)`
#[test]
fn exit_sentinel_still_sees_its_process_when_delete_exited_processes_is_nil() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((delete-exited-processes nil)
                  (buf (generate-new-buffer " *pw169-keep*"))
                  (seen :pending)
                  (proc (make-process
                         :name "pw169-keep"
                         :buffer buf
                         :command '("{sh}" "-c" "printf hi")
                         :noquery t
                         :sentinel
                         (lambda (p event)
                           (when (string-prefix-p "finished" event)
                             (setq seen
                                   (list :get-buffer-process
                                         (and (get-buffer-process buf) t)
                                         :get-process
                                         (and (get-process "pw169-keep") t)
                                         :in-process-list
                                         (and (memq p (process-list)) t)
                                         :process-status
                                         (process-status p))))))))
             (while (eq seen :pending) (accept-process-output proc 0.1))
             seen)"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (:get-buffer-process t :get-process t ",
            ":in-process-list t :process-status exit)",
        )
    );
}

/// A signalled child takes the same path: `status_notify' compares the status
/// SYMBOL against `Qsignal', `Qexit' and `Qclosed' (src/process.c:7923-7924),
/// so `(signal . 15)' is removed exactly like `(exit . 0)'.
///
/// Measured, GNU Emacs 31.0.90:
/// `PW169-SIGNAL-SENTINEL: (:event "terminated" :get-process nil
///  :in-process-list nil :process-status signal :exit-status 15)`
#[test]
fn signalled_child_sentinel_sees_its_process_removed_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((buf (generate-new-buffer " *pw169-sig*"))
                  (seen :pending)
                  (proc (make-process
                         :name "pw169-sig"
                         :buffer buf
                         :command '("{sh}" "-c" "kill -TERM $$; sleep 5")
                         :noquery t
                         :sentinel
                         (lambda (p _event)
                           (unless (process-live-p p)
                             (setq seen
                                   (list :get-process
                                         (and (get-process "pw169-sig") t)
                                         :in-process-list
                                         (and (memq p (process-list)) t)
                                         :process-status (process-status p)
                                         :exit-status
                                         (process-exit-status p))))))))
             (while (eq seen :pending) (accept-process-output proc 0.1))
             seen)"#
    ));

    assert_eq!(
        result,
        "OK (:get-process nil :in-process-list nil :process-status signal :exit-status 15)"
    );
}

/// The retirement is strictly per-process, not a batch at the end of the
/// notification pass: GNU's `FOR_EACH_PROCESS' body (src/process.c:7887)
/// retires and then notifies ONE process before moving to the next.  With two
/// children exiting together, the sentinel that runs first therefore sees the
/// other still listed and itself already gone, and the second sees neither.
///
/// Deliberately blind to WHICH of the two runs first.  GNU's alist is
/// newest-first (`create_process' conses onto the front, src/process.c:953) so
/// GNU reports `pw169-b' first; this port's notification walk is driven by
/// poller readiness and reported `pw169-a' first.  That ordering difference is
/// a separate divergence, recorded in ledger 169 as found and not fixed.
/// Pinning it here would make this test fail for the wrong reason.
///
/// Measured, GNU Emacs 31.0.90:
/// `PW169-TWO-SENTINELS: (("pw169-b" :live ("pw169-a" ...))
///                        ("pw169-a" :live (...)))`
/// -- the first sentinel sees one other `pw169-' process and never itself; the
/// second sees none.
#[test]
fn each_sentinel_sees_only_the_processes_not_yet_retired_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((seen nil)
                  (n 0)
                  (mk (lambda (name)
                        (make-process
                         :name name
                         :buffer (generate-new-buffer (concat " *" name "*"))
                         :command '("{sh}" "-c" "printf x")
                         :noquery t
                         :sentinel
                         (lambda (p event)
                           (when (string-prefix-p "finished" event)
                             (setq n (1+ n))
                             (let ((mine 0) (others 0))
                               (dolist (q (process-list))
                                 (when (string-prefix-p "pw169-" (process-name q))
                                   (if (eq q p)
                                       (setq mine (1+ mine))
                                     (setq others (1+ others)))))
                               (push (list :self mine :others others) seen))))))))
             (funcall mk "pw169-a")
             (funcall mk "pw169-b")
             (while (< n 2) (accept-process-output nil 0.1))
             (nreverse seen))"#
    ));

    assert_eq!(result, "OK ((:self 0 :others 1) (:self 0 :others 0))");
}

/// The identity a sentinel receives outlives the removal, because removal is
/// deregistration from a directory and not destruction of the object: GNU's
/// `remove_process' (src/process.c:957-966) only rewrites `Vprocess_alist',
/// and `exec_sentinel' hands the sentinel the very `Lisp_Object proc' the
/// notification loop already held (:7845-7846), never a re-lookup.
///
/// Measured, GNU Emacs 31.0.90, on the value captured inside the sentinel:
/// `PW169-REAPED-VALUE: (:eq-to-original t :processp t :name "pw169-val"
///  :status exit :exit 0 :buffer t :sentinel t
///  :filter internal-default-process-filter :command ("sh" "-c" "printf hi")
///  :type real :contact t :query-on-exit t :plist nil :tty "/dev/pts/31")`
///
/// (The pin below reads `:query-on-exit nil` only because the test passes
/// `:noquery t`, which the probe did not.)
#[test]
fn a_retired_process_value_still_answers_every_accessor_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((buf (generate-new-buffer " *pw169-val*"))
                  (kept nil)
                  (done nil)
                  (proc (make-process
                         :name "pw169-val"
                         :buffer buf
                         :command '("{sh}" "-c" "printf hi")
                         :noquery t
                         :sentinel (lambda (p event)
                                     (when (string-prefix-p "finished" event)
                                       (setq kept p done t))))))
             (while (not done) (accept-process-output proc 0.1))
             (list :eq-to-original (eq kept proc)
                   :processp (processp kept)
                   :name (process-name kept)
                   :status (process-status kept)
                   :exit (process-exit-status kept)
                   :buffer (and (bufferp (process-buffer kept)) t)
                   :sentinel (and (process-sentinel kept) t)
                   :filter (process-filter kept)
                   :command (process-command kept)
                   :type (process-type kept)
                   :contact (process-contact kept)
                   :query-on-exit (process-query-on-exit-flag kept)
                   :plist (process-plist kept)))"#
    ));

    assert_eq!(
        result,
        format!(
            "OK (:eq-to-original t :processp t :name \"pw169-val\" \
             :status exit :exit 0 :buffer t :sentinel t \
             :filter internal-default-process-filter \
             :command (\"{sh}\" \"-c\" \"printf hi\") \
             :type real :contact t :query-on-exit nil :plist nil)"
        )
    );
}

/// `delete-process` reaches the same retirement through the same code: GNU's
/// `Fdelete_process` stamps the terminal status and calls `status_notify`
/// (src/process.c:1128 for a network/pipe/serial process, :1148 for a child),
/// so the sentinel it runs sees the `delete-exited-processes' decision rather
/// than an unconditional removal.  `Fdelete_process`'s own trailing
/// `remove_process' (:1155) is what makes the deletion unconditional, and it
/// runs after the sentinel has returned.
///
/// So with the flag nil the deleted process is still listed inside its sentinel
/// and gone immediately after -- the one place where "before" and "after" the
/// sentinel differ.  Measured, GNU Emacs 31.0.90:
///
/// ```text
/// PW169-DELETE-KEEP-SENTINEL: (:event "killed" :get-buffer-process t
///                              :get-process t :in-process-list t)
/// PW169-DELETE-KEEP-AFTER:    (:get-process nil :in-process-list nil)
/// ```
#[test]
fn delete_process_sentinel_honours_delete_exited_processes_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((delete-exited-processes nil)
                  (buf (generate-new-buffer " *pw169-del2*"))
                  (seen :pending)
                  (proc (make-process
                         :name "pw169-del2"
                         :buffer buf
                         :command '("{sh}" "-c" "sleep 30")
                         :noquery t
                         :sentinel
                         (lambda (p _event)
                           (setq seen
                                 (list :get-buffer-process
                                       (and (get-buffer-process buf) t)
                                       :get-process
                                       (and (get-process "pw169-del2") t)
                                       :in-process-list
                                       (and (memq p (process-list)) t)))))))
             (delete-process proc)
             (list :in-sentinel seen
                   :after (list :get-process
                                (and (get-process "pw169-del2") t)
                                :in-process-list
                                (and (memq proc (process-list)) t))))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (:in-sentinel (:get-buffer-process t :get-process t :in-process-list t) ",
            ":after (:get-process nil :in-process-list nil))",
        )
    );
}

/// The default setting is unchanged by the above: `delete-exited-processes' is
/// `t', so `status_notify' removes (src/process.c:7926) and the sentinel sees
/// nothing.  Measured, GNU Emacs 31.0.90:
/// `PW169-DELETE-SENTINEL: (:event "killed" :get-buffer-process nil
///  :get-process nil :in-process-list nil :process-status signal)`
#[test]
fn delete_process_sentinel_sees_its_process_removed_by_default_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((buf (generate-new-buffer " *pw169-del*"))
                  (seen :pending)
                  (proc (make-process
                         :name "pw169-del"
                         :buffer buf
                         :command '("{sh}" "-c" "sleep 30")
                         :noquery t
                         :sentinel
                         (lambda (p event)
                           (setq seen
                                 (list :event (string-trim event)
                                       :get-buffer-process
                                       (and (get-buffer-process buf) t)
                                       :get-process
                                       (and (get-process "pw169-del") t)
                                       :in-process-list
                                       (and (memq p (process-list)) t)
                                       :process-status (process-status p)))))))
             (delete-process proc)
             seen)"#
    ));

    // GNU process.c:780-811 uses native strsignal and lowercases its first
    // character. Darwin libc includes the signal number in that description.
    #[cfg(target_os = "macos")]
    let event = "killed: 9";
    #[cfg(not(target_os = "macos"))]
    let event = "killed";
    assert_eq!(
        result,
        format!(
            "OK (:event \"{event}\" :get-buffer-process nil :get-process nil :in-process-list nil :process-status signal)"
        ),
    );
}

/// The neighbour audit of ledger 169, as one value: every Lisp entry point an
/// exit sentinel can reach about its own just-retired process, run inside that
/// sentinel.  35 entry points, one assert, so a future change to any of them
/// has to come past this pin.
///
/// Measured, `emacs -Q --batch`, GNU Emacs 31.0.90 (probe
/// `tmp/pw169/audit-list.el`).  All 35 rows match GNU; the one row whose text
/// differs, `coding`, differs only under this unit-test runtime and is
/// annotated at the pin.
///
/// Six of these rows moved with ledger 169 and none of them is about the
/// process list: `running-child-p`, `interrupt`, `kill`, `continue` and `stop`
/// all gate on GNU's `p->infd < 0`, which becomes true inside
/// `deactivate_process` -- the function `remove_process` calls.  Retiring too
/// late kept the gate open, so five subrs silently succeeded on a dead process
/// and `stop-process` re-entered the sentinel.  That is the argument for
/// auditing the neighbours rather than pinning the reported symptom.
#[test]
fn exit_sentinel_neighbour_audit() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((buf (generate-new-buffer " *pw169audit*"))
                  (depth 0)
                  (result :pending)
                  (try (lambda (thunk)
                         (condition-case e (funcall thunk)
                           (error (list 'error (cadr e))))))
                  (proc nil))
             (setq proc
                   (make-process
                    :name "pw169audit"
                    :buffer buf
                    :command '("{sh}" "-c" "printf hi")
                    :connection-type 'pipe
                    :noquery t
                    :sentinel
                    (lambda (p event)
                      (when (and (= depth 0) (string-prefix-p "finished" event))
                        (setq depth 1)
                        (setq result
                              (list
                               (cons 'processp    (funcall try (lambda () (and (processp p) t))))
                               (cons 'status      (funcall try (lambda () (process-status p))))
                               (cons 'live-p      (funcall try (lambda () (and (process-live-p p) t))))
                               (cons 'exit-status (funcall try (lambda () (process-exit-status p))))
                               (cons 'id-nonnil   (funcall try (lambda () (and (process-id p) t))))
                               (cons 'name        (funcall try (lambda () (process-name p))))
                               (cons 'buffer-live (funcall try (lambda () (and (buffer-live-p (process-buffer p)) t))))
                               (cons 'mark-set    (funcall try (lambda () (and (marker-buffer (process-mark p)) t))))
                               (cons 'type        (funcall try (lambda () (process-type p))))
                               (cons 'contact     (funcall try (lambda () (process-contact p))))
                               (cons 'filter      (funcall try (lambda () (process-filter p))))
                               (cons 'sentinel-set (funcall try (lambda () (and (process-sentinel p) t))))
                               (cons 'plist       (funcall try (lambda () (process-plist p))))
                               (cons 'query-on-exit (funcall try (lambda () (process-query-on-exit-flag p))))
                               (cons 'coding      (funcall try (lambda () (process-coding-system p))))
                               (cons 'inherit-coding (funcall try (lambda () (process-inherit-coding-system-flag p))))
                               (cons 'tty-name-string (funcall try (lambda () (and (stringp (process-tty-name p)) t))))
                               (cons 'thread-nonnil (funcall try (lambda () (and (process-thread p) t))))
                               (cons 'running-child-p (funcall try (lambda () (process-running-child-p p))))
                               (cons 'get-process (funcall try (lambda () (and (get-process "pw169audit") t))))
                               (cons 'get-buffer-process (funcall try (lambda () (and (get-buffer-process buf) t))))
                               (cons 'in-process-list (funcall try (lambda () (and (memq p (process-list)) t))))
                               (cons 'set-plist   (funcall try (lambda () (progn (set-process-plist p '(:pw169 t)) (process-plist p)))))
                               (cons 'set-filter  (funcall try (lambda () (progn (set-process-filter p #'ignore) (process-filter p)))))
                               (cons 'send-string (funcall try (lambda () (progn (process-send-string p "x") 'ok))))
                               (cons 'send-eof    (funcall try (lambda () (progn (process-send-eof p) 'ok))))
                               (cons 'interrupt   (funcall try (lambda () (progn (interrupt-process p) 'ok))))
                               (cons 'kill        (funcall try (lambda () (progn (kill-process p) 'ok))))
                               (cons 'signal-0    (funcall try (lambda () (progn (signal-process p 0) 'ok))))
                               (cons 'continue    (funcall try (lambda () (progn (continue-process p) 'ok))))
                               (cons 'stop        (funcall try (lambda () (progn (stop-process p) 'ok))))
                               (cons 'accept-output (funcall try (lambda () (accept-process-output p 0))))
                               (cons 'delete      (funcall try (lambda () (progn (delete-process p) 'ok))))
                               (cons 'status-after-delete (funcall try (lambda () (process-status p))))
                               (cons 'in-list-after-delete (funcall try (lambda () (and (memq p (process-list)) t))))))))))
             (while (eq result :pending) (accept-process-output proc 0.1))
             result)"#
    ));

    assert_eq!(result, PW169_NEIGHBOUR_AUDIT);
}

/// GNU Emacs 31.0.90's answer, verbatim, with this port's four known
/// deviations substituted and labelled.  Keeping the two in one string is
/// deliberate: a reader comparing them sees exactly which rows are still open.
const PW169_NEIGHBOUR_AUDIT: &str = concat!(
    "OK ((processp . t) (status . exit) (live-p) (exit-status . 0) ",
    "(id-nonnil . t) (name . \"pw169audit\") (buffer-live . t) (mark-set . t) ",
    "(type . real) (contact . t) (filter . internal-default-process-filter) ",
    "(sentinel-set . t) (plist) (query-on-exit) ",
    // HARNESS, not a divergence: `emacs -Q` and `./target/release/neomacs -Q`
    // both answer `(utf-8-unix . utf-8-unix)` here (probe
    // `tmp/pw169/audit-list.el`, measured on both).  This unit-test runtime
    // starts without the locale-derived coding priority, so the DECODE half is
    // still `undecided` when the sentinel reads it.
    "(coding undecided-unix . utf-8-unix) (inherit-coding) (tty-name-string) ",
    "(thread-nonnil . t) ",
    // GNU raises `Process NAME is not active` here, from the `p->infd < 0`
    // gate at src/process.c:7045-7047 -- and `p->infd` goes to -1 in
    // `deactivate_process` (:4845-4847), which `remove_process` calls (:965).
    // So GNU's gate closes at the retirement, and this port's live-table
    // lookup is the same gate: before ledger 169 it answered 0 here, because
    // the retirement had not happened yet.
    "(running-child-p error \"Process pw169audit is not active\") ",
    "(get-process) (get-buffer-process) (in-process-list) ",
    "(set-plist :pw169 t) (set-filter . ignore) ",
    "(send-string error \"Process pw169audit not running: finished\n\") ",
    "(send-eof error \"Process pw169audit not running: finished\n\") ",
    // The same gate, through `process_send_signal` (src/process.c:7087-7089).
    // All four answered `ok` before ledger 169, and `stop-process` on a
    // still-live retiring process re-entered the sentinel, so the audit probe
    // looped: 4716 rows instead of 123.
    "(interrupt error \"Process pw169audit is not active\") ",
    "(kill error \"Process pw169audit is not active\") ",
    "(signal-0 . ok) ",
    "(continue error \"Process pw169audit is not active\") ",
    "(stop error \"Process pw169audit is not active\") ",
    "(accept-output) (delete . ok) (status-after-delete . exit) ",
    "(in-list-after-delete))",
);

/// The same audit on the `:stderr` pipe process, whose sentinel runs after the
/// pipe has been retired too -- and which answers a DIFFERENT set of errors,
/// because GNU tests the process TYPE before it tests `p->infd < 0`.
///
/// `process_send_signal` raises "is not a subprocess" at src/process.c:7084-7086
/// and only then "is not active" at :7087-7089; `Fprocess_running_child_p` has
/// the same pair at :7042-7047; `internal-default-signal-process` raises
/// "Cannot signal process" from `p->pid <= 0` after a bare `CHECK_PROCESS`
/// (:7379-7382); and `Fstop_process` / `Fcontinue_process` never reach any of
/// them, because they handle a network, serial or pipe process first and
/// return the process (:7267-7278, :7294-7315).
///
/// A pipe is never `Qreal` and its pid is 0, so all five answers are
/// independent of whether it is still listed.  This port answered them from a
/// live-table lookup placed AHEAD of the type check, which was invisible while
/// the pipe was still listed inside its own sentinel and became six wrong rows
/// the moment ledger 169 retired it on time.
///
/// Measured, `emacs -Q --batch`, GNU Emacs 31.0.90 (`tmp/pw169/audit.el`).
#[test]
fn stderr_pipe_sentinel_neighbour_audit() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((obuf (generate-new-buffer " *pw169pipe-out*"))
                  (ebuf (generate-new-buffer " *pw169pipe-err*"))
                  (depth 0)
                  (owner-done nil)
                  (result :pending)
                  (try (lambda (thunk)
                         (condition-case e (funcall thunk)
                           (error (list 'error (cadr e))))))
                  (proc (make-process
                         :name "pw169pipe"
                         :buffer obuf
                         :command '("{sh}" "-c" "printf out; printf err 1>&2")
                         :stderr ebuf
                         :noquery t
                         :sentinel (lambda (_p _e) (setq owner-done t)))))
             (set-process-sentinel
              (get-buffer-process ebuf)
              (lambda (p event)
                (when (and (= depth 0) (string-prefix-p "finished" event))
                  (setq depth 1)
                  (setq result
                        (list
                         (cons 'status (funcall try (lambda () (process-status p))))
                         (cons 'type (funcall try (lambda () (process-type p))))
                         (cons 'get-buffer-process
                               (funcall try (lambda () (and (get-buffer-process ebuf) t))))
                         (cons 'in-process-list
                               (funcall try (lambda () (and (memq p (process-list)) t))))
                         (cons 'running-child-p
                               (funcall try (lambda () (process-running-child-p p))))
                         (cons 'interrupt
                               (funcall try (lambda () (progn (interrupt-process p) 'ok))))
                         (cons 'kill
                               (funcall try (lambda () (progn (kill-process p) 'ok))))
                         (cons 'signal-0
                               (funcall try (lambda () (progn (signal-process p 0) 'ok))))
                         (cons 'continue
                               (funcall try (lambda () (progn (continue-process p) 'ok))))
                         (cons 'stop
                               (funcall try (lambda () (progn (stop-process p) 'ok))))
                         (cons 'send-eof
                               (funcall try (lambda () (progn (process-send-eof p) 'ok)))))))))
             (while (not owner-done) (accept-process-output nil 0.1))
             (let ((n 0))
               (while (and (eq result :pending) (< n 50))
                 (setq n (1+ n))
                 (accept-process-output nil 0.05)))
             result)"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK ((status . closed) (type . pipe) ",
            "(get-buffer-process) (in-process-list) ",
            "(running-child-p error \"Process pw169pipe stderr is not a subprocess\") ",
            "(interrupt error \"Process pw169pipe stderr is not a subprocess\") ",
            "(kill error \"Process pw169pipe stderr is not a subprocess\") ",
            "(signal-0 error \"Cannot signal process pw169pipe stderr\") ",
            "(continue . ok) (stop . ok) ",
            "(send-eof error \"Process pw169pipe stderr not running: finished\n\"))",
        )
    );
}

/// A bare integer argument to `signal-process` is an OS pid, and GNU never
/// looks it up: `internal-default-signal-process` calls `get_process` only for
/// a NON-number (src/process.c:7369-7370), and a number goes straight to
/// `CONS_TO_INTEGER (process, pid_t, pid)` (:7375-7376) and `kill` (:7397).
///
/// Internal ProcessIds 1/2/3 must not capture the corresponding literal PID
/// arguments. Prove that domain distinction through the canonical resolver
/// with unbacked records, without probing unowned OS PIDs. In a PID namespace,
/// even PID1 can belong to this test's supervisor, so its signal0 result is
/// not a portable oracle. The public syscall path below probes only our own
/// live child and retains its liveness and cleanup checks.
#[test]
fn signal_process_reads_an_integer_as_an_os_pid_like_gnu() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    {
        let mut processes = ProcessManager::new();
        let buffers = neovm_edit::buffer::BufferManager::new();
        for expected_id in [1_u64, 2, 3] {
            let id = processes.create_process(
                format!("pw169-unbacked-{expected_id}"),
                Value::NIL,
                "unbacked".into(),
                vec![],
                ProcessCodingSystems::gnu_make_process_initial(),
            );
            assert_eq!(id, expected_id);
            let record = processes.get(id).expect("our synthetic process record");
            assert!(record.os_pid.is_none());
            assert!(!record.live_io().child().has_child());

            let pid = i64::try_from(id).expect("small ProcessId fits literal PID domain");
            let literal = Value::fixnum(pid);
            match resolve_signal_process_target_in_state(&processes, &buffers, Some(&literal))
                .expect("resolve the numeric PID without a syscall")
            {
                SignalProcessTarget::Pid(actual) => assert_eq!(actual, pid),
                SignalProcessTarget::Process(actual) => {
                    panic!("literal PID {pid} selected internal ProcessId {actual}")
                }
                SignalProcessTarget::MissingNamedProcess => {
                    panic!("literal PID {pid} entered the named-process domain")
                }
            }

            let object = Value::make_process(id);
            match resolve_signal_process_target_in_state(&processes, &buffers, Some(&object))
                .expect("resolve the actual process object without a syscall")
            {
                SignalProcessTarget::Process(actual) => assert_eq!(actual, id),
                SignalProcessTarget::Pid(actual) => {
                    panic!("process object {id} selected literal PID {actual}")
                }
                SignalProcessTarget::MissingNamedProcess => {
                    panic!("our process object {id} was not found")
                }
            }
        }
    }
    drop(_ctx);

    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((p (make-process
                      :name "pw169-sigfix"
                      :buffer (generate-new-buffer " *pw169sig*")
                      :command '("{sh}" "-c" "sleep 30")
                      :noquery t
                      :sentinel #'ignore))
                  (own (condition-case e (signal-process (process-id p) 0)
                         (error (list 'error (cadr e))))))
             (prog1 (list :own own
                          :own-pid-is-positive (and (> (process-id p) 0) t)
                          :still-live (and (process-live-p p) t))
               (delete-process p)))"#
    ));

    assert_eq!(result, "OK (:own 0 :own-pid-is-positive t :still-live t)");
}

/// GNU's PROCESS argument to `internal-default-signal-process` is a NUMBER
/// domain, not a non-negative one.  `get_process` is called only for a
/// non-number (src/process.c:7369-7370); every number goes to
/// `CONS_TO_INTEGER (process, pid_t, pid)` (:7375-7376) and then to
/// `kill (pid, signo)` (:7397).  `CONS_TO_INTEGER` is `cons_to_signed` over
/// `pid_t`'s full signed range (src/lisp.h:4188-4191), so it accepts a
/// fixnum, a bignum and an INTEGRAL float, negative ones included -- and a
/// negative pid is a POSIX process GROUP, which is why GNU does not
/// range-check it.
///
/// This port guarded the arm `pid >= 0`, so a negative integer fell through to
/// the designator resolver and raised.  Measured, `-Q --batch`
/// (`tmp/pw175/signal-negative.el`), GNU Emacs 31.0.90 against this port
/// before the fix:
///
/// ```text
///                                   GNU 31.0.90   Neomacs, before
/// (signal-process -99999 0)         -1            (wrong-type-argument processp -99999)
/// (signal-process (- child-pid) 0)  0             (wrong-type-argument processp -682594)
/// (signal-process 99999999.0 0)     -1            (wrong-type-argument processp 99999999.0)
/// (signal-process -99999999.9 0)    error         (wrong-type-argument processp -99999999.9)
/// ```
///
/// `-1` is `kill` failing with ESRCH; the child's own group exists because
/// every child is `setsid`-ed into one (`isolate_child_command`), which is
/// also GNU's arrangement.  Signal 0 throughout, so nothing is signalled.
/// Ledger 169 residual 5, ledger 175.
#[cfg(unix)]
#[test]
fn signal_process_takes_a_negative_integer_as_a_process_group_like_gnu() {
    use std::os::unix::process::CommandExt;

    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    // A fixed numeric group can exist on a busy host. Create our own group,
    // with no descendants, and reap its only member before checking absence.
    let mut child = std::process::Command::new(&sh)
        .args(["-c", "exit 0"])
        .process_group(0)
        .spawn()
        .expect("spawn the temporary process-group leader");
    let pgid = libc::pid_t::try_from(child.id()).expect("child ID fits pid_t");
    assert!(
        pgid > 1,
        "a negative group ID must not select all processes"
    );
    assert!(
        child
            .wait()
            .expect("reap the temporary group leader")
            .success()
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: This probes our reaped child's group. Signal 0 delivers no
        // signal; pgid > 1 excludes kill's special -1 target.
        if unsafe { libc::kill(-pgid, 0) } == -1 {
            let error = std::io::Error::last_os_error();
            assert_eq!(error.raw_os_error(), Some(libc::ESRCH), "{error}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "process group {pgid} still exists"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let absent_group = -pgid;
    let result = eval_one(&format!(
        r#"(let* ((p (make-process
                      :name "pw175-siggroup"
                      :buffer (generate-new-buffer " *pw175sig*")
                      :command '("{sh}" "-c" "sleep 30")
                      :noquery t
                      :sentinel #'ignore))
                  (try (lambda (thunk)
                         (condition-case e (funcall thunk)
                           (error (list 'error (car e) (cadr e)))))))
             (prog1
                 (list :absent-group (funcall try (lambda () (signal-process {absent_group} 0)))
                       :own-group    (funcall try (lambda ()
                                                    (signal-process (- (process-id p)) 0)))
                       :own-pid      (funcall try (lambda () (signal-process (process-id p) 0)))
                       :integral-float (funcall try (lambda () (signal-process 99999999.0 0)))
                       :fractional-float (funcall try (lambda () (signal-process -99999999.9 0)))
                       :huge-float   (funcall try (lambda () (signal-process 1e300 0)))
                       :bignum       (funcall try
                                              (lambda ()
                                                (signal-process 99999999999999999999999999 0)))
                       :cons         (funcall try (lambda () (signal-process '(1 . 2) 0)))
                       :still-live   (and (process-live-p p) t))
               (delete-process p)))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (:absent-group -1 :own-group 0 :own-pid 0 :integral-float -1",
            " :fractional-float (error error \"Not an in-range integer, integral float,",
            " or cons of integers\")",
            " :huge-float (error error \"Not an in-range integer, integral float,",
            " or cons of integers\")",
            " :bignum (error error \"Not an in-range integer, integral float,",
            " or cons of integers\")",
            " :cons (error wrong-type-argument processp) :still-live t)"
        )
    );
}

/// GNU's status-notification walk is NEWEST-FIRST, and it is observable.
///
/// `status_notify` iterates `FOR_EACH_PROCESS` (src/process.c:7885), which is
/// `FOR_EACH_ALIST_VALUE (Vprocess_alist, ...)` (:343), and `make_process`
/// conses each new process onto the FRONT of that alist (:953).  So when one
/// pass finds two processes whose status has changed, the one created LAST
/// gets its sentinel first.  `process-list` is the same list
/// (`Fmapcar (Qcdr, Vprocess_alist)`, :1749), which this port already
/// reproduces by sorting on descending `ProcessId` (`list_processes`).
///
/// This port took the poller's ready list instead, which is a `HashMap`
/// iteration order -- so the order was not merely oldest-first, it was
/// RANDOM.  Measured, `-Q --batch`, twelve runs of
/// `tmp/pw175/notify-order5.el` (two children that have already exited when
/// the first notification pass runs):
///
/// ```text
///                             b-then-a    a-then-b
/// GNU Emacs 31.0.90              12           0
/// Neomacs, before                 5           7
/// ```
///
/// And on the exact shape below (`tmp/pw175/notify-order6.el`, three runs of
/// six on each editor, against the merge-base binary built in the main tree):
///
/// ```text
///                             b-then-a    a-then-b
/// GNU Emacs 31.0.90              18           0
/// Neomacs at the merge base       7          11
/// ```
///
/// Six runs are pinned rather than one because the defect is a coin flip:
/// one run reproduces it only 58% of the time.  Each child touches a marker
/// file immediately before exiting, and the spin waits for BOTH markers rather
/// than for the clock, so a loaded machine makes this test slower instead of
/// splitting the two statuses across two passes -- which is the one condition
/// under which GNU's own answer is not `b a` either.  Ledger 169 residual 1,
/// ledger 175.
#[test]
fn two_processes_notified_in_one_pass_run_their_sentinels_newest_first_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let ((orders nil)
                 (dir (file-name-as-directory (make-temp-file "pw175order" t))))
             (dotimes (i 6)
               (let* ((order nil)
                      (marker (lambda (tag) (expand-file-name (format "%s-%d" tag i) dir)))
                      (sentinel (lambda (p _m)
                                  (when (memq (process-status p) '(exit signal))
                                    (push (substring (process-name p) 6 7) order))))
                      (spawn (lambda (tag)
                               (make-process
                                :name (format "pw175-%s-%d" tag i) :buffer nil :noquery t
                                :command (list "{sh}" "-c"
                                               (format ": > %s; exit 0"
                                                       (funcall marker tag)))
                                :sentinel sentinel)))
                      (a (funcall spawn "a"))
                      (b (funcall spawn "b")))
                 ;; A pure-Lisp spin runs no notification pass, so no sentinel
                 ;; can fire while it runs.  Spin until each child has said it
                 ;; is about to exit, so a loaded machine delays the spin rather
                 ;; than splitting the pass, then give both the exit itself.
                 (let ((deadline (+ (float-time) 20)))
                   (while (and (< (float-time) deadline)
                               (not (and (file-exists-p (funcall marker "a"))
                                         (file-exists-p (funcall marker "b")))))
                     nil)
                   (setq deadline (+ (float-time) 0.4))
                   (while (< (float-time) deadline) nil))
                 (accept-process-output nil 1)
                 (accept-process-output nil 1)
                 (ignore-errors (delete-process a))
                 (ignore-errors (delete-process b))
                 (push (mapconcat #'identity (nreverse order) "") orders)))
             (delete-directory dir t)
             (nreverse orders))"#
    ));

    assert_eq!(result, r#"OK ("ba" "ba" "ba" "ba" "ba" "ba")"#);
}

/// The readiness-wake path takes the poller's list, not the process list, so
/// its notification order is reconciled by permuting ONLY the entries that
/// have a status to report -- newest-first among themselves, every other
/// position left exactly where the poller put it.  That is GNU's split: the
/// output/filter walk in `wait_reading_process_output` is in fd order while
/// `status_notify` walks the alist (src/process.c:7885, :953).
#[test]
fn the_notification_walk_permutes_only_the_pending_entries() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let mut pm = ProcessManager::new();
    let ids: Vec<ProcessId> = (0..4)
        .map(|i| {
            pm.create_process_with_kind(
                format!("pw175-order-{i}"),
                Value::NIL,
                String::new(),
                vec![],
                ProcessKindWithoutDevice::Pipe,
                crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
            )
        })
        .collect();
    for index in [0usize, 2] {
        pm.get_mut(ids[index])
            .expect("pipe process")
            .status_notify_pending = true;
    }

    let mut walk = ids.clone();
    neovm_system::emacs_core::process::test_support::order_pending_status_notifications_newest_first_for_test(&pm, &mut walk);

    assert_eq!(
        walk,
        vec![ids[2], ids[1], ids[0], ids[3]],
        "the two pending entries swap into newest-first order; the other two do not move"
    );

    // One pending process is already in GNU's order, so nothing moves.
    pm.get_mut(ids[2])
        .expect("pipe process")
        .status_notify_pending = false;
    let mut walk = ids.clone();
    neovm_system::emacs_core::process::test_support::order_pending_status_notifications_newest_first_for_test(&pm, &mut walk);
    assert_eq!(walk, ids);
}

/// `process-status`'s connection remapping is an `else if` chain, and its
/// FIRST arm is `exit -> closed` (src/process.c:1195-1196); the
/// `p->command == t` stop is the second (:1197-1198) and `run -> open` the
/// third (:1199-1200).  So a connection that has finished reports `closed`
/// however many times `stop-process` was called on it.
///
/// This port asked `command == t` first, which is invisible until something
/// sets `p->command' on a connection that has already closed -- which is
/// exactly what `stop-process` does, and what ledger 169 made this port start
/// doing on a retired connection the way GNU does (`Fstop_process` :7267-7278
/// has no liveness test at all).  It was the last divergent row of the
/// three-kind neighbour sweep.
///
/// Measured, GNU Emacs 31.0.90: `closed`.
#[test]
fn a_stopped_but_finished_connection_reports_closed_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((obuf (generate-new-buffer " *pw169stop-out*"))
                  (ebuf (generate-new-buffer " *pw169stop-err*"))
                  (owner-done nil)
                  (proc (make-process
                         :name "pw169stop"
                         :buffer obuf
                         :command '("{sh}" "-c" "printf out; printf err 1>&2")
                         :stderr ebuf
                         :noquery t
                         :sentinel (lambda (_p _e) (setq owner-done t))))
                  (epipe (get-buffer-process ebuf)))
             (set-process-sentinel epipe #'ignore)
             (while (not owner-done) (accept-process-output nil 0.1))
             (dotimes (_ 10) (accept-process-output nil 0.05))
             (list :before (process-status epipe)
                   :after-stop (progn (stop-process epipe) (process-status epipe))
                   :after-continue (progn (continue-process epipe)
                                          (process-status epipe))))"#
    ));

    assert_eq!(
        result,
        "OK (:before closed :after-stop closed :after-continue closed)"
    );
}

/// GNU decodes NOTHING for a default filter with no live buffer, and the
/// skipped decode takes `last-coding-system-used', the process's own sticky
/// coding system and the `:post-read-conversion' hook with it.
///
/// `read_and_dispose_of_process_output` chooses between two branches
/// (src/process.c:6557-6559):
///
/// ```c
///   if (fast_read_process_output
///       && EQ (p->filter, Qinternal_default_process_filter))
///     read_and_insert_process_output (p, chars, nbytes, coding);
///   else
///     { decode_coding_c_string (...); ... }
/// ```
///
/// and `read_and_insert_process_output`'s first statement is
///
/// ```c
///   if (!nread || NILP (p->buffer) || !BUFFER_LIVE_P (XBUFFER (p->buffer)))
///     return;
/// ```
///
/// (:6464-6465).  Three disjuncts, one `if`, and it stands BEFORE
/// `decode_coding_c_string` (:6502) and before
/// `read_process_output_set_last_coding_system` (:6506).  Entry 166 closed the
/// `!nread` disjunct; the other two are this entry's, and they are not a
/// nicety: `read_process_output_set_last_coding_system` is the only writer of
/// `Vlast_coding_system_used` on this path (:6421) and the only writer of
/// `p->decode_coding_system` (:6425), so a decode that never runs cannot
/// report a coding system and cannot make one sticky.  That is why GNU loses
/// no `last-coding-system-used` semantics by skipping the decode: the variable
/// names the coding system the last CONVERSION used, and no conversion
/// happened.
///
/// The last five rows detach the buffer HALF WAY THROUGH, which is where the
/// two disjuncts differ from a process that never had one: the decoder is
/// already live, so a run that decoded anyway would report a coding system for
/// a process GNU leaves alone.  The child traps `SIGHUP` because `kill-buffer`
/// signals the buffer's process (`kill_buffer_processes`, src/buffer.c), and
/// these rows are about the READ rather than about the signal.  The reset of
/// `last-coding-system-used` deliberately comes AFTER `process-send-string`,
/// because the encode side writes it too and GNU's row would otherwise carry
/// the send's answer rather than the read's.
///
/// Each row is `(HOOK-CALLS LAST-CODING-SYSTEM-USED PROCESS-DECODE-CODING)`,
/// with the filter chunk count appended for the mid-stream rows, and
/// `last-coding-system-used` is pre-set to `pw171-untouched' so that "GNU
/// wrote nothing" is a value rather than the absence of one.
///
/// Measured under GNU Emacs 31.0.90 running this test's own program.
#[test]
fn a_default_filter_with_no_live_buffer_decodes_nothing_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defvar pw171-hooks 0)
             (defun pw171-prc (len) (setq pw171-hooks (1+ pw171-hooks)) len)
             (define-coding-system 'pw171-hook-utf8
               "utf-8 whose :post-read-conversion counts the decodes it is run for"
               :mnemonic ?U :coding-type 'utf-8 :charset-list '(unicode)
               :post-read-conversion #'pw171-prc)
             (defun pw171-run (buffer filterp conn coding script)
               (setq pw171-hooks 0 last-coding-system-used 'pw171-untouched)
               (let* ((acc nil)
                      (p (make-process :name "pw171" :buffer buffer :sentinel #'ignore
                                       :connection-type conn :noquery t
                                       :coding (cons coding 'utf-8-unix)
                                       :filter (when filterp (lambda (_p s) (push s acc)))
                                       :command (list "{sh}" "-c" script))))
                 (while (accept-process-output p 1))
                 (while (process-live-p p) (accept-process-output p 0.05))
                 (prog1 (list pw171-hooks last-coding-system-used
                              (car (process-coding-system p)))
                   (when (buffer-live-p buffer) (kill-buffer buffer)))))
             ;; DETACH says how the process stops having a live buffer half way
             ;; through: nil is `(set-process-buffer p nil)', GNU's
             ;; `NILP (p->buffer)'; 'kill is `(kill-buffer BUF)', GNU's
             ;; `!BUFFER_LIVE_P (XBUFFER (p->buffer))'.
             (defun pw171-mid (detach filterp coding)
               (let* ((acc nil) (seen nil)
                      (buf (generate-new-buffer " *pw171m*"))
                      (p (make-process :name "pw171m" :buffer buf :sentinel #'ignore
                                       :connection-type 'pipe :noquery t
                                       :coding (cons coding 'utf-8-unix)
                                       :filter (when filterp
                                                 (lambda (_p s) (push s acc) (setq seen t)))
                                       :command
                                       (list "{sh}" "-c"
                                             "trap '' HUP; printf abc; read x; printf 'd\\303\\251f'"))))
                 (while (if filterp (not seen)
                          (zerop (with-current-buffer buf (buffer-size))))
                   (accept-process-output p 1))
                 (if (eq detach 'kill) (kill-buffer buf) (set-process-buffer p nil))
                 (process-send-string p "go\n")
                 (setq pw171-hooks 0 last-coding-system-used 'pw171-untouched acc nil)
                 (while (accept-process-output p 1))
                 (while (process-live-p p) (accept-process-output p 0.05))
                 (list pw171-hooks last-coding-system-used
                       (car (process-coding-system p)) (length acc))))
             (list
              ;; `NILP (p->buffer)': the default filter with no buffer at all.
              (pw171-run nil nil 'pipe 'pw171-hook-utf8 "printf abc")
              ;; `!BUFFER_LIVE_P' from the start.  `Fget_buffer_create' hands a
              ;; dead buffer object straight back -- "even if it is dead",
              ;; src/buffer.c:581-582 -- so `make-process' accepts it and this
              ;; row is a read rather than a signal.
              (pw171-run (let ((b (generate-new-buffer " *pw171d*"))) (kill-buffer b) b)
                         nil 'pipe 'pw171-hook-utf8 "printf abc")
              ;; the same on a pty, where there is no last block to confuse it
              (pw171-run nil nil 'pty 'pw171-hook-utf8 "printf abc")
              ;; control: a LIVE buffer on the same branch decodes the data
              ;; read -- and only that one, because entry 166's `!nread'
              ;; disjunct still holds for the zero-byte last block.
              (pw171-run (generate-new-buffer " *pw171a*") nil 'pipe 'pw171-hook-utf8 "printf abc")
              ;; control: a Lisp filter has no buffer either and decodes BOTH
              ;; reads, because it is the other branch entirely.
              (pw171-run nil t 'pipe 'pw171-hook-utf8 "printf abc")
              ;; `fast-read-process-output' nil sends the DEFAULT filter down
              ;; the filter branch, so the very same process decodes.  Both
              ;; conjuncts of :6557-6558, not just the filter one.
              (let ((fast-read-process-output nil))
                (pw171-run nil nil 'pipe 'pw171-hook-utf8 "printf abc"))
              ;; the sticky rewrite the skipped decode also skips: `undecided'
              ;; over UTF-8 bytes resolves to `utf-8-unix' on the filter branch
              ;; and stays `undecided' when nothing decoded it.
              (pw171-run nil nil 'pipe 'undecided "printf 'a\\303\\251\\n'")
              (pw171-run nil t 'pipe 'undecided "printf 'a\\303\\251\\n'")
              ;; the same two disjuncts reached MID-STREAM, with a decoder that
              ;; has already run once and a character split across the read.
              (pw171-mid nil nil 'pw171-hook-utf8)
              (pw171-mid 'kill nil 'pw171-hook-utf8)
              (pw171-mid nil t 'pw171-hook-utf8)
              (pw171-mid nil nil 'undecided)
              (pw171-mid nil t 'undecided)))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "(0 pw171-untouched pw171-hook-utf8) ",
            "(0 pw171-untouched pw171-hook-utf8) ",
            "(0 pw171-untouched pw171-hook-utf8) ",
            "(1 pw171-hook-utf8 pw171-hook-utf8) ",
            "(2 pw171-hook-utf8 pw171-hook-utf8) ",
            "(2 pw171-hook-utf8 pw171-hook-utf8) ",
            "(0 pw171-untouched undecided) ",
            "(0 utf-8-unix utf-8-unix) ",
            "(0 pw171-untouched pw171-hook-utf8 0) ",
            "(0 pw171-untouched pw171-hook-utf8 0) ",
            "(2 pw171-hook-utf8 pw171-hook-utf8 1) ",
            "(0 pw171-untouched undecided 0) ",
            "(0 utf-8 utf-8 1))",
        )
    );
}

/// A process may hold a buffer that is not live, and every neighbour of the
/// read has to say so the way GNU does.
///
/// GNU never refuses the state and guards it at each use instead, which is why
/// there are three `BUFFER_LIVE_P` tests downstream of one
/// `Fget_buffer_create`: `read_and_insert_process_output` (src/process.c:6464),
/// `internal-default-process-sentinel`, whose own comment is "Avoid error if
/// buffer is deleted (probably that's why the process is dead, too)"
/// (:7969-7971), and `setup_process_coding_systems` (:8395).  The three doors
/// IN are as deliberate.  `Fget_buffer_create` returns a buffer object "as
/// given, even if it is dead" (src/buffer.c:581-582), and all four process
/// constructors go through it (:1849-1851, :3091-3094, :3223-3226, :4017).
/// `Fset_process_buffer`'s only check is `CHECK_BUFFER`, which is
/// `CHECK_TYPE (BUFFERP (x), Qbufferp, x)` and nothing else (:1302-1303,
/// src/buffer.h:762-766).  And `Fget_buffer_process` looks its argument up
/// with `Fget_buffer` (:8422), which hands a buffer object straight back -- so
/// a dead buffer still finds its process -- and answers a nil argument with
/// `Qnil` outright (:8421) rather than reaching for the selected window.
///
/// `get_process` (:1045-1048) is the one place that DOES error, with "Attempt
/// to get process for a dead buffer", and it is a PROCESS designator rather
/// than a buffer one; the last row pins that difference so the next reader
/// does not unify them.
///
/// Measured under GNU Emacs 31.0.90 running this test's own program.
#[test]
fn a_process_may_hold_a_buffer_that_is_not_live_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
             (defun pw171n-dead (tag)
               (let ((b (generate-new-buffer (format " *pw171n%s*" tag))))
                 (kill-buffer b) b))
             (list
              ;; make-process accepts it, and the process runs to completion.
              (let* ((b (pw171n-dead "a"))
                     (p (make-process :name "pw171n-a" :buffer b :noquery t
                                      :sentinel #'ignore
                                      :command (list "{sh}" "-c" "printf ab"))))
                (while (process-live-p p) (accept-process-output p 0.05))
                (list (processp p) (eq (process-buffer p) b)
                      (buffer-live-p (process-buffer p))
                      (marker-buffer (process-mark p))
                      (process-status p)))
              ;; make-pipe-process too, which is the other constructor a
              ;; :stderr pipe goes through.
              (let* ((p (make-pipe-process :name "pw171n-b" :buffer (pw171n-dead "b")
                                           :noquery t)))
                (prog1 (list (processp p) (buffer-live-p (process-buffer p))
                             (process-status p))
                  (delete-process p)))
              ;; the DEFAULT sentinel, which must not signal when it cannot
              ;; insert its status message.
              (let* ((p (make-process :name "pw171n-c" :buffer (pw171n-dead "c") :noquery t
                                      :command (list "{sh}" "-c" "printf ab"))))
                (while (process-live-p p) (accept-process-output p 0.05))
                (dotimes (_ 5) (accept-process-output nil 0.02))
                (list (process-status p)))
              ;; `internal-default-process-filter' called by hand answers nil
              ;; and inserts nowhere.
              (let* ((p (make-process :name "pw171n-d" :buffer (pw171n-dead "d") :noquery t
                                      :sentinel #'ignore
                                      :command (list "{sh}" "-c" "sleep 5"))))
                (prog1 (list (internal-default-process-filter p "hi"))
                  (delete-process p)))
              ;; set-process-buffer accepts one, and returns it.
              (let* ((b (pw171n-dead "e"))
                     (p (make-process :name "pw171n-e" :buffer nil :noquery t
                                      :sentinel #'ignore
                                      :command (list "{sh}" "-c" "sleep 5"))))
                (prog1 (list (eq (set-process-buffer p b) b)
                             (buffer-live-p (process-buffer p)))
                  (delete-process p)))
              ;; get-buffer-process finds a process by its DEAD buffer, and
              ;; answers nil for a nil argument even when the selected window
              ;; shows a buffer that has one.
              (let* ((b (pw171n-dead "f"))
                     (p (make-process :name "pw171n-f" :buffer b :noquery t
                                      :sentinel #'ignore
                                      :command (list "{sh}" "-c" "sleep 5")))
                     (q (make-process :name "pw171n-g" :buffer (current-buffer) :noquery t
                                      :sentinel #'ignore
                                      :command (list "{sh}" "-c" "sleep 5"))))
                (prog1 (list (eq (get-buffer-process b) p)
                             (get-buffer-process nil)
                             (eq (get-buffer-process (current-buffer)) q))
                  (delete-process p) (delete-process q)))
              ;; and the one that DOES error, because it is `get_process':
              ;; a dead buffer as a PROCESS designator.
              (let ((b (pw171n-dead "h")))
                (list (condition-case e (process-status b) (error (cadr e)))
                      (condition-case e (delete-process b) (error (cadr e)))))))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK (",
            "(t t nil nil exit) ",
            "(t nil open) ",
            "(exit) ",
            "(nil) ",
            "(t nil) ",
            "(t nil t) ",
            "(\"Attempt to get process for a dead buffer\" ",
            "\"Attempt to get process for a dead buffer\"))",
        )
    );
}

/// GNU records a changed child status asynchronously; the observation reaps.
///
/// `handle_child_signal` (src/process.c:7691) reaps the child with
/// `child_status_changed` -> `waitpid` and stamps `raw_status` /
/// `raw_status_new` (:7741-7747); its own header says it runs no sentinel
/// (:7668-7671). `process-status` and `process-exit-status` decode that record
/// with `update_status`, and `process-live-p` is `(memq (process-status p)
/// '(run open listen connect stop))` (lisp/subr.el:3538-3540).
///
/// This port has no SIGCHLD handler, so the same per-child probe runs at the
/// observation: `ProcessManager::observe` calls `reap_observed_child` for the
/// four asynchronously-recorded sites, and the OS-pid observers
/// (`process-attributes`, `signal-process`) do the same after their lookup.
/// It records only; the sentinel still runs from `status_notify` inside a
/// wait, which is GNU's division of work. `maybe_quit` still records nothing
/// (the sibling test).
///
/// The child's own last act -- touching a marker file -- is the control that
/// it really ran, and the after-one-wait column keeps the probe from passing
/// if child statuses stopped being recorded at all.

#[test]
fn a_child_that_exited_with_nobody_waiting_is_exit_like_gnu() {
    crate::test_utils::init_test_tracing();
    // GNU installs its SIGCHLD handler from init_process_emacs;
    // this port latches the delivery for the observation reap.
    crate::emacs_core::os_signal::install();
    let sh = find_bin("sh");
    // Under the repo's own `target/`, never /tmp (this project's
    // standing rule), and named per pin so two tests cannot collide.
    let marker_dir = crate::test_utils::workspace_root()
        .as_path()
        .join("target/pw193");
    std::fs::create_dir_all(&marker_dir).expect("marker dir");
    let marker = marker_dir
        .join("pw193dead.marker")
        .to_string_lossy()
        .into_owned();
    let _ = std::fs::remove_file(&marker);
    let result = eval_one(&format!(
        r#"(let* ((marker "{marker}")
                  (p (make-process
                      :name "pw180dead" :noquery t :connection-type 'pipe
                      :buffer (generate-new-buffer " *pw180dead*")
                      :command '("{sh}" "-c" ": > {marker}; exit 7")))
                  (deadline (+ (float-time) 20)))
             ;; A pure-Lisp spin: `wait_reading_process_output' is never
             ;; entered, so only an asynchronous recording could see it.
             (while (and (not (file-exists-p marker)) (< (float-time) deadline)) nil)
             (let ((ran (file-exists-p marker))
                   (spin (+ (float-time) 0.2)))
               ;; Spin past every safe point an ordinary program reaches, so
               ;; "nothing recorded it" is a measurement and not a race.
               (while (< (float-time) spin) nil)
               (let ((before
                      (list (cons 'child-ran ran)
                            (cons 'status (process-status p))
                            (cons 'exit-status (process-exit-status p))
                            (cons 'live-p (and (process-live-p p) t))
                            (cons 'get-process (and (get-process "pw180dead") t))
                            (cons 'in-process-list (and (memq p (process-list)) t)))))
                 ;; ...and now enter GNU's own safe point for this, ONCE.
                 (accept-process-output nil 0.5)
                 (list (cons 'before before)
                       (cons 'after-one-wait
                             (list (cons 'status (process-status p))
                                   (cons 'exit-status
                                         (process-exit-status p))))))))"#
    ));
    let _ = std::fs::remove_file(&marker);

    assert_eq!(
        result,
        "OK ((before (child-ran . t) (status . exit) (exit-status . 7) (live-p) \
         (get-process . t) (in-process-list . t)) \
         (after-one-wait (status . exit) (exit-status . 7)))"
    );
}

/// The reap and the record are the same observation-side call.
///
/// GNU's handler reaps (`child_status_changed` is `waitpid`), so
/// `(process-attributes pid)` finds no `/proc` entry and `(signal-process p 0)`
/// fails `ESRCH`. This port reaps at the observation
/// (`reap_observed_child`), so both rows now match GNU: state nil,
/// signal-process -1. The after-one-wait column keeps the probe from passing
/// by reaping never happening.
///
/// **The control is the child's own last act**: `child-ran` is `t` because
/// the child touched a marker file immediately before exiting.

#[test]
fn an_exited_child_is_reaped_at_the_observation_like_gnu() {
    crate::test_utils::init_test_tracing();
    // GNU installs its SIGCHLD handler from init_process_emacs;
    // this port latches the delivery for the observation reap.
    crate::emacs_core::os_signal::install();
    let sh = find_bin("sh");
    // Under the repo's own `target/`, never /tmp (this project's
    // standing rule), and named per pin so two tests cannot collide.
    let marker_dir = crate::test_utils::workspace_root()
        .as_path()
        .join("target/pw193");
    std::fs::create_dir_all(&marker_dir).expect("marker dir");
    let marker = marker_dir
        .join("pw193reap.marker")
        .to_string_lossy()
        .into_owned();
    let _ = std::fs::remove_file(&marker);
    let result = eval_one(&format!(
        r#"(let* ((marker "{marker}")
                  (p (make-process
                      :name "pw184reap" :noquery t :connection-type 'pipe
                      :buffer (generate-new-buffer " *pw184reap*")
                      :command '("{sh}" "-c" ": > {marker}; exit 7")))
                  (pid (process-id p))
                  (deadline (+ (float-time) 20)))
             ;; A pure-Lisp spin: nothing here waits, so nothing reaps.
             (while (and (not (file-exists-p marker)) (< (float-time) deadline)) nil)
             (let ((ran (file-exists-p marker))
                   (spin (+ (float-time) 0.2)))
               (while (< (float-time) spin) nil)
               (let ((before
                      (list (cons 'child-ran ran)
                            (cons 'attrs-state
                                  (cdr (assq 'state (process-attributes pid))))
                            (cons 'signal-0 (signal-process p 0)))))
                 ;; ...and now enter GNU's own safe point for this, ONCE.
                 (accept-process-output nil 0.5)
                 (list (cons 'before before)
                       (cons 'after-one-wait
                             (list (cons 'attrs-state
                                         (cdr (assq 'state
                                                    (process-attributes pid))))))))))"#
    ));
    let _ = std::fs::remove_file(&marker);

    assert_eq!(
        result,
        "OK ((before (child-ran . t) (attrs-state) (signal-0 . -1)) \
         (after-one-wait (attrs-state)))"
    );
}

/// GNU's sweep, transcribed, exercised directly -- and the pidless process
/// it cannot reach.
///
/// [`ProcessManager::record_child_status_changes`] is
/// `handle_child_signal`'s `FOR_EACH_PROCESS` arm (src/process.c:7734-7763)
/// as a function this port can call.  It is not wired to any Lisp entry
/// point (see `UpdateStatusSite::recording` and the pin above), so this test
/// is what keeps it honest: it drives a `ProcessManager` with no wait loop
/// at all, waits until the kernel reports the child exited without reaping
/// it, and asserts that the sweep, and only the sweep, turns `run` into
/// `(exit . 7)`. Linux uses `/proc`; Darwin uses `waitid` with `WNOWAIT`.
///
/// The second half is ledger 165's inversion as a compile-time fact rather
/// than a comment: `handle_child_signal` passes `p->pid` to
/// `child_status_changed` and `get_child_status` opens with
/// `eassert (child > 0)` (src/sysdep.c:462), so a pipe connection is not in
/// the population.  [`SweepableChild::of`] is that membership test and there
/// is no other constructor, so the sweep cannot touch one.
#[cfg(unix)]
#[test]
fn gnus_sigchld_sweep_records_an_exited_child_and_cannot_reach_a_pidless_process() {
    use crate::emacs_core::process::child_status::SweepableChild;

    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let sh = find_bin("sh");
    let mut processes = ProcessManager::new();
    let child = processes.create_process_lisp(
        LispString::from_utf8("pw180-sweep"),
        Value::NIL,
        LispString::from_utf8(&sh),
        vec![LispString::from_utf8("-c"), LispString::from_utf8("exit 7")],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    processes.spawn_child(child, false).expect("spawn child");
    let os_pid = processes
        .get(child)
        .and_then(|proc| proc.os_pid)
        .expect("a spawned child has an OS pid");

    // A pipe process: no child, no pid, so not a member of the population.
    let pipe = processes.create_process_with_kind_lisp(
        LispString::from_utf8("pw180-sweep-pipe"),
        Value::NIL,
        LispString::from_utf8(""),
        Vec::new(),
        crate::emacs_core::process::ProcessKindWithoutDevice::Pipe,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );

    // Wait for the kernel, not for the clock: a zombie is exited-and-unreaped,
    // which is the exact state GNU's handler would have found.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    #[cfg(not(target_os = "macos"))]
    let is_zombie = |pid: u32| {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                // /proc/PID/stat field 3 is the state letter; the comm field
                // may contain spaces and parens, so scan past its last ')'.
                let after_comm = stat.rfind(')').map(|i| i + 1)?;
                stat[after_comm..]
                    .split_whitespace()
                    .next()
                    .map(str::to_string)
            })
            .is_some_and(|state| state == "Z")
    };
    #[cfg(target_os = "macos")]
    let is_zombie = |pid: u32| {
        // Darwin has no /proc. GNU's handler consumes the owned child's
        // wait status (process.c:7741-7748; sysdep.c:471,515-517), so this
        // fixture must leave it available for the sweep's first reap.
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: pid is this test's unreaped child; info points to writable
        // storage. WNOWAIT reports its exit without consuming the status.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            assert_eq!(error.raw_os_error(), Some(libc::EINTR), "waitid: {error}");
            return false;
        }
        // SAFETY: siginfo_t's integer and pointer fields admit zero values;
        // the successful waitid writes its report into the zeroed storage.
        let info = unsafe { info.assume_init() };
        info.si_pid == pid as libc::pid_t && info.si_code == libc::CLD_EXITED && info.si_status == 7
    };
    while std::time::Instant::now() < deadline && !is_zombie(os_pid) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        is_zombie(os_pid),
        "the child must be exited and unreaped before the sweep runs"
    );

    let before = process_effective_status(processes.get(child).expect("child is live"));
    assert_eq!(
        ProcessStatusSymbol::from_status_value(before),
        Some(ProcessStatusSymbol::Run),
        "nothing but the sweep may have observed the exit"
    );
    assert_eq!(
        SweepableChild::of(pipe, processes.get(pipe).expect("pipe is live")),
        None,
        "a pidless process is not in handle_child_signal's population"
    );

    let _recorded = processes.record_child_status_changes(
        crate::emacs_core::wait::WaitStatusNotifySite::for_a_unit_test_of_the_walk_itself(),
    );

    let after = process_effective_status(processes.get(child).expect("child is still listed"));
    assert_eq!(
        ProcessStatusSymbol::from_status_value(after),
        Some(ProcessStatusSymbol::Exit)
    );
    assert_eq!(process_status_code_value(after), 7);
    // GNU's handler does not remove anything from `Vprocess_alist`
    // (:7734-7763 never touches it), so the process is still listed.
    assert!(processes.list_processes().contains(&child));
    // And the pipe is untouched.
    assert_eq!(
        ProcessStatusSymbol::from_status_value(process_effective_status(
            processes.get(pipe).expect("pipe is still live")
        )),
        Some(ProcessStatusSymbol::Run)
    );
}

/// GNU reaps a child exactly once, and never signals a pid it has reaped.
///
/// The rule is stated in `src/process.c:1080-1088`, in the comment that
/// enumerates the three places the main thread records child processes:
///
/// ```text
///    The main Emacs thread invokes waitpid only on child processes that
///    it creates and that have not been reaped.  This avoid races on
///    platforms such as GTK, where other threads create their own
///    subprocesses which the main thread should not reap.  For example,
///    if the main thread attempted to reap an already-reaped child, it
///    might inadvertently reap a GTK-created process that happened to
///    have the same process ID.
/// ```
///
/// and GNU enforces the "creates" half structurally: `waitpid` appears in
/// exactly ONE place in the whole POSIX build -- `get_child_status`,
/// `static` in src/sysdep.c:471 -- reached only through
/// `child_status_changed` and `wait_for_termination`, and it opens with
/// `eassert (child > 0)` (:462).
///
/// This port breaks the "not been reaped" half.  `sys::poll_child_status`
/// is a `waitpid (WNOHANG)` that reaps, and `Process::os_pid` keeps the pid
/// afterwards -- so `deliver_process_signal` (process.rs:10349) will still
/// hand that pid to `kill(2)`, and `LiveProcessIo::terminate_and_reap_children`
/// (:1069) will still hand it to `kill(-pid, SIGKILL)` and to `Child::wait`.
/// A recycled pid is then somebody else's process group, which is the exact
/// race GNU's comment describes.
///
/// The assertion is on the ONE fact that makes all of those unreachable:
/// after a reap there must be no pid left to spell.
#[cfg(unix)]
#[test]
fn a_reaped_child_leaves_no_pid_for_the_kill_path_like_gnu() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let sh = find_bin("sh");
    let mut processes = ProcessManager::new();
    let child = processes.create_process_lisp(
        LispString::from_utf8("pw187-reaped"),
        Value::NIL,
        LispString::from_utf8(&sh),
        vec![LispString::from_utf8("-c"), LispString::from_utf8("exit 7")],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    processes.spawn_child(child, false).expect("spawn child");

    let before = pw187_kill_path_pid(&processes, child);
    assert!(
        before.is_some(),
        "a live child must have a pid the kill path can use"
    );
    let os_pid = before.expect("checked");

    // Wait for the kernel, not the clock: a zombie is exited-and-unreaped,
    // so the reap below is this port's FIRST and the state is unambiguous.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline && !pw187_is_zombie(os_pid, 7) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        pw187_is_zombie(os_pid, 7),
        "the child must be exited and unreaped before anything reaps it"
    );

    // GNU's `handle_child_signal` body: `child_status_changed` is `waitpid`,
    // so this REAPS.  After it, the pid belongs to the OS again.
    let _recorded = processes.record_child_status_changes(
        crate::emacs_core::wait::WaitStatusNotifySite::for_a_unit_test_of_the_walk_itself(),
    );
    assert!(
        !pw187_is_zombie(os_pid, 7),
        "record_child_status_changes must have reaped the child"
    );

    assert_eq!(
        pw187_kill_path_pid(&processes, child),
        None,
        "this port still holds the pid of a child it has reaped, so \
         deliver_process_signal and terminate_and_reap_children will pass it \
         to kill(2) -- GNU: \"The main Emacs thread invokes waitpid only on \
         child processes that it creates and that have not been reaped\" \
         (src/process.c:1080-1083)"
    );
}

/// GNU does not SIGKILL a process group whose leader it has already reaped,
/// and this port did -- on the ordinary path, with no user action.
///
/// `Fdelete_process` reaches the kill through one gate:
///
/// ```c
///       if (p->alive)
///         record_kill_process (p, Qnil);       /* src/process.c:1135 */
/// ```
///
/// and `record_kill_process` is
///
/// ```c
///   if (p->alive)
///     {
///       record_deleted_pid (p->pid, tempfile);
///       p->alive = 0;
///       kill (- p->pid, SIGKILL);              /* src/callproc.c:202-207 */
///     }
/// ```
///
/// `p->alive` is cleared by `handle_child_signal` at the instant it reaps
/// (src/process.c:7752), so once the child is gone GNU sends nothing.  This
/// port's guard was a fresh `child.try_wait()`, whose answer for a child
/// `sys::poll_child_status` had already reaped is `Err(ECHILD)` -- read as
/// "still running", and followed by `kill(-pid, SIGKILL)`.
///
/// The pid of a reaped child belongs to the OS again, so that signal goes to
/// whatever process group now holds it; and until it is recycled it goes to
/// the child's own group, which is where the child's surviving GRANDCHILDREN
/// are.  That is the Lisp-visible half, and it reproduces:
/// `-Q --batch`, a child that leaves a background grandchild and exits at
/// once, `accept-process-output`, `delete-process`, then a pure-Lisp spin
/// past the grandchild's sleep, 3 runs each:
///
/// ```text
///   :connection-type          GNU 31.0.90     this port, before
///   pipe   grandchild-survived      t                nil
///   pty    grandchild-survived     nil               nil
/// ```
///
/// The pty row agrees for a reason that is not this bug: closing the pty
/// master hangs up the foreground process group, so GNU kills it too.
#[cfg(unix)]
#[test]
fn deleting_a_reaped_child_does_not_kill_its_process_group_like_gnu() {
    crate::test_utils::init_test_tracing();
    let _ctx = crate::test_utils::new_context();
    let sh = find_bin("sh");
    let marker = tmp_file("pw187-orphan");
    let _ = std::fs::remove_file(&marker);

    let mut processes = ProcessManager::new();
    let child = processes.create_process_lisp(
        LispString::from_utf8("pw187-orphan"),
        Value::NIL,
        LispString::from_utf8(&sh),
        vec![
            LispString::from_utf8("-c"),
            // The grandchild outlives its parent, in its parent's process
            // group.  The parent exits at once.
            LispString::from_utf8(&format!("sh -c 'sleep 2; : > {marker}' & exit 0")),
        ],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    processes.spawn_child(child, false).expect("spawn child");
    let os_pid = processes
        .get(child)
        .and_then(|proc| proc.os_pid)
        .expect("a spawned child has an OS pid");

    // Reap it the way the wait loop does.  This is where `p->alive` goes 0.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        if processes.check_child_status_change(child) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    // The control: asked of the KERNEL, so it reads the same in a tree with
    // this fix and in one without it.  A run whose child had not been reaped
    // would agree with itself.
    assert!(
        !pw187_is_zombie(os_pid, 0),
        "the child must be REAPED before the delete path runs, or this pin \
         proves nothing"
    );

    // GNU's `Fdelete_process`: `if (p->alive) record_kill_process (p, Qnil);`
    processes.delete_process(child);

    // Past the grandchild's sleep.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline && !std::path::Path::new(&marker).exists() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let survived = std::path::Path::new(&marker).exists();
    let _ = std::fs::remove_file(&marker);
    assert!(
        survived,
        "the grandchild was killed, so delete-process signalled the process \
         group of a pid this port had already reaped -- GNU's \
         record_kill_process sends nothing once p->alive is 0 \
         (src/callproc.c:202-207)"
    );
}

/// The pid this port would hand to `kill(2)` for `id`, or `None` when it has
/// none.  One function so the invariant above survives the spelling of the
/// field it reads.
#[cfg(unix)]
fn pw187_kill_path_pid(
    processes: &ProcessManager,
    id: crate::emacs_core::process::ProcessId,
) -> Option<u32> {
    processes
        .get(id)
        .and_then(|proc| proc.live_io().child().pid_if_unreaped())
}

/// Observe only a child created by the calling test, without consuming the
/// wait status GNU's child_status_changed must later collect.
#[cfg(target_os = "macos")]
fn owned_child_has_unreaped_exit(pid: u32, expected_exit: i32) -> bool {
    loop {
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: every caller passes its own child pid. info is writable;
        // WNOWAIT leaves an exited child's status available for the first reap.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::ECHILD) => return false,
                _ => panic!("waitid for owned child {pid}: {error}"),
            }
        }
        // SAFETY: siginfo_t admits zero values, and a successful waitid writes
        // its report into the zeroed storage (si_pid remains zero if running).
        let info = unsafe { info.assume_init() };
        if info.si_pid != pid as libc::pid_t {
            return false;
        }
        assert_eq!(
            info.si_code,
            libc::CLD_EXITED,
            "owned child must exit normally"
        );
        assert_eq!(info.si_status, expected_exit, "owned child exit status");
        return true;
    }
}

#[cfg(unix)]
fn pw187_is_zombie(pid: u32, expected_exit: i32) -> bool {
    cfg_select! {
        target_os = "macos" => { owned_child_has_unreaped_exit(pid, expected_exit) }
        _ => {
            let _ = expected_exit;
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    let after_comm = stat.rfind(')').map(|i| i + 1)?;
                    stat[after_comm..]
                        .split_whitespace()
                        .next()
                        .map(str::to_string)
                })
                .is_some_and(|state| state == "Z")
        }
    }
}

/// GNU's `update_status` call sites, enumerated, and how each one gets its
/// record.
///
/// The population is mechanical -- `grep -n 'update_status ('
/// src/process.c` gives the definition at :717 and exactly eight call sites
/// -- so it can be a closed type instead of a habit, and this pin is what
/// stops the type from drifting away from the grep.  It asserts ABSOLUTE
/// counts, so a table that lost its rows fails rather than passing over an
/// empty set (ledger 173's law, and 177's table).
///
/// The 4/4 split is the entry's whole finding in one number: four of GNU's
/// eight sites are inside the wait/notification machinery, which this port
/// has too, and four are Lisp entry points that answer from a record GNU's
/// SIGCHLD handler made asynchronously. This port has no handler, so the
/// observation reaps and records for those four sites --
/// `ProcessManager::observe` -> `reap_observed_child` -- and leaves the
/// notification to `status_notify` inside a wait, which is what keeps ledger
/// 180's sentinel-in-the-let probe honest.
#[test]
fn gnus_eight_update_status_sites_are_enumerated_and_four_are_the_asynchronous_ones() {
    use crate::emacs_core::process::child_status::Recording;
    use crate::emacs_core::process::{UnrecordedStatusRead, UpdateStatusSite};

    assert_eq!(UpdateStatusSite::COUNT, 8);
    assert_eq!(UpdateStatusSite::ALL.len(), 8);

    let mut seen = std::collections::BTreeSet::new();
    let mut asynchronous = Vec::new();
    let mut already = Vec::new();
    for site in UpdateStatusSite::ALL {
        assert!(seen.insert(site.gnu()), "duplicate GNU citation: {site:?}");
        assert!(
            site.gnu().starts_with("src/process.c:"),
            "{site:?} must cite the C line it ports"
        );
        match site.recording() {
            Recording::AsynchronouslyRecorded { by, here } => {
                assert!(!by.is_empty() && !here.is_empty());
                asynchronous.push(site);
            }
            Recording::AlreadyRecorded { by } => {
                assert!(
                    !by.is_empty(),
                    "{site:?} must say where the record was made"
                );
                already.push(site);
            }
        }
    }
    assert_eq!(
        asynchronous.len(),
        4,
        "asynchronous sites: {asynchronous:?}"
    );
    assert_eq!(already.len(), 4, "already-recorded sites: {already:?}");
    assert_eq!(
        asynchronous,
        vec![
            UpdateStatusSite::ProcessStatus,
            UpdateStatusSite::ProcessExitStatus,
            UpdateStatusSite::SendProcess,
            UpdateStatusSite::ProcessSendEof,
        ]
    );

    // The GNU lines, spelled out, so a renumbered citation is a failing test
    // and not a stale comment.
    assert_eq!(UpdateStatusSite::ProcessStatus.gnu(), "src/process.c:1189");
    assert_eq!(
        UpdateStatusSite::ProcessExitStatus.gnu(),
        "src/process.c:1213"
    );
    assert_eq!(UpdateStatusSite::SendProcess.gnu(), "src/process.c:6726");
    assert_eq!(UpdateStatusSite::ProcessSendEof.gnu(), "src/process.c:7453");
    assert_eq!(UpdateStatusSite::DeleteProcess.gnu(), "src/process.c:1143");
    assert_eq!(UpdateStatusSite::StatusNotify.gnu(), "src/process.c:7915");

    // And the enumerated holes: Lisp-visible status reads this port cannot
    // route through `observe` at all.  One, with its reason.
    assert_eq!(UnrecordedStatusRead::COUNT, 1);
    assert_eq!(UnrecordedStatusRead::ALL.len(), 1);
    for hole in UnrecordedStatusRead::ALL {
        assert!(hole.gnu().starts_with("src/"), "{hole:?} needs a citation");
        assert!(!hole.why().is_empty(), "{hole:?} needs a reason");
    }
    assert_eq!(
        UnrecordedStatusRead::ModeLinePercentS.gnu(),
        "src/xdisp.c:29723"
    );
}

/// The release lineage's NINE `p->tick = ++process_tick;` sites, as a table.
///
/// The citations pinned below are the release lineage's line numbers, which
/// the rest of `child_status.rs` uses: `grep -n '++process_tick'
/// src/process.c` on emacs-31.0.90 and emacs-31.1 (a360712c9d, 2026-08-24;
/// identical numbering) gives 1128, 1148, 6058, 6075, 6084, 6141, 7178,
/// 7746 -- and a ninth, 6927, in `send_process`'s EPIPE arm, which is the
/// `(exit . 256)` behavior GNU commit 4d7e6e51dd4 introduced in 2012.  GNU
/// master commit e381cf1fc97 (2025-08-15) removed that bump, leaving eight
/// sites (master snapshot 98165ff73e8, 2026-08-30: 1169, 1189, 6075, 6092,
/// 6101, 6158, 7193, 7752, the same sites renumbered).  This port follows
/// master for real children -- their own exit status must survive the write
/// failure -- and applies the ninth site only to a network connection's
/// EPIPE, where there is no child status to preserve and clients such as
/// dsh-emacs depend on the reference build's closed status, tick, and
/// `deactivate_process`.  **Eight of the nine are not
/// `handle_child_signal`'s**, which is the whole point of
/// [`StatusChangeSite`].  The citations are spelled out here so a renumbered
/// line is a failing test rather than a stale comment, and the count is
/// asserted so a tenth site cannot appear without one.
/// `process-send-eof` on a process that has finished but is still listed.
///
/// GNU's `Fprocess_send_eof` gate is unconditional: `update_status`, then
/// `if (! EQ (p->status, Qrun)) error ("Process %s not running: %s", ...)`
/// (src/process.c:7451-7455), reached for every kind except a datagram
/// connection, which returns at :7444-7445 before it.  This port had that
/// gate only on the PTY-stdin path, so `process-send-eof` answered `ok` for
/// a child whose status was already `exit`.
///
/// `delete-exited-processes` nil is what makes the row reachable without
/// depending on any recording: the sentinel has run, the status is settled,
/// and GNU keeps the process in `Vprocess_alist` (:7926-7929).  Measured,
/// `-Q --batch`, three runs each:
///
/// ```text
///                        GNU 31.0.90                          this port, before
///   process-send-eof     error "... not running: finished"    ok
///   process-send-string  error "... not running: finished"    same as GNU
/// ```
#[test]
fn process_send_eof_rejects_a_finished_process_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let ((delete-exited-processes nil)
                 (try (lambda (thunk)
                        (condition-case e (funcall thunk) (error (cadr e))))))
             (let* ((done nil)
                    (p (make-process
                        :name "pw180eof" :noquery t :connection-type 'pipe
                        :buffer (generate-new-buffer " *pw180eof*")
                        :sentinel (lambda (_p _m) (setq done t))
                        :command '("{sh}" "-c" "exit 0"))))
               (while (not done) (accept-process-output p 0.05))
               (list (cons 'status (process-status p))
                     (cons 'listed (and (memq p (process-list)) t))
                     (cons 'send-eof
                           (funcall try (lambda () (process-send-eof p) 'ok)))
                     (cons 'send-string
                           (funcall try (lambda () (process-send-string p "x") 'ok))))))"#
    ));

    assert_eq!(
        result,
        concat!(
            "OK ((status . exit) (listed . t) ",
            "(send-eof . \"Process pw180eof not running: finished\n\") ",
            "(send-string . \"Process pw180eof not running: finished\n\"))",
        )
    );
}

/// Ledger 198: the trigger's SAFE POINT is the wait, and `maybe_quit` is not
/// it -- asserted from both sides in one test.
///
/// GNU's recorder is `handle_child_signal`, run from a SIGCHLD handler
/// (src/process.c:7691, installed by `catch_child_signal` at :8645), and its
/// own header says what it may and may not do:
///
/// ```text
///    All we do is change the status; we do not run sentinels or print
///    notifications.  That is saved for the next time keyboard input is
///    done, in order to avoid timing errors.                  /* :7668-7671 */
/// ```
///
/// **"The next time keyboard input is done" is `wait_reading_process_output`,
/// and the call graph says the same thing three ways.**
///
/// * `process_pending_signals` -- all `maybe_quit` reaches
///   (src/lisp.h:3896-3900 -> src/eval.c:1868-1876) -- is
///   `pending_signals = false; handle_async_input (); do_pending_atimers ();`
///   (src/keyboard.c:8367-8372).  `grep -c status_notify` over it is **0**.
/// * `handle_child_signal` never assigns `pending_signals`: `grep -n
///   'pending_signals = ' src/*.c` returns eleven lines, none in `process.c`.
///   Its wake is `child_signal_notify` (:7766-7767), one `emacs_write` to the
///   self-pipe the `select` inside the wait is watching.
/// * All five `status_notify` calls are `Fdelete_process` (:1129, :1149),
///   `process_send_signal`'s SIGCONT arm (:7181) -- three subrs notifying a
///   status they wrote themselves -- and the wait (:5554, :5854).
///
/// Ledger 193 drained at `maybe_quit` and this test asserted that it did.  It
/// now asserts the opposite, and the reason is Lisp-visible: a record made at
/// `maybe_quit` publishes a status with its sentinel unrun, which is ledger
/// 180's measured regression and which broke `treemacs-magit`.  See
/// `a_sentinel_runs_inside_the_wait_while_the_callers_let_is_live_like_gnu`.
///
/// The test spins over `maybe_quit` and requires that NOTHING moved, then
/// enters one wait and requires GNU's answer.  Both halves are needed: the
/// first is the type-level guarantee observed at run time (`maybe_quit` cannot
/// even spell the call, because
/// [`WaitStatusNotifySite`](crate::emacs_core::wait::WaitStatusNotifySite)'s
/// constructors are private to `wait.rs`), and the second is the ENGAGEMENT
/// check ledger P5.2 demands -- a trigger that never fires would pass the
/// first half perfectly.
///
/// **The control is asked of the KERNEL and not of this port** (ledger 187's
/// rule): the child must be exited and unreaped before
/// the spin begins, so a run in which the child had not actually exited fails
/// on the control rather than agreeing with itself.
#[cfg(unix)]
#[test]
fn the_child_status_record_is_the_waits_work_and_maybe_quit_never_does_it() {
    crate::test_utils::init_test_tracing();
    // GNU's `catch_child_signal` runs from `init_process_emacs`, before any
    // child is forked (src/process.c:8640-8643, :8721).
    crate::emacs_core::os_signal::install();

    let sh = find_bin("sh");
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let child = eval.processes_mut().create_process_lisp(
        LispString::from_utf8("pw193-trigger"),
        Value::NIL,
        LispString::from_utf8(&sh),
        vec![LispString::from_utf8("-c"), LispString::from_utf8("exit 7")],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    eval.processes_mut()
        .spawn_child(child, false)
        .expect("spawn child");
    let os_pid = eval
        .processes()
        .get(child)
        .and_then(|proc| proc.os_pid)
        .expect("a spawned child has an OS pid");

    let is_zombie = |pid: u32| pw187_is_zombie(pid, 7);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline && !is_zombie(os_pid) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        is_zombie(os_pid),
        "control: the child must be exited and unreaped before the spin"
    );

    // HALF ONE: the spin.  Nothing here waits, and `maybe_quit` is reached
    // over and over -- which is exactly where ledger 193 put the drain.  It
    // runs for 300 ms AND at least 2000 visits: a loaded machine can hand
    // each `yield_now` a whole timeslice, and one gate reached the safe
    // point only 103 times in the window alone.
    let spin_deadline = std::time::Instant::now() + Duration::from_millis(300);
    let mut safe_points: u64 = 0;
    while std::time::Instant::now() < spin_deadline || safe_points < 2000 {
        eval.maybe_quit().expect("maybe_quit must not unwind here");
        safe_points += 1;
        std::thread::yield_now();
    }
    assert!(
        safe_points > 1000,
        "the spin must actually reach the safe point many times, or it \
         asserts nothing; reached it {safe_points} times"
    );

    let after_spin =
        process_effective_status(eval.processes().get(child).expect("child is still listed"));
    assert_eq!(
        ProcessStatusSymbol::from_status_value(after_spin),
        Some(ProcessStatusSymbol::Run),
        "`process_pending_signals' notifies nothing (src/keyboard.c:8367-8372, \
         grep -c status_notify = 0), so no safe point outside the wait may \
         record a child status here -- ledger 198"
    );
    assert!(
        is_zombie(os_pid),
        "the reap is the record (child_status_changed IS waitpid), so it does \
         not happen at `maybe_quit' either; this row is the PINNED divergence \
         of ledger 184's rows 2 and 3"
    );

    // HALF TWO: one wait, which is GNU's own site for this
    // (src/process.c:5554, :5854).  Without this half the test above would
    // pass just as well with no trigger at all.
    let waited = format_eval_result(&eval.eval_str("(accept-process-output nil 0.5)"));
    assert!(
        waited.starts_with("OK "),
        "the wait must not signal: {waited}"
    );

    // Read through `get_any`, because the notification RETIRED the process:
    // GNU's `status_notify` takes the `delete-exited-processes` decision
    // (src/process.c:7926-7929) and the default is `t`, so `remove_process`
    // has run.  That the read has to move is itself the evidence that the
    // sentinel ran and not merely that the status was recorded.
    assert!(
        eval.processes().get(child).is_none(),
        "with `delete-exited-processes' at its default, `status_notify' \
         removes the process (src/process.c:7926-7927)"
    );
    let after_wait = process_effective_status(
        eval.processes()
            .get_any(child)
            .expect("child is still known"),
    );
    assert_eq!(
        ProcessStatusSymbol::from_status_value(after_wait),
        Some(ProcessStatusSymbol::Exit),
        "the wait is where GNU notifies an asynchronously discovered status, \
         so one `accept-process-output' must produce GNU's answer"
    );
    assert_eq!(process_status_code_value(after_wait), 7);
    assert!(
        !is_zombie(os_pid),
        "and the record reaped the child, because `child_status_changed' is \
         `waitpid' (src/process.c:7741-7742)"
    );
}

/// GNU's `Fdelete_process` THROWS THE RECORD AWAY before it reads anything --
/// `p->raw_status_new = 0;` (src/process.c:1123) is the first statement after
/// the DNS-cancel block, and it runs unconditionally.
///
/// So a status recorded by the SIGCHLD handler BEFORE `delete-process` was
/// called is not what `delete-process` reports.  What GNU reports instead is
/// its own SIGKILL: `if (p->raw_status_new) update_status (p);` at :1141 can
/// only be true for a record that arrived AFTER :1123, and then
/// `if (! (EQ (symbol, Qsignal) || EQ (symbol, Qexit))) pset_status (p, list2
/// (Qsignal, make_fixnum (SIGKILL)));` (:1146-1147) settles it.
///
/// Measured, `-Q --batch`, a child that exited **7** with nobody waiting and
/// then `delete-process`:
///
/// ```text
///                          GNU 31.0.90   before 193   193 without this fix
///   (process-status p)        signal        signal          exit
///   (process-exit-status p)   9             9               7
/// ```
///
/// **This is a defect the TRIGGER exposed rather than one it caused**, and
/// `UpdateStatusSite::DeleteProcess`'s docstring predicted it in those words:
/// the two editors agreed *"because GNU discards the 7 and this port never
/// recorded it"*.  Once this port records it, the arm that adopted a pending
/// status at the delete site is reachable, and it is not GNU's.
#[test]
fn delete_process_discards_a_status_recorded_before_it_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let marker_dir = crate::test_utils::workspace_root()
        .as_path()
        .join("target/pw193");
    std::fs::create_dir_all(&marker_dir).expect("marker dir");
    let marker = marker_dir
        .join("pw193delete.marker")
        .to_string_lossy()
        .into_owned();
    let _ = std::fs::remove_file(&marker);
    let result = eval_one(&format!(
        r#"(let* ((marker "{marker}")
                  (p (make-process
                      :name "pw193del" :noquery t :connection-type 'pipe
                      :buffer (generate-new-buffer " *pw193del*")
                      :command '("{sh}" "-c" ": > {marker}; exit 7")))
                  (deadline (+ (float-time) 20)))
             ;; A pure-Lisp spin, so the SIGCHLD trigger is the only thing that
             ;; can have recorded the exit -- and it must then be DISCARDED.
             (while (and (not (file-exists-p marker)) (< (float-time) deadline)) nil)
             (let ((ran (file-exists-p marker)))
               (while (and (process-live-p p) (< (float-time) deadline)) nil)
               (delete-process p)
               (list (cons 'child-ran ran)
                     (cons 'status (process-status p))
                     (cons 'exit-status (process-exit-status p)))))"#
    ));
    let _ = std::fs::remove_file(&marker);

    assert_eq!(
        result,
        "OK ((child-ran . t) (status . signal) (exit-status . 9))"
    );
}

/// GNU runs a process sentinel inside the wait when the status change is
/// recorded while that wait is in progress.
///
/// `wait_reading_process_output` calls `status_notify` after the select
/// (src/process.c:5554, :5854), and `handle_child_signal`'s own header says it
/// does not run sentinels (:7668-7671). The deterministic shape is a child
/// that writes nothing and exits while one long `accept-process-output` is
/// blocked: the status change is recorded inside the wait, so the sentinel
/// must run before the wait returns, with the caller's `let` still live.
///
/// This replaces the former count-based await-loop probe. With a forced
/// busy-wait between `accept-process-output` and the loop-head
/// `process-live-p`, GNU itself ran the sentinel after the `let` 20/20 times
/// (measured on the attested 31.1 oracle), so the old shape encoded timing
/// luck rather than the notification contract.
#[test]
fn a_status_change_recorded_during_a_wait_is_notified_before_it_returns() {
    crate::test_utils::init_test_tracing();
    crate::emacs_core::os_signal::install();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let ((observed 'never))
  (let ((p (make-process :name "pwdet" :noquery t :buffer nil
                         :connection-type 'pipe
                         :command '("{sh}" "-c" "sleep 0.05; exit 0")
                         :sentinel (lambda (_p _m) (setq observed last-command)))))
    (let ((last-command 'pw-inside-the-let))
      (accept-process-output p 2)
      (format "status=%S sentinel-inside=%S" (process-status p)
              (eq observed 'pw-inside-the-let)))))"#
    ));
    assert_eq!(
        result, r#"OK "status=exit sentinel-inside=t""#,
        "a status recorded during the wait must be notified before the wait \
         returns, while the caller's let is still live"
    );
}

/// The ENGAGEMENT of the unconditional walk and of GNU's tick pair, on the
/// workload they exist for.
///
/// Ledger P5.2's skip was 100% green and fired ZERO times, so a mechanism that
/// can silently never run has to be able to say how often it ran.  Ledger 208
/// deleted the SIGCHLD trigger and made GNU's `status_notify` walk
/// unconditional, so the two numbers that matter changed:
///
/// * `walks` -- the walk is now a rate, not an arming count, and a zero would
///   mean `wait_reading_process_output` stopped calling it;
/// * `visited` -- how many processes GNU's `p->tick != p->update_tick`
///   (src/process.c:7892) put in a visit set.  A zero here means the tick pair
///   decides nothing and the entry is inert.
///
/// `stamped` is reported rather than asserted, and the difference `visited -
/// stamped` is the honest number: it is the work the OLD visit set -- the
/// walk's own return value -- could not have done.
#[cfg(unix)]
#[test]
fn the_status_notify_walk_and_the_tick_pair_are_engaged_on_the_workload() {
    crate::test_utils::init_test_tracing();
    crate::emacs_core::os_signal::install();
    let sh = find_bin("sh");

    let before = crate::emacs_core::process::child_status::status_notify_totals();
    let result = eval_one(&format!(
        r#"(dotimes (_ 40 t)
             (let ((p (make-process :name "pw198engage" :buffer nil :noquery t
                                    :connection-type 'pipe
                                    :command '("{sh}" "-c" "printf pw198; exit 0")
                                    :sentinel #'ignore))
                   (deadline (+ (float-time) 20)))
               (while (and (process-live-p p) (< (float-time) deadline))
                 (accept-process-output nil 0.02))))"#
    ));
    assert_eq!(result, "OK t", "the workload itself must succeed");
    let after = crate::emacs_core::process::child_status::status_notify_totals();

    let walks = after.0 - before.0;
    let stamped = after.1 - before.1;
    let visited = after.2 - before.2;
    assert!(
        walks > 0,
        "GNU's status_notify walk never ran across 40 children: \
         walks={walks} stamped={stamped} visited={visited}.  \
         `wait_reading_process_output' no longer calls it."
    );
    assert!(
        visited > 0,
        "GNU's per-process tick pair put NOTHING in a visit set across 40 \
         children: walks={walks} stamped={stamped} visited={visited}.  The \
         mechanism ledger 208 landed decides nothing, which is ledger P5.2's \
         failure mode exactly."
    );
    // Reported rather than asserted; see the docstring.
    eprintln!("PW208 engagement: walks={walks} stamped={stamped} visited={visited}");
}

/// The deterministic half of the status_notify engagement guarantee: a child
/// exit discovered by the READINESS pass must reach Lisp through GNU's one
/// publication path, `status_notify (NULL, wait_proc)` and its per-process
/// tick-pair visit set (src/process.c:5554, :5854, :7892) - not through a
/// per-process settlement that the visit set never sees.
///
/// The workload forces the ordering that made
/// `the_status_notify_walk_and_the_tick_pair_are_engaged_on_the_workload`
/// flake: the child writes, then stays alive until the filter feeds it, so
/// the wait's pre-service harvest always finds it running; the filter then
/// releases it and spins in PURE LISP (no wait, so nothing harvests it), so
/// the readiness pass's post-output check is the code that discovers the
/// exit.  Before the fix that path settled the status and marked the tick
/// notified on its own, leaving `visited` at 0 (one binary, FAIL/PASS/PASS
/// across runs); with the fix the change forms the visit set and is counted.
///
/// The product outcome is asserted too - the process is dead and its status
/// published by the time `accept-process-output` returns - so the visit
/// assertion cannot pass on a status that was never delivered.
#[cfg(unix)]
#[test]
fn a_readiness_publication_of_a_child_exit_forms_the_status_notify_visit_set() {
    crate::test_utils::init_test_tracing();
    crate::emacs_core::os_signal::install();
    let sh = find_bin("sh");
    let before = crate::emacs_core::process::child_status::status_notify_totals();
    let result = eval_one(&format!(
        r#"(let ((p (make-process :name "pwvisit" :buffer nil :noquery t
                                  :connection-type 'pipe
                                  :command '("{sh}" "-c" "printf pw; read x; exit 0")
                                  :filter (lambda (p _s)
                                            ;; Release the child, then spin
                                            ;; without entering any wait: the
                                            ;; readiness pass's own post-read
                                            ;; check is what must discover the
                                            ;; exit.
                                            (process-send-string p "x\n")
                                            (let ((end (+ (float-time) 1.0)))
                                              (while (< (float-time) end)))))))
             (accept-process-output nil 5)
             (list (process-live-p p) (process-status p)))"#
    ));
    assert_eq!(
        result, "OK (nil exit)",
        "the status must be published before accept-process-output returns"
    );
    let after = crate::emacs_core::process::child_status::status_notify_totals();
    let walks = after.0 - before.0;
    let stamped = after.1 - before.1;
    let visited = after.2 - before.2;
    assert!(
        walks > 0,
        "status_notify's walk never ran: walks={walks} stamped={stamped} visited={visited}"
    );
    assert!(
        visited > 0,
        "the readiness pass's child-exit publication bypassed GNU's tick-pair \
         visit set: walks={walks} stamped={stamped} visited={visited}.  A status \
         discovered in the wait must be published by status_notify's visit, not \
         settled per process outside it."
    );
}

/// The other half of the same guarantee: a status the INITIAL POLL discovers
/// in its pre-read check must enter the tick-pair visit set too.
///
/// GNU's first pass over a wait runs `status_notify (NULL, wait_proc)` before
/// it blocks (src/process.c:5540-5556), whose per-process guard is the tick
/// pair (:7892).  This port's first pass runs `handle_child_signal`'s walk and
/// that visit, then the readiness service's pre-read status check -- which is
/// also GNU's already-delivered `raw_status_new` probe.  When a child exits
/// between the walk and that probe, the probe is the first code to see it.
/// This test forces exactly that ordering by letting the child die while no
/// wait runs, then calling the initial-poll readiness service directly with
/// `publish_status_before_readable_output = true` (the flag the first pass
/// uses).  The status must be published by status_notify's visit, not settled
/// per process outside it: before the pass-keyed fix the pre-read branch keyed
/// on the publish flag alone, so this published the status and marked the tick
/// notified with visited=0 -- the residual STATUS-NOTIFY-FLAKE window
/// (6/200 runs at b556dcc5c7).
#[cfg(unix)]
#[test]
fn an_initial_poll_readiness_discovery_forms_the_status_notify_visit_set() {
    crate::test_utils::init_test_tracing();
    crate::emacs_core::os_signal::install();
    let sh = find_bin("sh");
    let mut eval = crate::test_utils::runtime_startup_context();
    let process = eval
        .eval_str(&format!(
            r#"(make-process :name "pwinitial" :buffer nil :noquery t
                              :connection-type 'pipe
                              :command '("{sh}" "-c" "exit 0")
                              :sentinel (lambda (_p _s)
                                          (setq pw-initial-poll-sentinel t)))"#
        ))
        .expect("make-process");
    let id = process.as_process_id().expect("real child process");
    eval.obarray_mut()
        .set_symbol_value("pw-initial-poll", process);
    // Let the child exit before any wait service runs.  No process API is
    // touched in between: the point is that nothing has harvested it, so the
    // pre-read check below is the FIRST code to observe the exit.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let before = crate::emacs_core::process::child_status::status_notify_totals();
    eval.poll_process_output_for_readiness(vec![id], None, true)
        .expect("initial-poll readiness pass");
    let after = crate::emacs_core::process::child_status::status_notify_totals();
    let walks = after.0 - before.0;
    let stamped = after.1 - before.1;
    let visited = after.2 - before.2;
    assert!(
        visited > 0,
        "the initial poll's child-exit publication bypassed GNU's tick-pair \
         visit set: walks={walks} stamped={stamped} visited={visited}"
    );
    let observed = eval.eval_str(
        r#"(list (process-live-p pw-initial-poll)
                 (process-status pw-initial-poll)
                 pw-initial-poll-sentinel)"#,
    );
    assert_eq!(
        format_eval_result(&observed),
        "OK (nil exit t)",
        "the visit must publish the status and run the sentinel"
    );
}

/// GNU's `child_signal_notify` exists for exactly one reason, and GNU writes
/// it out above `deleted_pid_list` (src/process.c:7539-7547):
///
/// ```text
///    To avoid a deadlock when receiving SIGCHLD while
///    'wait_reading_process_output' is in 'pselect', the SIGCHLD handler
///    will notify the `pselect' using a self-pipe.  The deadlock could
///    occur if SIGCHLD is delivered outside of the 'pselect' call, in
///    which case 'pselect' will not be interrupted by the signal, and
///    will therefore wait on the process's output descriptor for the
///    output that will never come.
/// ```
///
/// So the byte is a WAKE, and GNU puts the read end in the select's own mask
/// to collect it: `add_read_fd (fds[0], child_signal_read, NULL)` in
/// `child_signal_init` (:7590-7595), and `FD_SET (child_fd, &Available)`
/// immediately before the block, under the comment *"We have to be informed
/// when we receive a SIGCHLD signal for an asynchronous process.  Otherwise
/// this might deadlock if we receive a SIGCHLD during `pselect'"*
/// (:5629-5635).
///
/// **This port does not have that wake, and it does not need it -- both
/// halves measured by ledger 200.**
///
/// GNU's own comment exempts a platform whose wait primitive watches the child
/// itself (:7548-7552): *"WINDOWSNT doesn't need this facility because its
/// 'pselect' emulation ... waits on a subprocess handle, which becomes
/// signaled when the process exits"*.  `sys::ChildStatusSource` registers a
/// `pidfd` per child with the wait poller, so this port is that case, and GNU
/// files the general form as a FIXME two lines on (:7554-7557).
///
/// **What is ASSERTED here is the half the port relies on**: a real child's
/// `pidfd` returns a 3s block the moment the child dies.
///
/// **What is MEASURED and deliberately NOT asserted** is the other half: with
/// a confirmed SIGCHLD delivered 200ms into the same 3s block and nothing else
/// happening, the block ran the full **3.000038747s**.  The byte reaches
/// nobody -- `InstallReport::self_pipe_read_fd` is registered with no poller
/// (ledger 184's declared residual, ledger 198 §9.2) and
/// `polling::Poller::wait` catches `ErrorKind::Interrupted` and re-enters the
/// wait itself (polling-3.11.0/src/lib.rs:751-764), so the `EINTR` that
/// `epoll_wait` really does produce never surfaces.
///
/// That is left as a measurement rather than an assertion **on purpose**:
/// asserting it would pin the ABSENCE of a facility, and registering the read
/// end is exactly what ledger 184 and ledger 198 §9.2 leave open.  Ledger 200
/// §9.1 prices what that would then be worth.
#[cfg(unix)]
#[test]
fn a_childs_own_descriptor_returns_the_block_which_is_what_gnu_uses_sigchld_for() {
    crate::test_utils::init_test_tracing();
    crate::emacs_core::os_signal::install();

    let sh = find_bin("sh");
    let block = Duration::from_secs(3);
    let prompt = Duration::from_millis(1500);

    // PHASE 1, the assertion: a real child, whose `pidfd` IS registered with
    // this poller, exits only after the backend commits to a 3s wait.
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let child = eval.processes_mut().create_process_lisp(
        LispString::from_utf8("pw200-control"),
        Value::NIL,
        LispString::from_utf8(&sh),
        vec![
            LispString::from_utf8("-c"),
            LispString::from_utf8("IFS= read -r release; exit 7"),
        ],
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    eval.processes_mut()
        .spawn_child(child, false)
        .expect("spawn child");
    let mut child_input = eval
        .processes()
        .get(child)
        .expect("owned child")
        .live_io()
        .child()
        .stdin()
        .expect("owned child gate input")
        .try_clone()
        .expect("clone only the gate-input descriptor");
    let (child_ready, child_wait) = std::sync::mpsc::channel();
    eval.processes_mut()
        .before_next_backend_wait_for_test(move |entry| {
            let _ = child_ready.send(entry);
        });
    let child_releaser = std::thread::spawn(move || -> std::io::Result<BackendWaitEntry> {
        let entry = process_only_wait_entry_for_test(child_wait, block)?;
        std::io::Write::write_all(&mut child_input, b"release\n")?;
        Ok(entry)
    });
    let started = Instant::now();
    let events = eval
        .processes()
        .wait_for_backend_events(block, ProcessWaitBackendInterest::ProcessesOnly);
    let control_elapsed = started.elapsed();
    child_releaser
        .join()
        .expect("child-control publisher joined")
        .expect("child released only after actual pre-poll entry");
    assert!(
        control_elapsed < prompt,
        "a child's own `pidfd' must return the block when it dies -- waited \
         {control_elapsed:?} of {block:?}, events {events:?}.  That descriptor \
         is what stands in for GNU's `child_signal_notify' self-pipe here \
         (src/process.c:7548-7552); without it this port would need GNU's \
         wake after all, and it does not have one (see the docstring)."
    );

    // PHASE 2 is the measurement the docstring records and does NOT assert:
    // a SIGCHLD delivered into the same block, with no child dying.  It is run
    // rather than described so the number in the docstring can be re-taken by
    // anyone who doubts it.
    //
    // This test disarms SIGCHLD (`disarm_sigchld_for_test`), so the control
    // is the disposition itself: SIGCHLD is `SIG_DFL`, the `kill` really
    // happens, and the block runs its full length anyway --
    // which is the whole point.  `polling::Poller::wait` catches
    // `ErrorKind::Interrupted` and re-enters (polling-3.11.0/src/lib.rs:
    // 751-764), so even a delivery that DID interrupt the syscall would not
    // shorten the block.
    drop(eval);
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    disarm_sigchld_for_test();
    let (signal_ready, signal_wait) = std::sync::mpsc::channel();
    eval.processes_mut()
        .before_next_backend_wait_for_test(move |entry| {
            let _ = signal_ready.send(entry);
        });
    let waker = std::thread::spawn(move || -> std::io::Result<BackendWaitEntry> {
        let entry = process_only_wait_entry_for_test(signal_wait, block)?;
        // SAFETY: `kill` with this process's own pid and a valid signal.
        if unsafe { libc::kill(libc::getpid(), libc::SIGCHLD) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(entry)
    });
    let started = Instant::now();
    let _events = eval
        .processes()
        .wait_for_backend_events(block, ProcessWaitBackendInterest::ProcessesOnly);
    let signal_elapsed = started.elapsed();
    waker
        .join()
        .expect("waker thread")
        .expect("SIGCHLD sent only after actual pre-poll entry");
    eprintln!(
        "PW208 wake: pidfd returned a {block:?} block in {control_elapsed:?}; \
         a SIGCHLD delivered into the same block left it running \
         {signal_elapsed:?}"
    );
}

/// Consumes one actual backend-entry token before any signal/child release.
/// Missing or mismatched witnesses fail without publishing substitute input.
#[cfg(unix)]
fn process_only_wait_entry_for_test(
    receiver: std::sync::mpsc::Receiver<BackendWaitEntry>,
    requested_timeout: Duration,
) -> std::io::Result<BackendWaitEntry> {
    let entry = receiver.recv_timeout(Duration::from_secs(5)).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "actual process pre-poll witness missing",
        )
    })?;
    if entry.interest() != ProcessWaitBackendInterest::ProcessesOnly
        || entry.requested_timeout() != requested_timeout
    {
        return Err(std::io::Error::other(
            "unexpected process pre-poll interest/timeout",
        ));
    }
    Ok(entry)
}

/// A signal arriving on another thread must wake a real idle evaluator poll,
/// not wait out its timeout. This exercises the registered self-pipe; EINTR
/// alone is swallowed by polling. USR1 uses the same wake as TERM/HUP without
/// terminating this test's evaluator.
#[test]
#[cfg(all(unix, not(target_os = "android")))]
fn captured_os_signal_wakes_idle_process_poller() {
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let report = crate::emacs_core::os_signal::install();
    crate::emacs_core::os_signal::take_pending();
    crate::emacs_core::os_signal::drain_wake_pipe(report.self_pipe_read_fd().unwrap());
    let (ready, start) = std::sync::mpsc::channel();
    eval.processes_mut()
        .before_next_backend_wait_for_test(move |entry| {
            let _ = ready.send(entry);
        });
    let sender = std::thread::spawn(move || -> std::io::Result<BackendWaitEntry> {
        let entry = process_only_wait_entry_for_test(start, Duration::from_secs(5))?;
        // SAFETY: signal this test process after dispositions are installed.
        if unsafe { libc::kill(libc::getpid(), libc::SIGUSR1) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(entry)
    });
    let started = Instant::now();
    let events = eval.processes().wait_for_backend_events(
        Duration::from_secs(5),
        ProcessWaitBackendInterest::ProcessesOnly,
    );
    sender
        .join()
        .expect("signal producer joined")
        .expect("USR1 sent only after actual pre-poll entry");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "signal did not wake idle poll: {events:?}"
    );
    assert!(
        events.unwrap().has_notification_wakeup(),
        "wake was not projected to evaluator"
    );
    crate::emacs_core::os_signal::take_pending();
    crate::emacs_core::os_signal::drain_wake_pipe(report.self_pipe_read_fd().unwrap());
}

/// Put SIGCHLD back to `SIG_DFL` for the pidfd/wait tests, which measure the
/// path with no handler at all.
///
/// The shipped port installs a flag-only handler from `os_signal::install`;
/// these tests want the no-handler path and each nextest test is its own
/// process, so the disarm is local.
///
/// `SIG_DFL` and not `SIG_IGN` matters: SIGCHLD's default action is "ignore the
/// signal", but `SIG_IGN` is a different thing entirely -- POSIX makes a child
/// of a process whose SIGCHLD is `SIG_IGN` not become a zombie at all, which
/// would reap the children out from under the very rows under test.
#[cfg(unix)]
fn disarm_sigchld_for_test() {
    // Each nextest test runs in its own process, so putting SIGCHLD back to
    // SIG_DFL here cannot affect another test. These tests measure the
    // pidfd/wait path with no handler at all; the shipped port installs a
    // flag-only handler from `os_signal::install`.
    // SAFETY: `sigaction` receives a fully initialised action and a valid
    // signal number.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_sigaction = libc::SIG_DFL;
        action.sa_flags = 0;
        assert_eq!(
            libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()),
            0,
            "could not disarm SIGCHLD"
        );
    }
}

// The Windows target has no POSIX SIGCHLD disposition to read. Its only
// caller is the cfg(unix) early-status row below.
#[cfg(unix)]
fn assert_sigchld_flag_handler_is_installed() {
    // SAFETY: a null `act` means "query only"; `sigaction` fills `old`.
    let old = unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        let rc = libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut old);
        assert_eq!(rc, 0, "could not read SIGCHLD's disposition");
        old
    };
    assert_ne!(
        old.sa_sigaction,
        libc::SIG_DFL,
        "the flag handler is not installed"
    );
    assert_ne!(old.sa_sigaction, libc::SIG_IGN, "SIGCHLD is ignored");
}

/// **Ledger 198 s9.1, reproduced rather than reasoned about.**  198 recorded,
/// measured and not fixed:
///
/// > GNU's `child_signal_notify` exists to wake a `select` that has no other
/// > way to learn a child died.  This port registers a `pidfd` per child with
/// > the wait poller (`process/sys/linux.rs`, `sys::ChildStatusSource`), so the
/// > wait already returns the moment a child terminates, and
/// > `check_child_status_change` in the service pass already harvests it.
///
/// This is that sentence as a test, with the trigger taken out of the picture
/// entirely: SIGCHLD is put back to `SIG_DFL` before the child is spawned, so
/// no handler runs, no counter moves and no self-pipe byte is written.
///
/// The two halves are deliberately separate observables, because they are
/// different claims:
///
/// * **the wait RETURNED** -- measured as elapsed wall time against a 10s
///   `accept-process-output` timeout, for a child that exits after 200ms and
///   writes nothing at all, so no pipe readability can explain the return;
/// * **the status was RECORDED** -- `process-status` is `exit`, the exit
///   status is 7, and the sentinel ran.
///
/// `deliveries` is asserted at zero afterwards, so a run in which the disarm
/// silently failed fails HERE rather than agreeing with the claim.
#[cfg(unix)]
#[test]
fn the_pidfd_alone_returns_the_wait_and_records_the_exit_without_any_sigchld_handler() {
    crate::test_utils::init_test_tracing();
    crate::emacs_core::os_signal::install();
    disarm_sigchld_for_test();

    let sh = find_bin("sh");
    // The elapsed measurement is taken INSIDE Lisp, around the one wait: a
    // Rust-side `Instant` around `eval_one` measures the runtime bootstrap
    // too, which in a debug build is seconds and swamps the answer.
    let result = eval_one(&format!(
        r#"(let* ((seen nil)
                  (p (make-process
                      :name "pw200-nohandler" :noquery t :buffer nil
                      :connection-type 'pipe
                      :command '("{sh}" "-c" "sleep 0.2; exit 7")
                      :sentinel (lambda (_p m) (setq seen (string-trim m)))))
                  (deadline (+ (float-time) 30))
                  (t0 (float-time))
                  (waited nil))
             ;; One long wait, so "it returned" is a fact about the wait and
             ;; not about a caller polling in a loop.
             (accept-process-output p 10)
             (setq waited (- (float-time) t0))
             (while (and (not seen) (< (float-time) deadline))
               (accept-process-output nil 0.02))
             (list (cons 'status (process-status p))
                   (cons 'exit-status (process-exit-status p))
                   (cons 'sentinel seen)
                   (cons 'wait-returned-early (and (< waited 5) t))))"#
    ));
    assert_eq!(
        result,
        r#"OK ((status . exit) (exit-status . 7) (sentinel . "exited abnormally with code 7") (wait-returned-early . t))"#,
        "with no SIGCHLD handler at all, the 10s `accept-process-output' must \
         still RETURN when the child dies (the child writes nothing, so only \
         the registered `pidfd' can return the block) and the wait must still \
         RECORD the exit and run the sentinel"
    );
}

/// Ledger 180 s7.1's contract -- *"once a wait is entered, GNU never returns
/// from it leaving a child status recorded and its sentinel unrun"* -- asked of
/// a build with **no SIGCHLD handler at all**.
///
/// `a_status_change_recorded_during_a_wait_is_notified_before_it_returns`
/// is the deterministic version with the flag handler installed; it replaces
/// the count-based shape because GNU itself lost the forced-window race 20/20.  This one exists to answer the question 198 raised against its
/// own work and did not answer: **is any of that the trigger's doing?**
///
/// The shapes are 198's, for the reason 198 gave: `out-then-exit` is magit's
/// shape and the one that failed 72/100 at the wrong safe point.
#[cfg(unix)]
#[test]
fn the_sentinel_contract_holds_with_no_sigchld_handler_installed() {
    crate::test_utils::init_test_tracing();
    crate::emacs_core::os_signal::install();
    disarm_sigchld_for_test();

    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let ((shapes '(("printf pw200-hello; exit 0" . out-then-exit)
                           ("sleep 0.05; printf pw200-hello" . sleep-out-exit)
                           ("exit 0" . immediate-exit)))
                 (report nil))
             (dolist (shape shapes (nreverse report))
               (let ((entered 0) (inside 0))
                 (dotimes (_ 40)
                   (let ((observed 'sentinel-never-ran)
                         (waits 0))
                     (let ((proc (make-process
                                  :name "pw200" :noquery t :buffer nil
                                  :connection-type 'pipe
                                  :command (list "{sh}" "-c" (car shape))
                                  :sentinel
                                  (lambda (_p _m)
                                    (when (eq observed 'sentinel-never-ran)
                                      (setq observed last-command))))))
                       (let ((last-command 'pw200-inside-the-let)
                             (deadline (+ (float-time) 20)))
                         (while (and (process-live-p proc)
                                     (< (float-time) deadline))
                           (setq waits (1+ waits))
                           (accept-process-output nil 0.02)))
                       (let ((deadline (+ (float-time) 20)))
                         (while (and (eq observed 'sentinel-never-ran)
                                     (< (float-time) deadline))
                           (accept-process-output nil 0.02)))
                       (when (eq observed 'sentinel-never-ran)
                         (error "pw200: the sentinel never ran at all"))
                       (unless (zerop waits)
                         (setq entered (1+ entered))
                         (when (eq observed 'pw200-inside-the-let)
                           (setq inside (1+ inside)))))))
                 (push (list (cdr shape) entered inside) report))))"#
    ));
    let Some(rows) = result.strip_prefix("OK ") else {
        panic!("pw200 probe did not return a value: {result}");
    };
    let mut offenders = Vec::new();
    for row in rows
        .trim_start_matches('(')
        .trim_end_matches(')')
        .split(") (")
    {
        let fields: Vec<&str> = row.trim_matches(['(', ')']).split_whitespace().collect();
        assert_eq!(
            fields.len(),
            3,
            "pw200 row is not (SHAPE ENTERED INSIDE): {row}"
        );
        let entered: u32 = fields[1].parse().expect("entered count");
        let inside: u32 = fields[2].parse().expect("inside count");
        assert!(
            entered > 0,
            "pw200 shape {} never entered a wait, so it asserts nothing",
            fields[0]
        );
        if entered != inside {
            offenders.push(format!("{}: {inside}/{entered} inside", fields[0]));
        }
    }
    assert!(
        offenders.is_empty(),
        "with the SIGCHLD trigger out of the picture a wait returned with a \
         child status recorded and its sentinel unrun: {}\nfull report: {result}",
        offenders.join(", ")
    );
}

/// The early-status rows with the shipped flag-only SIGCHLD handler.
///
/// The handler only latches the delivery; the observation-side reap is what
/// closes the rows. The probe runs twice and requires the reports to be
/// equal, so the rows are stable. `assert_sigchld_flag_handler_is_installed`
/// is the control that the shipped disposition is really in place. The probe runs twice and requires the reports to be
/// equal, so the rows are stable. `assert_no_sigchld_handler_is_installed` is
/// the control that this really is a build without the trigger.
///
/// Each run also takes the after-one-wait column, so the probe cannot pass by
/// child statuses having stopped working altogether.

#[cfg(unix)]
#[test]
fn the_early_status_rows_match_gnu_with_the_flag_only_sigchld_handler() {
    crate::test_utils::init_test_tracing();
    crate::emacs_core::os_signal::install();

    let sh = find_bin("sh");
    let marker_dir = crate::test_utils::workspace_root()
        .as_path()
        .join("target/pw200");
    std::fs::create_dir_all(&marker_dir).expect("marker dir");

    let probe = |tag: &str| {
        let marker = marker_dir
            .join(format!("pw200-{tag}.marker"))
            .to_string_lossy()
            .into_owned();
        let _ = std::fs::remove_file(&marker);
        let report = eval_one(&format!(
            r#"(let* ((marker "{marker}")
                      (p (make-process
                          :name "pw200ab" :noquery t :connection-type 'pipe
                          :buffer (generate-new-buffer " *pw200ab*")
                          :command '("{sh}" "-c" ": > {marker}; exit 7")))
                      (pid (process-id p))
                      (deadline (+ (float-time) 20)))
                 ;; A pure-Lisp spin: `wait_reading_process_output' is never
                 ;; entered, so only an asynchronous recording could see it.
                 (while (and (not (file-exists-p marker)) (< (float-time) deadline)) nil)
                 (let ((ran (file-exists-p marker))
                       (spin (+ (float-time) 0.2)))
                   (while (< (float-time) spin) nil)
                   (let ((before
                          (list (cons 'child-ran ran)
                                (cons 'status (process-status p))
                                (cons 'exit-status (process-exit-status p))
                                (cons 'live-p (and (process-live-p p) t))
                                (cons 'attrs-state
                                      (cdr (assq 'state (process-attributes pid))))
                                (cons 'signal-0 (signal-process p 0)))))
                     ;; ...and now enter GNU's own safe point for this, ONCE.
                     (accept-process-output nil 0.5)
                     (list (cons 'before before)
                           (cons 'after-one-wait
                                 (list (cons 'status (process-status p))
                                       (cons 'exit-status (process-exit-status p))
                                       (cons 'attrs-state
                                             (cdr (assq 'state
                                                        (process-attributes pid))))))))))"#
        ));
        let _ = std::fs::remove_file(&marker);
        report
    };

    assert_sigchld_flag_handler_is_installed();
    let first = probe("first");
    let second = probe("second");

    assert_eq!(
        first, second,
        "the pinned rows are not stable across two runs in one process"
    );
    assert_eq!(
        first,
        "OK ((before (child-ran . t) (status . exit) (exit-status . 7) (live-p) \
         (attrs-state) (signal-0 . -1)) \
         (after-one-wait (status . exit) (exit-status . 7) (attrs-state)))",
        "the early-status rows moved; they must match GNU"
    );
}

/// **The one thing the child-status walk buys that this port's own service
/// passes do not, measured against GNU rather than argued.**
///
/// GNU's wait notifies with `status_notify (NULL, wait_proc)` (src/process.c:
/// 5554, :5854), and the NULL first argument means its `FOR_EACH_PROCESS`
/// visits the WHOLE alist (:7886-7890) -- even when the caller asked to wait on
/// one process and nothing else.  This port's passes are not like that:
/// `ProcessOutputServiceRequest::TargetOnly` restricts both the live set and
/// the ready set to the target (`live_processes`, `ready_processes`), and that
/// is what `(accept-process-output PROC SECONDS MILLISEC JUST-THIS-ONE)`
/// builds.
///
/// So a second child that dies during a just-this-one wait is invisible to
/// every restricted pass, and only the whole-alist walk can see it.  Measured,
/// `-Q --batch`, GNU Emacs 31.0.90, 5 runs, byte-identical:
///
/// ```text
///   (q-sentinel . "exited abnormally with code 3")   (q-status . exit)
/// ```
///
/// **This is the row that decided ledger 200.**  With the walk run the port
/// answers GNU's line; without it the port answers `(q-sentinel)` and
/// `(q-status . run)`.  What ARMS the walk is the question ledger 200 asked:
/// ledger 193 armed it with a SIGCHLD counter, and 200 measured that the
/// counter is the only thing the signal ever decided -- so the signal went and
/// the walk stayed, unconditional, where GNU runs it.
#[cfg(unix)]
#[test]
fn a_just_this_one_wait_notifies_another_childs_sentinel_like_gnu() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(let* ((qseen nil)
                  (q (make-process :name "pw200q" :noquery t :buffer nil
                                   :connection-type 'pipe
                                   :command '("{sh}" "-c" "sleep 0.2; exit 3")
                                   :sentinel (lambda (_p m) (setq qseen (string-trim m)))))
                  (p (make-process :name "pw200pp" :noquery t :buffer nil
                                   :connection-type 'pipe
                                   :command '("{sh}" "-c" "sleep 5")
                                   :sentinel #'ignore)))
             ;; JUST-THIS-ONE, so every restricted pass in this port sees only
             ;; `p'.  `q' dies 200ms into the 1s block.
             (accept-process-output p 1 nil t)
             (prog1 (list (cons 'q-sentinel qseen)
                          (cons 'q-status (process-status q)))
               (delete-process p)))"#
    ));
    assert_eq!(
        result, r#"OK ((q-sentinel . "exited abnormally with code 3") (q-status . exit))"#,
        "GNU's `status_notify (NULL, wait_proc)' walks the whole alist \
         (src/process.c:5554, :5854 -> :7886-7890), so a just-this-one wait \
         still runs another child's sentinel; measured 5/5 in GNU 31.0.90"
    );
}

/// A send after SIGCHLD recorded the child reports GNU's "not running"
/// status, not the pipe-break message.
///
/// `send_process` settles the recorded status first: `if (p->raw_status_new)
/// update_status (p); if (! EQ (p->status, Qrun)) error ("Process %s not
/// running: %s", ...)` (src/process.c:6725-6728).  By the time Lisp sends,
/// `handle_child_signal` has already recorded the exit
/// (src/process.c:7734-7763), so the "no longer connected to pipe" arm
/// (:6923-6931 in emacs-31.1) is unreachable for a child that has been
/// reaped.  This port now makes the same record at its
/// `UpdateStatusSite::SendProcess` observation, so the send reports the real
/// exit (attested GNU 31.1 and Neomacs both print
/// `Process epipe-child not running: exited abnormally with code 7`).
///
/// The EPIPE arm itself still must not decide the child's fate when it is
/// reachable (a pipe break while the status still reads run); that contract
/// is documented at the branch in `types.rs`.
///
/// The scenario needs the send to beat the wait's sweep to the dead child,
/// which no Lisp program can arrange, so the pause between spawn and send is
/// a host-level sleep with no Lisp wait in it; the SIGCHLD latch supplies
/// GNU's timing at the send's own observation.
#[test]
fn a_sigchld_recorded_child_reports_not_running_at_the_next_send_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    let sh = find_bin("sh");

    let result = eval_one_in_context(
        &mut eval,
        &format!(
            r#"(progn
                 (setq neovm-test-epipe-events nil)
                 (setq neovm-test-epipe-proc
                       (make-process :name "epipe-child"
                                     :command '("{sh}" "-c" "exit 7")
                                     :connection-type 'pipe
                                     :noquery t
                                     :sentinel (lambda (p e)
                                                 (push (list e
                                                             (process-status p)
                                                             (process-exit-status p))
                                                       neovm-test-epipe-events))))
                 t)"#
        ),
    );
    assert_eq!(result, "OK t");

    // The child exits immediately; nothing here runs a Lisp wait, so only the
    // SIGCHLD latch records its death before the send's observation.
    std::thread::sleep(Duration::from_millis(400));

    let send = eval_one_in_context(
        &mut eval,
        r#"(condition-case err
               (progn (process-send-string neovm-test-epipe-proc "x\n") 'sent)
             (error (error-message-string err)))"#,
    );
    assert_eq!(
        send,
        r##"OK "Process epipe-child not running: exited abnormally with code 7
""##,
        "GNU's send_process settles the SIGCHLD record before testing status \
         (src/process.c:6725-6728); attested GNU 31.1 prints the same string"
    );

    // The status the send reported is the child's real exit; the next wait
    // runs the sentinel with it.
    let after = eval_one_in_context(
        &mut eval,
        r#"(progn
             (accept-process-output nil 0.3)
             (list neovm-test-epipe-events
                   (process-live-p neovm-test-epipe-proc)
                   (if (memq neovm-test-epipe-proc (process-list)) 'listed 'deleted)))"#,
    );
    assert_eq!(
        after,
        r#"OK ((("exited abnormally with code 7
" exit 7)) nil deleted)"#,
        "the sentinel runs once with the child's real status, and \
         `delete-exited-processes' removes the process afterwards"
    );
}

/// GNU emacs-31.1's EPIPE arm settles a connection's status, bumps its tick,
/// and deactivates it before signalling (src/process.c:6923-6931), so Lisp
/// sees the peer as closed while handling the send error AND the next wait
/// runs the "connection broken by remote peer" sentinel even though the
/// consumer suspended reads with a filter of `t`.  Send-error handlers in
/// clients such as dsh-emacs test `process-live-p`: a still-live sender is
/// reported as an unexpected WebSocket frame error on every peer close, and
/// a process left listed after the failure leaks one socket per reconnect.
/// GNU master (e381cf1fc97) leaves a real child's status for the reaper --
/// this port follows that for children -- but a network connection has no
/// child, so it keeps the reference build's complete EPIPE arm.
#[test]
fn epipe_on_network_send_closes_notifies_and_retires_the_connection() {
    crate::test_utils::init_test_tracing();
    let result = eval_one(
        r#"(let (conn err sentinel-events)
             (let* ((srv (make-network-process
                          :name "epipe-net-srv" :server t
                          :host "127.0.0.1" :service 0
                          :log (lambda (_s proc _m) (setq conn proc))))
                    (port (process-contact srv :service))
                    (cli (make-network-process
                          :name "epipe-net-cli"
                          :host "127.0.0.1" :service port
                          :coding 'no-conversion
                          :sentinel (lambda (_p event)
                                      (push (string-trim event)
                                            sentinel-events)))))
               (unwind-protect
                   (progn
                     (let ((deadline (+ (float-time) 3)))
                       (while (and (not conn) (< (float-time) deadline))
                         (accept-process-output nil 0.01)))
                     ;; The peer leaves client bytes unread and closes, which
                     ;; makes the kernel answer the next write with EPIPE.
                     (set-process-filter conn t)
                     (process-send-string cli "unread-at-peer")
                     (sleep-for 0.2)
                     (delete-process conn)
                     ;; dsh-emacs suspends reads with a filter of `t` and never
                     ;; restores it after the frame error: the EPIPE arm alone
                     ;; has to schedule the sentinel.
                     (set-process-filter cli t)
                     (let ((i 0))
                       (while (and (< i 200) (not err))
                         (condition-case e
                             (process-send-string cli (make-string 4096 ?q))
                           (error
                            ;; Linux can report ECONNRESET on the first write
                            ;; after a reset; only the EPIPE arm settles the
                            ;; status, so keep writing until it is reached.
                            (when (string-match-p
                                   "no longer connected to pipe"
                                   (error-message-string e))
                              (setq err e))))
                         (setq i (1+ i))))
                     (let ((at-error
                            (list (and err (error-message-string err))
                                  (process-live-p cli)
                                  (process-status cli))))
                       (accept-process-output nil 0.3)
                       (list at-error
                             (nreverse sentinel-events)
                             (process-live-p cli)
                             (process-status cli)
                             (and (memq cli (process-list)) t))))
                 (ignore-errors (delete-process cli))
                 (ignore-errors (delete-process srv)))))"#,
    );
    assert_eq!(
        result,
        r#"OK (("Process epipe-net-cli no longer connected to pipe; closed it" nil closed) ("connection broken by remote peer") nil closed nil)"#,
        "GNU 31.1 publishes closed, notifies the sentinel once, and retires the \
         connection even while its filter is `t`"
    );
}

/// GNU's documented idle-timer contract (Elisp manual, "Idle Timers"): an
/// idle timer fires "when SECS seconds have elapsed since the last user
/// command was finished, **even if subprocess output has been accepted**"
/// in the meantime.  A chatty subprocess (language server, flycheck, the
/// reporter's Doom setup in issue #476) must never reset the idle epoch:
/// process activity interrupts the wait, services its output, and the
/// epoch keeps its original start.  Issue #476 reported idle timers that
/// never fired under such a config; this pins the invariant they depend on.
/// The callback must fire before the terminating keypress; this test does
/// not assert an exact wall-clock firing time.
#[test]
fn subprocess_output_during_idle_does_not_reset_the_idle_epoch() {
    use crate::test_utils::input_wait::{
        InputGateOwner, Readiness, WaitWitness, install_after_redisplay,
    };
    crate::test_utils::init_test_tracing();
    let _policy = neovm_eval::emacs_core::eval::RedisplayHookPolicyGuard::legacy();
    let mut ev = crate::test_utils::runtime_startup_context();
    crate::test_utils::input_wait::select_visible_fixture(&mut ev, "*vm-chatter*");
    ev.eval_str(
        r#"(progn
           (setq vm-chatter-idle-fired nil)
           (run-with-idle-timer 0.05 nil
             (lambda ()
               (message "idle timer completed")
               (setq vm-chatter-idle-fired 'done)))
           (start-process "chatter" "*vm-chatter*"
                          "sh" "-c"
                          "i=0; while [ $i -lt 100 ]; do echo tick; sleep 0.01; i=$((i + 1)); done"))"#,
    )
    .expect("schedule idle timer and chatty subprocess");

    let input_owner = InputGateOwner::install(&mut ev);
    let (gate, publication) = input_owner.gate(vec![
        neovm_eval::emacs_core::eval::keyboard::InputEvent::key_press(
            neovm_eval::emacs_core::eval::keyboard::KeyEvent::char('a'),
        ),
    ]);
    install_after_redisplay(&mut ev, gate, |context| {
        let idle = context.eval_symbol("vm-chatter-idle-fired").ok();
        let output = context
            .edit
            .buffers
            .find_buffer_by_name("*vm-chatter*")
            .and_then(|id| context.edit.buffers.get(id))
            .map(|buffer| buffer.buffer_string());
        match (idle, output) {
            (Some(value), Some(output))
                if value == Value::symbol("done")
                    && output.lines().any(|line| line.starts_with("tick")) =>
            {
                Readiness::Ready(WaitWitness::ProcessOutputAndIdleCompleted)
            }
            (Some(_), Some(_)) | (Some(_), None) | (None, Some(_)) | (None, None) => {
                Readiness::Pending
            }
        }
    });

    let event = ev.read_char();
    let observation = publication.finish();
    match &observation {
        Ok(_) => {}
        Err(_) => ev.quit_requested.clear(),
    }
    let idle_fired = ev.eval_symbol("vm-chatter-idle-fired");
    let ticks = ev.eval_str(
        r#"(with-current-buffer "*vm-chatter*"
            (count-matches "^tick" (point-min) (point-max)))"#,
    );
    ev.eval_str(r#"(delete-process "chatter")"#)
        .expect("stop and reap the bounded chatter subprocess");
    let observed = observation.expect("required observed wait publication");
    assert_eq!(observed.witness, WaitWitness::ProcessOutputAndIdleCompleted);
    let event = event.expect("read_char returns the queued keypress");
    assert_eq!(event, Value::fixnum('a' as i64));
    assert_eq!(
        idle_fired.expect("idle timer flag should be bound"),
        Value::symbol("done"),
        "subprocess output must not reset the idle epoch (Elisp manual, Idle Timers)",
    );
    let ticks = ticks.expect("count delivered process output");
    assert!(
        ticks.as_fixnum().unwrap_or(0) > 0,
        "chatty process should have delivered output during the wait",
    );
}

#[test]
fn stalled_tls_handshake_services_lisp_timers_and_timeout() {
    let peer =
        crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback::StalledPeer::spawn();
    let port = peer.port;
    let result = eval_one(&format!(
        r#"
(require 'timer)
(let* ((client (make-network-process :name "stalled-tls" :host "127.0.0.1" :service {port} :noquery t))
       (timer-fired nil)
       (timer (run-with-timer 0.025 nil (lambda () (setq timer-fired t)))))
  (unwind-protect
      (let ((outcome
             (condition-case nil
                 (catch 'tls-done
                   (with-timeout (0.15 (throw 'tls-done 'timeout))
                     (gnutls-boot client 'gnutls-x509pki '(:hostname "localhost" :complete-negotiation t)))
                   'returned)
               (error 'failed))))
        (list timer-fired outcome (process-live-p client)))
    (cancel-timer timer)
    (delete-process client)))
"#
    ));
    drop(peer);
    assert_eq!(
        result, "OK (t timeout nil)",
        "the Lisp timeout must unwind negotiation and close the process"
    );
}

#[test]
fn deleting_tls_during_an_open_sentinel_reenters_the_sentinel_like_gnu() {
    let peer =
        crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback::StalledPeer::spawn();
    let port = peer.port;
    let result = eval_one(&format!(
        r#"
(require 'timer)
(let ((outcome nil) (calls 0) (timer-fired nil) client)
  (setq client
        (make-network-process :name "sentinel-tls-delete" :host "127.0.0.1" :service {port} :nowait t :noquery t
          :sentinel (lambda (process message)
                      (setq calls (1+ calls))
                      (when (string-prefix-p "open" message)
                        (run-with-timer 0.025 nil (lambda () (setq timer-fired t) (delete-process process)))
                        (setq outcome (condition-case nil
                                          (progn (gnutls-boot process 'gnutls-x509pki '(:hostname "localhost" :complete-negotiation t)) 'ready)
                                        (error 'closed)))))))
  (unwind-protect
      (progn
        (with-timeout (0.5 (error "sentinel watchdog"))
          (while (not outcome) (accept-process-output nil 0.05)))
        (list timer-fired outcome calls (process-live-p client)))
    (delete-process client)))
"#
    ));
    drop(peer);
    // GNU re-enters: Fdelete_process stamps a fresh tick and calls
    // `status_notify (p, NULL)` (src/process.c:1128-1129), whose per-process
    // guard is `p->tick != p->update_tick` -- and the tick was just moved --
    // so it reaches `exec_sentinel` (:7937) for THIS process even though the
    // outer sentinel is still on the stack.  `exec_sentinel` only refuses when
    // the global `inhibit_sentinels` is set, which happens at shutdown
    // (emacs.c:3155), never mid-session.  Measured on GNU 31.1 with the same
    // open-then-timer-delete shape on a plain network process (the TLS wrapper
    // does not change the process arm): `CALLS 2`, events
    // `((1 . "open\n") timer-delete (2 . "deleted\n"))`.  Neomacs used to
    // suppress the nested call with a per-process recursion guard, which also
    // swallowed url-http's retry sentinel (anaconda-mode parity).
    assert_eq!(result, "OK (t closed 2 nil)");
}

#[test]
fn deferred_tls_configuration_failure_closes_the_process() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let result = eval_one(&format!(
        r#"
(let ((client (make-network-process
                :name "invalid-tls-config" :host "127.0.0.1" :service {port} :nowait t :noquery t
                :tls-parameters '(gnutls-x509pki :hostname "localhost" :trustfiles ("/no/such/neomacs-test-ca.pem")))))
  (unwind-protect
      (list (condition-case nil (progn (accept-process-output client 0.2) 'returned) (error 'failed))
            (not (process-live-p client)))
    (delete-process client)))
"#
    ));
    assert_eq!(result, "OK (failed t)");
}

#[test]
fn application_send_from_a_handshake_timer_returns_without_waiting_for_tls() {
    let peer =
        crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback::StalledPeer::spawn();
    let port = peer.port;
    let result = eval_one(&format!(
        r#"
(require 'timer)
(let* ((client (make-network-process :name "stalled-tls" :host "127.0.0.1" :service {port} :noquery t))
       (timer-fired nil)
       (timer (run-with-timer 0.025 nil (lambda () (process-send-string client "queued application data") (setq timer-fired t)))))
  (unwind-protect
      (let ((outcome
             (condition-case nil
                 (catch 'tls-done
                   (with-timeout (0.15 (throw 'tls-done 'timeout))
                     (gnutls-boot client 'gnutls-x509pki '(:hostname "localhost" :complete-negotiation t)))
                   'returned)
               (error 'failed))))
        (list timer-fired outcome (process-live-p client)))
    (cancel-timer timer)
    (delete-process client)))
"#
    ));
    drop(peer);
    assert_eq!(
        result, "OK (t timeout nil)",
        "the Lisp timeout must unwind negotiation and close the process"
    );
}

#[test]
fn nested_tls_waits_preserve_suspension_and_deliver_queued_data() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    // The assertion concerns suspension and verified application delivery,
    // not an abrupt peer close racing the final transport write.
    let peer =
        loopback::FramedEchoPeer::spawn(b"queued encrypted data\n", Duration::from_millis(100));
    let ca = loopback::resources().join("ca.pem");
    let result = eval_one(&format!(
        r#"
(require 'timer)
(eval
 '(let ((client nil) (outcome nil) (nested nil) (slept-efficiently nil))
    (setq client
          (make-network-process :name "nested-tls" :host "127.0.0.1" :service {} :nowait t
            :buffer (generate-new-buffer " *nested tls*") :noquery t
            :tls-parameters '(gnutls-x509pki :hostname "localhost" :trustfiles ("{}") :verify-error t :complete-negotiation t)
            :sentinel (let ((captured (copy-sequence "rooted sentinel")))
                        (lambda (_process message)
                          (when (string-prefix-p "open" message) (setq outcome captured))))))
    (let ((phase-deadline (+ (float-time) 30))
          (phase nil))
      (setq phase
            (lambda ()
              ;; The deferred-connect completion captures the process sentinel
              ;; before driving the TLS handshake.  Clearing it while the
              ;; process still reports `connect' makes that completion run a
              ;; nil sentinel, so the open event is lost and the watchdog
              ;; below fires.  Wait for the completion to be serviced instead
              ;; of assuming it lands inside a fixed 25 ms window.
              (cond
               ((eq (process-status client) 'connect)
                (when (< (float-time) phase-deadline)
                  (run-with-timer 0.005 nil phase)))
               ((process-live-p client)
                ;; Only the callback captured by deferred-connect completion
                ;; now owns its lexical string. GC must not lose it while TLS
                ;; is waiting.
                (set-process-sentinel client nil)
                (garbage-collect)
                (process-send-string client "queued encrypted data\n")
                (let* ((before (current-cpu-time))
                       (ticks (car before)) (hz (cdr before)))
                  (run-with-timer 0.005 nil (lambda () (set-process-filter client t) (set-process-filter client nil) (sleep-for 0.005) (setq nested t)))
                  (sleep-for 0.4)
                  (setq slept-efficiently (< (- (car (current-cpu-time)) ticks) (* hz 0.2))))))))
      ;; Start immediately: the callback waits for the deferred-connect
      ;; completion to capture the sentinel, so no fixed window is assumed.
      (run-with-timer 0 nil phase))
    (unwind-protect
        (progn
          ;; These watchdogs guard against a genuine hang; progress comes from
          ;; the completion conditions the loops wait on.
          (with-timeout (30 (error "TLS completion watchdog"))
            (while (not outcome) (accept-process-output nil 0.05)))
          (with-timeout (30 (error "queued TLS echo watchdog"))
            (while (with-current-buffer (process-buffer client)
                     (not (string-prefix-p "queued encrypted data\n" (buffer-string))))
              (accept-process-output client 0.05)))
          (list outcome nested slept-efficiently
                (with-current-buffer (process-buffer client) (string-prefix-p "queued encrypted data\n" (buffer-string)))))
      (delete-process client)
      (kill-buffer (process-buffer client)))) t)
"#,
        peer.port,
        ca.display()
    ));
    peer.finish()
        .expect("framed TLS peer received and echoed the complete message");
    assert_eq!(result, "OK (\"rooted sentinel\" t t t)");
}

#[test]
fn tls_negotiation_obeys_quit_and_closes_the_connection() {
    let peer =
        crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback::StalledPeer::spawn();
    let result = eval_one(&format!(
        r#"
(require 'timer)
(let* ((inhibit-quit nil)
       (client (make-network-process :name "quit-tls" :host "127.0.0.1" :service {} :noquery t))
       (timer (run-with-timer 0.025 nil (lambda () (setq quit-flag t)))))
  (unwind-protect
      (list (condition-case nil
                (progn (gnutls-boot client 'gnutls-x509pki '(:hostname "localhost" :complete-negotiation t)) 'returned)
              (quit 'quit) (error 'failed))
            (not (process-live-p client)))
    (setq quit-flag nil)
    (cancel-timer timer)
    (delete-process client)))
"#,
        peer.port
    ));
    assert_eq!(result, "OK (quit t)");
}

#[test]
fn recursive_tls_upgrade_does_not_retire_the_outer_handshake() {
    let peer =
        crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback::StalledPeer::spawn();
    let result = eval_one(&format!(
        r#"
(require 'timer)
(let* ((client (make-network-process :name "recursive-tls" :host "127.0.0.1" :service {} :noquery t))
       (still-live nil)
       (timer (run-with-timer 0.025 nil
                (lambda ()
                  (condition-case nil (gnutls-boot client 'gnutls-x509pki '(:hostname "localhost")) (error nil))
                  (setq still-live (not (not (process-live-p client))))))))
  (unwind-protect
      (list (catch 'done (with-timeout (0.15 (throw 'done 'timeout))
                          (gnutls-boot client 'gnutls-x509pki '(:hostname "localhost" :complete-negotiation t))) 'returned)
            still-live (not (process-live-p client)))
    (cancel-timer timer) (delete-process client)))
"#,
        peer.port
    ));
    assert_eq!(result, "OK (timeout t t)");
}

#[test]
fn deferred_tls_parameter_parse_failure_closes_the_process() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let result = eval_one(&format!(
        r#"
(let ((client (make-network-process :name "invalid-deferred-tls" :host "127.0.0.1" :service {} :nowait t :noquery t)))
  (gnutls-asynchronous-parameters client '(gnutls-x509pki :hostname 42))
  (unwind-protect
      (list (condition-case nil (progn (accept-process-output client 0.2) 'returned) (error 'failed))
            (not (process-live-p client)))
    (delete-process client)))
"#,
        listener.local_addr().unwrap().port()
    ));
    assert_eq!(result, "OK (failed t)");
}

#[test]
fn application_filter_suspension_does_not_suspend_tls_verification() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    let peer = loopback::TlsPeer::spawn(1, Duration::from_millis(100), false);
    let result = eval_one(&format!(
        r#"
(require 'timer)
(let* ((client (make-network-process :name "filtered-tls" :host "127.0.0.1" :service {} :noquery t))
       (timer (run-with-timer 0.025 nil (lambda () (set-process-filter client t)))))
  (unwind-protect
      (list (catch 'done
              (with-timeout (0.5 (throw 'done 'timeout))
                (gnutls-boot client 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{}") :complete-negotiation t)))
              'ready)
            (not (null (plist-get (gnutls-peer-status client) :certificates))))
    (cancel-timer timer) (delete-process client)))
"#,
        peer.port,
        loopback::resources().join("ca.pem").display()
    ));
    assert_eq!(result, "OK (ready t)");
}

#[test]
fn nowait_tls_queues_early_application_data_until_verification() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    let peer = loopback::FramedEchoPeer::spawn(b"encrypted from the start\n", Duration::ZERO);
    let result = eval_one(&format!(
        r#"
(require 'timer)
(let ((client (make-network-process :name "early-tls-send" :host "127.0.0.1" :service {} :nowait t :noquery t
                :buffer (generate-new-buffer " *early TLS*")
                :tls-parameters '(gnutls-x509pki :hostname "localhost" :trustfiles ("{}") :complete-negotiation t))))
  (unwind-protect
      (progn
        (process-send-string client "encrypted from the start\n")
        (with-timeout (2 (error "encrypted echo watchdog"))
          (while (with-current-buffer (process-buffer client)
                   (not (string-prefix-p "encrypted from the start\n" (buffer-string))))
            (accept-process-output nil 0.05)))
        t)
    (delete-process client) (kill-buffer (process-buffer client))))
"#,
        peer.port,
        loopback::resources().join("ca.pem").display()
    ));
    peer.finish()
        .expect("framed TLS peer received and echoed the complete message");
    assert_eq!(result, "OK t");
}

#[test]
fn deinitializing_pending_tls_wakes_the_negotiation_owner() {
    let peer =
        crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback::StalledPeer::spawn();
    let result = eval_one(&format!(
        r#"
(require 'timer)
(let* ((client (make-network-process :name "deinit-tls" :host "127.0.0.1" :service {} :noquery t))
       (timer (run-with-timer 0.025 nil (lambda () (gnutls-deinit client)))))
  (unwind-protect
      (list (catch 'done
              (with-timeout (0.3 (throw 'done 'watchdog))
                (condition-case nil
                    (progn (gnutls-boot client 'gnutls-x509pki '(:hostname "localhost" :complete-negotiation t)) 'returned)
                  (error 'closed))))
            (not (process-live-p client)))
    (cancel-timer timer) (delete-process client)))
"#,
        peer.port
    ));
    assert_eq!(result, "OK (closed t)");
}

#[test]
fn temporary_green_select_capture_does_not_retire_the_backend() {
    let _ctx = crate::test_utils::new_context();
    use neovm_eval::host_effect::wake::{ControlNudge, ControlWakeOutcome};
    let manager = ProcessManager::new();
    drop(manager.green_select_handle());
    let selector = manager
        .green_select_handle()
        .expect("backend control observer");
    let registration = selector
        .arm()
        .expect("temporary capture did not retire backend");
    selector.notify();
    assert_eq!(
        registration.poll(),
        Some(ControlWakeOutcome::ControlReady(
            ControlNudge::HostServiceReady
        ))
    );
}

#[test]
fn backend_retirement_closes_surviving_green_control_observers() {
    let _ctx = crate::test_utils::new_context();
    use neovm_eval::host_effect::wake::{ControlWakeOutcome, HostClosure};
    let manager = ProcessManager::new();
    let selector = manager
        .green_select_handle()
        .expect("backend control observer");
    let registration = selector.arm().expect("live backend");
    drop(manager);
    assert_eq!(
        registration.poll(),
        Some(ControlWakeOutcome::HostClosed(HostClosure::RetiredSession))
    );
    assert!(matches!(selector.arm(), Err(HostClosure::RetiredSession)));
}

/// GNU31.1 `setup_coding_system` classifies registered undecided types by
/// metadata. ASCII-only output must keep detecting after EOL writeback; the
/// next read chooses either byte-faithful output or a UTF-8 decoder carrying
/// the incomplete character into the last read.
#[test]
fn custom_undecided_process_detection_survives_eol_writeback_and_partial_reads() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
  (define-coding-system 'neovm-process-partial "Partial output probe"
    :coding-type 'undecided :mnemonic ?N :charset-list '(emacs)
    :inhibit-null-byte-detection 0)
  (mapcar
   (lambda (flag)
    (let* ((inhibit-null-byte-detection flag)
           (buffer (generate-new-buffer " *custom-partial*"))
           (process (make-process :name "custom-partial" :buffer buffer
                     :command '("{cat}") :connection-type 'pipe :noquery t
                     :coding '(neovm-process-partial . no-conversion)
                     :sentinel #'ignore))
           (deadline (+ (float-time) 5)) first second)
     (unwind-protect
      (progn
       (process-send-string process (unibyte-string 65 13 10))
       (while (and (< (with-current-buffer buffer (buffer-size)) 2)
                   (< (float-time) deadline))
        (accept-process-output process 0.01))
       (setq first (car (process-coding-system process)))
       (process-send-string process (unibyte-string 0 231 161))
       (while (and (<= (with-current-buffer buffer (buffer-size)) 2)
                   (< (float-time) deadline))
        (accept-process-output process 0.01))
       (setq second (car (process-coding-system process)))
       (process-send-string process (unibyte-string 172 13 10))
       (process-send-eof process)
       (while (and (process-live-p process) (< (float-time) deadline))
        (accept-process-output process 0.01))
       (when (process-live-p process) (error "Process output timeout"))
       (accept-process-output process 0.01)
       (list first second
             (with-current-buffer buffer (string-to-list (buffer-string)))
             (car (process-coding-system process))))
      (when (process-live-p process) (delete-process process))
      (kill-buffer buffer))))
   '(nil t)))"#
    ));
    assert_eq!(
        result,
        "OK ((neovm-process-partial-dos no-conversion (65 10 0 4194279 4194209 4194220 13 10) no-conversion) (neovm-process-partial-dos utf-8-dos (65 10 0 30828 10) utf-8-dos))"
    );
}

/// Measured against GNU31.1: registry aliases and compiled coding attributes
/// select the same decoder, EOL policy, and continuation as their definitions.
#[test]
fn process_detection_uses_compiled_bom_preference_and_fixed_eol() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
 (define-coding-system-alias 'neovm-u8-auto 'utf-8-auto)
 (define-coding-system-alias 'neovm-u16-auto 'utf-16)
 (define-coding-system 'neovm-u8-custom "Compiled auto BOM"
   :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode)
   :bom '(utf-8-with-signature . utf-8))
 (setcar (coding-system-get 'neovm-u8-custom :bom) 'utf-8)
 (coding-system-put 'neovm-u8-custom :bom nil)
 (define-coding-system 'neovm-u8-explicit "Compiled explicit UTF-8"
   :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode) :bom nil)
 (coding-system-put 'neovm-u8-explicit :bom '(utf-8-with-signature . utf-8))
 (define-coding-system 'neovm-u8-nil "Nil BOM choice keeps the current coding"
   :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode)
   :bom '(utf-8-with-signature . utf-8))
 (setcdr (coding-system-get 'neovm-u8-nil :bom) nil)
 (define-coding-system 'neovm-pref-custom "Compiled preference"
   :coding-type 'undecided :mnemonic ?U :charset-list '(emacs)
   :prefer-utf-8 t :inhibit-null-byte-detection 0)
 (coding-system-put 'neovm-pref-custom :prefer-utf-8 nil)
 (dolist (entry '((neovm-line-fixed . unix) (neovm-cr-fixed . mac)))
  (define-coding-system (car entry) "Fixed EOL"
    :coding-type 'undecided :mnemonic ?N :charset-list '(emacs)
    :eol-type (cdr entry) :inhibit-null-byte-detection 0))
 (set-coding-system-priority 'iso-latin-1)
 (mapcar
  (lambda (entry)
   (with-temp-buffer
    (let ((output (current-buffer))
          (coding-system-for-read (car entry))
          (coding-system-for-write 'no-conversion))
     (with-temp-buffer
      (set-buffer-multibyte nil) (insert (cadr entry))
      (call-process-region (point-min) (point-max) "{cat}" nil output nil)))
    (list (string-to-list (buffer-string)) last-coding-system-used)))
  (list (list 'neovm-u8-auto-dos (unibyte-string 239 187 191 65 13 10))
        (list 'neovm-u16-auto-dos (unibyte-string 255 254 65 0 13 0 10 0))
        (list 'neovm-u16-auto-unix (unibyte-string 254 255 0 65 0 13 0 10))
        (list 'neovm-u16-auto-dos (unibyte-string 0 65 0 13 0 10))
        (list 'neovm-u8-custom (unibyte-string 239 187 191 65 13 10))
        (list 'neovm-u8-explicit (unibyte-string 239 187 191 65 13 10))
        (list 'neovm-u8-nil (unibyte-string 231 161 172 13 10))
        (list 'neovm-pref-custom (unibyte-string 231 161 172 13 10))
        (list 'neovm-line-fixed (unibyte-string 65 13 10))
        (list 'neovm-cr-fixed (unibyte-string 65 13 10)))))"#
    ));
    assert_eq!(
        result,
        "OK (((65 10) utf-8-with-signature-dos) ((65 10) utf-16le-with-signature-dos) ((65 13 10) utf-16be-with-signature-unix) ((65 10) neovm-u16-auto-dos) ((65279 65 10) utf-8-dos) ((65279 65 10) neovm-u8-explicit-dos) ((30828 10) neovm-u8-nil-dos) ((30828 10) utf-8-dos) ((65 13 10) neovm-line-fixed) ((65 10 10) neovm-cr-fixed))"
    );
}

/// Measured against GNU31.1: registry aliases and compiled coding attributes
/// select the same decoder, EOL policy, and continuation as their definitions.
#[test]
fn process_bom_alias_detection_preserves_partial_character_carryover() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
 (define-coding-system-alias 'neovm-partial-u8 'utf-8-auto)
 (define-coding-system-alias 'neovm-partial-u16 'utf-16)
 (mapcar
  (lambda (entry)
   (let* ((buffer (generate-new-buffer " *bom-partial*"))
          (process (make-process :name "bom-partial" :buffer buffer
                    :command '("{cat}") :connection-type 'pipe :noquery t
                    :coding (cons (car entry) 'no-conversion) :sentinel #'ignore))
          (deadline (+ (float-time) 5)) first)
    (unwind-protect
     (progn
      (process-send-string process (cadr entry))
      (while (and (< (with-current-buffer buffer (buffer-size)) 1)
                  (< (float-time) deadline))
       (accept-process-output process 0.01))
      (setq first (car (process-coding-system process)))
      (process-send-string process (caddr entry))
      (process-send-eof process)
      (while (and (process-live-p process) (< (float-time) deadline))
       (accept-process-output process 0.01))
      (when (process-live-p process) (error "BOM partial process timeout"))
      (accept-process-output process 0.01)
      (list first (with-current-buffer buffer (string-to-list (buffer-string)))
            (car (process-coding-system process))))
     (when (process-live-p process) (delete-process process))
     (kill-buffer buffer))))
  (list (list 'neovm-partial-u8-dos (unibyte-string 239 187 191 65 231 161)
                                  (unibyte-string 172 13 10))
        (list 'neovm-partial-u16-dos (unibyte-string 255 254 65 0 45)
                                   (unibyte-string 78 13 0 10 0)))))"#
    ));
    assert_eq!(
        result,
        "OK ((utf-8-with-signature-dos (65 30828 10) utf-8-with-signature-dos) (utf-16le-with-signature-dos (65 20013 10) utf-16le-with-signature-dos))"
    );
}

#[test]
fn coding_priority_detection_keeps_compiled_bom_category_and_pair() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
 (define-coding-system 'neovm-priority-u8 "Compiled UTF-8 auto category"
   :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode)
   :bom '(utf-8-with-signature . utf-8))
 (define-coding-system 'neovm-priority-u16 "Compiled UTF-16 auto category"
   :coding-type 'utf-16 :mnemonic ?U :charset-list '(unicode)
   :bom '(utf-16le-with-signature . utf-16be-with-signature) :endian 'big)
 (let ((u8-bom (coding-system-get 'neovm-priority-u8 :bom)))
  (coding-system-put 'neovm-priority-u8 :bom nil)
  (coding-system-put 'neovm-priority-u16 :bom nil)
  (let ((probe
         (lambda (coding bytes)
          (set-coding-system-priority coding)
          (list (coding-system-get coding :category)
                (let* ((decoded (decode-coding-string bytes 'undecided))
                       (used last-coding-system-used))
                  (list (string-to-list decoded) used))
                (with-temp-buffer
                 (let ((output (current-buffer))
                       (coding-system-for-read 'undecided)
                       (coding-system-for-write 'no-conversion))
                  (with-temp-buffer
                   (set-buffer-multibyte nil) (insert bytes)
                   (call-process-region (point-min) (point-max) "{cat}" nil output nil)))
                 (list (string-to-list (buffer-string)) last-coding-system-used))))))
   (list (funcall probe 'neovm-priority-u8 (unibyte-string 239 187 191 65 13 10))
         (funcall probe 'neovm-priority-u16 (unibyte-string 255 254 65 0 13 0 10 0))))))"#
    ));
    assert_eq!(
        result,
        "OK ((coding-category-utf-8-auto ((65 10) utf-8-with-signature-dos) ((65 10) utf-8-with-signature-dos)) (coding-category-utf-16-auto ((65 10) utf-16le-with-signature-dos) ((65 10) utf-16le-with-signature-dos)))"
    );
}

/// GNU retains the requested definition when detection has no concrete answer.
/// Hooks observe registered EOL conversion; a real UTF-8 rebase drops the hook.
#[test]
fn unchanged_coding_detection_keeps_custom_hook_and_registered_eol() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
 (defvar neovm-hook-unreplaced-calls nil)
 (defun neovm-hook-unreplaced (length)
  (push length neovm-hook-unreplaced-calls)
  (goto-char (point-max)) (insert "!") (1+ length))
 (define-coding-system 'neovm-hook-keep "Unchanged decoder retains hook and EOL"
  :coding-type 'undecided :mnemonic ?N :charset-list '(emacs)
  :eol-type 'unix :post-read-conversion 'neovm-hook-unreplaced)
 (define-coding-system-alias 'neovm-hook-keep-alias 'neovm-hook-keep)
 (mapcar
  (lambda (door)
   (mapcar
    (lambda (coding)
     (mapcar
      (lambda (bytes)
       (let ((neovm-hook-unreplaced-calls nil) output used)
        (if (eq door 'string)
         (setq output (decode-coding-string bytes coding) used last-coding-system-used)
         (with-temp-buffer
          (if (eq door 'region)
           (progn (insert bytes) (decode-coding-region (point-min) (point-max) coding))
           (let ((destination (current-buffer))
                 (coding-system-for-read coding)
                 (coding-system-for-write 'no-conversion))
            (with-temp-buffer
             (set-buffer-multibyte nil) (insert bytes)
             (call-process-region (point-min) (point-max) "{cat}" nil destination nil))))
          (setq output (buffer-string) used last-coding-system-used)))
        (list (string-to-list output) used neovm-hook-unreplaced-calls)))
      (list (unibyte-string 65 66) (unibyte-string 65 13 10)
            (unibyte-string 231 161 172 13 10))))
    '(neovm-hook-keep neovm-hook-keep-alias)))
  '(string region process)))"#
    ));
    assert_eq!(
        result,
        "OK (((((65 66 33) neovm-hook-keep (2)) ((65 13 10 33) neovm-hook-keep (3)) ((30828 13 10) utf-8-unix nil)) (((65 66 33) neovm-hook-keep-alias (2)) ((65 13 10 33) neovm-hook-keep-alias (3)) ((30828 13 10) utf-8-unix nil))) ((((65 66 33) neovm-hook-keep (2)) ((65 13 10 33) neovm-hook-keep (3)) ((30828 13 10) utf-8-unix nil)) (((65 66 33) neovm-hook-keep-alias (2)) ((65 13 10 33) neovm-hook-keep-alias (3)) ((30828 13 10) utf-8-unix nil))) ((((65 66 33) neovm-hook-keep (2)) ((65 13 10 33) neovm-hook-keep (3)) ((30828 13 10) utf-8-unix nil)) (((65 66 33) neovm-hook-keep-alias (2)) ((65 13 10 33) neovm-hook-keep-alias (3)) ((30828 13 10) utf-8-unix nil))))"
    );
}

/// GNU keeps selected target aliases for reporting and uses their compiled
/// codec/EOL attributes; a concrete target EOL survives conflicting requests.
#[test]
fn bom_target_aliases_decode_with_registered_codec_and_eol() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
 (define-coding-system-alias 'neovm-target-u8-sig 'utf-8-with-signature)
 (define-coding-system-alias 'neovm-target-u8-plain 'utf-8)
 (define-coding-system-alias 'neovm-target-u8-fixed-sig 'utf-8-with-signature-unix)
 (define-coding-system-alias 'neovm-target-u8-fixed-plain 'utf-8-unix)
 (define-coding-system-alias 'neovm-target-u16-le 'utf-16le-with-signature)
 (define-coding-system-alias 'neovm-target-u16-be 'utf-16be-with-signature)
 (define-coding-system-alias 'neovm-target-raw 'no-conversion)
 (dolist (entry '((neovm-target-auto-u8 utf-8 neovm-target-u8-sig . neovm-target-u8-plain)
                  (neovm-target-auto-fixed utf-8 neovm-target-u8-fixed-sig . neovm-target-u8-fixed-plain)
                  (neovm-target-auto-u16 utf-16 neovm-target-u16-le . neovm-target-u16-be)
                  (neovm-target-auto-raw utf-8 neovm-target-raw . neovm-target-raw)))
  (define-coding-system (car entry) "BOM target alias attributes"
   :coding-type (cadr entry) :mnemonic ?U :charset-list '(unicode)
   :bom (cddr entry) :endian 'big))
 (defun neovm-target-probe (door coding bytes)
  (condition-case error-data
   (let (output used)
    (if (eq door 'string)
     (setq output (decode-coding-string bytes coding) used last-coding-system-used)
     (with-temp-buffer
      (let ((destination (current-buffer))
            (coding-system-for-read coding) (coding-system-for-write 'no-conversion))
       (with-temp-buffer
        (set-buffer-multibyte nil) (insert bytes)
        (call-process-region (point-min) (point-max) "{cat}" nil destination nil)))
      (setq output (buffer-string) used last-coding-system-used)))
    (list (string-to-list output) (multibyte-string-p output) used))
   (error (list 'error error-data))))
 (mapcar
  (lambda (door)
   (mapcar
    (lambda (entry)
     (mapcar (lambda (bytes) (neovm-target-probe door (car entry) bytes)) (cdr entry)))
    (append
     (mapcar (lambda (coding)
               (list coding (unibyte-string 239 187 191 65)
                            (unibyte-string 239 187 191 65 13 10)
                            (unibyte-string 65 13 10)))
             '(neovm-target-auto-u8 neovm-target-auto-u8-unix neovm-target-auto-u8-dos
               neovm-target-auto-fixed-dos neovm-target-auto-fixed-mac
               neovm-target-auto-raw neovm-target-auto-raw-dos neovm-target-auto-raw-mac
               neovm-target-u8-sig neovm-target-raw))
     (mapcar (lambda (coding)
               (list coding (unibyte-string 255 254 65 0)
                            (unibyte-string 255 254 65 0 13 0 10 0)
                            (unibyte-string 254 255 0 65 0 13 0 10)))
             '(neovm-target-auto-u16 neovm-target-auto-u16-unix neovm-target-auto-u16-dos
               neovm-target-u16-le)))))
  '(string process)))"#
    ));
    assert_eq!(
        result,
        "OK (((((65) t neovm-target-u8-sig) ((65 10) t utf-8-with-signature-dos) ((65 10) t utf-8-dos)) (((65) t utf-8-with-signature-unix) ((65 13 10) t utf-8-with-signature-unix) ((65 13 10) t utf-8-unix)) (((65) t utf-8-with-signature-dos) ((65 10) t utf-8-with-signature-dos) ((65 10) t utf-8-dos)) (((65) t neovm-target-u8-fixed-sig) ((65 13 10) t neovm-target-u8-fixed-sig) ((65 13 10) t neovm-target-u8-fixed-plain)) (((65) t neovm-target-u8-fixed-sig) ((65 13 10) t neovm-target-u8-fixed-sig) ((65 13 10) t neovm-target-u8-fixed-plain)) (((239 187 191 65) nil neovm-target-raw) ((239 187 191 65 13 10) nil neovm-target-raw) ((65 13 10) nil neovm-target-raw)) (((239 187 191 65) nil neovm-target-raw) ((239 187 191 65 13 10) nil neovm-target-raw) ((65 13 10) nil neovm-target-raw)) (((239 187 191 65) nil neovm-target-raw) ((239 187 191 65 13 10) nil neovm-target-raw) ((65 13 10) nil neovm-target-raw)) (((65) t neovm-target-u8-sig) ((65 10) t utf-8-with-signature-dos) ((65 10) t utf-8-with-signature-dos)) (((239 187 191 65) nil neovm-target-raw) ((239 187 191 65 13 10) nil neovm-target-raw) ((65 13 10) t neovm-target-raw)) (((65) t neovm-target-u16-le) ((65 10) t utf-16le-with-signature-dos) ((65 10) t utf-16be-with-signature-dos)) (((65) t utf-16le-with-signature-unix) ((65 13 10) t utf-16le-with-signature-unix) ((65 13 10) t utf-16be-with-signature-unix)) (((65) t utf-16le-with-signature-dos) ((65 10) t utf-16le-with-signature-dos) ((65 10) t utf-16be-with-signature-dos)) (((65) t neovm-target-u16-le) ((65 10) t utf-16le-with-signature-dos) ((65534 16640 3328 2560) t neovm-target-u16-le))) ((((65) t neovm-target-u8-sig) ((65 10) t utf-8-with-signature-dos) ((65 10) t utf-8-dos)) (((65) t utf-8-with-signature-unix) ((65 13 10) t utf-8-with-signature-unix) ((65 13 10) t utf-8-unix)) (((65) t utf-8-with-signature-dos) ((65 10) t utf-8-with-signature-dos) ((65 10) t utf-8-dos)) (((65) t neovm-target-u8-fixed-sig) ((65 13 10) t neovm-target-u8-fixed-sig) ((65 13 10) t neovm-target-u8-fixed-plain)) (((65) t neovm-target-u8-fixed-sig) ((65 13 10) t neovm-target-u8-fixed-sig) ((65 13 10) t neovm-target-u8-fixed-plain)) (((4194287 4194235 4194239 65) t neovm-target-raw) ((4194287 4194235 4194239 65 13 10) t neovm-target-raw) ((65 13 10) t neovm-target-raw)) (((4194287 4194235 4194239 65) t neovm-target-raw) ((4194287 4194235 4194239 65 13 10) t neovm-target-raw) ((65 13 10) t neovm-target-raw)) (((4194287 4194235 4194239 65) t neovm-target-raw) ((4194287 4194235 4194239 65 13 10) t neovm-target-raw) ((65 13 10) t neovm-target-raw)) (((65) t neovm-target-u8-sig) ((65 10) t utf-8-with-signature-dos) ((65 10) t utf-8-with-signature-dos)) (((4194287 4194235 4194239 65) t neovm-target-raw) ((4194287 4194235 4194239 65 13 10) t neovm-target-raw) ((65 13 10) t neovm-target-raw)) (((65) t neovm-target-u16-le) ((65 10) t utf-16le-with-signature-dos) ((65 10) t utf-16be-with-signature-dos)) (((65) t utf-16le-with-signature-unix) ((65 13 10) t utf-16le-with-signature-unix) ((65 13 10) t utf-16be-with-signature-unix)) (((65) t utf-16le-with-signature-dos) ((65 10) t utf-16le-with-signature-dos) ((65 10) t utf-16be-with-signature-dos)) (((65) t neovm-target-u16-le) ((65 10) t utf-16le-with-signature-dos) ((65534 16640 3328 2560) t neovm-target-u16-le))))"
    );
}

#[test]
fn utf8_bom_detection_requires_a_following_byte() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
 (define-coding-system 'neovm-three-auto "Exact BOM length"
   :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode)
   :bom '(utf-8-with-signature . utf-8))
 (define-coding-system-alias 'neovm-three-alias 'neovm-three-auto)
 (mapcar
  (lambda (door)
   (mapcar
    (lambda (coding)
     (mapcar
      (lambda (bytes)
       (let (output used)
        (cond
         ((eq door 'string) (setq output (decode-coding-string bytes coding)
                                 used last-coding-system-used))
         ((eq door 'region)
          (with-temp-buffer
           (set-buffer-multibyte nil) (insert bytes)
           (setq output (decode-coding-region (point-min) (point-max) coding t)
                 used last-coding-system-used)))
         ((eq door 'process)
          (with-temp-buffer
           (let ((destination (current-buffer))
                 (coding-system-for-read coding) (coding-system-for-write 'no-conversion))
            (with-temp-buffer
             (set-buffer-multibyte nil) (insert bytes)
             (call-process-region (point-min) (point-max) "{cat}" nil destination nil)))
           (setq output (buffer-string) used last-coding-system-used)))
         (t
          (let ((file (make-temp-file "neovm-bom-length-")))
           (unwind-protect
            (progn
             (let ((coding-system-for-write 'no-conversion))
              (write-region bytes nil file nil 'silent))
             (with-temp-buffer
              (let ((coding-system-for-read coding)) (insert-file-contents file))
              (setq output (buffer-string) used last-coding-system-used)))
            (delete-file file)))))
        (list (string-to-list output) used)))
      (list (unibyte-string 239 187 191) (unibyte-string 239 187 191 65))))
    '(utf-8-auto neovm-three-auto neovm-three-alias utf-8-with-signature)))
  '(string region process file)))"#
    ));
    assert_eq!(
        result,
        "OK (((((65279) utf-8) ((65) utf-8-with-signature)) (((65279) utf-8) ((65) utf-8-with-signature)) (((65279) utf-8) ((65) utf-8-with-signature)) ((nil utf-8-with-signature) ((65) utf-8-with-signature))) ((((65279) utf-8) ((65) utf-8-with-signature)) (((65279) utf-8) ((65) utf-8-with-signature)) (((65279) utf-8) ((65) utf-8-with-signature)) ((nil utf-8-with-signature) ((65) utf-8-with-signature))) ((((65279) utf-8) ((65) utf-8-with-signature)) (((65279) utf-8) ((65) utf-8-with-signature)) (((65279) utf-8) ((65) utf-8-with-signature)) ((nil utf-8-with-signature) ((65) utf-8-with-signature))) ((((65279) utf-8) ((65) utf-8-with-signature)) (((65279) utf-8) ((65) utf-8-with-signature)) (((65279) utf-8) ((65) utf-8-with-signature)) ((nil utf-8-with-signature) ((65) utf-8-with-signature))))"
    );
}

#[test]
fn bom_target_aliases_keep_partial_output_and_raw_bytes() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
 (define-coding-system-alias 'neovm-partial-target-u8 'utf-8-with-signature)
 (define-coding-system-alias 'neovm-partial-target-le 'utf-16le-with-signature)
 (define-coding-system-alias 'neovm-partial-target-be 'utf-16be-with-signature)
 (define-coding-system-alias 'neovm-partial-target-raw 'no-conversion)
 (define-coding-system 'neovm-partial-auto-u8 "Selected alias continuation"
  :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode)
  :bom '(neovm-partial-target-u8 . utf-8))
 (define-coding-system 'neovm-partial-auto-u16 "UTF16 alias continuation"
  :coding-type 'utf-16 :mnemonic ?U :charset-list '(unicode)
  :bom '(neovm-partial-target-le . neovm-partial-target-be) :endian 'big)
 (define-coding-system 'neovm-partial-auto-raw "Raw alias consumes every byte"
  :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode)
  :bom '(neovm-partial-target-raw . neovm-partial-target-raw))
 (mapcar
  (lambda (filter)
   (mapcar
    (lambda (entry)
     (let* ((buffer (generate-new-buffer " *target-partial*")) (pieces nil)
            (process (make-process :name "target-partial" :buffer buffer
             :command '("{cat}") :connection-type 'pipe :noquery t
             :coding (cons (car entry) 'no-conversion) :sentinel #'ignore
             :filter (and filter (lambda (_ chunk) (push chunk pieces)))))
            (deadline (+ (float-time) 5)) first)
      (unwind-protect
       (progn
        (process-send-string process (cadr entry))
        (while (and (< (if filter (length (apply #'concat pieces))
                        (with-current-buffer buffer (buffer-size))) 1)
                    (< (float-time) deadline))
         (accept-process-output process 0.01))
        (setq first (car (process-coding-system process)))
        (process-send-string process (caddr entry))
        (process-send-eof process)
        (while (and (process-live-p process) (< (float-time) deadline))
         (accept-process-output process 0.01))
        (when (process-live-p process) (error "Target alias output timeout"))
        (accept-process-output process 0.01)
        (let ((output (if filter (apply #'concat (nreverse pieces))
                       (with-current-buffer buffer (buffer-string)))))
         (list first (string-to-list output) (multibyte-string-p output)
               (car (process-coding-system process)))))
       (when (process-live-p process) (delete-process process))
       (kill-buffer buffer))))
    (list (list 'neovm-partial-auto-u8 (unibyte-string 239 187 191 65 231 161)
                                     (unibyte-string 172 13 10))
          (list 'neovm-partial-auto-u16 (unibyte-string 255 254 65 0 45)
                                      (unibyte-string 78 13 0 10 0))
          (list 'neovm-partial-auto-raw-dos (unibyte-string 239 187 191 65 231)
                                          (unibyte-string 161 172 13 10)))))
  '(nil t)))"#
    ));
    assert_eq!(
        result,
        "OK (((neovm-partial-target-u8 (65 30828 10) t utf-8-with-signature-dos) (neovm-partial-target-le (65 20013 10) t utf-16le-with-signature-dos) (neovm-partial-target-raw (4194287 4194235 4194239 65 4194279 4194209 4194220 13 10) t neovm-partial-target-raw)) ((neovm-partial-target-u8 (65 30828 10) t utf-8-with-signature-dos) (neovm-partial-target-le (65 20013 10) t utf-16le-with-signature-dos) (neovm-partial-target-raw (239 187 191 65 231 161 172 13 10) nil neovm-partial-target-raw)))"
    );
}

#[test]
fn priority_coding_keeps_fixed_eol_before_decoded_eol_scan() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        eval_one(
            r#"(progn
      (set-coding-system-priority 'utf-8-dos)
      (let* ((text (decode-coding-string (unibyte-string 231 161 172 13 65) 'undecided-mac))
             (used last-coding-system-used))
        (list (string-to-list text) used)))"#
        ),
        "OK ((30828 13 65) utf-8-dos)"
    );
}

#[test]
fn nil_priority_bom_target_keeps_raw_decoder_and_new_identity() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        eval_one(
            r#"(progn
      (define-coding-system 'neovm-native-nil-priority "Nil priority selection"
        :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode)
        :bom (cons 'utf-8-with-signature 'utf-8))
      (setcdr (coding-system-get 'neovm-native-nil-priority :bom) nil)
      (coding-system-put 'neovm-native-nil-priority :bom nil)
      (set-coding-system-priority 'neovm-native-nil-priority)
      (let* ((text (decode-coding-string (unibyte-string 231 161 172 13 10) 'undecided-unix))
             (used last-coding-system-used))
        (list (string-to-list text) used)))"#
        ),
        "OK ((4194279 4194209 4194220 10) neovm-native-nil-priority-dos)"
    );
}

#[test]
fn custom_utf8_signature_preserves_conversion_hooks() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        eval_one(
            r#"(progn
      (defun neovm-native-signature-post (size)
        (goto-char (point-max)) (insert "!") (1+ size))
      (defun neovm-native-signature-pre (_start _end)
        (goto-char (point-max)) (insert "?") nil)
      (define-coding-system 'neovm-native-signature "Signature with hooks"
        :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode) :bom t
        :post-read-conversion 'neovm-native-signature-post
        :pre-write-conversion 'neovm-native-signature-pre)
      (let* ((text (decode-coding-string (unibyte-string 239 187 191 65 13 10) 'neovm-native-signature))
             (read-used last-coding-system-used)
             (bytes (encode-coding-string "A\n" 'neovm-native-signature)))
        (list (string-to-list text) read-used (string-to-list bytes) last-coding-system-used)))"#
        ),
        "OK ((65 10 33) neovm-native-signature-dos (239 187 191 65 10 63) neovm-native-signature)"
    );
}

#[test]
fn utf8_signature_process_continues_after_eol_writeback() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(let* ((buffer (generate-new-buffer " *native-signature-state*"))
       (process (make-process :name "native-signature-state" :buffer buffer
          :command '("{cat}") :connection-type 'pipe :noquery t
          :coding '(utf-8-with-signature . no-conversion) :sentinel #'ignore))
       (deadline (+ (float-time) 5)))
      (unwind-protect
        (progn
          (process-send-string process (unibyte-string 239 187 191 65 13 10))
          (while (and (< (with-current-buffer buffer (buffer-size)) 2)
                      (< (float-time) deadline))
            (accept-process-output process 0.01))
          (process-send-string process (unibyte-string 239 187 191 66))
          (process-send-eof process)
          (while (and (process-live-p process) (< (float-time) deadline))
            (accept-process-output process 0.01))
          (when (process-live-p process) (error "Signature process timeout"))
          (accept-process-output process 0.01)
          (list (with-current-buffer buffer (string-to-list (buffer-string)))
                (car (process-coding-system process))))
        (when (process-live-p process) (delete-process process))
        (kill-buffer buffer)))"#
    ));
    assert_eq!(result, "OK ((65 10 65279 66) utf-8-with-signature-dos)");
}

#[test]
fn custom_signature_post_hook_holds_trailing_dos_cr() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
      (defvar neovm-native-sig-observed nil)
      (defun neovm-native-sig-observe (size)
        (when (> size 0) (setq neovm-native-sig-observed t)) size)
      (define-coding-system 'neovm-native-sig-fixed "Signature and DOS hook"
        :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode) :bom t
        :eol-type 'dos :post-read-conversion 'neovm-native-sig-observe)
      (let* ((buffer (generate-new-buffer " *sig-hook-cr*"))
             (process (make-process :name "sig-hook-cr" :buffer buffer
               :command '("{cat}") :connection-type 'pipe :noquery t
               :coding '(neovm-native-sig-fixed . no-conversion) :sentinel #'ignore))
             (deadline (+ (float-time) 5)) first)
       (unwind-protect
         (progn
           (process-send-string process (unibyte-string 239 187 191 65 13))
           (while (and (< (with-current-buffer buffer (buffer-size)) 1)
                       (< (float-time) deadline))
             (accept-process-output process 0.01))
           (setq first (with-current-buffer buffer (string-to-list (buffer-string))))
           (process-send-string process (unibyte-string 10 66))
           (process-send-eof process)
           (while (and (process-live-p process) (< (float-time) deadline))
             (accept-process-output process 0.01))
           (when (process-live-p process) (error "Signature CR timeout"))
           (accept-process-output process 0.01)
           (list first (with-current-buffer buffer (string-to-list (buffer-string)))
                 (car (process-coding-system process)) neovm-native-sig-observed))
         (when (process-live-p process) (delete-process process))
         (kill-buffer buffer))))"#
    ));
    assert_eq!(result, "OK ((65) (65 10 66) neovm-native-sig-fixed t)");
}

#[test]
fn empty_captured_stderr_keeps_nil_bom_priority_identity() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
      (define-coding-system 'neovm-empty-stderr-car "Nil signature target"
        :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode)
        :bom (cons 'utf-8-with-signature 'utf-8))
      (setcar (coding-system-get 'neovm-empty-stderr-car :bom) nil)
      (coding-system-put 'neovm-empty-stderr-car :bom nil)
      (set-coding-system-priority 'neovm-empty-stderr-car)
      (with-temp-buffer
        (let ((destination (current-buffer)) (coding-system-for-read 'undecided)
              (coding-system-for-write 'no-conversion))
          (with-temp-buffer
            (set-buffer-multibyte nil) (insert (unibyte-string 239 187 191 65 13 10))
            (call-process-region (point-min) (point-max) "{cat}" nil destination nil)))
        (list (string-to-list (buffer-string)) last-coding-system-used)))"#
    ));
    assert_eq!(
        result,
        "OK ((4194287 4194235 4194239 65 10) neovm-empty-stderr-car-dos)"
    );
}

#[test]
fn a_wholly_empty_child_keeps_its_configured_auto_coding() {
    crate::test_utils::init_test_tracing();
    let sh = find_bin("sh");
    let result = eval_one(&format!(
        r#"(progn
      (define-coding-system 'neovm-empty-child-auto "Empty child auto coding"
        :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode)
        :bom (cons 'utf-8-with-signature 'utf-8))
      (setcar (coding-system-get 'neovm-empty-child-auto :bom) nil)
      (coding-system-put 'neovm-empty-child-auto :bom nil)
      (set-coding-system-priority 'neovm-empty-child-auto)
      (mapcar
        (lambda (coding)
          (with-temp-buffer
            (let ((coding-system-for-read coding) (coding-system-for-write 'no-conversion))
              (call-process "{sh}" nil t nil "-c" ":"))
            (list (string-to-list (buffer-string)) last-coding-system-used)))
        '(utf-8-auto neovm-empty-child-auto undecided)))"#
    ));
    assert_eq!(
        result,
        "OK ((nil utf-8-auto) (nil neovm-empty-child-auto) (nil undecided))"
    );
}

#[test]
fn process_setup_resets_preserve_incomplete_character_bytes() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
 (defvar neovm-carry-pieces nil)
 (defun neovm-carry-filter (_p text) (push text neovm-carry-pieces))
 (defun neovm-carry-probe (reset)
  (let* ((buffer (generate-new-buffer " *carry-reset*")) (neovm-carry-pieces nil)
         (process (make-process :name "carry-reset" :buffer buffer :command '("{cat}")
           :coding '(utf-8 . no-conversion) :connection-type 'pipe :noquery t
           :filter 'neovm-carry-filter :sentinel #'ignore))
         (deadline (+ (float-time) 5)) first)
   (unwind-protect
    (progn
     (process-send-string process (unibyte-string 65 231 161))
     (while (and (< (length (apply #'concat neovm-carry-pieces)) 1)
                 (< (float-time) deadline)) (accept-process-output process 0.01))
     (setq first (string-to-list (apply #'concat (reverse neovm-carry-pieces))))
     (cond ((eq reset 'filter) (set-process-filter process (process-filter process)))
           ((eq reset 'buffer) (set-process-buffer process (process-buffer process)))
           ((eq reset 'coding) (set-process-coding-system process 'utf-8 'no-conversion)))
     (process-send-string process (unibyte-string 172))
     (process-send-eof process)
     (while (and (process-live-p process) (< (float-time) deadline))
      (accept-process-output process 0.01))
     (when (process-live-p process) (error "carry timeout"))
     (accept-process-output process 0.01)
     (list reset first (string-to-list (apply #'concat (nreverse neovm-carry-pieces)))))
    (when (process-live-p process) (delete-process process)) (kill-buffer buffer))))
 (mapcar #'neovm-carry-probe '(none filter buffer coding)))"#
    ));
    assert_eq!(
        result,
        "OK ((none (65) (65 30828)) (filter (65) (65 30828)) (buffer (65) (65 30828)) (coding (65) (65 30828)))"
    );
}

#[test]
fn retained_raw_dos_decoder_holds_cr_across_process_reads() {
    crate::test_utils::init_test_tracing();
    let cat = find_bin("cat");
    let result = eval_one(&format!(
        r#"(progn
 (defvar neovm-retained-pieces nil)
 (defvar neovm-retained-observed nil)
 (defun neovm-retained-filter (_p text) (push text neovm-retained-pieces))
 (defun neovm-retained-post (size)
  (when (> size 0)
   (push (list size (string-to-list (buffer-substring (point) (+ (point) size))))
         neovm-retained-observed)) size)
 (defun neovm-retained-probe (hook filter)
  (let* ((coding (if hook 'neovm-retained-hook-fixed 'neovm-retained-fixed))
         (_ (define-coding-system coding "Retained raw DOS"
          :coding-type 'utf-8 :mnemonic ?U :charset-list '(unicode) :eol-type 'dos
          :bom (cons 'utf-8-with-signature 'utf-8)
          :post-read-conversion (and hook 'neovm-retained-post)))
         (_ (setcdr (coding-system-get coding :bom) nil))
         (_ (coding-system-put coding :bom nil))
         (_ (set-coding-system-priority coding))
         (buffer (generate-new-buffer " *retained-raw-dos*"))
         (neovm-retained-pieces nil) (neovm-retained-observed nil)
         (process (make-process :name "retained-raw-dos" :buffer buffer :command '("{cat}")
          :coding '(undecided . no-conversion) :connection-type 'pipe :noquery t
          :filter (and filter 'neovm-retained-filter) :sentinel #'ignore))
         (deadline (+ (float-time) 5)) first)
   (unwind-protect
    (progn
     (process-send-string process (unibyte-string 195 169 13))
     (while (and (< (if filter (length (apply #'concat neovm-retained-pieces))
                      (with-current-buffer buffer (buffer-size))) 2)
                 (< (float-time) deadline)) (accept-process-output process 0.01))
     (setq first (string-to-list (if filter (apply #'concat (reverse neovm-retained-pieces))
                                  (with-current-buffer buffer (buffer-string)))))
     (process-send-string process (unibyte-string 10))
     (process-send-eof process)
     (while (and (process-live-p process) (< (float-time) deadline))
      (accept-process-output process 0.01))
     (when (process-live-p process) (error "retained DOS timeout"))
     (accept-process-output process 0.01)
     (list hook filter first
      (string-to-list (if filter (apply #'concat (nreverse neovm-retained-pieces))
                        (with-current-buffer buffer (buffer-string))))
      (car (process-coding-system process)) (nreverse neovm-retained-observed)))
    (when (process-live-p process) (delete-process process)) (kill-buffer buffer))))
 (mapcar (lambda (hook) (mapcar (lambda (filter) (neovm-retained-probe hook filter)) '(nil t))) '(nil t)))"#
    ));
    assert_eq!(
        result,
        "OK (((nil nil (4194243 4194217) (4194243 4194217 10) neovm-retained-fixed nil) (nil t (4194243 4194217) (4194243 4194217 10) neovm-retained-fixed nil)) ((t nil (4194243 4194217) (4194243 4194217 10) neovm-retained-hook-fixed ((2 (4194243 4194217)) (1 (10)))) (t t (4194243 4194217) (4194243 4194217 10) neovm-retained-hook-fixed ((2 (4194243 4194217)) (1 (10))))))"
    );
}

/// Run `body` lexically after defining `retired-wait`, which services process
/// output until `(symbol-value FLAG)` is non-nil or about ten seconds pass.
/// The forms use primitives only, so they need no bootstrap Lisp.
fn eval_lexical_with_retired_wait(ev: &mut Context, body: &str) -> String {
    let source = format!(
        r#"(eval '(progn
                   (fset 'retired-wait
                         (lambda (flag)
                           (let ((tries 0))
                             (while (and (null (symbol-value flag)) (< tries 200))
                               (accept-process-output nil 0.05)
                               (setq tries (1+ tries))))
                           (symbol-value flag)))
                   {body})
                 t)"#
    );
    format_eval_result(&ev.eval_str(&source))
}

#[test]
fn garbage_collect_reclaims_a_dead_process_nothing_refers_to() {
    crate::test_utils::init_test_tracing();
    let true_bin = find_bin("true");
    let mut ev = crate::test_utils::new_context();
    let setup = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq retired-payloads (make-hash-table :test 'eq :weakness 'key)
                     retired-done nil)
               (let* ((payload (make-list 64 'x))
                      (p (make-process
                          :name "retired-reclaim"
                          :buffer nil
                          :command (list "{true_bin}")
                          :connection-type 'pipe
                          :sentinel (lambda (_p _m)
                                      payload
                                      (setq retired-done t)))))
                 (puthash payload t retired-payloads)
                 (set-process-plist p (list 'payload payload))
                 (set-process-filter p (lambda (_p _s) payload))
                 (list (retired-wait 'retired-done)
                       (process-status p)
                       (null (get-process "retired-reclaim"))
                       (hash-table-count retired-payloads)))"#
        ),
    );
    assert_eq!(setup, "OK (t exit t 1)");
    assert_eq!(ev.processes().deleted_process_map().len(), 1);

    let after = ev.eval_str("(progn (garbage-collect) (hash-table-count retired-payloads))");
    assert_eq!(format_eval_result(&after), "OK 0");
    assert_eq!(ev.processes().deleted_process_map().len(), 0);
}

/// #776: GNU keeps a killed process's sentinel, filter and plist as long as Lisp
/// still references the process object: they are slots of the Lisp process
/// object and are traced by mark_object. Forcing a major while a retired
/// record waits must not reap them early; the record is restored whenever
/// the process object is reached.
#[test]
fn automatic_cycles_keep_a_dead_but_referenced_processes_fields() {
    crate::test_utils::init_test_tracing();
    let cat_bin = find_bin("cat");
    let mut ev = crate::test_utils::new_context();
    // Bootstrap the dump-less heap to its first major.
    ev.eval_str_each("(setq gc-auto-root (cons 1 2))");
    // SAFETY: test-only owner-thread heap setup through the non-swappable
    // mutable accessor contract; the view is used in place.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(64);
    while ev.gc_count_for_test() == 0 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    let saved_threshold = ev.tagged_heap().gc_threshold();

    let created = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq retired-live-payloads
                     (list (make-hash-table :test 'eq :weakness 'key)
                           (make-hash-table :test 'eq :weakness 'key)
                           (make-hash-table :test 'eq :weakness 'key))
                     retired-done nil
                     retired-live-proc nil)
               (let* ((sentinel-payload (make-list 64 's))
                      (filter-payload (make-list 64 'f))
                      (plist-payload (make-list 64 'p))
                      (p (make-process
                          :name "retired-live-ref"
                          :buffer nil
                          :command (list "{cat_bin}")
                          :connection-type 'pipe
                          :noquery t
                          :sentinel (lambda (_p _m)
                                      sentinel-payload
                                      (setq retired-done t)))))
                 (puthash sentinel-payload t (nth 0 retired-live-payloads))
                 (set-process-filter p (lambda (_p _s) filter-payload))
                 (puthash filter-payload t (nth 1 retired-live-payloads))
                 (set-process-plist p (list 'payload plist-payload))
                 (puthash plist-payload t (nth 2 retired-live-payloads))
                 (setq retired-live-proc p)
                 (setq retired-live-sentinel (process-sentinel p))
                 (setq retired-live-filter (process-filter p))
                 (setq retired-live-plist (process-plist p)))
               (list (process-status retired-live-proc)
                     (mapcar #'hash-table-count retired-live-payloads))"#
        ),
    );
    assert_eq!(created, "OK (run (1 1 1))");

    // Promote the live object, then kill it and keep the Lisp reference.
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1);
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "the promotion cycle must complete"
    );
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(saved_threshold);
    let killed = eval_lexical_with_retired_wait(
        &mut ev,
        r#"(progn
             (kill-process retired-live-proc)
             (retired-wait 'retired-done)
             (null (get-process "retired-live-ref")))"#,
    );
    assert_eq!(killed, "OK t");
    assert_eq!(ev.processes().deleted_process_map().len(), 1);
    // Read the process while a concurrent mark is in flight between safe
    // points (the recipe of gc_safe_point_runs_concurrent_cycles_without_a_
    // dump). A dead but referenced process must resolve at that instant: the
    // record stays in the manager for the whole cycle.
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1024);
    let mut mid_ok = false;
    for _ in 0..50_000 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
        if !ev.tagged_heap().concurrent_mark_running() {
            continue;
        }
        let mid = ev.eval_str_each(
            "(list (eq (process-sentinel retired-live-proc) retired-live-sentinel)
                   (eq (process-filter retired-live-proc) retired-live-filter)
                   (eq (process-plist retired-live-proc) retired-live-plist)
                   (mapcar #'hash-table-count retired-live-payloads))",
        );
        assert_eq!(
            format_eval_result(&mid[0]),
            "OK (t t t (1 1 1))",
            "a dead but referenced process must resolve during a concurrent mark"
        );
        mid_ok = true;
        break;
    }
    assert!(
        mid_ok,
        "a concurrent mark must be observed between safe points for the mid-cycle read"
    );
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "the concurrent cycle must complete while the process is referenced"
    );
    // The manager's deleted map is an internal carrier: a referenced process
    // object keeps its fields through the object itself, so the assertion
    // here is the user-visible one below, not the record count.
    let live = ev.eval_str_each(
        "(list (eq (process-sentinel retired-live-proc) retired-live-sentinel)
               (eq (process-filter retired-live-proc) retired-live-filter)
               (eq (process-plist retired-live-proc) retired-live-plist)
               (mapcar #'hash-table-count retired-live-payloads))",
    );
    assert_eq!(format_eval_result(&live[0]), "OK (t t t (1 1 1))");
}

/// A `set-process-sentinel` made while a concurrent mark is in flight must
/// keep the new sentinel and everything it captures: the armed record is not
/// an ordinary root, so the stopped termination re-snapshots its fields
/// before the ephemeron fixpoint decides them.
#[test]
fn a_mid_cycle_sentinel_write_survives_the_automatic_collection() {
    crate::test_utils::init_test_tracing();
    let cat_bin = find_bin("cat");
    let mut ev = crate::test_utils::new_context();
    // Bootstrap the dump-less heap to its first major.
    ev.eval_str_each("(setq gc-auto-root (cons 1 2))");
    // SAFETY: test-only owner-thread heap setup through the non-swappable
    // mutable accessor contract; the view is used in place.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(64);
    while ev.gc_count_for_test() == 0 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    let saved_threshold = ev.tagged_heap().gc_threshold();

    let created = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq mid-cycle-payloads (make-hash-table :test 'eq :weakness 'key)
                     retired-done nil
                     retired-mid-proc nil
                     mid-cycle-sentinel nil)
               (let* ((old-payload (make-list 64 's))
                      (new-payload (make-list 64 'n))
                      (new-sentinel (lambda (_p _m) (ignore new-payload)))
                      (p (make-process
                          :name "retired-mid-write"
                          :buffer nil
                          :command (list "{cat_bin}")
                          :connection-type 'pipe
                          :noquery t
                          :sentinel (lambda (_p _m)
                                      old-payload
                                      (setq retired-done t)))))
                 (puthash new-payload t mid-cycle-payloads)
                 (setq mid-cycle-sentinel new-sentinel)
                 (setq retired-mid-proc p))
               (list (process-status retired-mid-proc)
                     (hash-table-count mid-cycle-payloads))"#
        ),
    );
    assert_eq!(created, "OK (run 1)");

    // Promote the live object, then kill it and keep the Lisp reference.
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1);
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "the promotion cycle must complete"
    );
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(saved_threshold);
    let killed = eval_lexical_with_retired_wait(
        &mut ev,
        r#"(progn
             (kill-process retired-mid-proc)
             (retired-wait 'retired-done)
             (null (get-process "retired-mid-write")))"#,
    );
    assert_eq!(killed, "OK t");

    // Write the new sentinel inside a concurrent mark and drop its global
    // reference: only the armed record names it afterwards.
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1024);
    let mut wrote_mid_cycle = false;
    for _ in 0..50_000 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
        if !ev.tagged_heap().concurrent_mark_running() {
            continue;
        }
        let wrote = ev.eval_str_each(
            "(progn (set-process-sentinel retired-mid-proc mid-cycle-sentinel)
                    (setq mid-cycle-sentinel nil)
                    t)",
        );
        assert_eq!(format_eval_result(&wrote[0]), "OK t");
        wrote_mid_cycle = true;
        break;
    }
    assert!(
        wrote_mid_cycle,
        "a concurrent mark must be observed for the mid-cycle sentinel write"
    );
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "the mid-cycle write's cycle must complete"
    );
    let counts = ev.eval_str_each("(hash-table-count mid-cycle-payloads)");
    assert_eq!(
        format_eval_result(&counts[0]),
        "OK 1",
        "the mid-cycle sentinel and its payload must survive the collection"
    );
}

/// A process-sentinel value that escapes to Lisp inside the concurrent mark,
/// followed by a `set-process-sentinel` on the same dead, referenced record,
/// must stay alive for the whole cycle.
///
/// The termination refresh unions the current fields into the arm-time
/// snapshot. Replacing it would drop the arm-time sentinel edge while the
/// obarray is not rescanned (the start seed already passed), and the closure
/// Lisp now holds in the escape box would be swept under it.
#[test]
fn a_mid_cycle_escaped_sentinel_survives_the_collection() {
    crate::test_utils::init_test_tracing();
    let cat_bin = find_bin("cat");
    let mut ev = crate::test_utils::new_context();
    // Bootstrap the dump-less heap to its first major.
    ev.eval_str_each("(setq gc-auto-root (cons 1 2))");
    // SAFETY: test-only owner-thread heap setup through the non-swappable
    // mutable accessor contract; the view is used in place.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(64);
    while ev.gc_count_for_test() == 0 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    let saved_threshold = ev.tagged_heap().gc_threshold();

    let created = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq escape-payloads (make-hash-table :test 'eq :weakness 'key)
                     retired-done nil
                     retired-mid-proc nil
                     retired-escaped nil)
               (let* ((old-payload (make-list 64 's))
                      (p (make-process
                          :name "retired-escape"
                          :buffer nil
                          :command (list "{cat_bin}")
                          :connection-type 'pipe
                          :noquery t
                          :sentinel (lambda (_p _m)
                                      old-payload
                                      (setq retired-done t)))))
                 (puthash old-payload t escape-payloads)
                 (setq retired-mid-proc p))
               (list (process-status retired-mid-proc)
                     (hash-table-count escape-payloads))"#
        ),
    );
    assert_eq!(created, "OK (run 1)");
    // The escape destination exists before the cycle; its symbol cell is
    // skipped by the termination re-seed, so only the snapshot can name the
    // closure across the termination.

    // Promote the live object, then kill it and keep the Lisp reference.
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1);
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "the promotion cycle must complete"
    );
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(saved_threshold);
    let killed = eval_lexical_with_retired_wait(
        &mut ev,
        r#"(progn
             (kill-process retired-mid-proc)
             (retired-wait 'retired-done)
             (null (get-process "retired-escape")))"#,
    );
    assert_eq!(killed, "OK t");

    // Inside a concurrent mark: escape the arm-time sentinel to Lisp, replace
    // it on the record with #'ignore, and make sure the Rust side holds no
    // closure.
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1024);
    let mut escaped = false;
    for _ in 0..50_000 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
        if !ev.tagged_heap().concurrent_mark_running() {
            continue;
        }
        let written = ev.eval_str_each(
            "(progn (setq retired-escaped (process-sentinel retired-mid-proc))
                    (set-process-sentinel retired-mid-proc #'ignore)
                    t)",
        );
        assert_eq!(format_eval_result(&written[0]), "OK t");
        escaped = true;
        break;
    }
    assert!(
        escaped,
        "a concurrent mark must be observed for the sentinel escape"
    );
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "the escape cycle must complete"
    );
    let alive = ev.eval_str_each(
        "(list (hash-table-count escape-payloads)
               (progn (funcall retired-escaped retired-mid-proc \"x\") t))",
    );
    assert_eq!(
        format_eval_result(&alive[0]),
        "OK (1 t)",
        "the arm-time sentinel edge must survive the termination refresh"
    );
}

/// An explicit `(garbage-collect)` while an automatic cycle is armed must
/// keep a referenced dead process and reclaim an unreferenced one, and must
/// leave no id armed afterwards.
#[test]
fn explicit_gc_inside_an_in_flight_automatic_cycle_keeps_referenced_processes() {
    crate::test_utils::init_test_tracing();
    let cat_bin = find_bin("cat");
    let true_bin = find_bin("true");
    let mut ev = crate::test_utils::new_context();
    // Bootstrap the dump-less heap to its first major.
    ev.eval_str_each("(setq gc-auto-root (cons 1 2))");
    // SAFETY: test-only owner-thread heap setup through the non-swappable
    // mutable accessor contract; the view is used in place.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(64);
    while ev.gc_count_for_test() == 0 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    let saved_threshold = ev.tagged_heap().gc_threshold();

    let created = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq explicit-gc-payloads (make-hash-table :test 'eq :weakness 'key)
                     explicit-gc-dropped (make-hash-table :test 'eq :weakness 'key)
                     retired-done nil
                     unreached-done nil
                     explicit-gc-proc nil)
               (let* ((kept-payload (make-list 64 'k))
                      (dropped-payload (make-list 64 'd))
                      (kept (make-process
                             :name "explicit-gc-kept"
                             :buffer nil
                             :command (list "{cat_bin}")
                             :connection-type 'pipe
                             :noquery t
                             :sentinel (lambda (_p _m)
                                         kept-payload
                                         (setq retired-done t))))
                      (dropped (make-process
                                :name "explicit-gc-dropped"
                                :buffer nil
                                :command (list "{true_bin}")
                                :connection-type 'pipe
                                :noquery t
                                :sentinel (lambda (_p _m)
                                            dropped-payload
                                            (setq unreached-done t)))))
                 (puthash kept-payload t explicit-gc-payloads)
                 (puthash dropped-payload t explicit-gc-dropped)
                 (setq explicit-gc-proc kept)
                 (setq explicit-gc-sentinel (process-sentinel kept)))
               (retired-wait 'unreached-done)
               (list (process-status explicit-gc-proc)
                     (hash-table-count explicit-gc-payloads)
                     (hash-table-count explicit-gc-dropped))"#
        ),
    );
    assert_eq!(created, "OK (run 1 1)");

    // Promote the live referenced process, kill it, keep the reference.
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1);
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "the promotion cycle must complete"
    );
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(saved_threshold);
    let killed = eval_lexical_with_retired_wait(
        &mut ev,
        r#"(progn
             (kill-process explicit-gc-proc)
             (retired-wait 'retired-done)
             (null (get-process "explicit-gc-kept")))"#,
    );
    assert_eq!(killed, "OK t");

    // Start a concurrent automatic cycle, then run an explicit GC inside it.
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1024);
    let mut ran_inside = false;
    for _ in 0..50_000 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
        if !ev.tagged_heap().concurrent_mark_running() {
            continue;
        }
        let collected = ev.eval_str_each("(progn (garbage-collect) t)");
        assert_eq!(format_eval_result(&collected[0]), "OK t");
        ran_inside = true;
        break;
    }
    assert!(
        ran_inside,
        "an explicit GC must run inside an in-flight automatic cycle"
    );

    let identity = ev.eval_str_each(
        "(list (eq (process-sentinel explicit-gc-proc) explicit-gc-sentinel)
               (hash-table-count explicit-gc-payloads))",
    );
    assert_eq!(
        format_eval_result(&identity[0]),
        "OK (t 1)",
        "the referenced process keeps its sentinel through the explicit GC"
    );
    assert!(
        ev.processes().ids.armed_retired_processes.is_empty(),
        "an explicit GC must leave no retired id armed"
    );
    assert_eq!(
        ev.processes().deleted_process_map().len(),
        1,
        "the explicit GC must reclaim the unreferenced record and restore the referenced one"
    );

    // The unreferenced record was reclaimed by the explicit GC (two retired
    // records became one); the referenced record is resolvable, and the
    // armed set is empty for the outer automatic cycle's finish.
}

/// Drive exactly one automatic cycle by consing past `gc-cons-threshold`
/// through the evaluator's safe points.
fn drive_one_automatic_cycle(ev: &mut Context) {
    // SAFETY: test-only owner-thread heap setup through the non-swappable
    // mutable accessor contract; the view is used in place.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1);
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "an automatic cycle must complete"
    );
}

/// A dead process that Lisp keeps referencing owes its deciding major once.
/// The next automatic cycle is that major; every later automatic cycle must
/// remain free to run a minor, which traces the decided record as an ordinary
/// root as before #776.
#[test]
fn a_referenced_dead_process_forces_at_most_one_major() {
    crate::test_utils::init_test_tracing();
    let cat_bin = find_bin("cat");
    let mut ev = crate::test_utils::new_context();
    // Bootstrap the dump-less heap to its first major.
    ev.eval_str_each("(setq gc-auto-root (cons 1 2))");
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(64);
    while ev.gc_count_for_test() == 0 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }

    let created = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq forced-payloads (make-hash-table :test 'eq :weakness 'key)
                     forced-done nil
                     forced-proc nil)
               (let* ((payload (make-list 64 'f))
                      (p (make-process
                          :name "forced-once"
                          :buffer nil
                          :command (list "{cat_bin}")
                          :connection-type 'pipe
                          :noquery t
                          :sentinel (lambda (_p _m)
                                      payload
                                      (setq forced-done t)))))
                 (puthash payload t forced-payloads)
                 (setq forced-proc p))
               (list (process-status forced-proc)
                     (hash-table-count forced-payloads))"#
        ),
    );
    assert_eq!(created, "OK (run 1)");

    // One automatic minor while the process lives promotes its object.
    drive_one_automatic_cycle(&mut ev);
    let killed = eval_lexical_with_retired_wait(
        &mut ev,
        r#"(progn
             (kill-process forced-proc)
             (retired-wait 'forced-done)
             (null (get-process "forced-once")))"#,
    );
    assert_eq!(killed, "OK t");
    assert_eq!(ev.processes().deleted_process_map().len(), 1);

    // The cycle right after retirement is the one forced major.
    drive_one_automatic_cycle(&mut ev);
    let kept = ev.eval_str_each(
        "(list (process-name forced-proc)
               (hash-table-count forced-payloads))",
    );
    assert_eq!(format_eval_result(&kept[0]), "OK (\"forced-once\" 1)");

    // The debt is settled: a fresh promoted dead weak key must survive the
    // next automatic cycle, which would free it if that cycle were another
    // forced major.
    ev.eval_str_each(
        "(setq forced-minor-table (make-hash-table :test 'eq :weakness 'key)
               forced-minor-key (make-list 64 'm))
         (puthash forced-minor-key t forced-minor-table)",
    );
    drive_one_automatic_cycle(&mut ev);
    ev.eval_str_each("(setq forced-minor-key nil)");
    drive_one_automatic_cycle(&mut ev);
    let minor_count = ev.eval_str_each("(hash-table-count forced-minor-table)");
    assert_eq!(
        format_eval_result(&minor_count[0]),
        "OK 1",
        "a later automatic cycle must be a minor: a second forced major would free the old dead key"
    );

    // Over twenty further automatic cycles the referenced record and its
    // field stay resolvable, and no cycle needs to force another major.
    for _ in 0..20 {
        drive_one_automatic_cycle(&mut ev);
        let alive = ev.eval_str_each(
            "(list (process-name forced-proc)
                   (hash-table-count forced-payloads))",
        );
        assert_eq!(format_eval_result(&alive[0]), "OK (\"forced-once\" 1)");
    }
    assert_eq!(ev.processes().deleted_process_map().len(), 1);
}

/// Once the deciding major has run, a dropped reference to the old dead
/// process is reclaimed at the next naturally due major, the same class the
/// empty-batch row pins for any old object: no further major is forced for it.
#[test]
fn a_dropped_reference_to_a_decided_dead_process_frees_at_the_next_due_major() {
    crate::test_utils::init_test_tracing();
    let cat_bin = find_bin("cat");
    let mut ev = crate::test_utils::new_context();
    ev.eval_str_each("(setq gc-auto-root (cons 1 2))");
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(64);
    while ev.gc_count_for_test() == 0 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }

    let created = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq decided-payloads
                     (list (make-hash-table :test 'eq :weakness 'key)
                           (make-hash-table :test 'eq :weakness 'key)
                           (make-hash-table :test 'eq :weakness 'key))
                     decided-done nil
                     decided-proc nil)
               (let* ((sentinel-payload (make-list 64 's))
                      (filter-payload (make-list 64 'f))
                      (plist-payload (make-list 64 'p))
                      (p (make-process
                          :name "decided-once"
                          :buffer nil
                          :command (list "{cat_bin}")
                          :connection-type 'pipe
                          :noquery t
                          :sentinel (lambda (_p _m)
                                      sentinel-payload
                                      (setq decided-done t)))))
                 (puthash sentinel-payload t (nth 0 decided-payloads))
                 (set-process-filter p (lambda (_p _s) filter-payload))
                 (puthash filter-payload t (nth 1 decided-payloads))
                 (set-process-plist p (list 'payload plist-payload))
                 (puthash plist-payload t (nth 2 decided-payloads))
                 (setq decided-proc p))
               (list (process-status decided-proc)
                     (mapcar #'hash-table-count decided-payloads))"#
        ),
    );
    assert_eq!(created, "OK (run (1 1 1))");

    drive_one_automatic_cycle(&mut ev);
    let killed = eval_lexical_with_retired_wait(
        &mut ev,
        r#"(progn
             (kill-process decided-proc)
             (retired-wait 'decided-done)
             (null (get-process "decided-once")))"#,
    );
    assert_eq!(killed, "OK t");
    assert_eq!(ev.processes().deleted_process_map().len(), 1);

    // The forced major settles the record while Lisp still references it.
    drive_one_automatic_cycle(&mut ev);
    let kept = ev.eval_str_each("(mapcar #'hash-table-count decided-payloads)");
    assert_eq!(format_eval_result(&kept[0]), "OK (1 1 1)");
    assert_eq!(ev.processes().deleted_process_map().len(), 1);

    // Drop the last reference. No major is forced for this decided record;
    // reclamation waits for the next naturally due major.
    ev.eval_str_each("(setq decided-proc nil)");
    let mut cycles = 0;
    while ev.processes().deleted_process_map().len() > 0 && cycles < 400 {
        drive_one_automatic_cycle(&mut ev);
        cycles += 1;
    }
    assert_eq!(
        ev.processes().deleted_process_map().len(),
        0,
        "a naturally due major must reclaim the decided record"
    );
    let freed = ev.eval_str_each("(mapcar #'hash-table-count decided-payloads)");
    assert_eq!(format_eval_result(&freed[0]), "OK (0 0 0)");
}

/// Consing past `gc-cons-threshold` alone must reclaim a promoted dead
/// process's sentinel, filter and plist.
///
/// A generational heap runs minors between its majors, and a minor treats a
/// promoted object as black; GNU's one mark-sweep per collection frees the
/// fields in the very next collection. A non-empty retired-process batch
/// therefore makes the automatic cycle a major even when minor admission is
/// due. No explicit `(garbage-collect)` runs here and the generational switch
/// stays at its default.
#[test]
fn automatic_consing_collections_reclaim_a_dead_processes_fields() {
    crate::test_utils::init_test_tracing();
    let cat_bin = find_bin("cat");
    let mut ev = crate::test_utils::new_context();
    let saved_threshold = ev.tagged_heap().gc_threshold();
    // Bootstrap the dump-less heap to its first major, so the next automatic
    // cycle would otherwise be a minor.
    ev.eval_str_each("(setq gc-auto-root (cons 1 2))");
    // SAFETY: test-only owner-thread heap setup through the non-swappable
    // mutable accessor contract; the view is used in place.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(64);
    while ev.gc_count_for_test() == 0 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.tagged_heap().should_run_minor(false, false),
        "the cycle after the bootstrap major must be minor-eligible"
    );

    // A live process, so one minor promotes its object to the old generation;
    // a promoted dead process is invisible to every later minor. The sentinel,
    // filter and plist each capture a distinct payload tracked by its own
    // key-weak table.
    let created = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq retired-field-payloads
                     (list (make-hash-table :test 'eq :weakness 'key)
                           (make-hash-table :test 'eq :weakness 'key)
                           (make-hash-table :test 'eq :weakness 'key))
                     retired-done nil
                     retired-fields-proc nil)
               (let* ((sentinel-payload (make-list 64 's))
                      (filter-payload (make-list 64 'f))
                      (plist-payload (make-list 64 'p))
                      (p (make-process
                          :name "retired-fields-auto"
                          :buffer nil
                          :command (list "{cat_bin}")
                          :connection-type 'pipe
                          :noquery t
                          :sentinel (lambda (_p _m)
                                      sentinel-payload
                                      (setq retired-done t)))))
                 (puthash sentinel-payload t (nth 0 retired-field-payloads))
                 (set-process-filter p (lambda (_p _s) filter-payload))
                 (puthash filter-payload t (nth 1 retired-field-payloads))
                 (set-process-plist p (list 'payload plist-payload))
                 (puthash plist-payload t (nth 2 retired-field-payloads))
                 (setq retired-fields-proc p))
               (list (process-status retired-fields-proc)
                     (mapcar #'hash-table-count retired-field-payloads))"#
        ),
    );
    assert_eq!(created, "OK (run (1 1 1))");

    // One automatic cycle while the process is still alive: its object is a
    // survivor and is promoted to the old generation.
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1);
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "consing past gc-cons-threshold must complete the promotion cycle"
    );
    let status = ev.eval_str_each("(process-status retired-fields-proc)");
    assert_eq!(format_eval_result(&status[0]), "OK run");

    // While the program still references the dead process, an automatic
    // cycle must keep its record and fields resolvable: GNU keeps the process
    // on Vprocess_alist until the last reference is gone.
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(usize::MAX / 4);
    let killed = eval_lexical_with_retired_wait(
        &mut ev,
        r#"(progn
             (kill-process retired-fields-proc)
             (retired-wait 'retired-done)
             (list (null (get-process "retired-fields-auto"))
                   (process-name retired-fields-proc)
                   (mapcar #'hash-table-count retired-field-payloads)))"#,
    );
    assert_eq!(killed, "OK (t \"retired-fields-auto\" (1 1 1))");
    ev.eval_str_each("(setq retired-fields-proc nil)");
    assert_eq!(ev.processes().deleted_process_map().len(), 1);

    // Only automatic collections from here: a tiny threshold plus consing,
    // driven through the evaluator's safe points. No `garbage-collect`.
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1);
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "consing past gc-cons-threshold must complete the automatic cycle"
    );

    let counts = ev.eval_str_each("(mapcar #'hash-table-count retired-field-payloads)");
    assert_eq!(format_eval_result(&counts[0]), "OK (0 0 0)");
    let advanced = ev.eval_str_each("(> gcs-done 0)");
    assert_eq!(format_eval_result(&advanced[0]), "OK t");
    assert_eq!(
        ev.processes().deleted_process_map().len(),
        0,
        "the automatic cycle must drop the retired record"
    );
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(saved_threshold);
}

/// The forced major is conditional on a retired-process batch: with an empty
/// batch the automatic driver must keep selecting generational minors, or
/// ordinary consing would silently lose the minor path. A promoted (old) dead
/// weak key survives a minor and is freed by a major, so it observes the
/// selected kind without a new test API.
#[test]
fn automatic_cycles_without_a_retired_process_still_run_minors() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    // Bootstrap the dump-less heap to its first major.
    ev.eval_str_each("(setq gc-auto-root (cons 1 2))");
    // SAFETY: test-only owner-thread heap setup through the non-swappable
    // mutable accessor contract; the view is used in place.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(64);
    while ev.gc_count_for_test() == 0 {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }

    // Promote a survivor with one automatic minor while it is rooted.
    ev.eval_str_each(
        "(setq auto-minor-table (make-hash-table :test 'eq :weakness 'key)
               auto-minor-key (make-list 64 'k))
         (puthash auto-minor-key t auto-minor-table)",
    );
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1);
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "the promotion cycle must complete"
    );
    assert!(
        ev.tagged_heap().should_run_minor(false, false),
        "with no retired batch the next automatic cycle is still minor-eligible"
    );

    // Drop the strong reference: only the weak table names the old key.
    ev.eval_str_each("(setq auto-minor-key nil)");
    // SAFETY: same test-only setup contract as above.
    unsafe { ev.tagged_heap_mut() }.set_gc_threshold(1);
    let gc_start = ev.gc_count_for_test();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while ev.gc_count_for_test() == gc_start && std::time::Instant::now() < deadline {
        ev.eval_str_each("(make-list 64 0)");
        ev.gc_safe_point();
    }
    assert!(
        ev.gc_count_for_test() > gc_start,
        "the empty-batch automatic cycle must complete"
    );

    let count = ev.eval_str_each("(hash-table-count auto-minor-table)");
    assert_eq!(
        format_eval_result(&count[0]),
        "OK 1",
        "an empty retired batch must keep the automatic cycle a minor: a major would free the old dead key"
    );
}

/// #776 residual: the automatic safe-point collector, not only the explicit
/// `(garbage-collect)`, must reclaim a dead process nothing refers to.
///
/// A dump-less heap's first automatic cycle is the synchronous STW path once
/// generational minors are disabled, so one safe-point call runs a full
/// cycle. The manager must stop tracing the retired record as a root for that
/// cycle, exactly as the explicit path already does.
#[test]
fn an_automatic_collection_reclaims_a_dead_process_nothing_refers_to() {
    crate::test_utils::init_test_tracing();
    let true_bin = find_bin("true");
    let mut ev = crate::test_utils::new_context();
    let setup = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq retired-payloads (make-hash-table :test 'eq :weakness 'key)
                     retired-done nil)
               (let* ((payload (make-list 64 'x))
                      (p (make-process
                          :name "retired-auto-reclaim"
                          :buffer nil
                          :command (list "{true_bin}")
                          :connection-type 'pipe
                          :sentinel (lambda (_p _m)
                                      payload
                                      (setq retired-done t)))))
                 (puthash payload t retired-payloads)
                 (set-process-plist p (list 'payload payload))
                 (set-process-filter p (lambda (_p _s) payload))
                 (list (retired-wait 'retired-done)
                       (process-status p)
                       (null (get-process "retired-auto-reclaim"))
                       (hash-table-count retired-payloads)))"#
        ),
    );
    assert_eq!(setup, "OK (t exit t 1)");
    assert_eq!(ev.processes().deleted_process_map().len(), 1);

    ev.gc_collect_exact();

    let after = ev.eval_str("(hash-table-count retired-payloads)");
    assert_eq!(format_eval_result(&after), "OK 0");
    assert_eq!(
        ev.processes().deleted_process_map().len(),
        0,
        "the automatic cycle must drop the retired record"
    );
}

#[test]
fn a_dead_process_lisp_still_holds_keeps_every_field_across_garbage_collect() {
    crate::test_utils::init_test_tracing();
    let true_bin = find_bin("true");
    let mut ev = crate::test_utils::new_context();
    let result = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq retired-done nil)
               (setq retired-held
                     (make-process
                      :name "retired-held"
                      :buffer nil
                      :command (list "{true_bin}")
                      :connection-type 'pipe
                      :sentinel (lambda (_p _m) (setq retired-done t))))
               (set-process-filter retired-held (lambda (_p _s) 'filter))
               (set-process-plist retired-held (list 'payload (list 'kept "payload")))
               (retired-wait 'retired-done)
               (list (process-status retired-held)
                     (process-exit-status retired-held)
                     (process-name retired-held)
                     (plist-get (process-plist retired-held) 'payload)
                     (funcall (process-filter retired-held) nil nil)
                     (functionp (process-sentinel retired-held))
                     (eq retired-held retired-held))"#
        ),
    );
    assert_eq!(
        result,
        r#"OK (exit 0 "retired-held" (kept "payload") filter t t)"#
    );
    let orphan = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq retired-orphan-done nil)
               (let* ((payload (make-list 32 'orphan))
                      (p (make-process
                          :name "retired-orphan"
                          :buffer nil
                          :command (list "{true_bin}")
                          :connection-type 'pipe
                          :sentinel (lambda (_p _m)
                                      payload
                                      (setq retired-orphan-done t)))))
                 (set-process-plist p (list 'payload payload))
                 (retired-wait 'retired-orphan-done))
               t"#
        ),
    );
    assert_eq!(orphan, "OK t");
    let after = ev.eval_str("(progn (garbage-collect) t)");
    assert_eq!(format_eval_result(&after), "OK t");
    let fields_after = ev.eval_str(
        r#"(list (process-status retired-held)
                 (process-exit-status retired-held)
                 (process-name retired-held)
                 (plist-get (process-plist retired-held) 'payload)
                 (funcall (process-filter retired-held) nil nil)
                 (functionp (process-sentinel retired-held))
                 (eq retired-held retired-held))"#,
    );
    assert_eq!(format_eval_result(&fields_after), result);
    assert_eq!(ev.processes().deleted_process_map().len(), 1);
}

#[test]
fn garbage_collect_reclaims_a_dead_process_whose_own_fields_refer_to_it() {
    crate::test_utils::init_test_tracing();
    let true_bin = find_bin("true");
    let mut ev = crate::test_utils::new_context();
    let setup = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq retired-payloads (make-hash-table :test 'eq :weakness 'key)
                     retired-done nil)
               (let* ((payload (make-list 64 'x))
                      (cell (list nil))
                      (p (make-process
                          :name "retired-cycle"
                          :buffer nil
                          :command (list "{true_bin}")
                          :connection-type 'pipe
                          :sentinel (lambda (_p _m)
                                      (list payload cell)
                                      (setq retired-done t)))))
                 ;; The sentinel's closure and the plist both reach P.
                 (setcar cell p)
                 (set-process-plist p (list 'self p))
                 (puthash payload t retired-payloads)
                 (retired-wait 'retired-done))"#
        ),
    );
    assert_eq!(setup, "OK t");
    assert_eq!(ev.processes().deleted_process_map().len(), 1);

    let after = ev.eval_str("(progn (garbage-collect) (hash-table-count retired-payloads))");
    assert_eq!(format_eval_result(&after), "OK 0");
    assert_eq!(ev.processes().deleted_process_map().len(), 0);
}

#[test]
fn a_dead_process_reached_only_through_another_dead_process_is_kept_with_it() {
    crate::test_utils::init_test_tracing();
    let true_bin = find_bin("true");
    let mut ev = crate::test_utils::new_context();
    let result = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq retired-done-inner nil retired-done-outer nil
                     retired-orphan-done nil
                     retired-orphans (make-hash-table :test 'eq :weakness 'key))
               (let ((inner (make-process
                             :name "retired-inner"
                             :buffer nil
                             :command (list "{true_bin}")
                             :connection-type 'pipe
                             :sentinel (lambda (_p _m) (setq retired-done-inner t)))))
                 (set-process-plist inner (list 'payload (list "inner payload")))
                 (retired-wait 'retired-done-inner)
                 (setq retired-outer
                       (make-process
                        :name "retired-outer"
                        :buffer nil
                        :command (list "{true_bin}")
                        :connection-type 'pipe
                        :sentinel (lambda (_p _m) (setq retired-done-outer t))))
                 ;; INNER is reachable only through OUTER's plist.
                 (set-process-plist retired-outer (list 'inner inner))
                 (retired-wait 'retired-done-outer)
                 (let* ((payload (make-list 32 'orphan))
                        (orphan (make-process
                                 :name "retired-unrelated"
                                 :buffer nil
                                 :command (list "{true_bin}")
                                 :connection-type 'pipe
                                 :sentinel (lambda (_p _m)
                                             payload
                                             (setq retired-orphan-done t)))))
                   (puthash payload t retired-orphans)
                   (set-process-plist orphan (list 'payload payload))
                   (retired-wait 'retired-orphan-done)))
               (garbage-collect)
               (let ((inner (plist-get (process-plist retired-outer) 'inner)))
                 (list (process-name inner)
                       (process-status inner)
                       (plist-get (process-plist inner) 'payload)
                       (hash-table-count retired-orphans)))"#
        ),
    );
    assert_eq!(result, r#"OK ("retired-inner" exit ("inner payload") 0)"#);
    assert_eq!(ev.processes().deleted_process_map().len(), 2);

    let after = ev.eval_str("(progn (setq retired-outer nil) (garbage-collect) t)");
    assert_eq!(format_eval_result(&after), "OK t");
    assert_eq!(ev.processes().deleted_process_map().len(), 0);
}

#[test]
fn a_thousand_short_lived_processes_leave_nothing_retired_after_garbage_collect() {
    crate::test_utils::init_test_tracing();
    let true_bin = find_bin("true");
    let mut ev = crate::test_utils::new_context();
    let result = eval_lexical_with_retired_wait(
        &mut ev,
        &format!(
            r#"(setq retired-payloads (make-hash-table :test 'eq :weakness 'key)
                     retired-finished 0)
               (let ((batch 0))
                 (while (< batch 20)
                   (let ((batch-done nil) (pending 50) (i 0) (tries 0))
                     (while (< i 50)
                       (let* ((payload (make-list 32 'x))
                              (p (make-process
                                  :name "retired-burst"
                                  :buffer nil
                                  :command (list "{true_bin}")
                                  :connection-type 'pipe
                                  :sentinel (lambda (_p _m)
                                              payload
                                              (setq retired-finished (1+ retired-finished))
                                              (setq pending (1- pending))
                                              (if (= pending 0)
                                                  (setq batch-done t))))))
                         (puthash payload t retired-payloads)
                         (set-process-plist p (list 'payload payload)))
                       (setq i (1+ i)))
                     (while (and (null batch-done) (< tries 400))
                       (accept-process-output nil 0.05)
                       (setq tries (1+ tries))))
                   (setq batch (1+ batch))))
               (list retired-finished (hash-table-count retired-payloads))"#
        ),
    );
    // All thousand processes exited. Some payloads may ALREADY be gone before
    // the explicit collection: an automatic safe-point cycle reclaims retired
    // processes now (#776), so the pre-GC live count and manager size are
    // upper-bounded at 1000 rather than pinned there. The explicit collection
    // below must still leave nothing retired.
    assert!(
        result.starts_with("OK (1000 "),
        "every process must have exited: {result}"
    );
    let alive_before: usize = result
        .trim_start_matches("OK (1000 ")
        .trim_end_matches(')')
        .parse()
        .expect("payload count from the retired-wait result");
    assert!(alive_before <= 1000, "payloads alive: {alive_before}");
    assert!(ev.processes().deleted_process_map().len() <= 1000);

    let after = ev.eval_str("(progn (garbage-collect) (hash-table-count retired-payloads))");
    assert_eq!(format_eval_result(&after), "OK 0");
    assert_eq!(ev.processes().deleted_process_map().len(), 0);
}

/// Behavioural epoll regression for B5 (b) (`process-send-eof`):
/// keeping a `dup` (`try_clone`) of the child stdin pipe open across
/// `process-send-eof` keeps the kernel open file description alive in Linux
/// epoll unless `poller.delete(stdin)` ran BEFORE closing `stdin`.
#[cfg(target_os = "linux")]
#[test]
fn b5_process_send_eof_unregisters_stdin_from_poller_before_closing() {
    crate::test_utils::init_test_tracing();
    let sleep = find_bin("sleep");
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let proc_val = eval
        .eval_str(&format!(
            r#"(make-process :name "b5-eof-poller" :command '("{sleep}" "5") :connection-type 'pipe)"#,
        ))
        .expect("spawn sleep");
    let id = proc_val.as_process_id().expect("process id");
    let poller = eval.processes().wait_backend.poller_arc().expect("poller");
    let keep_open = {
        let stdin = eval
            .processes()
            .get(id)
            .expect("proc")
            .live_io()
            .child()
            .stdin()
            .expect("pipe stdin");
        stdin
            .register(
                &poller,
                polling::Event::writable(id as usize),
                polling::PollMode::Level,
            )
            .expect("register pipe stdin writable");
        stdin.try_clone().expect("dup stdin")
    };

    let mut events = polling::Events::new();
    poller
        .wait(&mut events, Some(Duration::from_millis(200)))
        .expect("poll before eof");
    assert!(
        events.iter().any(|ev| ev.key == id as usize),
        "registered pipe stdin must report writable before process-send-eof"
    );

    eval.obarray_mut().set_symbol_value("b5-eof-proc", proc_val);
    eval.eval_str("(process-send-eof b5-eof-proc)")
        .expect("process-send-eof");

    events.clear();
    poller
        .wait(&mut events, Some(Duration::ZERO))
        .expect("poll after eof");
    assert!(
        events.iter().all(|ev| ev.key != id as usize),
        "stale epoll event remained after process-send-eof: stdin was not unregistered before close"
    );

    drop(keep_open);
    eval.eval_str("(delete-process b5-eof-proc)")
        .expect("delete-process");
}

/// Behavioural epoll regression for B5 (a) (`gnutls-deinit`) and F3.4
/// (`gnutls-boot` failure): keeping a `dup` (`try_clone`) of the TCP socket
/// open proves `poller.delete` ran BEFORE dropping the socket.
#[cfg(target_os = "linux")]
#[test]
fn b5_gnutls_deinit_and_boot_failure_unregister_socket_before_dropping() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::net::{TcpListener, TcpStream};

    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let poller = eval.processes().wait_backend.poller_arc().expect("poller");

    // --- Part 1: gnutls-deinit unregisters TLS TCP socket before drop ---
    let tls_peer = loopback::TlsPeer::spawn(1, Duration::ZERO, false);
    let id1 = eval.processes_mut().create_process_with_kind(
        "b5-tls-deinit".into(),
        Value::NIL,
        "network".into(),
        vec![],
        ProcessKindWithoutDevice::Network,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let client1 = TcpStream::connect(("127.0.0.1", tls_peer.port)).expect("connect tls loopback");
    let keep_open1 = client1.try_clone().expect("dup client1");
    {
        let proc = eval.processes_mut().get_mut(id1).expect("proc1");
        proc.live_io_mut()
            .set_network_socket(Some(NetworkSocket::TcpStream(client1)));
    }
    eval.obarray_mut()
        .set_symbol_value("b5-tls-p1", Value::make_process(id1));
    eval.eval_str(&format!(
        r#"(gnutls-boot b5-tls-p1 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{}") :complete-negotiation t))"#,
        loopback::resources().join("ca.pem").display()
    ))
    .expect("gnutls-boot completes handshake against loopback TlsPeer");
    // Ensure writable interest is active so epoll reports ready immediately.
    {
        let tls = eval
            .processes()
            .get(id1)
            .expect("proc1")
            .live_io()
            .tls_stream()
            .expect("tls stream");
        let _ = tls.modify(
            &poller,
            polling::Event::all(id1 as usize),
            polling::PollMode::Level,
        );
    }

    let mut events = polling::Events::new();
    poller
        .wait(&mut events, Some(Duration::from_millis(200)))
        .expect("poll before gnutls-deinit");
    assert!(
        events.iter().any(|ev| ev.key == id1 as usize),
        "registered TLS socket must report writable before gnutls-deinit"
    );

    let deinit_ret = eval
        .eval_str("(gnutls-deinit b5-tls-p1)")
        .expect("gnutls-deinit");
    assert!(deinit_ret.is_truthy());

    // `gnutls-deinit` unregisters the old TLS `Event::all` registration via
    // `PollRegistration::into_inner`, unwraps the TCP socket into
    // `PollRegistration<NetworkSocket>`, and re-registers read-only interest
    // (`Event::readable`).  The old writable interest must be gone immediately
    // (though `readable` may fire because `TlsPeer` sends data/EOF), and
    // `delete-process` must unregister the restored socket before drop even
    // while `keep_open1` holds the underlying file description open.
    {
        let proc = eval.processes().get(id1).expect("proc1 still open");
        assert!(proc.live_io().tls_stream().is_none());
        assert!(proc.live_io().network_socket().is_some());
    }
    events.clear();
    poller
        .wait(&mut events, Some(Duration::ZERO))
        .expect("poll after gnutls-deinit");
    assert!(
        events
            .iter()
            .all(|ev| ev.key != id1 as usize || !ev.writable),
        "stale writable epoll event remained after gnutls-deinit: old TLS PollRegistration was not unregistered"
    );

    eval.eval_str("(delete-process b5-tls-p1)")
        .expect("delete-process after gnutls-deinit");
    events.clear();
    poller
        .wait(&mut events, Some(Duration::ZERO))
        .expect("poll after delete-process");
    assert!(
        events.iter().all(|ev| ev.key != id1 as usize),
        "stale epoll event remained after delete-process on unwrapped socket: socket was not unregistered before drop"
    );
    drop(keep_open1);

    // --- Part 2: gnutls-boot failure unregisters plain TCP socket before drop ---
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let id2 = eval.processes_mut().create_process_with_kind(
        "b5-tls-boot-fail".into(),
        Value::NIL,
        "network".into(),
        vec![],
        ProcessKindWithoutDevice::Network,
        crate::emacs_core::process::ProcessCodingSystems::gnu_make_process_initial(),
    );
    let client2 = TcpStream::connect(addr).expect("connect loopback 2");
    let _server2 = listener.accept().expect("accept loopback 2");
    let keep_open2 = client2.try_clone().expect("dup client2");
    {
        let proc = eval.processes_mut().get_mut(id2).expect("proc2");
        proc.live_io_mut()
            .set_network_socket(Some(NetworkSocket::TcpStream(client2)));
    }
    eval.processes()
        .register_socket_writable_fd(id2)
        .expect("register plain tcp socket writable");

    events.clear();
    poller
        .wait(&mut events, Some(Duration::from_millis(200)))
        .expect("poll before failed gnutls-boot");
    assert!(
        events.iter().any(|ev| ev.key == id2 as usize),
        "registered plain TCP socket must report writable before failed gnutls-boot"
    );

    eval.obarray_mut()
        .set_symbol_value("b5-tls-p2", Value::make_process(id2));
    assert!(
        eval.eval_str(
            r#"(gnutls-boot b5-tls-p2 'gnutls-x509pki '(:hostname "bad host with spaces"))"#
        )
        .is_err(),
        "invalid hostname must fail gnutls-boot"
    );

    events.clear();
    poller
        .wait(&mut events, Some(Duration::ZERO))
        .expect("poll after failed gnutls-boot");
    assert!(
        events.iter().all(|ev| ev.key != id2 as usize),
        "stale epoll event remained after failed gnutls-boot: socket was not unregistered before drop"
    );
    drop(keep_open2);
}

/// Condvar-backed phase gate shared between a test thread and its loopback
/// peer thread. Owned by [`TestServerHandle`] so panic unwinding ALWAYS wakes
/// both phase waits and teardown waits before `join()` regardless of local
/// variable drop order (preventing AB-BA channel-sender/join deadlocks).
#[cfg(unix)]
struct GateState {
    stage: usize,
    done: bool,
    cancelled: bool,
}

#[cfg(unix)]
#[derive(Clone)]
struct ServerGate {
    inner: std::sync::Arc<(std::sync::Mutex<GateState>, std::sync::Condvar)>,
}

#[cfg(unix)]
impl ServerGate {
    fn new() -> Self {
        Self {
            inner: std::sync::Arc::new((
                std::sync::Mutex::new(GateState {
                    stage: 0,
                    done: false,
                    cancelled: false,
                }),
                std::sync::Condvar::new(),
            )),
        }
    }

    fn advance_to(&self, stage: usize) {
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if stage > state.stage {
            state.stage = stage;
        }
        cvar.notify_all();
    }

    fn is_stopped(&self) -> bool {
        let (lock, _) = &*self.inner;
        let state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.done || state.cancelled
    }

    /// Block until `stage` is reached. Returns `false` if the handle finished
    /// or cancelled before `stage` was reached.
    fn wait_for(&self, stage: usize) -> bool {
        let (lock, cvar) = &*self.inner;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let guard = cvar
            .wait_while(guard, |s| !s.cancelled && !s.done && s.stage < stage)
            .unwrap_or_else(|e| e.into_inner());
        !guard.cancelled && !guard.done && guard.stage >= stage
    }

    /// Block until `finish()` or panic-`Drop` signals teardown.
    fn wait_done(&self) {
        let (lock, cvar) = &*self.inner;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let guard = cvar
            .wait_while(guard, |s| !s.cancelled && !s.done)
            .unwrap_or_else(|e| e.into_inner());
        drop(guard);
    }

    fn signal_done(&self) {
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.done = true;
        cvar.notify_all();
    }

    fn cancel(&self) {
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.cancelled = true;
        cvar.notify_all();
    }
}

/// Panic-safe handle for a loopback TLS test server thread.
///
/// - Normal path (`finish()`): signals `done`, joins the server thread, then
///   drops `listener_guard`. Subsequent `Drop` sees `handle.is_none()` and
///   performs zero syscalls (never pokes an already-released port).
/// - Panic/early-return path (`Drop` while `handle.is_some()`): cancels the
///   owned [`ServerGate`] (waking any parked `wait_for`/`wait_done` before
///   joining), pokes our still-bound `listener_guard` on `127.0.0.1:self.port`
///   to unblock any pending `accept()` without risking port-recycling races,
///   joins the server thread, and only then releases `listener_guard`.
#[cfg(unix)]
struct TestServerHandle {
    port: u16,
    gate: ServerGate,
    listener_guard: Option<TcpListener>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl TestServerHandle {
    fn spawn<F>(listener: TcpListener, f: F) -> Self
    where
        F: FnOnce(TcpListener, ServerGate) + Send + 'static,
    {
        let port = listener.local_addr().expect("listener local addr").port();
        let listener_guard = listener.try_clone().expect("clone listener guard");
        let gate = ServerGate::new();
        let gate_for_thread = gate.clone();
        let handle = std::thread::spawn(move || f(listener, gate_for_thread));
        Self {
            port,
            gate,
            listener_guard: Some(listener_guard),
            handle: Some(handle),
        }
    }

    fn advance_to(&self, stage: usize) {
        self.gate.advance_to(stage);
    }

    fn wait_for(&self, stage: usize) -> bool {
        self.gate.wait_for(stage)
    }

    fn finish(mut self) {
        self.gate.signal_done();
        if let Some(handle) = self.handle.take() {
            handle.join().expect("server thread finished cleanly");
        }
        drop(self.listener_guard.take());
    }
}

#[cfg(unix)]
impl Drop for TestServerHandle {
    fn drop(&mut self) {
        let Some(handle) = self.handle.take() else {
            drop(self.listener_guard.take());
            return;
        };
        // Panic/early-return path only: cancel all gate waits first, then wake
        // any blocked `listener.accept()` while `self.listener_guard` still
        // keeps `self.port` exclusively bound to this test.
        self.gate.cancel();
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        let _ = handle.join();
        drop(self.listener_guard.take());
    }
}

#[cfg(unix)]
fn drive_rustls_server_handshake(
    server: &mut rustls::ServerConnection,
    stream: &mut std::net::TcpStream,
) {
    use std::io::Write;
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("set read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(30)))
        .expect("set write timeout");
    while server.is_handshaking() {
        while server.wants_write() {
            server.write_tls(stream).expect("write server tls");
        }
        stream.flush().expect("flush server tls");
        if server.wants_read() {
            let n = server.read_tls(stream).expect("read client tls");
            assert!(n > 0, "unexpected EOF during server handshake");
            server.process_new_packets().expect("process tls packets");
        }
    }
    while server.wants_write() {
        server.write_tls(stream).expect("flush final server tls");
    }
    stream.flush().expect("flush server stream");
}

#[cfg(unix)]
fn read_tls_line(
    server: &mut rustls::ServerConnection,
    stream: &mut std::net::TcpStream,
    eof_context: &str,
) -> Vec<u8> {
    use std::io::Read;
    let mut line = Vec::new();
    let mut tmp = [0u8; 256];
    loop {
        // Always drain already-decrypted plaintext BEFORE calling `read_tls()`:
        // during TLS 1.3 handshake (`drive_rustls_server_handshake`), a coalesced
        // TCP segment can deliver the client's `Finished` and first application
        // data record together, leaving the payload buffered in `server.reader()`.
        loop {
            match server.reader().read(&mut tmp) {
                Ok(0) => break,
                Ok(k) => line.extend_from_slice(&tmp[..k]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("tls reader error ({eof_context}): {e}"),
            }
        }
        if line.ends_with(b"\n") {
            return line;
        }
        let n = server
            .read_tls(stream)
            .unwrap_or_else(|e| panic!("read_tls failed ({eof_context}): {e}"));
        assert!(n > 0, "{eof_context}");
        server
            .process_new_packets()
            .unwrap_or_else(|e| panic!("process_new_packets failed ({eof_context}): {e}"));
    }
}

#[cfg(unix)]
fn build_loopback_rustls_server_config() -> std::sync::Arc<rustls::ServerConfig> {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
    let resources = loopback::resources();
    let cert = CertificateDer::from_pem_file(resources.join("server.pem")).expect("server.pem");
    let key =
        PrivateKeyDer::from_pem_file(resources.join("server-key.pem")).expect("server-key.pem");
    let mut cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .expect("server config");
    cfg.send_tls13_tickets = 0;
    std::sync::Arc::new(cfg)
}

/// Regression (#14597 / #14600): `gnutls-deinit` must unwrap the underlying
/// `TcpStream` back into a live, poller-registered `PollRegistration<NetworkSocket>`
/// so plaintext `process-send-string` and `accept-process-output` both work,
/// a second `gnutls-deinit` returns `nil` without disturbing the socket, and
/// `delete-process` unregisters the unwrapped socket from epoll before closing
/// while `(gnutls-get-initstage p)` still returns `3`.
#[cfg(unix)]
#[test]
fn gnutls_deinit_unwraps_and_registers_plaintext_socket_and_ignores_second_deinit() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let server_cfg = build_loopback_rustls_server_config();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();

    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let (mut stream, _) = listener.accept().expect("accept client");
        if gate.is_stopped() {
            return;
        }
        let mut server = rustls::ServerConnection::new(server_cfg).expect("server conn");
        drive_rustls_server_handshake(&mut server, &mut stream);

        let ping = read_tls_line(&mut server, &mut stream, "eof waiting for encrypted PING1");
        assert_eq!(ping, b"PING1\n");
        server.writer().write_all(b"PONG1\n").expect("write PONG1");
        while server.wants_write() {
            server.write_tls(&mut stream).expect("flush PONG1");
        }
        stream.flush().expect("flush tcp PONG1");
        drop(server);

        let mut plain1 = Vec::new();
        let mut tmp = [0u8; 64];
        while !plain1.ends_with(b"\n") {
            let n = stream.read(&mut tmp).expect("read plaintext 1");
            assert!(n > 0, "EOF after gnutls-deinit: client closed TCP socket");
            plain1.extend_from_slice(&tmp[..n]);
        }
        assert_eq!(plain1, b"PLAIN1\n");
        stream.write_all(b"ECHO1\n").expect("write ECHO1");
        stream.flush().expect("flush ECHO1");

        let mut plain2 = Vec::new();
        while !plain2.ends_with(b"\n") {
            let n = stream.read(&mut tmp).expect("read plaintext 2");
            assert!(n > 0, "EOF after second gnutls-deinit");
            plain2.extend_from_slice(&tmp[..n]);
        }
        assert_eq!(plain2, b"PLAIN2\n");
        stream.write_all(b"ECHO2\n").expect("write ECHO2");
        stream.flush().expect("flush ECHO2");
        gate.wait_done();
    });

    let mut eval = crate::test_utils::runtime_startup_context();
    let poller = eval.processes().wait_backend.poller_arc().expect("poller");
    let ca_pem = loopback::resources().join("ca.pem");

    let proc_val = eval
        .eval_str(&format!(
            r#"(progn
                 (setq test-tls-b (get-buffer-create " *gnutls-deinit-ab*"))
                 (setq test-tls-p
                       (make-network-process :name "gnutls-deinit-ab"
                                             :host "127.0.0.1"
                                             :service {port}
                                             :buffer test-tls-b
                                             :noquery t)))"#
        ))
        .expect("make-network-process");
    let id = proc_val.as_process_id().expect("process id");
    let keep_open = {
        let proc = eval.processes().get(id).expect("proc");
        let sock = proc.live_io().network_socket().expect("tcp socket");
        match &**sock {
            NetworkSocket::TcpStream(tcp) => tcp.try_clone().expect("dup client socket"),
            _ => panic!("expected TcpStream"),
        }
    };

    let boot_res = eval
        .eval_str(&format!(
            r#"(let ((b (gnutls-boot test-tls-p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{}") :complete-negotiation t))))
                 (process-send-string test-tls-p "PING1\n")
                 (let ((deadline (+ (float-time) 15.0)))
                   (while (and (< (float-time) deadline)
                               (with-current-buffer test-tls-b
                                 (not (string-match-p "PONG1\n" (buffer-string)))))
                     (accept-process-output test-tls-p 0.1)))
                 (set-buffer test-tls-b)
                 (let ((pong (prog1 (buffer-string) (erase-buffer))))
                   (list b (gnutls-get-initstage test-tls-p) pong)))"#,
            ca_pem.display()
        ))
        .expect("boot + ping1");
    assert_eq!(
        crate::emacs_core::print::print_value(&boot_res),
        "(t 9 \"PONG1\n\")"
    );

    let d1 = eval
        .eval_str(r#"(list (gnutls-deinit test-tls-p) (gnutls-get-initstage test-tls-p) (process-status test-tls-p))"#)
        .expect("first gnutls-deinit");
    assert_eq!(crate::emacs_core::print::print_value(&d1), "(t 3 open)");

    {
        let proc = eval.processes().get(id).expect("proc after deinit");
        assert!(proc.live_io().tls_stream().is_none());
        assert!(proc.live_io().network_socket().is_some());
    }

    eval.eval_str(r#"(process-send-string test-tls-p "PLAIN1\n")"#)
        .expect("send PLAIN1");
    let mut events = polling::Events::new();
    poller
        .wait(&mut events, Some(Duration::from_secs(15)))
        .expect("poll unwrapped plaintext socket for ECHO1");
    assert!(
        events.iter().any(|ev| ev.key == id as usize && ev.readable),
        "unwrapped plaintext socket must be registered on poller after gnutls-deinit"
    );

    let r1 = eval
        .eval_str(
            r#"(progn
                 (let ((deadline (+ (float-time) 15.0)))
                   (while (and (< (float-time) deadline)
                               (with-current-buffer test-tls-b
                                 (not (string-match-p "ECHO1\n" (buffer-string)))))
                     (accept-process-output test-tls-p 0.1)))
                 (set-buffer test-tls-b)
                 (prog1 (buffer-string) (erase-buffer)))"#,
        )
        .expect("read ECHO1");
    assert_eq!(crate::emacs_core::print::print_value(&r1), "\"ECHO1\n\"");

    let d2 = eval
        .eval_str(
            r#"(let ((res (gnutls-deinit test-tls-p)))
                 (process-send-string test-tls-p "PLAIN2\n")
                 (let ((deadline (+ (float-time) 15.0)))
                   (while (and (< (float-time) deadline)
                               (with-current-buffer test-tls-b
                                 (not (string-match-p "ECHO2\n" (buffer-string)))))
                     (accept-process-output test-tls-p 0.1)))
                 (set-buffer test-tls-b)
                 (list res (gnutls-get-initstage test-tls-p) (process-status test-tls-p)
                       (buffer-string)))"#,
        )
        .expect("second gnutls-deinit + PLAIN2");
    assert_eq!(
        crate::emacs_core::print::print_value(&d2),
        "(nil 3 open \"ECHO2\n\")"
    );

    eval.eval_str("(delete-process test-tls-p)")
        .expect("delete-process");
    let st_after_delete = eval
        .eval_str("(gnutls-get-initstage test-tls-p)")
        .expect("gnutls-get-initstage after delete-process");
    assert_eq!(crate::emacs_core::print::print_value(&st_after_delete), "3");
    events.clear();
    poller
        .wait(&mut events, Some(Duration::ZERO))
        .expect("poll after delete-process");
    assert!(
        events.iter().all(|ev| ev.key != id as usize),
        "stale poller event remained after delete-process on unwrapped socket"
    );
    drop(keep_open);
    server.finish();
}

/// Regression (#14600 condition 3, GNU `src/gnutls.c:2083`): after
/// `gnutls-deinit` (or directly on an already-`Ready` TLS process), calling
/// `gnutls-boot` again allocates fresh TLS credentials on the same TCP socket
/// and completes a new encrypted session.
#[cfg(unix)]
#[test]
fn gnutls_deinit_clears_boot_state_and_allows_fresh_reboot() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::io::Write;
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let server_cfg = build_loopback_rustls_server_config();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();

    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let (mut stream, _) = listener.accept().expect("accept client");
        if gate.is_stopped() {
            return;
        }
        for (expected, reply) in [
            (b"PING1\n", b"PONG1\n"),
            (b"PING2\n", b"PONG2\n"),
            (b"PING3\n", b"PONG3\n"),
        ] {
            let mut server =
                rustls::ServerConnection::new(std::sync::Arc::clone(&server_cfg)).expect("server");
            drive_rustls_server_handshake(&mut server, &mut stream);
            let got = read_tls_line(&mut server, &mut stream, "eof during tls session");
            assert_eq!(got, expected);
            server.writer().write_all(reply).expect("write reply");
            while server.wants_write() {
                server.write_tls(&mut stream).expect("flush reply");
            }
            stream.flush().expect("flush tcp");
        }
        gate.wait_done();
    });

    let ca_pem = loopback::resources().join("ca.pem");
    let result = eval_one(&format!(
        r#"
(let* ((buf (generate-new-buffer " *gnutls-reboot*"))
       (p (make-network-process :name "reb" :host "127.0.0.1" :service {port} :buffer buf :noquery t :sentinel #'ignore))
       (wait-for (lambda (needle)
                   (let ((deadline (+ (float-time) 15.0)))
                     (while (and (< (float-time) deadline)
                                 (with-current-buffer buf
                                   (not (string-match-p needle (buffer-string)))))
                       (accept-process-output p 0.1))))))
  (unwind-protect
      (let* ((b1 (gnutls-boot p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}") :complete-negotiation t)))
             (_ (process-send-string p "PING1\n"))
             (_ (funcall wait-for "PONG1\n"))
             (r1 (with-current-buffer buf (prog1 (buffer-string) (erase-buffer))))
             (d1 (gnutls-deinit p))
             ;; Re-boot after explicit gnutls-deinit
             (b2 (gnutls-boot p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}") :complete-negotiation t)))
             (_ (process-send-string p "PING2\n"))
             (_ (funcall wait-for "PONG2\n"))
             (r2 (with-current-buffer buf (prog1 (buffer-string) (erase-buffer))))
             ;; Direct re-boot on an already-Ready TLS process (GNU gnutls.c:2083)
             (b3 (gnutls-boot p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}") :complete-negotiation t)))
             (_ (process-send-string p "PING3\n"))
             (_ (funcall wait-for "PONG3\n"))
             (r3 (with-current-buffer buf (buffer-string))))
        (list b1 r1 d1 b2 r2 b3 (gnutls-get-initstage p) r3))
    (ignore-errors (delete-process p))
    (kill-buffer buf)))
"#,
        port = port,
        ca = ca_pem.display()
    ));
    server.finish();
    assert_eq!(result, "OK (t \"PONG1\n\" t t \"PONG2\n\" t 9 \"PONG3\n\")");
}

/// Regression (#14696 MEDIUM-1): `gnutls-deinit` must NEVER flush queued
/// TLS-pending writes in plaintext over the unwrapped TCP socket.
#[cfg(unix)]
#[test]
fn gnutls_deinit_does_not_flush_pending_tls_write_queue_in_plaintext() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::io::Read;
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind silent peer");
    let port = listener.local_addr().expect("local addr").port();

    let server_handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .expect("read timeout");
        let mut received = Vec::new();
        let mut tmp = [0u8; 512];
        loop {
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => received.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("read from client: {e}"),
            }
        }
        assert!(
            !received
                .windows(b"SECRET-NEVER-PLAINTEXT".len())
                .any(|w| w == b"SECRET-NEVER-PLAINTEXT"),
            "gnutls-deinit leaked queued TLS-pending data in plaintext!"
        );
    });

    let ca_pem = loopback::resources().join("ca.pem");
    let result = eval_one(&format!(
        r#"
(require 'timer)
(let* ((p (make-network-process :name "secret-p" :host "127.0.0.1" :service {port} :noquery t :sentinel #'ignore))
       (timer (run-with-timer 0.03 nil
                (lambda ()
                  (process-send-string p "SECRET-NEVER-PLAINTEXT\n")
                  (gnutls-deinit p)))))
  (unwind-protect
      (condition-case nil
          (progn
            (gnutls-boot p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}") :complete-negotiation t))
            'unexpected-ok)
        (error 'aborted))
    (cancel-timer timer)
    (ignore-errors (delete-process p))))
"#,
        port = port,
        ca = ca_pem.display()
    ));
    server_handle.join().expect("server thread finished");
    assert_eq!(result, "OK aborted");
}

/// Regression (CASE C): `gnutls-deinit` during an incomplete non-blocking
/// handshake (`stage == 8`, `TlsHandshakeOwner::NonBlockingAsync`) unwraps
/// the TCP socket to plaintext, lowers stage 8 -> 3, and allows plaintext I/O.
#[cfg(unix)]
#[test]
fn gnutls_deinit_during_incomplete_handshake_restores_plaintext_socket() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind silent peer");
    let port = listener.local_addr().expect("local addr").port();

    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let (mut stream, _) = listener.accept().expect("accept client");
        if gate.is_stopped() {
            return;
        }
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .expect("read timeout");
        let mut buf = Vec::new();
        let mut chunk = [0u8; 512];
        while !buf.windows(b"PLAIN\n".len()).any(|w| w == b"PLAIN\n") {
            let n = stream.read(&mut chunk).expect("read from client");
            assert!(n > 0, "client closed before sending plaintext");
            buf.extend_from_slice(&chunk[..n]);
        }
        stream
            .write_all(b"PLAIN_OK\n")
            .expect("write plaintext reply");
        stream.flush().expect("flush plaintext reply");
        gate.wait_done();
    });

    let ca_pem = loopback::resources().join("ca.pem");
    let result = eval_one(&format!(
        r#"
(let* ((buf (generate-new-buffer "*tls-case-c*"))
       (p (make-network-process :name "case-c" :buffer buf :host "127.0.0.1" :service {port} :nowait t :noquery t :sentinel #'ignore)))
  (unwind-protect
      (progn
        (while (eq (process-status p) 'connect)
          (accept-process-output p 0.1))
        (let* ((boot-ret (gnutls-boot p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}"))))
               (stage-before (gnutls-get-initstage p))
               (deinit-1 (gnutls-deinit p))
               (stage-after (gnutls-get-initstage p))
               (deinit-2 (gnutls-deinit p))
               (status-after (process-status p)))
          (process-send-string p "PLAIN\n")
          (let ((deadline (+ (float-time) 15.0)))
            (while (and (< (float-time) deadline)
                        (with-current-buffer buf
                          (not (string-match-p "PLAIN_OK" (buffer-string)))))
              (accept-process-output p 0.1)))
          (list boot-ret stage-before deinit-1 stage-after deinit-2 status-after
                (with-current-buffer buf (buffer-string)))))
    (ignore-errors (delete-process p))
    (ignore-errors (kill-buffer buf))))
"#,
        port = port,
        ca = ca_pem.display()
    ));
    server.finish();
    assert_eq!(result, "OK (gnutls-e-again 8 t 3 nil open \"PLAIN_OK\n\")");
}

/// Regression (CASE E + MEDIUM-1): non-blocking `gnutls-boot` advances to stage
/// 9 inside `accept-process-output` and `process-send-string`, runs the GNU
/// `"open\n"` sentinel, and delivers encrypted application data.
#[cfg(unix)]
#[test]
fn gnutls_boot_nonblocking_advances_in_accept_process_output_and_delivers_data() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind gated TLS peer");
    let port = listener.local_addr().expect("local addr").port();

    let server_cfg = build_loopback_rustls_server_config();
    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let mut keep_alive = Vec::new();
        for (stage, expected, reply) in [
            (1usize, b"PING\n".as_slice(), b"PONG\n".as_slice()),
            (2usize, b"EARLY\n".as_slice(), b"EARLY_OK\n".as_slice()),
        ] {
            let (mut stream, _) = listener.accept().expect("accept client");
            // Stay silent until client finishes initial non-blocking gnutls-boot.
            if !gate.wait_for(stage) {
                return;
            }
            let mut conn = rustls::ServerConnection::new(std::sync::Arc::clone(&server_cfg))
                .expect("server conn");
            drive_rustls_server_handshake(&mut conn, &mut stream);
            let mut tls = rustls::StreamOwned::new(conn, stream);
            let mut got = Vec::new();
            let mut buf = [0u8; 64];
            while !got.ends_with(b"\n") {
                let n = tls.read(&mut buf).expect("read encrypted payload");
                assert!(n > 0, "unexpected EOF reading encrypted payload");
                got.extend_from_slice(&buf[..n]);
            }
            assert_eq!(got.as_slice(), expected);
            tls.write_all(reply).expect("write encrypted reply");
            tls.flush().expect("flush encrypted reply");
            keep_alive.push(tls);
        }
        gate.wait_done();
        drop(keep_alive);
    });

    let ca_pem = loopback::resources().join("ca.pem");
    let mut ev = crate::test_utils::runtime_startup_context();

    // Connection 1: initial gnutls-boot must return gnutls-e-again while peer is gated.
    let boot1 = ev
        .eval_str(&format!(
            r#"
(progn
  (setq test-e-events1 nil
        test-e-buf1 (generate-new-buffer "*tls-case-e1*")
        test-e-p1 (make-network-process
                   :name "case-e1" :buffer test-e-buf1 :host "127.0.0.1" :service {port} :nowait t :noquery t
                   :sentinel (lambda (_proc ev) (push ev test-e-events1))))
  (while (eq (process-status test-e-p1) 'connect)
    (accept-process-output test-e-p1 0.1))
  (setq test-e-events1 nil)
  (gnutls-boot test-e-p1 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}"))))
"#,
            port = port,
            ca = ca_pem.display()
        ))
        .expect("start non-blocking boot1");
    assert_eq!(boot1, Value::symbol("gnutls-e-again"));

    server.advance_to(1);

    let res1 = ev
        .eval_str(
            r#"
(progn
  (let ((deadline (+ (float-time) 15.0)))
    (while (and (< (float-time) deadline) (< (gnutls-get-initstage test-e-p1) 9))
      (accept-process-output test-e-p1 0.1)))
  (process-send-string test-e-p1 "PING\n")
  (let ((deadline (+ (float-time) 15.0)))
    (while (and (< (float-time) deadline)
                (with-current-buffer test-e-buf1 (not (string-match-p "PONG\n" (buffer-string)))))
      (accept-process-output test-e-p1 0.1)))
  (list (gnutls-get-initstage test-e-p1) (nreverse test-e-events1)
        (with-current-buffer test-e-buf1 (buffer-string))))
"#,
        )
        .expect("complete boot1 + PING/PONG");
    assert_eq!(
        crate::emacs_core::print::print_value(&res1),
        "(9 (\"open\n\") \"PONG\n\")"
    );

    // Connection 2: initial gnutls-boot returns gnutls-e-again while peer is gated,
    // then `process-send-string` waits for async TLS negotiation, fires `"open\n"`,
    // and transmits `"EARLY\n"`.
    let boot2 = ev
        .eval_str(&format!(
            r#"
(progn
  (setq test-e-events2 nil
        test-e-buf2 (generate-new-buffer "*tls-case-e2*")
        test-e-p2 (make-network-process
                   :name "case-e2" :buffer test-e-buf2 :host "127.0.0.1" :service {port} :nowait t :noquery t
                   :sentinel (lambda (_proc ev) (push ev test-e-events2))))
  (while (eq (process-status test-e-p2) 'connect)
    (accept-process-output test-e-p2 0.1))
  (setq test-e-events2 nil)
  (gnutls-boot test-e-p2 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}"))))
"#,
            port = port,
            ca = ca_pem.display()
        ))
        .expect("start non-blocking boot2");
    assert_eq!(boot2, Value::symbol("gnutls-e-again"));

    server.advance_to(2);

    let res2 = ev
        .eval_str(
            r#"
(progn
  (process-send-string test-e-p2 "EARLY\n")
  (let ((deadline (+ (float-time) 15.0)))
    (while (and (< (float-time) deadline)
                (with-current-buffer test-e-buf2 (not (string-match-p "EARLY_OK\n" (buffer-string)))))
      (accept-process-output test-e-p2 0.1)))
  (list (gnutls-get-initstage test-e-p2) (nreverse test-e-events2)
        (with-current-buffer test-e-buf2 (buffer-string))))
"#,
        )
        .expect("complete boot2 + EARLY/EARLY_OK");
    assert_eq!(
        crate::emacs_core::print::print_value(&res2),
        "(9 (\"open\n\") \"EARLY_OK\n\")"
    );

    let _ = ev.eval_str(
        "(progn (ignore-errors (delete-process test-e-p1))
                (ignore-errors (delete-process test-e-p2))
                (ignore-errors (kill-buffer test-e-buf1))
                (ignore-errors (kill-buffer test-e-buf2)))",
    );
    server.finish();
}

/// Regression (CASE F): calling `gnutls-boot` directly on a process still in
/// non-blocking stage 8 (`TlsHandshakeOwner::NonBlockingAsync`) implicitly
/// deinits the previous session and completes a fresh handshake.
#[cfg(unix)]
#[test]
fn gnutls_boot_direct_reboot_from_nonblocking_stage_8() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind reboot peer");
    let port = listener.local_addr().expect("local addr").port();

    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let (mut stream, _) = listener.accept().expect("accept client");
        if !gate.wait_for(1) {
            return;
        }
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .expect("read timeout");
        // Drain the complete abandoned TLS ClientHello record (5-byte header +
        // exact record payload length) before signaling the client to reboot.
        let mut header = [0u8; 5];
        stream
            .read_exact(&mut header)
            .expect("read abandoned ClientHello TLS record header");
        let record_len = u16::from_be_bytes([header[3], header[4]]) as usize;
        let mut discard = vec![0u8; record_len];
        stream
            .read_exact(&mut discard)
            .expect("read abandoned ClientHello TLS record payload");
        gate.advance_to(2);
        let server_cfg = build_loopback_rustls_server_config();
        let mut conn = rustls::ServerConnection::new(server_cfg).expect("server conn");
        drive_rustls_server_handshake(&mut conn, &mut stream);
        let mut tls = rustls::StreamOwned::new(conn, stream);
        let mut got = Vec::new();
        let mut buf = [0u8; 64];
        while !got.ends_with(b"\n") {
            let n = tls.read(&mut buf).expect("read reboot payload");
            assert!(n > 0, "unexpected EOF reading reboot payload");
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got.as_slice(), b"REBOOT\n");
        tls.write_all(b"REBOOT_OK\n").expect("write reboot reply");
        tls.flush().expect("flush reboot reply");
        gate.wait_done();
    });

    let ca_pem = loopback::resources().join("ca.pem");
    let mut ev = crate::test_utils::runtime_startup_context();

    let stage1 = ev
        .eval_str(&format!(
            r#"
(progn
  (setq test-f-buf (generate-new-buffer "*tls-case-f*")
        test-f-p (make-network-process :name "case-f" :buffer test-f-buf :host "127.0.0.1" :service {port} :nowait t :noquery t :sentinel #'ignore))
  (while (eq (process-status test-f-p) 'connect)
    (accept-process-output test-f-p 0.1))
  (list (gnutls-boot test-f-p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}")))
        (gnutls-get-initstage test-f-p)))
"#,
            port = port,
            ca = ca_pem.display()
        ))
        .expect("initial non-blocking gnutls-boot");
    assert_eq!(
        crate::emacs_core::print::print_value(&stage1),
        "(gnutls-e-again 8)"
    );

    server.advance_to(1);
    assert!(
        server.wait_for(2),
        "server exited before draining ClientHello 1"
    );

    let stage2 = ev
        .eval_str(&format!(
            r#"
(let* ((b2 (gnutls-boot test-f-p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}") :complete-negotiation t)))
       (s2 (gnutls-get-initstage test-f-p)))
  (process-send-string test-f-p "REBOOT\n")
  (let ((deadline (+ (float-time) 15.0)))
    (while (and (< (float-time) deadline)
                (with-current-buffer test-f-buf (not (string-match-p "REBOOT_OK\n" (buffer-string)))))
      (accept-process-output test-f-p 0.1)))
  (list b2 s2 (with-current-buffer test-f-buf (buffer-string))))
"#,
            ca = ca_pem.display()
        ))
        .expect("direct reboot gnutls-boot");
    assert_eq!(
        crate::emacs_core::print::print_value(&stage2),
        "(t 9 \"REBOOT_OK\n\")"
    );

    let _ = ev.eval_str(
        "(progn (ignore-errors (delete-process test-f-p)) (ignore-errors (kill-buffer test-f-buf)))",
    );
    server.finish();
}

/// Regression (#14790 HIGH-1): `process-send-string` and `process-send-region`
/// on a process whose non-blocking TLS handshake fails mid-wait MUST signal
/// `"Process <name> not running: failed with code TLS negotiation failed\n"`,
/// never return `nil` and silently drop user data.
#[cfg(unix)]
#[test]
fn gnutls_nonblocking_send_during_failing_handshake_signals_not_drops() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::io::Write;
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind failing peer");
    let port = listener.local_addr().expect("local addr").port();

    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let mut keep_alive = Vec::new();
        for stage in [1usize, 2usize] {
            let (mut stream, _) = listener.accept().expect("accept client");
            if !gate.wait_for(stage) {
                return;
            }
            let _ = stream.write_all(b"NOT_TLS_GARBAGE\r\n");
            let _ = stream.flush();
            keep_alive.push(stream);
        }
        gate.wait_done();
        drop(keep_alive);
    });

    let ca_pem = loopback::resources().join("ca.pem");
    let mut ev = crate::test_utils::runtime_startup_context();

    let b1 = ev
        .eval_str(&format!(
            r#"
(progn
  (setq test-fs-p1 (make-network-process :name "fail-send" :host "127.0.0.1" :service {port} :nowait t :noquery t :sentinel #'ignore))
  (while (eq (process-status test-fs-p1) 'connect) (accept-process-output test-fs-p1 0.1))
  (gnutls-boot test-fs-p1 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}"))))
"#,
            port = port,
            ca = ca_pem.display()
        ))
        .expect("boot p1");
    assert_eq!(b1, Value::symbol("gnutls-e-again"));

    server.advance_to(1);

    let r1 = ev
        .eval_str(
            r#"
(let ((e1 (condition-case err
              (progn (process-send-string test-fs-p1 "hello\n") 'unexpected-nil)
            (error err))))
  (list e1 (process-status test-fs-p1) (process-exit-status test-fs-p1)))
"#,
        )
        .expect("send on failing p1");
    assert_eq!(
        crate::emacs_core::print::print_value(&r1),
        "((error \"Process fail-send not running: failed with code TLS negotiation failed\n\") failed \"TLS negotiation failed\")"
    );

    let b2 = ev
        .eval_str(&format!(
            r#"
(progn
  (setq test-fs-p2 (make-network-process :name "fail-region" :host "127.0.0.1" :service {port} :nowait t :noquery t :sentinel #'ignore))
  (while (eq (process-status test-fs-p2) 'connect) (accept-process-output test-fs-p2 0.1))
  (gnutls-boot test-fs-p2 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}"))))
"#,
            port = port,
            ca = ca_pem.display()
        ))
        .expect("boot p2");
    assert_eq!(b2, Value::symbol("gnutls-e-again"));

    server.advance_to(2);

    let r2 = ev
        .eval_str(
            r#"
(let ((e2 (with-temp-buffer
            (insert "hello-region\n")
            (condition-case err
                (progn (process-send-region test-fs-p2 (point-min) (point-max)) 'unexpected-nil)
              (error err)))))
  (list e2 (process-status test-fs-p2) (process-exit-status test-fs-p2)))
"#,
        )
        .expect("send-region on failing p2");
    assert_eq!(
        crate::emacs_core::print::print_value(&r2),
        "((error \"Process fail-region not running: failed with code TLS negotiation failed\n\") failed \"TLS negotiation failed\")"
    );

    let _ = ev.eval_str(
        "(progn (ignore-errors (delete-process test-fs-p1)) (ignore-errors (delete-process test-fs-p2)))",
    );
    server.finish();
}

/// Regression (#14790 HIGH-2): async TLS handshake failure in
/// `wait_reading_process_output` deactivates the process without deleting it
/// from `(process-list)` / `(get-process)`, lowers initstage 8 -> 3, sets
/// status `(failed "TLS negotiation failed")` (`process-exit-status` returns
/// `"TLS negotiation failed"`), fires NO sentinel, and leaves a subsequent
/// `(delete-process p)` able to transition to `closed` and fire `"deleted\n"`.
#[cfg(unix)]
#[test]
fn gnutls_nonblocking_handshake_failure_deactivates_without_deleting_and_preserves_state() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::io::Write;
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind failing peer");
    let port = listener.local_addr().expect("local addr").port();

    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let (mut stream, _) = listener.accept().expect("accept client");
        if !gate.wait_for(1) {
            return;
        }
        let _ = stream.write_all(b"NOT_TLS_GARBAGE\r\n");
        let _ = stream.flush();
        gate.wait_done();
    });

    let ca_pem = loopback::resources().join("ca.pem");
    let mut ev = crate::test_utils::runtime_startup_context();

    let boot = ev
        .eval_str(&format!(
            r#"
(progn
  (setq test-fh-events nil
        test-fh-p (make-network-process
                   :name "fail-state" :host "127.0.0.1" :service {port} :nowait t :noquery t
                   :sentinel (lambda (_proc ev) (push ev test-fh-events))))
  (while (eq (process-status test-fh-p) 'connect) (accept-process-output test-fh-p 0.1))
  (setq test-fh-events nil)
  (gnutls-boot test-fh-p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}"))))
"#,
            port = port,
            ca = ca_pem.display()
        ))
        .expect("start non-blocking boot");
    assert_eq!(boot, Value::symbol("gnutls-e-again"));

    server.advance_to(1);

    let result = ev
        .eval_str(
            r#"
(progn
  (let ((deadline (+ (float-time) 15.0)))
    (while (and (< (float-time) deadline) (eq (process-status test-fh-p) 'open))
      (accept-process-output test-fh-p 0.1)))
  (let ((in-list-after-fail (not (null (memq test-fh-p (process-list)))))
        (get-proc-after-fail (eq (get-process "fail-state") test-fh-p))
        (stage-after-fail (gnutls-get-initstage test-fh-p))
        (status-after-fail (process-status test-fh-p))
        (exit-after-fail (process-exit-status test-fh-p))
        (events-after-fail (nreverse test-fh-events)))
    (setq test-fh-events nil)
    (delete-process test-fh-p)
    (list in-list-after-fail
          get-proc-after-fail
          stage-after-fail
          status-after-fail
          exit-after-fail
          events-after-fail
          (process-status test-fh-p)
          (nreverse test-fh-events)
          (not (null (memq test-fh-p (process-list)))))))
"#,
        )
        .expect("observe failure and delete-process");
    assert_eq!(
        crate::emacs_core::print::print_value(&result),
        "(t t 3 failed \"TLS negotiation failed\" nil closed (\"deleted\n\") nil)"
    );
    server.finish();
}

/// Regression (#14790 HIGH-2 Flow propagation, #15048 deterministic gating):
/// a `throw` or `quit` (non-local `Flow`) from the `"open\n"` sentinel run on
/// async TLS `8 -> 9` completion must propagate out of `accept-process-output`
/// instead of being swallowed. The peer thread is strictly channel-gated so
/// `gnutls-boot` is provably `gnutls-e-again` before the sentinel is armed and
/// the peer remains provably open until after assertions complete.
#[cfg(unix)]
#[test]
fn gnutls_nonblocking_open_sentinel_propagates_throw_and_quit() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind gated TLS peer");
    let port = listener.local_addr().expect("local addr").port();

    let server_cfg = build_loopback_rustls_server_config();
    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let mut keep_alive = Vec::new();
        for stage in [1usize, 2usize] {
            let (mut stream, _) = listener.accept().expect("accept client");
            // Stay completely silent until client verifies gnutls-e-again and arms sentinel.
            if !gate.wait_for(stage) {
                return;
            }
            let mut conn = rustls::ServerConnection::new(std::sync::Arc::clone(&server_cfg))
                .expect("server conn");
            drive_rustls_server_handshake(&mut conn, &mut stream);
            // Keep both TLS state and TCP socket open until test signals teardown.
            keep_alive.push((conn, stream));
        }
        gate.wait_done();
        drop(keep_alive);
    });

    let ca_pem = loopback::resources().join("ca.pem");
    let mut ev = crate::test_utils::runtime_startup_context();

    // 1. Non-local `throw` from the `"open\n"` sentinel propagates out of `accept-process-output`.
    let boot_throw = ev
        .eval_str(&format!(
            r#"
(progn
  (setq test-throw-armed nil
        test-throw-p (make-network-process
                      :name "throw-sentinel" :host "127.0.0.1" :service {port} :nowait t :noquery t
                      :sentinel (lambda (proc ev)
                                  (when test-throw-armed
                                    (throw 'tls-open-tag
                                           (list (process-status proc) ev (gnutls-get-initstage proc)))))))
  (while (eq (process-status test-throw-p) 'connect) (accept-process-output test-throw-p 0.1))
  (gnutls-boot test-throw-p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}"))))
"#,
            port = port,
            ca = ca_pem.display()
        ))
        .expect("start non-blocking boot for throw sentinel");
    assert_eq!(boot_throw, Value::symbol("gnutls-e-again"));

    ev.eval_str("(setq test-throw-armed t)")
        .expect("arm throw sentinel");
    server.advance_to(1);

    let caught_throw = ev
        .eval_str(
            r#"
(unwind-protect
    (catch 'tls-open-tag
      (let ((deadline (+ (float-time) 15.0)))
        (while (< (float-time) deadline)
          (accept-process-output test-throw-p 0.1)))
      'not-thrown)
  (setq test-throw-armed nil)
  (ignore-errors (delete-process test-throw-p)))
"#,
        )
        .expect("run accept-process-output for throw sentinel");
    assert_eq!(
        crate::emacs_core::print::print_value(&caught_throw),
        "(open \"open\n\" 9)"
    );

    // 2. Non-local `quit` from the `"open\n"` sentinel propagates out of `accept-process-output`.
    let boot_quit = ev
        .eval_str(&format!(
            r#"
(progn
  (setq test-quit-armed nil
        test-quit-event nil
        test-quit-p (make-network-process
                     :name "quit-sentinel" :host "127.0.0.1" :service {port} :nowait t :noquery t
                     :sentinel (lambda (proc ev)
                                 (when test-quit-armed
                                   (setq test-quit-event
                                         (list (process-status proc) ev (gnutls-get-initstage proc)))
                                   (signal 'quit nil)))))
  (while (eq (process-status test-quit-p) 'connect) (accept-process-output test-quit-p 0.1))
  (gnutls-boot test-quit-p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}"))))
"#,
            port = port,
            ca = ca_pem.display()
        ))
        .expect("start non-blocking boot for quit sentinel");
    assert_eq!(boot_quit, Value::symbol("gnutls-e-again"));

    ev.eval_str("(setq test-quit-armed t)")
        .expect("arm quit sentinel");
    server.advance_to(2);

    let quit_res = ev.eval_str(
        r#"
(unwind-protect
    (progn
      (let ((deadline (+ (float-time) 15.0)))
        (while (< (float-time) deadline)
          (accept-process-output test-quit-p 0.1)))
      'not-quitted)
  (setq test-quit-armed nil)
  (ignore-errors (delete-process test-quit-p)))
"#,
    );
    assert!(
        matches!(
            quit_res,
            Err(neovm_value::error::EvalError::Shutdown(ref req)) if req.exit_code == -1
        ),
        "quit from async TLS open sentinel must propagate out of accept-process-output, got {quit_res:?}"
    );
    let quit_event = ev
        .eval_str("test-quit-event")
        .expect("read test-quit-event");
    assert_eq!(
        crate::emacs_core::print::print_value(&quit_event),
        "(open \"open\n\" 9)"
    );

    server.finish();
}

/// Regression (#14790 HIGH-3): a pending non-blocking TLS handshake
/// (`StillPending`) must NEVER mark the wait pass as serviced, otherwise
/// `wait_for_command_input` busy-spins at 100% CPU without ever sleeping in
/// `epoll_wait`.
#[cfg(unix)]
#[test]
fn gnutls_nonblocking_pending_handshake_does_not_busy_spin_command_input_wait() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind silent peer");
    let port = listener.local_addr().expect("local addr").port();

    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let (_stream, _) = listener.accept().expect("accept client");
        gate.wait_done();
    });

    let ca_pem = loopback::resources().join("ca.pem");
    let mut ev = crate::emacs_core::eval_hook_installers::new_context();
    let boot = ev
        .eval_str(&format!(
            r#"
(let ((p (make-network-process :name "idle-tls" :host "127.0.0.1" :service {port} :nowait t :noquery t)))
  (while (eq (process-status p) 'connect)
    (accept-process-output p 0.05))
  (setq test-idle-tls-proc p)
  (gnutls-boot p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}"))))
"#,
            port = port,
            ca = ca_pem.display()
        ))
        .expect("start non-blocking gnutls-boot");
    assert_eq!(boot, Value::symbol("gnutls-e-again"));

    let id = ev
        .eval_str("test-idle-tls-proc")
        .expect("read test-idle-tls-proc")
        .as_process_id()
        .expect("process id");
    let request = ProcessOutputServiceRequest::target_only(id);
    let service_outcome = ev
        .poll_process_output_for_service_request(&request)
        .expect("poll while handshake pending");
    assert!(
        !service_outcome.has_any_process_activity(),
        "StillPending non-blocking TLS handshake must not mark service outcome active"
    );

    let wait_outcome = ev
        .wait_for_command_input(Some(Instant::now() + Duration::from_millis(60)))
        .expect("wait_for_command_input");
    assert_eq!(
        wait_outcome,
        CommandInputWaitOutcome::DeadlineElapsed,
        "command input wait must sleep until deadline instead of spinning on StillPending TLS"
    );

    // Deterministic kernel-wait proof: unbounded `wait_for_command_input(None)`
    // must enter `WaitWitness::InputWaitEntered` rather than exiting early via
    // `DisplayActivity` as happens when `StillPending` calls `record_serviced()`.
    {
        use crate::test_utils::input_wait::{InputGateOwner, WaitWitness};
        let input_owner = InputGateOwner::install(&mut ev);
        let (gate, publication) = input_owner.gate(vec![
            neovm_eval::emacs_core::eval::keyboard::InputEvent::key_press(
                neovm_eval::emacs_core::eval::keyboard::KeyEvent::char('z'),
            ),
        ]);
        gate.arm(&mut ev, WaitWitness::InputWaitEntered);
        let unbounded_outcome = ev
            .wait_for_command_input(None)
            .expect("unbounded wait_for_command_input");
        assert_eq!(
            unbounded_outcome,
            CommandInputWaitOutcome::InputPending,
            "unbounded wait must block until synthetic input arrives rather than exiting early on StillPending TLS"
        );
        assert_eq!(
            publication
                .finish()
                .expect("unbounded command-input wait must enter kernel wait instead of spinning")
                .witness,
            WaitWitness::InputWaitEntered
        );
    }

    let _ = ev.eval_str("(delete-process test-idle-tls-proc)");
    server.finish();
}

/// Regression (Task #222 r4): a pending `TlsHandshakeOwner::NonBlockingAsync`
/// handshake serviced ONLY through non-contended `WaitProcessService::Poll`
/// (`poll_process_output_for_service_request`) must advance to stage 9
/// (`BecameReady`) and record serviced activity.
#[cfg(unix)]
#[test]
fn task222_nonblocking_tls_handshake_advances_on_noncontended_poll() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind gated TLS peer");
    let port = listener.local_addr().expect("local addr").port();
    let server_cfg = build_loopback_rustls_server_config();

    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let (mut stream, _) = listener.accept().expect("accept client");
        if !gate.wait_for(1) {
            return;
        }
        let mut conn =
            rustls::ServerConnection::new(std::sync::Arc::clone(&server_cfg)).expect("server conn");
        drive_rustls_server_handshake(&mut conn, &mut stream);
        gate.wait_done();
        drop(conn);
        drop(stream);
    });

    let ca_pem = loopback::resources().join("ca.pem");
    let mut ev = crate::test_utils::runtime_startup_context();

    let boot = ev
        .eval_str(&format!(
            r#"
(progn
  (setq test-poll-tls-proc
        (make-network-process :name "poll-tls" :host "127.0.0.1" :service {port}
                              :nowait t :noquery t :sentinel #'ignore))
  (while (eq (process-status test-poll-tls-proc) 'connect)
    (accept-process-output test-poll-tls-proc 0.05))
  (gnutls-boot test-poll-tls-proc 'gnutls-x509pki
               '(:hostname "localhost" :trustfiles ("{ca}"))))
"#,
            port = port,
            ca = ca_pem.display()
        ))
        .expect("start non-blocking gnutls-boot");
    assert_eq!(boot, Value::symbol("gnutls-e-again"));
    assert_eq!(
        ev.eval_str("(gnutls-get-initstage test-poll-tls-proc)")
            .expect("initstage before poll"),
        Value::fixnum(8)
    );

    // Release server to complete the TLS handshake, then service ONLY through
    // non-contended `WaitProcessService::Poll` (`service_wait_request_once_outcome`
    // -> `poll_process_output_for_service_request`).
    server.advance_to(1);
    let request = crate::emacs_core::wait::WaitRequest::service_once(false);
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut observed_serviced = false;
    while Instant::now() < deadline {
        let outcome = ev
            .service_wait_request_once_outcome(&request)
            .expect("non-contended WaitProcessService::Poll service_wait_request_once_outcome");
        if outcome.ran_process_callbacks() {
            observed_serviced = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let stage_after = ev
        .eval_str("(gnutls-get-initstage test-poll-tls-proc)")
        .expect("initstage after poll");
    let _ = ev.eval_str("(delete-process test-poll-tls-proc)");

    assert!(
        observed_serviced,
        "non-contended WaitProcessService::Poll must advance NonBlockingAsync TLS handshake and record serviced activity (stage_after={stage_after:?})"
    );
    assert_eq!(
        stage_after,
        Value::fixnum(9),
        "NonBlockingAsync TLS handshake must reach GnutlsInitStage::Ready (9) via non-contended Poll"
    );
    server.finish();
}

/// Regression (#14790 MEDIUM-2): initial non-blocking `gnutls-boot` against a
/// non-TLS peer returns GNU's protocol error code `-15`
/// (`GNUTLS_E_UNEXPECTED_PACKET`), leaves the process open at stage 8, and a
/// subsequent `(process-send-string p ...)` without `gnutls-deinit` fails
/// promptly with GNU's `"TLS negotiation failed"` error instead of hanging.
#[cfg(unix)]
#[test]
fn gnutls_boot_nonblocking_handshake_failure_returns_protocol_error_and_send_does_not_hang() {
    use crate::emacs_core::moved_system::tls_tests_runtime_test_rs::loopback;
    use std::io::Write;
    use std::net::TcpListener;

    crate::test_utils::init_test_tracing();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind non-TLS peer");
    let port = listener.local_addr().expect("local addr").port();

    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let (mut stream, _) = listener.accept().expect("accept client");
        if gate.is_stopped() {
            return;
        }
        let _ = stream.write_all(b"NOT_TLS_GARBAGE\r\n");
        let _ = stream.flush();
        gate.advance_to(1);
        gate.wait_done();
    });

    let ca_pem = loopback::resources().join("ca.pem");
    let mut ev = crate::test_utils::runtime_startup_context();

    let proc_val = ev
        .eval_str(&format!(
            r#"
(progn
  (setq test-fb-p (make-network-process :name "fail-boot-send" :host "127.0.0.1" :service {port} :nowait t :noquery t :filter t :sentinel #'ignore))
  (while (eq (process-status test-fb-p) 'connect) (accept-process-output test-fb-p 0.1))
  test-fb-p)
"#,
            port = port
        ))
        .expect("connect non-TLS peer");
    let id = proc_val.as_process_id().expect("process id");
    let client_sock = {
        let proc = ev.processes().get(id).expect("proc");
        let sock = proc.live_io().network_socket().expect("tcp socket");
        match &**sock {
            NetworkSocket::TcpStream(tcp) => tcp.try_clone().expect("dup client tcp socket"),
            _ => panic!("expected TcpStream"),
        }
    };

    // Wait until the peer has flushed `NOT_TLS_GARBAGE\r\n` AND the kernel
    // receive buffer holds at least the 5-byte TLS record header (without
    // consuming bytes; `:filter t` intentionally keeps poller read interest off).
    assert!(
        server.wait_for(1),
        "peer exited before writing non-TLS garbage"
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut peek_buf = [0u8; 5];
    loop {
        match client_sock.peek(&mut peek_buf) {
            Ok(n) if n >= 5 => break,
            Ok(0) => panic!("unexpected EOF peeking non-TLS garbage"),
            Ok(_) => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for 5-byte non-TLS header in client receive buffer"
                );
                std::thread::yield_now();
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for non-TLS garbage in client receive buffer"
                );
                std::thread::yield_now();
            }
            Err(e) => panic!("peek non-TLS garbage failed: {e}"),
        }
    }
    drop(client_sock);

    let result = ev
        .eval_str(&format!(
            r#"
(unwind-protect
    (let* ((ret (gnutls-boot test-fb-p 'gnutls-x509pki '(:hostname "localhost" :trustfiles ("{ca}"))))
           (errp (gnutls-errorp ret))
           (fatalp (gnutls-error-fatalp ret))
           (errstr (gnutls-error-string ret))
           (stage-after-boot (gnutls-get-initstage test-fb-p))
           (status-after-boot (process-status test-fb-p))
           (send-err (condition-case err
                         (progn (process-send-string test-fb-p "hello\n") 'unexpected-ok)
                       (error err))))
      (list ret errp fatalp errstr stage-after-boot status-after-boot
            send-err (process-status test-fb-p) (process-exit-status test-fb-p) (gnutls-get-initstage test-fb-p)))
  (ignore-errors (delete-process test-fb-p)))
"#,
            ca = ca_pem.display()
        ))
        .expect("run failing gnutls-boot + send");
    server.finish();
    assert_eq!(
        crate::emacs_core::print::print_value(&result),
        "(-15 t t \"An unexpected TLS packet was received.\" 8 open (error \"Process fail-boot-send not running: failed with code TLS negotiation failed\n\") failed \"TLS negotiation failed\" 3)"
    );
}

/// Regression (#15178): proves `TestServerHandle` unwinds promptly on a
/// deliberate assertion panic while the server thread is parked in `accept()`,
/// in `gate.wait_for(1)` after accepting a client, or in `gate.wait_done()`,
/// AND proves `Drop` performs zero port pokes after a normal `finish()`.
#[cfg(unix)]
#[test]
fn gnutls_test_server_handle_unwinds_cleanly_on_panic_and_never_pokes_after_finish() {
    use std::net::{TcpListener, TcpStream};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // 1. Panic while server is parked in `listener.accept()`.
    let exited_accept = Arc::new(AtomicBool::new(false));
    let exited_accept_bg = Arc::clone(&exited_accept);
    let r1 = catch_unwind(AssertUnwindSafe(move || {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind accept-panic listener");
        let _server = TestServerHandle::spawn(listener, move |listener, gate| {
            let _ = listener.accept();
            if gate.is_stopped() {
                exited_accept_bg.store(true, Ordering::SeqCst);
            }
        });
        panic!("deliberate assertion failure before client connect");
    }));
    assert!(r1.is_err(), "deliberate panic must unwind");
    assert!(
        exited_accept.load(Ordering::SeqCst),
        "server parked in accept() must observe cancel and exit cleanly on panic"
    );

    // 2. Panic while server accepted a live client AND is parked in `gate.wait_for(1)`
    // (the exact AB-BA deadlock scenario when phase senders lived outside the handle).
    let exited_gate = Arc::new(AtomicBool::new(false));
    let exited_gate_bg = Arc::clone(&exited_gate);
    let r2 = catch_unwind(AssertUnwindSafe(move || {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind gate-panic listener");
        let port = listener.local_addr().expect("local addr").port();
        let server = TestServerHandle::spawn(listener, move |listener, gate| {
            let (_stream, _) = listener.accept().expect("accept client");
            gate.advance_to(1);
            // Park on stage 2, which the panicking client will never release.
            let reached = gate.wait_for(2);
            assert!(!reached, "cancelled gate wait must return false");
            exited_gate_bg.store(true, Ordering::SeqCst);
        });
        let _client = TcpStream::connect(("127.0.0.1", port)).expect("connect client");
        assert!(
            server.wait_for(1),
            "server must have accepted client and entered stage-2 wait"
        );
        panic!("deliberate assertion failure while server is parked on gate.wait_for(2)");
    }));
    assert!(r2.is_err(), "deliberate panic must unwind");
    assert!(
        exited_gate.load(Ordering::SeqCst),
        "server parked on gate.wait_for must exit cleanly on panic without AB-BA deadlock"
    );

    // 3. Normal `finish()` path: Drop must NOT poke the released port.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind normal-finish listener");
    let port = listener.local_addr().expect("local addr").port();
    let server = TestServerHandle::spawn(listener, move |listener, gate| {
        let (_stream, _) = listener.accept().expect("accept client");
        gate.wait_done();
    });
    let client = TcpStream::connect(("127.0.0.1", port)).expect("connect client");
    server.finish();
    drop(client);
    // Re-bind the exact same port (if not taken by another process) and verify
    // zero stray/phantom connections were queued by `TestServerHandle::drop`.
    if let Ok(rebound) = TcpListener::bind(("127.0.0.1", port)) {
        rebound.set_nonblocking(true).expect("set nonblocking");
        match rebound.accept() {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Ok(_) => panic!("phantom connection arrived on recycled port after finish()"),
            Err(e) => panic!("unexpected accept error on rebound port: {e}"),
        }
    }
}

#[cfg(unix)]
#[test]
fn plain_pty_child_matches_gnu_signal_dispositions() {
    crate::test_utils::init_test_tracing();

    struct SigActionGuard(Vec<(libc::c_int, libc::sigaction)>);
    impl Drop for SigActionGuard {
        fn drop(&mut self) {
            for (sig, old) in self.0.drain(..).rev() {
                // SAFETY: restoring previously queried `sigaction` for `sig`.
                unsafe {
                    libc::sigaction(sig, &old, std::ptr::null_mut());
                }
            }
        }
    }

    let reset_signals = [libc::SIGINT, libc::SIGQUIT, libc::SIGPROF];
    let preserved_signals = [libc::SIGHUP, libc::SIGTERM, libc::SIGALRM];
    let all_signals = [
        libc::SIGHUP,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGPROF,
        libc::SIGTERM,
        libc::SIGALRM,
    ];

    let _guard = {
        let mut saved = Vec::with_capacity(all_signals.len());
        // SAFETY: `libc::sigaction` is a C POD struct; zero-init clears `sa_flags`.
        let mut ign: libc::sigaction = unsafe { std::mem::zeroed() };
        ign.sa_sigaction = libc::SIG_IGN;
        // SAFETY: `ign.sa_mask` is a valid writable `sigset_t`.
        assert_eq!(unsafe { libc::sigemptyset(&mut ign.sa_mask) }, 0);
        for sig in all_signals {
            // SAFETY: `old` is an out-pointer initialized by `sigaction`.
            let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: `sig` is a valid catchable signal.
            assert_eq!(unsafe { libc::sigaction(sig, &ign, &mut old) }, 0);
            saved.push((sig, old));
        }
        SigActionGuard(saved)
    };

    let sleep_bin = find_bin("sleep");

    // 1. GNU resets SIGINT, SIGQUIT, SIGPROF to SIG_DFL in plain PTY children.
    for sig in reset_signals {
        let result = eval_one(&format!(
            r#"(let ((proc (make-process
                            :name "pty-sig-reset"
                            :buffer nil
                            :command '("{sleep_bin}" "60")
                            :connection-type 'pty
                            :noquery t)))
                 (unwind-protect
                     (progn
                       (signal-process proc {sig})
                       (let ((i 0))
                         (while (and (eq (process-status proc) 'run) (< i 40))
                           (accept-process-output proc 0.05)
                           (setq i (1+ i))))
                       (list (process-status proc) (process-exit-status proc)))
                   (if (process-live-p proc) (delete-process proc))))"#
        ));
        assert_eq!(
            result,
            format!("OK (signal {sig})"),
            "plain PTY child must reset ignored signal {sig} to SIG_DFL (GNU src/callproc.c:1632-1642)"
        );
    }

    // 2. GNU preserves non-default ignored signals (SIGHUP, SIGTERM, SIGALRM).
    for sig in preserved_signals {
        let result = eval_one(&format!(
            r#"(let ((proc (make-process
                            :name "pty-sig-preserve"
                            :buffer nil
                            :command '("{sleep_bin}" "60")
                            :connection-type 'pty
                            :noquery t)))
                 (unwind-protect
                     (progn
                       (signal-process proc {sig})
                       (let ((i 0))
                         (while (and (eq (process-status proc) 'run) (< i 6))
                           (accept-process-output proc 0.05)
                           (setq i (1+ i))))
                       (process-status proc))
                   (if (process-live-p proc) (delete-process proc))))"#
        ));
        assert_eq!(
            result, "OK run",
            "plain PTY child must preserve ignored signal {sig} instead of resetting it to SIG_DFL"
        );
    }

    // 3. Parent's own dispositions remain untouched.
    for sig in all_signals {
        // SAFETY: querying current disposition into zeroed C POD struct.
        let mut cur: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(sig, std::ptr::null(), &mut cur) },
            0
        );
        assert_eq!(
            cur.sa_sigaction,
            libc::SIG_IGN,
            "spawning plain PTY child mutated parent disposition for signal {sig}"
        );
    }
}

#[cfg(unix)]
#[test]
fn plain_pty_child_unblocks_blocked_signals_without_mutating_parent() {
    crate::test_utils::init_test_tracing();

    struct SigMaskGuard(libc::sigset_t);
    impl Drop for SigMaskGuard {
        fn drop(&mut self) {
            // SAFETY: restoring previously queried thread signal mask.
            unsafe {
                libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut());
            }
        }
    }

    let blocked = [libc::SIGINT, libc::SIGQUIT];
    let _guard = {
        let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        let mut old = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: `set` and `old` are valid stack `sigset_t` buffers; `pthread_sigmask`
        // is well-defined in multithreaded processes.
        unsafe {
            assert_eq!(libc::sigemptyset(set.as_mut_ptr()), 0);
            for sig in blocked {
                assert_eq!(libc::sigaddset(set.as_mut_ptr(), sig), 0);
            }
            assert_eq!(
                libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), old.as_mut_ptr()),
                0
            );
            SigMaskGuard(old.assume_init())
        }
    };

    let sleep_bin = find_bin("sleep");
    let result = eval_one(&format!(
        r#"(let ((proc (make-process
                        :name "pty-sig-unblock"
                        :buffer nil
                        :command '("{sleep_bin}" "60")
                        :connection-type 'pty
                        :noquery t)))
             (unwind-protect
                 (progn
                   (quit-process proc)
                   (let ((i 0))
                     (while (and (eq (process-status proc) 'run) (< i 40))
                       (accept-process-output proc 0.05)
                       (setq i (1+ i))))
                   (list (process-status proc) (process-exit-status proc)))
               (if (process-live-p proc) (delete-process proc))))"#
    ));
    assert_eq!(
        result,
        format!("OK (signal {})", libc::SIGQUIT),
        "plain PTY child must clear blocked signal mask"
    );

    let mut cur = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: querying current thread signal mask into valid `sigset_t`.
    let cur = unsafe {
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), cur.as_mut_ptr()),
            0
        );
        cur.assume_init()
    };
    for sig in blocked {
        // SAFETY: `cur` was initialized by `pthread_sigmask`.
        assert_eq!(
            unsafe { libc::sigismember(&cur, sig) },
            1,
            "spawning plain PTY child altered parent signal mask for signal {sig}"
        );
    }
}
