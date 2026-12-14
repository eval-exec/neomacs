#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(target_os = "linux")]
//! X11 `_NET_WM_ICON` oracle test for `icon-type` (#46/#67).
//!
//! Generates PNG, XBM, XPM, and non-image test inputs in code inside an owned
//! scratch directory, runs the same step sequence on the pinned `linux-gtk3`
//! GNU Emacs 31.1 oracle and on Neomacs under Xvfb, and compares `_NET_WM_ICON`
//! dimensions and pixel bytes (read via `xprop -notype -f _NET_WM_ICON 32c`)
//! plus Lisp read-back at every step:
//! - PNG, XBM, and XPM pixels match GNU byte-for-byte;
//! - non-image and missing files keep the previous icon;
//! - `nil` keeps the previous icon on X11 (F1, never clears `_NET_WM_ICON`);
//! - `~/...` expands through GNU's `image_find_image_fd` seam (F2);
//! - `make-frame` with `(icon-type . FILE)` applies the icon to the new window (F3).

use neomacs_gui_tests::{HangCap, NegativeSoak};
use neomacs_infra::display::{DisplaySession, start_local_xvfb_with_size};
use neomacs_test_env::TestScratchDir;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use std::{fs, thread};

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Icon inputs generated in code. Each path is absolute; `tilde` names
/// `blue.png` the way a user's `default-frame-alist` would.
#[derive(Clone)]
struct IconAssets {
    red: PathBuf,
    blue: PathBuf,
    xbm: PathBuf,
    xpm: PathBuf,
    evil_xpm3: PathBuf,
    evil_xpm2: PathBuf,
    not_image: PathBuf,
    tilde: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IconObservation {
    read_back: String,
    signal: String,
    /// `(width, height)` + raw `_NET_WM_ICON` 32-bit pixel list text, or `None` if absent.
    net_wm_icon: Option<String>,
}

fn write_solid_png(path: &Path, width: u32, height: u32, rgba: [u8; 4]) {
    let mut img = image::RgbaImage::new(width, height);
    for px in img.pixels_mut() {
        *px = image::Rgba(rgba);
    }
    img.save_with_format(path, image::ImageFormat::Png)
        .expect("write test PNG");
}

/// Write the icon inputs below the owned `home` scratch, in its `icons/`
/// directory (so `~/icons/blue.png` resolves through the fake `HOME`).
fn write_test_assets(home: &TestScratchDir) -> IconAssets {
    let sub = home.join("icons");
    fs::create_dir_all(&sub).expect("create icons dir");
    let red = sub.join("red.png");
    let blue = sub.join("blue.png");
    let xbm = sub.join("ok.xbm");
    let xpm = sub.join("dot.xpm");
    let evil_xpm3 = sub.join("evil3.xpm");
    let evil_xpm2 = sub.join("evil2.xpm");
    let not_img = sub.join("notimage.txt");

    write_solid_png(&red, 32, 32, [242, 79, 43, 255]);
    write_solid_png(&blue, 32, 32, [55, 192, 240, 255]);
    fs::write(
        &xbm,
        "#define ok_width 16\n#define ok_height 16\nstatic unsigned char ok_bits[] = {\n\
         0xff, 0x00, 0x81, 0x00, 0x81, 0x00, 0x81, 0x00,\n\
         0x81, 0x00, 0x81, 0x00, 0x81, 0x00, 0xff, 0x00,\n\
         0x00, 0xff, 0x00, 0x81, 0x00, 0x81, 0x00, 0x81,\n\
         0x00, 0x81, 0x00, 0x81, 0x00, 0x81, 0x00, 0xff };\n",
    )
    .expect("write test XBM");
    fs::write(
        &xpm,
        "/* XPM */\nstatic char * dot_xpm[] = {\n\"2 2 2 1\",\n\"a c #ff0000\",\n\"b c #0000ff\",\n\"ab\",\n\"ba\"};\n",
    )
    .expect("write test XPM");
    let mut xpm3_buf = String::from(
        "/* XPM */\nstatic char * evil[] = {\n\"4294967295 16384 1 1\",\n\". c #ff0000\",\n",
    );
    for _ in 0..16384 {
        xpm3_buf.push_str("\".\",\n");
    }
    xpm3_buf.push_str("};\n");
    fs::write(&evil_xpm3, xpm3_buf).expect("write huge-header XPM3");
    let mut xpm2_buf = String::from("! XPM2\n4294967295 64 1 1\n. c #ff0000\n");
    for _ in 0..64 {
        xpm2_buf.push_str(".\n");
    }
    fs::write(&evil_xpm2, xpm2_buf).expect("write huge-header XPM2");
    fs::write(&not_img, "not an image\n").expect("write non-image file");

    IconAssets {
        red,
        blue,
        xbm,
        xpm,
        evil_xpm3,
        evil_xpm2,
        not_image: not_img,
        tilde: "~/icons/blue.png".to_owned(),
    }
}

fn xprop_net_wm_icon(env: &[(String, String)], window_id: &str) -> Option<String> {
    let out = Command::new("xprop")
        .args([
            "-id",
            window_id,
            "-notype",
            "-f",
            "_NET_WM_ICON",
            "32c",
            "_NET_WM_ICON",
        ])
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .expect("run xprop");
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (_, rhs) = text.split_once('=')?;
    let trimmed = rhs.trim();
    if trimmed.is_empty() || trimmed.contains("not found") {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn visible_windows_for_pid(env: &[(String, String)], pid: u32) -> Vec<String> {
    let out = Command::new("xdotool")
        .args(["search", "--onlyvisible", "--pid", &pid.to_string()])
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .expect("run xdotool search");
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn parse_step_meta(raw: &str) -> (String, String, Option<String>) {
    let mut read_back = String::new();
    let mut signal = String::new();
    let mut outer_id = None;
    for line in raw.lines() {
        if let Some(v) = line.strip_prefix("READ=") {
            read_back = v.to_owned();
        } else if let Some(v) = line.strip_prefix("ERR=") {
            signal = v.to_owned();
        } else if let Some(v) = line.strip_prefix("WID=")
            && v != "nil"
            && !v.is_empty()
        {
            outer_id = Some(v.to_owned());
        }
    }
    (read_back, signal, outer_id)
}

const DRIVER_EL: &str = r#";;; -*- lexical-binding: t; -*-
(setq inhibit-startup-screen t
      initial-scratch-message nil)
(defvar ic-dir (getenv "NEOMACS_ICON_DIR"))
(defvar ic-red (getenv "NEOMACS_ICON_RED"))
(defvar ic-blue (getenv "NEOMACS_ICON_BLUE"))
(defvar ic-xbm (getenv "NEOMACS_ICON_XBM"))
(defvar ic-xpm (getenv "NEOMACS_ICON_XPM"))
(defvar ic-evil3 (getenv "NEOMACS_ICON_EVIL3"))
(defvar ic-evil2 (getenv "NEOMACS_ICON_EVIL2"))
(defvar ic-notimg (getenv "NEOMACS_ICON_NOTIMG"))
(defvar ic-tilde (getenv "NEOMACS_ICON_TILDE"))
(defvar ic-f2 nil)

(defun ic-write (name content)
  (let ((tmp (expand-file-name (concat name ".tmp") ic-dir))
        (dst (expand-file-name name ic-dir)))
    (with-temp-file tmp (insert content))
    (rename-file tmp dst t)))

(defun ic-run-step (tag frame thunk)
  (let ((err "none"))
    (condition-case e
        (funcall thunk)
      (error (setq err (format "%S" e))))
    (redisplay t)
    (let* ((f (or frame (selected-frame)))
           (wid (or (frame-parameter f 'outer-window-id)
                    (frame-parameter f 'window-id))))
      (ic-write (concat "ready." tag)
                (format "READ=%S\nERR=%s\nWID=%s\n"
                        (frame-parameter f 'icon-type)
                        err
                        wid))))
  (let ((ack (expand-file-name (concat "ack." tag) ic-dir)))
    (while (not (file-exists-p ack))
      (sleep-for 0.02))))

(run-at-time 0.4 nil
  (lambda ()
    (redisplay t)
    (ic-run-step "default" nil #'ignore)
    (ic-run-step "png" nil
      (lambda () (modify-frame-parameters nil (list (cons 'icon-type ic-red)))))
    (ic-run-step "xbm" nil
      (lambda () (modify-frame-parameters nil (list (cons 'icon-type ic-xbm)))))
    (ic-run-step "xpm" nil
      (lambda () (modify-frame-parameters nil (list (cons 'icon-type ic-xpm)))))
    (ic-run-step "png-again" nil
      (lambda () (modify-frame-parameters nil (list (cons 'icon-type ic-red)))))
    (ic-run-step "evil-xpm3-icon" nil
      (lambda () (modify-frame-parameters nil (list (cons 'icon-type ic-evil3)))))
    (ic-run-step "evil-xpm2-icon" nil
      (lambda () (modify-frame-parameters nil (list (cons 'icon-type ic-evil2)))))
    (ic-run-step "evil-xpm3-insert" nil
      (lambda () (insert-image (create-image ic-evil3))))
    (ic-run-step "evil-xpm2-insert" nil
      (lambda () (insert-image (create-image ic-evil2))))
    (ic-run-step "non-image" nil
      (lambda () (modify-frame-parameters nil (list (cons 'icon-type ic-notimg)))))
    (ic-run-step "missing" nil
      (lambda () (modify-frame-parameters nil '((icon-type . "/no/such/icon-999.png")))))
    (ic-run-step "nil-keeps" nil
      (lambda () (modify-frame-parameters nil '((icon-type . nil)))))
    (ic-run-step "tilde" nil
      (lambda () (modify-frame-parameters nil (list (cons 'icon-type ic-tilde)))))
    (ic-run-step "t-default" nil
      (lambda () (modify-frame-parameters nil '((icon-type . t)))))
    (setq ic-f2 (make-frame (list (cons 'icon-type ic-red))))
    (ic-run-step "make-frame" ic-f2 #'ignore)
    (ic-run-step "f2-blue" ic-f2
      (lambda () (modify-frame-parameters ic-f2 (list (cons 'icon-type ic-blue)))))
    (ic-run-step "f2-nil-keeps" ic-f2
      (lambda () (modify-frame-parameters ic-f2 '((icon-type . nil)))))
    (kill-emacs 0)))
"#;

const STEPS: &[&str] = &[
    "default",
    "png",
    "xbm",
    "xpm",
    "png-again",
    "evil-xpm3-icon",
    "evil-xpm2-icon",
    "evil-xpm3-insert",
    "evil-xpm2-insert",
    "non-image",
    "missing",
    "nil-keeps",
    "tilde",
    "t-default",
    "make-frame",
    "f2-blue",
    "f2-nil-keeps",
];

/// Run the driver on one editor. Every file this writes goes below `scratch`,
/// an owned scratch directory the caller keeps alive for the whole leg.
fn run_leg(
    session: &DisplaySession,
    scratch: &TestScratchDir,
    home: &TestScratchDir,
    assets: &IconAssets,
    program: &Path,
    extra_env: &[(&str, &str)],
) -> BTreeMap<String, IconObservation> {
    let dir = scratch.join("steps");
    fs::create_dir_all(&dir).expect("create steps dir");
    let script = dir.join("driver.el");
    fs::write(&script, DRIVER_EL).expect("write driver.el");

    let mut env: Vec<(String, String)> = session.env().to_vec();
    env.push((
        "HOME".to_owned(),
        home.path().to_string_lossy().into_owned(),
    ));
    env.push((
        "NEOMACS_ICON_DIR".to_owned(),
        dir.to_string_lossy().into_owned(),
    ));
    for (key, value) in [
        ("NEOMACS_ICON_RED", assets.red.as_path()),
        ("NEOMACS_ICON_BLUE", assets.blue.as_path()),
        ("NEOMACS_ICON_XBM", assets.xbm.as_path()),
        ("NEOMACS_ICON_XPM", assets.xpm.as_path()),
        ("NEOMACS_ICON_EVIL3", assets.evil_xpm3.as_path()),
        ("NEOMACS_ICON_EVIL2", assets.evil_xpm2.as_path()),
        ("NEOMACS_ICON_NOTIMG", assets.not_image.as_path()),
    ] {
        env.push((key.to_owned(), value.to_string_lossy().into_owned()));
    }
    env.push(("NEOMACS_ICON_TILDE".to_owned(), assets.tilde.clone()));
    for &(k, v) in extra_env {
        env.push((k.to_owned(), v.to_owned()));
    }

    let stderr_path = dir.join("stderr.log");
    let mut child = ChildGuard(
        Command::new(program)
            .args(["-Q", "-l"])
            .arg(&script)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(fs::File::create(&stderr_path).unwrap()))
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {}: {e}", program.display())),
    );
    let pid = child.0.id();

    let mut out = BTreeMap::new();
    let mut f1_wid: Option<String> = None;
    let mut f2_wid: Option<String> = None;
    let mut last_f1_icon: Option<String> = None;
    let mut last_f2_icon: Option<String> = None;
    let mut default_icon: Option<String> = None;

    for &step in STEPS {
        let ready = dir.join(format!("ready.{step}"));
        let ready_cap = HangCap::from_secs(20);
        while !ready.exists() {
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "{} exited early before {step}; stderr:\n{}",
                program.display(),
                fs::read_to_string(&stderr_path).unwrap_or_default()
            );
            ready_cap.assert_not_expired(format!("waiting for {step} on {}", program.display()));
            thread::sleep(Duration::from_millis(20));
        }
        let raw = fs::read_to_string(&ready).expect("read step file");
        let (read_back, signal, outer_id) = parse_step_meta(&raw);

        let is_f2 = step.starts_with("make-frame") || step.starts_with("f2-");
        let wid = if let Some(id) = outer_id {
            if is_f2 {
                f2_wid = Some(id.clone());
            } else {
                f1_wid = Some(id.clone());
            }
            id
        } else if is_f2 {
            if let Some(id) = f2_wid.clone() {
                id
            } else {
                let cap = HangCap::from_secs(10);
                loop {
                    let wins = visible_windows_for_pid(&env, pid);
                    if let Some(new_win) = wins
                        .into_iter()
                        .find(|w| f1_wid.as_deref() != Some(w.as_str()))
                    {
                        f2_wid = Some(new_win.clone());
                        break new_win;
                    }
                    cap.assert_not_expired("second frame window never mapped on X11");
                    thread::sleep(Duration::from_millis(50));
                }
            }
        } else if let Some(id) = f1_wid.clone() {
            id
        } else {
            let cap = HangCap::from_secs(10);
            loop {
                let wins = visible_windows_for_pid(&env, pid);
                if let Some(first) = wins.into_iter().next() {
                    f1_wid = Some(first.clone());
                    break first;
                }
                cap.assert_not_expired("first frame window never mapped on X11");
                thread::sleep(Duration::from_millis(50));
            }
        };

        // Wait for expected icon transitions to land on the X server. A step
        // that must not change the icon is observed across a bounded negative
        // soak instead: the backend has no positive receipt for a no-op, so
        // the only honest observation is that the property stays put.
        let expects_change = matches!(
            step,
            "png" | "xbm" | "xpm" | "png-again" | "tilde" | "t-default" | "make-frame" | "f2-blue"
        );
        let prev_icon = if step == "make-frame" {
            default_icon.clone()
        } else if is_f2 {
            last_f2_icon.clone()
        } else {
            last_f1_icon.clone()
        };
        let net_wm_icon = if step == "default" || expects_change {
            let cap = HangCap::from_secs(10);
            loop {
                let icon = xprop_net_wm_icon(&env, &wid);
                let settled = if step == "default" {
                    icon.is_some()
                } else {
                    icon.is_some() && icon != prev_icon
                };
                if settled {
                    break icon;
                }
                cap.assert_not_expired(format!(
                    "{step}: _NET_WM_ICON never settled on {}",
                    program.display()
                ));
                thread::sleep(Duration::from_millis(50));
            }
        } else {
            NegativeSoak::observe(Duration::from_secs(1), Duration::from_millis(50), || {
                let icon = xprop_net_wm_icon(&env, &wid);
                assert_eq!(
                    icon,
                    prev_icon,
                    "{step}: an icon the backend must keep was replaced on {}",
                    program.display()
                );
            });
            xprop_net_wm_icon(&env, &wid)
        };
        if step == "default" {
            default_icon = net_wm_icon.clone();
        }
        if is_f2 {
            last_f2_icon = net_wm_icon.clone();
        } else {
            last_f1_icon = net_wm_icon.clone();
        }

        out.insert(
            step.to_owned(),
            IconObservation {
                read_back,
                signal,
                net_wm_icon,
            },
        );
        let ack_name = ::neomacs_test_env::RelativeTestPath::new(format!("ack.{step}"))
            .expect("relative ack path");
        fs::write(dir.join(ack_name), "ok").expect("write ack");
    }

    let exit_cap = HangCap::from_secs(10);
    while child.0.try_wait().unwrap().is_none() {
        exit_cap.assert_not_expired("editor did not exit after the last step");
        thread::sleep(Duration::from_millis(20));
    }
    out
}

fn neomacs_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

#[test]
fn x11_icon_type_net_wm_icon_matches_gnu() {
    let root = neomacs_infra::crate_root!().join("../..");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned linux-gtk3 GNU Emacs 31.1 oracle"
    );

    let home = TestScratchDir::new("gui-icon-type-home").expect("create owned home scratch");
    let assets = write_test_assets(&home);

    let xvfb_gnu =
        TestScratchDir::new("gui-icon-type-xvfb-gnu").expect("create owned GNU Xvfb scratch");
    let leg_gnu =
        TestScratchDir::new("gui-icon-type-leg-gnu").expect("create owned GNU leg scratch");
    let gnu_session = start_local_xvfb_with_size(&xvfb_gnu, 1280, 800).expect("start GNU Xvfb");
    let gnu = run_leg(
        &gnu_session,
        &leg_gnu,
        &home,
        &assets,
        &oracle.executable_path(),
        &[("GDK_BACKEND", "x11")],
    );

    let binary = neomacs_binary(&root);
    assert!(binary.exists(), "build {binary:?} before running GUI test");
    let xvfb_neo =
        TestScratchDir::new("gui-icon-type-xvfb-neo").expect("create owned Neo Xvfb scratch");
    let leg_neo =
        TestScratchDir::new("gui-icon-type-leg-neo").expect("create owned Neo leg scratch");
    let neo_session = start_local_xvfb_with_size(&xvfb_neo, 1280, 800).expect("start Neo Xvfb");
    let neo = run_leg(
        &neo_session,
        &leg_neo,
        &home,
        &assets,
        &binary,
        &[("WINIT_UNIX_BACKEND", "x11"), ("WGPU_BACKEND", "vulkan")],
    );

    // Every step must agree on Lisp read-back and absence of signals.
    for &step in STEPS {
        assert_eq!(
            (neo[step].read_back.as_str(), neo[step].signal.as_str()),
            (gnu[step].read_back.as_str(), gnu[step].signal.as_str()),
            "step {step}: Lisp read-back/signal mismatch vs GNU"
        );
    }

    // Exact `_NET_WM_ICON` pixel identity for every user-icon and keep step!
    for &step in &[
        "png",
        "xbm",
        "xpm",
        "png-again",
        "evil-xpm3-icon",
        "evil-xpm2-icon",
        "evil-xpm3-insert",
        "evil-xpm2-insert",
        "non-image",
        "missing",
        "nil-keeps",
        "tilde",
        "make-frame",
        "f2-blue",
        "f2-nil-keeps",
    ] {
        assert!(
            gnu[step].net_wm_icon.is_some(),
            "GNU unexpectedly had no _NET_WM_ICON at {step}"
        );
        if neo[step].net_wm_icon != gnu[step].net_wm_icon {
            let preview = |opt: &Option<String>| -> String {
                match opt {
                    None => "ABSENT".to_owned(),
                    Some(s) => s.chars().take(80).collect(),
                }
            };
            panic!(
                "step {step}: _NET_WM_ICON pixels diverged from attested GNU 31.1 linux-gtk3\n  neo: {}\n  gnu: {}",
                preview(&neo[step].net_wm_icon),
                preview(&gnu[step].net_wm_icon),
            );
        }
    }

    // Verify F1 (`nil` keeps red/blue), F2 (`~/` changes to blue), F3 (`make-frame` matches red).
    assert_eq!(neo["nil-keeps"].net_wm_icon, neo["png"].net_wm_icon);
    assert_ne!(neo["tilde"].net_wm_icon, neo["png"].net_wm_icon);
    assert_eq!(neo["tilde"].net_wm_icon, neo["f2-blue"].net_wm_icon);
    assert_eq!(neo["make-frame"].net_wm_icon, neo["png"].net_wm_icon);
    assert_eq!(neo["f2-nil-keeps"].net_wm_icon, neo["f2-blue"].net_wm_icon);

    // `t` restores the application default icon (present, and differs from blue.png).
    assert!(neo["t-default"].net_wm_icon.is_some());
    assert_ne!(neo["t-default"].net_wm_icon, neo["tilde"].net_wm_icon);
}
