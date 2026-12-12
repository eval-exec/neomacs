//! #381: translated popup geometry must survive modifier-triggered redraw.
//! #387: real submenu input must preserve the native display connection.
//! Requires Weston (X11 backend/kiosk shell), Xvfb, xdotool, ImageMagick import,
//! and a fresh-built
//! release runtime. Executables may be overridden with NEOMACS_GUI_WESTON and
//! NEOMACS_GUI_TEST_BINARY. All pointer input goes to an isolated X server.
//! Weston 15 aborts in weston_coord_global_to_surface on this sequence;
//! Weston 16 updates the dirty parent transform and passes. Keep this test
//! behavioral: do not skip old compositors or assert a particular crash text.
#![cfg(target_os = "linux")]

use std::{
    fs,
    os::{fd::AsRawFd, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

#[path = "native_menus/interaction.rs"]
mod interaction;
#[path = "native_menus/popup_trace.rs"]
mod popup_trace;

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Ready {
    char_width: u32,
    char_height: u32,
}

/// #178 residual: every step of a native enlargement must present content
/// laid out for the new size. GNU 31.1 gtkutil.c:1144-1166 queues the native
/// size from the ConfigureNotify handler
/// (`change_frame_size (..., delay=true)` at gtkutil.c:1159),
/// `SET_FRAME_GARBAGED` follows, and dispnew.c:6694-6742 applies the queued
/// pixel size at the next redisplay, so Emacs never draws the pre-resize
/// layout on the resized surface. xterm.c:21586-21662 is the X11
/// ConfigureNotify path this contract mirrors. The capture after the native
/// resize can still show the previous frame, so the observation waits for a
/// presentation whose content extent matches the requested size.
///
/// The same vanilla capture also pins glyph preservation: each editor must
/// preserve its own glyph pixels, and the GNU GTK and Neomacs menus need not
/// have identical decorations or rasterization. No unrelated Lisp
/// polling/redisplay rescues this test; the capture itself injects no input.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn vanilla_menu_and_resize_preserve_glyph_pixels_like_gnu() {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-native-menus")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let display = neomacs_infra::display::start_local_xvfb_with_size(&artifacts, 1280, 800)
        .expect("isolated GNU Xvfb display");
    let gnu = neomacs_test_oracle::gnu::gnu_oracle().executable_path();
    let mut editor = OwnedChild(
        Command::new(gnu)
            .args(["-Q", "-l"])
            .arg(root.join("crates/neomacs-gui-tests/fixtures/vanilla-menu-resize.el"))
            .envs(display.env().iter().map(|(key, value)| (key, value)))
            .env_remove("WAYLAND_DISPLAY")
            .env("GDK_BACKEND", "x11")
            .env("GSETTINGS_BACKEND", "memory")
            .env("NEOMACS_GUI_MENU_CONTROL", &artifacts)
            .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
            .stderr(fs::File::create(artifacts.join("stderr.log")).unwrap())
            .stdin(Stdio::null())
            .spawn()
            .expect("start checked GNU GUI oracle"),
    );
    let pid = editor.0.id().to_string();
    let ready = wait_for("GNU vanilla fixture readiness", &artifacts, || {
        alive(&mut editor, "GNU before input", &artifacts);
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(artifacts.join("state.json")).ok()?).ok()?;
        Some(Ready {
            char_width: state["char-width"].as_u64()?.try_into().ok()?,
            char_height: state["char-height"].as_u64()?.try_into().ok()?,
        })
    });
    let window = wait_for("GNU native frame", &artifacts, || {
        alive(&mut editor, "GNU frame discovery", &artifacts);
        let output = Command::new("xdotool")
            .args(["search", "--onlyvisible", "--pid", &pid])
            .envs(display.env().iter().map(|(key, value)| (key, value)))
            .output()
            .ok()?;
        String::from_utf8(output.stdout)
            .ok()?
            .lines()
            .next()
            .map(str::to_owned)
    });
    observe_vanilla_menu_resize(display.env(), &window, &ready, &artifacts, &mut editor);
    exit_vanilla_fixture(display.env());
    let status = wait_for("GNU vanilla fixture shutdown", &artifacts, || {
        editor.0.try_wait().unwrap()
    });
    assert!(status.success(), "GNU exit: {status}; {artifacts:?}");
    drop(editor);
    drop(display);

    // Native menus require Wayland; the nested compositor still presents to
    // an isolated Xvfb, so the same physical-input/pixel contract applies.
    with_native_menu(
        "vanilla-menu-resize.el",
        |env, window, ready, artifacts, editor, compositor| {
            observe_vanilla_menu_resize(env, window, ready, artifacts, editor);
            alive(compositor, "compositor after vanilla resize", artifacts);
            exit_vanilla_fixture(env);
        },
    );
}

