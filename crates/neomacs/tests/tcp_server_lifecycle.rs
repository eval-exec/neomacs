//! A real server.el listener, authentication file, and native client exchange.
//! Requires `fresh-build` and its matching final runtime image; the test never
//! provisions an image or substitutes a mock network listener.
#![cfg(feature = "release-pdump-tests")]
#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use neomacs_test_env::{CanonicalEnvironment, CanonicalProfile, bounded_temp_dir};
use neovm_core::emacs_core::load::{RuntimeImageRole, runtime_image_path_for_executable};

struct OwnedChild(Child);

impl OwnedChild {
    fn wait_until(&mut self, deadline: Instant) -> Option<ExitStatus> {
        loop {
            if let Some(status) = self.0.try_wait().expect("poll owned child") {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        // No daemonization: this handle always names our own process, even
        // when an assertion unwinds before the normal stop-marker handshake.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn fresh_editor() -> (PathBuf, PathBuf) {
    let editor = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            neomacs_infra::workspace_root()
                .join("target/release-fast")
                .join(format!("neomacs{}", std::env::consts::EXE_SUFFIX))
        });
    assert!(
        editor.is_file(),
        "missing editor {}; run cargo xtask fresh-build --profile release-fast \
         or set NEOMACS_GUI_TEST_BINARY to the freshly built editor",
        editor.display()
    );
    let stamp = neomacs_test_env::fresh_build_stamp::verify(
        &editor,
        &neomacs_infra::workspace_root().join("lisp"),
    )
    .expect("TCP lifecycle needs the editor and generated Lisp from one fresh-build");
    assert!(matches!(
        stamp,
        neomacs_test_env::fresh_build_stamp::StampVerdict::Verified { .. }
    ));
    let image = runtime_image_path_for_executable(&editor, RuntimeImageRole::Final);
    assert!(
        !neomacs_infra::runtime_image::image_is_older_than(&image, &editor),
        "missing, empty, or stale final runtime image {}; rerun fresh-build \
         for {} before this test",
        image.display(),
        editor.display()
    );
    (editor, image)
}

fn captured(root: &Path, name: &str) -> String {
    fs::read_to_string(root.join(name)).unwrap_or_default()
}

#[test]
fn real_tcp_server_auth_file_accepts_native_client_eval() {
    let (editor, image) = fresh_editor();
    let root = bounded_temp_dir("nv-tcp-").expect("private TCP server fixture");
    for name in ["home", "tmp"] {
        fs::create_dir(
            root.path().join(
                ::neomacs_test_env::RelativeTestPath::new(name)
                    .expect("relative TCP fixture directory"),
            ),
        )
        .expect("fixture directory");
    }
    let environment = CanonicalEnvironment::new(
        CanonicalProfile::Tui,
        &root.path().join("home"),
        &root.path().join("tmp"),
        neomacs_infra::workspace_root(),
    )
    .expect("isolated server environment");
    let script = root.path().join("server.el");
    fs::write(
        &script,
        r#"(require 'server)
(when (eq system-type 'windows-nt)
  (unless (and server-use-tcp (null server-socket-dir))
    (error "Windows server.el did not default to TCP without a socket directory")))
(let* ((directory (getenv "NEOMACS_TCP_TEST_DIR"))
       (server-auth-dir (expand-file-name "auth" directory))
       (server-name "issue944")
       (server-auth-key (concat "-" (make-string 63 ?&)))
       (server-use-tcp t)
       (server-host nil)
       (server-port nil)
       (deadline (+ (float-time) 30)))
  (unwind-protect
      (progn
        (server-start nil t)
        (unless (and (eq (process-status server-process) 'listen)
                     (file-exists-p (server--file-name))
                     (server-running-p server-name))
          (error "TCP server did not become ready"))
        (with-temp-file (expand-file-name "ready" directory) (insert "ready"))
        (while (and (not (file-exists-p (expand-file-name "stop" directory)))
                    (< (float-time) deadline))
          (accept-process-output nil 0.05))
        (unless (file-exists-p (expand-file-name "stop" directory))
          (error "TCP test exceeded its server deadline")))
    (server-force-stop)))
"#,
    )
    .expect("server fixture script");
    let mut command = environment.command(&editor);
    command
        .args(["-Q", "--batch", "--dump-file"])
        .arg(&image)
        .arg("--load")
        .arg(&script)
        .env("NEOMACS_TCP_TEST_DIR", root.path())
        .env_remove("EMACS_SERVER_FILE")
        .env_remove("EMACS_SOCKET_NAME")
        .env_remove("ALTERNATE_EDITOR")
        .stdin(Stdio::null())
        .stdout(fs::File::create(root.path().join("server.stdout")).unwrap())
        .stderr(fs::File::create(root.path().join("server.stderr")).unwrap());
    let mut server = OwnedChild(command.spawn().expect("spawn real TCP server"));
    let ready_deadline = Instant::now() + Duration::from_secs(20);
    while !root.path().join("ready").is_file() {
        assert!(
            server
                .0
                .try_wait()
                .expect("poll server readiness")
                .is_none(),
            "server exited before readiness: {}",
            captured(root.path(), "server.stderr")
        );
        assert!(
            Instant::now() < ready_deadline,
            "server readiness timed out: {}",
            captured(root.path(), "server.stderr")
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let auth_file = root.path().join("auth/issue944");
    let auth = fs::read_to_string(&auth_file).expect("server.el authentication file");
    let (address, key) = auth.split_once('\n').expect("auth address/key separator");
    assert!(
        address.starts_with("127.0.0.1:"),
        "TCP loopback auth address"
    );
    assert_eq!(key.len(), 64, "GNU-format authentication key length");
    let mut command = environment.command(env!("CARGO_BIN_EXE_neomacsclient"));
    command
        .arg("--server-file")
        .arg(&auth_file)
        .args(["--timeout", "5", "--eval", "42"])
        .env_remove("EMACS_SOCKET_NAME")
        .env_remove("ALTERNATE_EDITOR")
        .stdin(Stdio::null())
        .stdout(fs::File::create(root.path().join("client.stdout")).unwrap())
        .stderr(fs::File::create(root.path().join("client.stderr")).unwrap());
    let mut client = OwnedChild(command.spawn().expect("spawn native TCP client"));
    let status = client
        .wait_until(Instant::now() + Duration::from_secs(10))
        .expect("native TCP client exceeded its deadline");
    assert!(
        status.success(),
        "native TCP client failed: {}; server: {}",
        captured(root.path(), "client.stderr"),
        captured(root.path(), "server.stderr")
    );
    assert_eq!(captured(root.path(), "client.stdout").trim(), "42");

    fs::write(root.path().join("stop"), "stop").expect("request owned server shutdown");
    let status = server
        .wait_until(Instant::now() + Duration::from_secs(5))
        .expect("owned TCP server did not shut down");
    assert!(
        status.success(),
        "server shutdown failed: {}",
        captured(root.path(), "server.stderr")
    );
}