fn exit_vanilla_fixture(env: &[(String, String)]) {
    // The final observation deliberately types a standalone Escape. GNU
    // leaves its ESC-prefix pending (subr.el:1719-1729), so clear it only
    // after every pixel assertion has completed.
    //
    // Exit through the standard quit chord rather than the fixture's [f12]
    // binding: function keys are not deliverable through every X keymap this
    // suite runs on (xdotool reports success while the server delivers
    // nothing), which made the observation hang after all assertions had
    // passed. The scratch buffer is unmodified, so this needs no prompt.
    input(env, &["key", "--clearmodifiers", "ctrl+g"]);
    thread::sleep(Duration::from_millis(100));
    input(env, &["key", "--clearmodifiers", "ctrl+x", "ctrl+c"]);
}

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn observe_vanilla_menu_resize(
    env: &[(String, String)],
    window: &str,
    ready: &Ready,
    artifacts: &Path,
    editor: &mut OwnedChild,
) {
    assert!(ready.char_width > 0 && ready.char_height > 0);
    input(env, &["windowmove", "--sync", window, "0", "0"]);
    input(env, &["windowfocus", "--sync", window]);
    input(env, &["windowsize", "--sync", window, "800", "500"]);
    park_vanilla_pointer(env, window);
    let before_menu = settled_vanilla_pixels(env, ready, artifacts, "before-menu");
    let x = (ready.char_width * 3).to_string();
    let y = (ready.char_height / 2).to_string();
    input(
        env,
        &["mousemove", "--window", window, &x, &y, "click", "1"],
    );
    // Exclude the heading itself: a highlighted "File" label alone cannot
    // satisfy the observation that a real native popup was presented.
    let closed = image::imageops::crop_imm(&before_menu, 0, ready.char_height, 600, 350).to_image();
    let popup_delta = wait_for("vanilla File popup pixels", artifacts, || {
        alive(editor, "opening vanilla File", artifacts);
        let popup = capture_vanilla_pixels(env, artifacts, "file-popup");
        let popup = image::imageops::crop_imm(&popup, 0, ready.char_height, 600, 350).to_image();
        let changed = pixel_delta(&closed, &popup);
        (changed > 1000).then_some(changed)
    });
    input(env, &["key", "Escape"]);
    wait_for("vanilla File popup dismissal", artifacts, || {
        let pixels = capture_vanilla_pixels(env, artifacts, "dismissed-popup");
        let pixels = image::imageops::crop_imm(&pixels, 0, ready.char_height, 600, 350).to_image();
        (pixel_delta(&closed, &pixels) < 1000).then_some(())
    });
    park_vanilla_pointer(env, window);
    let before = settled_vanilla_pixels(env, ready, artifacts, "before-resize");
    let strip = vanilla_text_strip(&before, ready);
    assert_eq!(
        pixel_delta(&vanilla_text_strip(&before_menu, ready), &strip),
        0,
        "dismissing File must preserve toolbar/text pixels; {artifacts:?}"
    );

    let background = *before.get_pixel(750, 300);
    assert_ne!(
        *before.get_pixel(1050, 300),
        background,
        "the resize witness must start outside the editor; {artifacts:?}"
    );
    // Only native size notifications and external pixel captures occur
    // between the baseline and the final resized capture; neither injects
    // input into the editor. Keyboard input comes afterwards to test the
    // Escape claim. GNU queues the ConfigureNotify size in the resize
    // handler (gtkutil.c:1159, delay=true) and applies it at the next
    // redisplay before drawing (dispnew.c:6694-6742). windowsize --sync
    // returns when the native window has the new size, which can still
    // show the previous frame letterboxed inside it. Wait until editor
    // content reaches that size. The deadline fails the step; the glyph
    // comparison below is not retried.
    for (width, height) in [(850, 540), (900, 590), (950, 640), (1000, 690), (1100, 760)] {
        input(
            env,
            &[
                "windowsize",
                "--sync",
                window,
                &width.to_string(),
                &height.to_string(),
            ],
        );
        // Empty compositor captures and a pre-resize extent are both the
        // wrong presentation. Keep sampling until the content extent matches
        // the requested native size, or the deadline expires.
        let (extent_x, extent_y, extent_width, extent_height) = {
            let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(10));
            let mut attempt = 0;
            let mut last_extent = None;
            loop {
                let name = format!("growing-{width}x{height}-{attempt}");
                let (frame, native) = capture_native_frame(env, window, artifacts, &name);
                assert_eq!(
                    native,
                    (width, height),
                    "the native window did not reach the requested resize step; {artifacts:?}"
                );
                let extent = content_extent(&frame);
                let settled =
                    extent.is_some_and(|(x, y, w, h)| x == 0 && w == width && y + h + 1 >= height);
                if settled {
                    break extent.expect("settled extent");
                }
                last_extent = extent;
                attempt += 1;
                assert!(
                    !deadline.is_expired(),
                    "the {width}x{height} native window did not present editor content at the \
                     requested extent within 10s; last extent={last_extent:?}; attempts={attempt}; \
                     {artifacts:?}"
                );
                thread::sleep(Duration::from_millis(20));
            }
        };
        assert_eq!(
            extent_x, 0,
            "the settled capture at the {width}x{height} native size does not reach \
             the left edge; extent=({extent_x},{extent_y},{extent_width},{extent_height}) {artifacts:?}"
        );
        assert_eq!(
            extent_width, width,
            "the settled capture at the {width}x{height} native size still has \
             the pre-resize content width; extent=({extent_x},{extent_y},{extent_width},\
             {extent_height}) {artifacts:?}"
        );
        assert!(
            extent_y + extent_height + 1 >= height,
            "the settled capture at the {width}x{height} native size does not reach \
             the bottom edge; extent=({extent_x},{extent_y},{extent_width},{extent_height}) \
             {artifacts:?}"
        );
    }
    wait_for("resized background presentation", artifacts, || {
        alive(editor, "idle vanilla resize", artifacts);
        let pixels = capture_vanilla_pixels(env, artifacts, "resize-witness");
        (*pixels.get_pixel(1050, 300) == background).then_some(())
    });
    let resized = settled_vanilla_pixels(env, ready, artifacts, "resized-idle");
    assert_eq!(
        pixel_delta(&strip, &vanilla_text_strip(&resized, ready)),
        0,
        "idle resize must preserve existing toolbar/text glyph pixels; {artifacts:?}"
    );
    input(env, &["key", "Escape"]);
    park_vanilla_pointer(env, window);
    let escaped = settled_vanilla_pixels(env, ready, artifacts, "after-escape");
    assert_eq!(
        pixel_delta(&strip, &vanilla_text_strip(&escaped, ready)),
        0,
        "Escape must not repair toolbar/text glyph pixels; {artifacts:?}"
    );
    alive(editor, "after vanilla menu and resize", artifacts);
    fs::write(
        artifacts.join("observation.json"),
        serde_json::json!({
            "popup-changed-pixels": popup_delta,
            "resize-glyph-changed-pixels": 0,
            "escape-glyph-changed-pixels": 0,
            "stable-captures-per-stage": 3,
        })
        .to_string(),
    )
    .unwrap();
}

fn park_vanilla_pointer(env: &[(String, String)], window: &str) {
    // Leaving Weston through its outer X11 boundary leaves its native cursor
    // at the previous position. Move inside the editor, below the crop,
    // rather than leaving a stale File-heading cursor in the screenshot.
    input(env, &["mousemove", "--window", window, "701", "300"]);
    input(
        env,
        &["mousemove", "--sync", "--window", window, "700", "300"],
    );
}

fn capture_vanilla_pixels(
    env: &[(String, String)],
    artifacts: &Path,
    name: &str,
) -> image::RgbImage {
    let path = artifacts.join(format!("{name}.png"));
    let output = Command::new("import")
        .args(["-window", "root"])
        .arg(&path)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .output()
        .expect("ImageMagick import for vanilla menu pixels");
    assert!(
        output.status.success(),
        "screenshot: {}; {artifacts:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    image::open(path).unwrap().to_rgb8()
}

/// Capture the native frame window itself, cropped out of the root capture
/// using the server's own geometry. The crop is the exact area the compositor
/// or X server displayed for the resized window.
fn capture_native_frame(
    env: &[(String, String)],
    window: &str,
    artifacts: &Path,
    name: &str,
) -> (image::RgbImage, (u32, u32)) {
    let root = capture_vanilla_pixels(env, artifacts, name);
    let output = Command::new("xdotool")
        .args(["getwindowgeometry", "--shell", window])
        .envs(env.iter().map(|(key, value)| (key, value)))
        .output()
        .expect("xdotool getwindowgeometry for the resized native frame");
    assert!(
        output.status.success(),
        "xdotool getwindowgeometry failed: {}; {artifacts:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let geometry = String::from_utf8_lossy(&output.stdout);
    let field = |key: &str| -> u32 {
        geometry
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| panic!("missing {key} in window geometry {geometry:?}"))
    };
    let (x, y, width, height) = (field("X="), field("Y="), field("WIDTH="), field("HEIGHT="));
    assert!(
        width > 0 && height > 0,
        "degenerate native geometry {geometry:?}"
    );
    let frame = image::imageops::crop_imm(&root, x, y, width, height).to_image();
    (frame, (width, height))
}

/// Pixel extent `(x, y, width, height)` of everything that differs from the
/// window's top-left color, the same observation ImageMagick `-trim` makes.
/// One RGB8 level is tolerated: root capture quantizes unchanged pixels by
/// that much during a resize.
fn content_extent(frame: &image::RgbImage) -> Option<(u32, u32, u32, u32)> {
    let corner = *frame.get_pixel(0, 0);
    let (width, height) = frame.dimensions();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, 0, 0);
    let mut found = false;
    for y in 0..height {
        for x in 0..width {
            let pixel = frame.get_pixel(x, y).0;
            if pixel
                .iter()
                .zip(corner.0.iter())
                .any(|(a, b)| a.abs_diff(*b) > 1)
            {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    found.then(|| (min_x, min_y, max_x - min_x + 1, max_y - min_y + 1))
}

fn vanilla_text_strip(pixels: &image::RgbImage, ready: &Ready) -> image::RgbImage {
    // The standard scratch cursor is below this strip. Leave the menu heading
    // out as well: a menu selection is distinct from damaged font pixels.
    image::imageops::crop_imm(pixels, 0, ready.char_height, 600, ready.char_height * 4).to_image()
}

fn pixel_delta(before: &image::RgbImage, after: &image::RgbImage) -> usize {
    assert_eq!(before.dimensions(), after.dimensions());
    before
        .pixels()
        .zip(after.pixels())
        // Root-window capture can quantize two unchanged glyph pixels by
        // one RGB8 level during resize. Movement or duplicate ink changes
        // channels by more than that observed capture rounding.
        .filter(|(a, b)| a.0.iter().zip(&b.0).any(|(a, b)| a.abs_diff(*b) > 1))
        .count()
}

fn settled_vanilla_pixels(
    env: &[(String, String)],
    ready: &Ready,
    artifacts: &Path,
    stage: &str,
) -> image::RgbImage {
    thread::sleep(Duration::from_millis(150));
    let mut previous = None;
    let mut equal = 0;
    let mut sample = 0;
    wait_for("settled vanilla glyph pixels", artifacts, || {
        let pixels = capture_vanilla_pixels(env, artifacts, &format!("{stage}-{sample}"));
        sample += 1;
        let strip = vanilla_text_strip(&pixels, ready);
        equal = if previous.as_ref() == Some(&strip) {
            equal + 1
        } else {
            1
        };
        previous = Some(strip);
        if equal >= 3 {
            Some(pixels)
        } else {
            thread::sleep(Duration::from_millis(100));
            None
        }
    })
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn native_submenu_hover_keeps_editor_and_compositor_alive() {
    with_native_menu(
        "native-menus.el",
        |env, window, ready, artifacts, editor, compositor| {
            let x = (ready.char_width * 3).to_string();
            let menu_y = (ready.char_height / 2).to_string();
            let row_y = (ready.char_height * 2).to_string();
            for cycle in 0..10 {
                let before = popup_requests(artifacts);
                let configured_before = fs::read_to_string(artifacts.join("wayland.log"))
                    .map(|log| popup_trace::configured(&log).len())
                    .unwrap_or(0);
                input(
                    env,
                    &["mousemove", "--window", window, &x, &menu_y, "click", "1"],
                );
                wait_for("root popup", artifacts, || {
                    alive(compositor, "compositor", artifacts);
                    alive(editor, "editor", artifacts);
                    (popup_requests(artifacts) > before).then_some(())
                });
                input(env, &["mousemove", "--window", window, &x, &row_y]);
                wait_for("submenu request", artifacts, || {
                    alive(compositor, "compositor", artifacts);
                    alive(editor, "editor", artifacts);
                    (popup_requests(artifacts) >= before + 2).then_some(())
                });
                // get_popup is asynchronous; the compositor's configure of the
                // submenu is the receipt that both popups are mapped, so the
                // dismissal click does not race their creation.
                wait_for("submenu configuration", artifacts, || {
                    alive(compositor, "compositor before submenu configure", artifacts);
                    alive(editor, "editor before submenu configure", artifacts);
                    let log = fs::read_to_string(artifacts.join("wayland.log")).ok()?;
                    (popup_trace::configured(&log).len() >= configured_before + 2).then_some(())
                });
                alive(compositor, "compositor after submenu", artifacts);
                alive(editor, "editor after submenu", artifacts);
                input(
                    env,
                    &["mousemove", "--window", window, "950", "650", "click", "1"],
                );
                thread::sleep(Duration::from_millis(100));
                alive(compositor, "compositor after dismissal", artifacts);
                alive(editor, "editor after dismissal", artifacts);
                fs::write(artifacts.join("completed-cycles"), (cycle + 1).to_string()).unwrap();
            }
        },
    );
}

#[test]
fn translated_menu_geometry_survives_control_key_redraw() {
    with_native_menu(
        "issue-381-translated-menu.el",
        |env, window, ready, artifacts, editor, compositor| {
            let x = (ready.char_width * 3).to_string();
            let y = (ready.char_height / 2).to_string();
            input(
                env,
                &["mousemove", "--window", window, &x, &y, "click", "1"],
            );
            wait_for("translated popup", artifacts, || {
                alive(editor, "editor opening translated popup", artifacts);
                (popup_requests(artifacts) > 0).then_some(())
            });
            let before = stable_menu_pixels(env, ready, artifacts, "before-control");
            input(env, &["keydown", "Control_L"]);
            let held = stable_menu_pixels(env, ready, artifacts, "control-held");
            input(env, &["keyup", "Control_L"]);
            let released = stable_menu_pixels(env, ready, artifacts, "control-released");
            alive(editor, "editor after Control", artifacts);
            alive(compositor, "compositor after Control", artifacts);
            let changed = |after: &image::RgbImage| {
                before
                    .pixels()
                    .zip(after.pixels())
                    .filter(|(a, b)| a != b)
                    .count()
            };
            assert_eq!(
                changed(&held),
                0,
                "Control must not change Chinese/Latin menu glyph spacing or shortcut alignment; artifacts: {}",
                artifacts.display()
            );
            assert_eq!(
                changed(&released),
                0,
                "releasing Control must preserve menu geometry; artifacts: {}",
                artifacts.display()
            );
        },
    );
}

/// #567: two sibling rows each own a submenu. Replacing the open submenu must
/// not map the replacement while the retired popup still holds the grab: the
/// xdg-shell topmost-popup rule rejects that, and the protocol error tears the
/// display connection down.
#[test]
fn switching_between_sibling_submenus_keeps_the_display_connection() {
    with_native_menu(
        "menu-sibling-submenus.el",
        |env, window, ready, artifacts, editor, compositor| {
            // The harness already waited for the first primary-surface
            // presentation; no fixed settle is needed before the first click.
            input(
                env,
                &[
                    "mousemove",
                    "--window",
                    window,
                    &(ready.char_width * 3).to_string(),
                    &(ready.char_height / 2).to_string(),
                    "click",
                    "1",
                ],
            );
            let root = wait_for("root popup", artifacts, || {
                alive(editor, "root popup", artifacts);
                popup_trace::configured(&fs::read_to_string(artifacts.join("wayland.log")).ok()?)
                    .first()
                    .copied()
            });
            // Panel inset 4px, one text row, then 3px spacing between rows.
            let row = |index: i32| {
                root.y + 4 + (ready.char_height as i32 + 3) * index + (ready.char_height as i32) / 2
            };
            let x = (root.x + 30).to_string();
            input(
                env,
                &["mousemove", "--window", window, &x, &row(0).to_string()],
            );
            wait_for("first submenu", artifacts, || {
                alive(editor, "first submenu", artifacts);
                (popup_requests(artifacts) >= 2).then_some(())
            });
            input(
                env,
                &["mousemove", "--window", window, &x, &row(1).to_string()],
            );
            wait_for("sibling submenu", artifacts, || {
                alive(editor, "sibling submenu", artifacts);
                (popup_requests(artifacts) >= 3).then_some(())
            });
            thread::sleep(Duration::from_millis(200));
            alive(editor, "after sibling switch", artifacts);
            alive(compositor, "after sibling switch", artifacts);
            let trace = fs::read_to_string(artifacts.join("wayland.log")).unwrap_or_default();
            let trace = popup_trace::strip_ansi(&trace);
            assert!(
                !trace.contains("parent not top most surface") && !trace.contains("Protocol error"),
                "sibling submenu switch broke the xdg-shell popup chain; artifacts: {}",
                artifacts.display()
            );
        },
    );
}

#[test]
fn cjk_menu_bar_last_character_opens_its_own_menu() {
    with_native_menu(
        "issue-381-menu-bar.el",
        |env, window, ready, artifacts, editor, compositor| {
            // Within the fourth CJK glyph, beyond the old four-scalar hit box.
            let x = (16 + ready.char_width * 6).to_string();
            let y = (ready.char_height / 2).to_string();
            input(
                env,
                &["mousemove", "--window", window, &x, &y, "click", "1"],
            );
            wait_for("wide heading popup", artifacts, || {
                alive(editor, "opening wide heading", artifacts);
                (popup_requests(artifacts) > 0).then_some(())
            });
            let _ = stable_menu_pixels(env, ready, artifacts, "wide-heading-open");
            input(env, &["key", "Down", "Return"]);
            let selected = wait_for("heading command", artifacts, || {
                alive(editor, "selecting heading command", artifacts);
                alive(compositor, "selecting heading command", artifacts);
                fs::read_to_string(artifacts.join("selected-heading")).ok()
            });
            assert_eq!(
                selected,
                "first",
                "right side of CJK heading must open its own menu; artifacts: {}",
                artifacts.display()
            );
        },
    );
}

fn stable_menu_pixels(
    env: &[(String, String)],
    ready: &Ready,
    artifacts: &Path,
    name: &str,
) -> image::RgbImage {
    // Input delivery and native popup presentation are asynchronous.
    thread::sleep(Duration::from_millis(150));
    let path = artifacts.join(format!("{name}.png"));
    let mut previous = None;
    wait_for("stable menu screenshot", artifacts, || {
        let output = Command::new("import")
            .args(["-window", "root"])
            .arg(&path)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .output()
            .expect("install ImageMagick import for native popup screenshots");
        assert!(
            output.status.success(),
            "screenshot: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The native popup belongs to a separate Wayland surface, so capture
        // the compositor output, not the editor's main-surface readback.
        // Exclude the menu bar and the minibuffer, which can echo modifiers.
        let pixels = image::open(&path)
            .unwrap()
            .crop_imm(0, ready.char_height, 600, ready.char_height * 6)
            .to_rgb8();
        let stable = previous.as_ref() == Some(&pixels);
        previous = Some(pixels.clone());
        stable.then_some(pixels)
    })
}

fn with_native_menu(
    fixture: &str,
    exercise: impl FnOnce(&[(String, String)], &str, &Ready, &Path, &mut OwnedChild, &mut OwnedChild),
) {
    with_native_menu_at_scale(fixture, 1, exercise);
}

#[expect(
    clippy::disallowed_methods,
    reason = "test stimulus: this run-owned path is created, replaced, or moved so the test can observe the filesystem event; it is not a published artifact."
)]
fn with_native_menu_at_scale(
    fixture: &str,
    scale: u32,
    exercise: impl FnOnce(&[(String, String)], &str, &Ready, &Path, &mut OwnedChild, &mut OwnedChild),
) {
    let root = neomacs_infra::workspace_root();
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-native-menus")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    eprintln!(
        "native menu fixture {fixture}, scale {scale}; artifacts: {}",
        artifacts.display()
    );
    fs::set_permissions(&artifacts, fs::Permissions::from_mode(0o700)).unwrap();
    // Keep the handle alive: this short alias avoids Unix socket path limits.
    let directory = fs::File::open(&artifacts).unwrap();
    let runtime = format!("/proc/{}/fd/{}", std::process::id(), directory.as_raw_fd());
    // The compositor's X11 backend enables its output through MIT-SHM, which
    // an X server denies to TCP clients; the local socket is the only
    // transport that carries it.
    let display = neomacs_infra::display::start_local_xvfb_with_size(
        &artifacts,
        (1000 * scale).max(1280),
        (700 * scale).max(800),
    )
    .unwrap();
    let log = fs::File::create(artifacts.join("weston.log")).unwrap();
    let mut compositor = OwnedChild(
        Command::new(std::env::var_os("NEOMACS_GUI_WESTON").unwrap_or_else(|| "weston".into()))
            .args([
                "--backend=x11",
                // Software compositing like the harness's headless sessions:
                // the x11 backend presents through MIT-SHM, and the private
                // Xvfb is started on the local socket precisely so that
                // works.  No EGL screen is needed on the runner.
                "--renderer=pixman",
                "--shell=kiosk-shell.so",
                "--no-config",
                "--width=1000",
                "--height=700",
                "--socket=menu-test",
            ])
            .arg(format!("--scale={scale}"))
            .envs(display.env().iter().map(|(k, v)| (k, v)))
            .env("XDG_RUNTIME_DIR", &runtime)
            .env_remove("WAYLAND_DISPLAY")
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("install Weston with X11 backend and kiosk shell"),
    );
    wait_for("Wayland socket", &artifacts, || {
        alive(&mut compositor, "compositor", &artifacts);
        artifacts.join("menu-test").exists().then_some(())
    });
    // Read the exact outer X11 window ID, not a localized title or PID property.
    let window = wait_for("Weston X11 window", &artifacts, || {
        let log = fs::read_to_string(artifacts.join("weston.log")).ok()?;
        log.lines().find_map(|l| {
            l.split_once("window id ")
                .map(|(_, id)| id.trim().to_owned())
        })
    });
    let binary = std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"));
    let mut editor = OwnedChild(
        Command::new(binary)
            .args(["-Q", "-l"])
            .arg(root.join("crates/neomacs-gui-tests/fixtures").join(fixture))
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("WAYLAND_DISPLAY", "menu-test")
            .env_remove("DISPLAY")
            .env("WINIT_UNIX_BACKEND", "wayland")
            // Pin the software Vulkan backend the rest of the suite presents
            // through: the runner image has no EGL screen, so a GL editor
            // never reaches the fixture's readiness file.
            .env("WGPU_BACKEND", "vulkan")
            .env("NEOMACS_GUI_MENU_CONTROL", &artifacts)
            .env("WAYLAND_DEBUG", "1")
            .env("RUST_LOG", "warn,neomacs_display_runtime=debug")
            .env("NEOMACS_LOG_FILE", artifacts.join("neomacs.log"))
            .stdout(fs::File::create(artifacts.join("stdout.log")).unwrap())
            .stderr(fs::File::create(artifacts.join("wayland.log")).unwrap())
            .stdin(Stdio::null())
            .spawn()
            .expect("fresh-build the editor runtime"),
    );
    let ready: Ready = wait_for("fixture readiness", &artifacts, || {
        alive(&mut compositor, "compositor", &artifacts);
        alive(&mut editor, "editor", &artifacts);
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(artifacts.join("state.json")).ok()?).ok()?;
        Some(Ready {
            char_width: state["char-width"].as_u64()?.try_into().ok()?,
            char_height: state["char-height"].as_u64()?.try_into().ok()?,
        })
    });
    // In this headless nested display, Weston maps the click target only
    // after the first content-buffer commit. Its surface frame callback proves
    // that commit was processed; Lisp readiness can precede the first GPU swap.
    wait_for("primary surface presentation", &artifacts, || {
        alive(&mut compositor, "compositor before input", &artifacts);
        alive(&mut editor, "editor before input", &artifacts);
        let log = fs::read_to_string(artifacts.join("wayland.log")).ok()?;
        popup_trace::primary_surface_presented(&log).then_some(())
    });
    input(display.env(), &["windowfocus", &window]);
    exercise(
        display.env(),
        &window,
        &ready,
        &artifacts,
        &mut editor,
        &mut compositor,
    );
    fs::write(artifacts.join("stop"), "stop").unwrap();
    let status = wait_for("editor shutdown", &artifacts, || {
        editor.0.try_wait().unwrap()
    });
    assert!(
        status.success(),
        "editor exit: {status}; artifacts: {}",
        artifacts.display()
    );
}

fn alive(child: &mut OwnedChild, role: &str, artifacts: &Path) {
    if let Some(status) = child.0.try_wait().unwrap() {
        panic!(
            "{role} exited unexpectedly: {status}; artifacts: {}",
            artifacts.display()
        );
    }
}
fn popup_requests(artifacts: &Path) -> usize {
    // libwayland 1.26 colorizes the dump and inserts a reset between the
    // method name and its argument list (".get_popup[0m("), so the raw
    // substring test misses it; the runner's 1.22 prints plain.
    fs::read_to_string(artifacts.join("wayland.log"))
        .unwrap_or_default()
        .lines()
        .filter(|line| popup_trace::strip_ansi(line).contains(".get_popup("))
        .count()
}
fn wait_for<T>(label: &str, artifacts: &Path, mut observe: impl FnMut() -> Option<T>) -> T {
    let deadline = neomacs_gui_tests::HangCap::new(Duration::from_secs(10));
    loop {
        if let Some(value) = observe() {
            return value;
        }
        assert!(
            !deadline.is_expired(),
            "timed out waiting for {label}; artifacts: {}",
            artifacts.display()
        );
        thread::sleep(Duration::from_millis(25));
    }
}
fn input(env: &[(String, String)], args: &[&str]) {
    let output = Command::new("xdotool")
        .args(args)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .expect("install xdotool");
    assert!(
        output.status.success(),
        "xdotool {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[path = "native_menus/contracts.rs"]
mod contracts;

#[test]
fn shared_desktop_menu_contract() {
    use neomacs_gui_tests::interaction::{DesktopRect, linux::LinuxSession};
    with_native_menu("menu-driver.el", |env, window, ready, artifacts, _, _| {
        let frame = DesktopRect {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 700.0,
        };
        let mut driver =
            LinuxSession::new(env, window, frame, artifacts.join("wayland.log")).unwrap();
        contracts::exercise(
            &mut driver,
            artifacts,
            frame,
            ready.char_height as f64,
            ready.char_width as f64,
        );
    });
}

#[test]
fn shared_retina_menu_contract() {
    use neomacs_gui_tests::interaction::{DesktopRect, linux::LinuxSession};
    with_native_menu_at_scale(
        "menu-driver.el",
        2,
        |env, window, ready, artifacts, _, _| {
            let frame = DesktopRect {
                x: 0.0,
                y: 0.0,
                width: 1000.0,
                height: 700.0,
            };
            let mut driver =
                LinuxSession::new(env, window, frame, artifacts.join("wayland.log")).unwrap();
            contracts::exercise(
                &mut driver,
                artifacts,
                frame,
                ready.char_height as f64,
                ready.char_width as f64,
            );
        },
    );
}

#[test]
fn shared_bottom_edge_contract() {
    use neomacs_gui_tests::interaction::{DesktopRect, linux::LinuxSession};
    with_native_menu("menu-driver-tall.el", |env, window, _, artifacts, _, _| {
        let frame = DesktopRect {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 700.0,
        };
        let mut driver =
            LinuxSession::new(env, window, frame, artifacts.join("wayland.log")).unwrap();
        contracts::exercise_bottom_edges(&mut driver, artifacts);
    });
}
