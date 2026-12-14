#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
#![cfg(target_os = "linux")]
//! #986: an X11 popup menu holds the pointer the way GNU's toolkit menu does,
//! and `posn-at-x-y` names a margin on a window-system frame.
//!
//! GNU contract, GNU Emacs 31.1 a360712c9d:
//! - `x_popup_menu_1` hands the popup to the toolkit with the button that
//!   opened it (`create_and_show_popup_menu`, `src/xmenu.c:1547-1580`: the
//!   grabbed button, "If keys aren't grabbed (i.e., a mouse up event), use
//!   0"). The toolkit owns that button's release: it "is not passed to Emacs
//!   event loop" (`src/xmenu.c:1595-1597`), so while it is held a drag out of
//!   the menu and the release behind it reach no Lisp binding.
//! - `coordinates_in_window` (`src/window.c:1464-1484`) classifies the left
//!   margin from `WINDOW_LEFT_MARGIN_COLS (w) * FRAME_COLUMN_WIDTH` on every
//!   frame, `posn-at-x-y` included.
//!
//! The same X11 input is injected into GNU Emacs and Neomacs on Xvfb. "Is the
//! menu open" is read off the X server: a popup is a mapped top-level window
//! other than the editor frame. Each row asserts the GNU leg against the
//! contract and then Neomacs against GNU.
//!
//! Every wait is a positive receipt bounded by a [`HangCap`]; a negative
//! observable ("the quick click kept the menu open", "the click ran no Lisp")
//! is proved by the next positive step, since X events arrive in order. No
//! sleep stands in for a state.
//!
//! The menu is opened by *holding* button 3 (the `[down-mouse-3]` shape), so
//! every gesture is a press, a drag and one release of the same button. GTK's
//! `GtkMenuShell` ignores a release within `MENU_SHELL_TIMEOUT` (500 ms,
//! `gtk/gtkmenushell.c`) of the popup's activation and treats it as the click
//! that opened the menu; the drags below therefore move the pointer for
//! 0.8 s before releasing, which is both a real gesture and the interval GTK
//! needs to read the release as a choice. The one row that pins the quick
//! window is the clock-free one: the click is immediate, so it is far inside
//! the window.

use neomacs_gui_tests::HangCap;
use neomacs_infra::display::{DisplaySession, start_local_xvfb_with_size};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use std::{fs, thread};

const FIXTURE: &str = "crates/neomacs-gui-tests/fixtures/popup-menu-grab.el";
/// Where the fixture's `[down-mouse-3]` binding opens its menu.
const OPEN_X: i32 = 72;
const OPEN_Y: i32 = 64;

/// Every observable the two legs must agree on.
///
/// The menu is opened by holding button 3 (the `[down-mouse-3]` keymap
/// popup, the context-menu shape). The items, top to bottom, are the title
/// row, the submenu parent and two plain items; the rows are addressed by
/// their fraction of the popup height, the only geometry both toolkits
/// publish.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Grab {
    /// Press 3 on the text, drag onto a plain item, release 3: the toolkit
    /// activates the item and the menu closes.
    drag_release_selects: bool,
    drag_release_closes: bool,
    /// Press 3, drag across an item, then out onto the frame and release 3.
    drag_release_outside_closes: bool,
    drag_release_outside_selects: bool,
    /// A quick click 3 at the opening point leaves the menu up: GTK treats a
    /// release within its gesture window as the opening click, not a choice.
    quick_click_keeps_menu_open: bool,
    quick_click_selects: bool,
    /// Escape closes the menu the quick click left open.
    escape_closes: bool,
    escape_selects: bool,
    /// While the menu holds the grab, a click 1 on the frame is consumed by
    /// the toolkit: it reaches neither Lisp nor the item.
    outside_click_is_consumed: bool,
    /// The release of the opened button still dismisses afterwards.
    outside_release_closes: bool,
    /// Hovering the submenu parent maps a nested popup.
    submenu_opens: bool,
    /// Moving off the parent unmaps the nested popup.
    submenu_closes: bool,
    /// A click 3 on the parent item after the nested popup closed selects it:
    /// the parent holds the pointer grab again (FU1).
    submenu_reacquires_grab: bool,
    /// A click 1 in the left margin: the event's area and the area
    /// `posn-at-x-y` answers for the same frame pixel.
    margin_click_area: String,
    margin_posn_at_x_y_area: String,
}

type Env = Vec<(String, String)>;

struct Editor {
    env: Env,
    frame: String,
    out: PathBuf,
    stop: PathBuf,
    child: Child,
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn tool(env: &Env, program: &str, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .output()
        .unwrap_or_else(|error| panic!("{program} must be installed: {error}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Wait for one positive receipt, bounded by a `HangCap`. The sleep is this
/// loop's poll interval; it is not a state of its own.
fn wait_positive(what: &str, mut condition: impl FnMut() -> bool) {
    let cap = HangCap::from_secs(10);
    loop {
        if condition() {
            return;
        }
        cap.assert_not_expired(what);
        thread::sleep(Duration::from_millis(20));
    }
}

fn field(info: &str, label: &str) -> Option<i32> {
    info.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .ends_with(label)
            .then(|| value.trim().parse::<i32>().ok())
            .flatten()
    })
}

fn top_level_ids(env: &Env) -> Vec<String> {
    tool(env, "xwininfo", &["-root", "-children"])
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("0x"))
        .filter_map(|rest| rest.split_whitespace().next().map(|id| format!("0x{id}")))
        .collect()
}

/// One top-level window as root `(x, y, width, height)`, or `None` when it is
/// unmapped, too small to be a menu, or a helper parked at (-100, -100).
fn mapped_rect(env: &Env, id: &str) -> Option<[i32; 4]> {
    let info = tool(env, "xwininfo", &["-id", id]);
    if !info
        .lines()
        .any(|line| line.trim() == "Map State: IsViewable")
    {
        return None;
    }
    let rect = [
        field(&info, "Absolute upper-left X")?,
        field(&info, "Absolute upper-left Y")?,
        field(&info, "Width")?,
        field(&info, "Height")?,
    ];
    (rect[2] >= 20 && rect[3] >= 10 && rect[..2] != [-100, -100]).then_some(rect)
}

/// The largest viewable top-level window: on a bare Xvfb that is the editor.
fn frame_window(env: &Env) -> String {
    let cap = HangCap::from_secs(20);
    loop {
        let mut best: Option<(i32, String)> = None;
        for id in top_level_ids(env) {
            if let Some([_, _, width, height]) = mapped_rect(env, &id)
                && width >= 200
                && height >= 100
                && best.as_ref().is_none_or(|(area, _)| width * height > *area)
            {
                best = Some((width * height, id));
            }
        }
        if let Some((_, id)) = best {
            return id;
        }
        cap.assert_not_expired("the editor did not map a visible frame");
        thread::sleep(Duration::from_millis(100));
    }
}

fn start(
    session: &DisplaySession,
    root: &Path,
    scratch: &Path,
    program: &Path,
    backend: &[(&str, &str)],
) -> Editor {
    let dir = scratch.join("run");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let out = dir.join("log");
    let ready = dir.join("ready");
    let stop = dir.join("stop");
    let mut env: Env = session.env().to_vec();
    for (key, value) in [
        ("NEOMACS_GRAB_OUT", out.to_string_lossy().into_owned()),
        ("NEOMACS_GRAB_READY", ready.to_string_lossy().into_owned()),
        ("NEOMACS_GRAB_STOP", stop.to_string_lossy().into_owned()),
    ] {
        env.push((key.to_owned(), value));
    }
    env.extend(
        backend
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned())),
    );
    let stderr_path = dir.join("stderr");
    let child = Command::new(program)
        .args(["-Q", "-l"])
        .arg(root.join(FIXTURE))
        .envs(env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(fs::File::create(&stderr_path).unwrap()))
        .spawn()
        .unwrap_or_else(|error| panic!("start {}: {error}", program.display()));
    let stderr = stderr_path.clone();
    let mut editor = Editor {
        env,
        frame: String::new(),
        out,
        stop,
        child,
    };
    // `EDGES` is the fixture's post-redisplay receipt; the frame is mapped by
    // then, and `frame_window` waits for the mapped top-level itself.
    let cap = HangCap::from_secs(30);
    loop {
        assert!(
            editor.child.try_wait().unwrap().is_none(),
            "the editor exited before its fixture was ready; stderr:\n{}",
            fs::read_to_string(&stderr).unwrap_or_default()
        );
        if editor.log().contains("EDGES ") {
            break;
        }
        cap.assert_not_expired(format!(
            "the fixture never displayed its buffer; stderr:\n{}",
            fs::read_to_string(&stderr).unwrap_or_default()
        ));
        thread::sleep(Duration::from_millis(50));
    }
    editor.frame = frame_window(&editor.env);
    editor.xdotool(&["windowfocus", &editor.frame]);
    editor
}

impl Editor {
    fn xdotool(&self, args: &[&str]) {
        tool(&self.env, "xdotool", args);
    }

    /// Move the pointer to frame-relative `(x, y)`.
    fn point(&self, x: i32, y: i32) {
        let (x, y) = (x.to_string(), y.to_string());
        self.xdotool(&["mousemove", "--window", &self.frame, &x, &y]);
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.out).unwrap_or_default()
    }

    fn selects(&self) -> usize {
        self.log().matches("SELECTED").count()
    }

    fn click_events(&self) -> usize {
        self.log().matches("EVENT area=").count()
    }

    /// The menus mapped now: every viewable top-level window but the frame.
    fn popups(&self) -> Vec<(String, [i32; 4])> {
        top_level_ids(&self.env)
            .into_iter()
            .filter_map(|id| mapped_rect(&self.env, &id).map(|rect| (id, rect)))
            .filter(|(id, _)| *id != self.frame)
            .collect()
    }

    /// A click 1 on the frame's text, far from where the menu opens. The
    /// caller waits for the click's receipt (its `EVENT` line, or the menu
    /// closing); this is only the injection.
    fn click_text(&self, x: i32, y: i32) {
        self.point(x, y);
        self.xdotool(&["click", "1"]);
    }

    /// Close whatever menu is open, so every variant starts with none.
    fn settle(&self) {
        if !self.popups().is_empty() {
            self.xdotool(&["key", "--clearmodifiers", "Escape"]);
            wait_positive("Escape must close the menu before the next variant", || {
                self.popups().is_empty()
            });
        }
        assert!(
            self.popups().is_empty(),
            "Escape must close the menu before the next variant"
        );
    }

    /// Prove the input path is live before a press that follows a menu
    /// interaction: inject a harmless margin click until its Lisp receipt is
    /// logged. A toolkit menu can swallow the first press while it finishes
    /// deactivating after a selection; the loop ends on the receipt, and the
    /// cap is only a hang backstop.
    fn input_ready(&self, margin_x: i32, margin_y: i32) {
        let cap = HangCap::from_secs(20);
        loop {
            let before = self.click_events();
            self.click_text(margin_x, margin_y);
            let slice = HangCap::from_secs(5);
            while self.click_events() == before {
                if slice.is_expired() {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            if self.click_events() > before {
                return;
            }
            cap.assert_not_expired("the toolkit must accept input after a menu interaction");
        }
    }

    /// Whether a top-level window that was not mapped in `before` is mapped.
    fn has_new_popup(&self, before: &[(String, [i32; 4])]) -> bool {
        self.popups()
            .iter()
            .any(|(id, _)| !before.iter().any(|(seen, _)| seen == id))
    }

    /// Wait for a top-level window that was not mapped in `before`.
    fn wait_new_popup(&self, before: &[(String, [i32; 4])], what: &str) -> [i32; 4] {
        let cap = HangCap::from_secs(10);
        loop {
            if let Some((_, rect)) = self
                .popups()
                .into_iter()
                .find(|(id, _)| !before.iter().any(|(seen, _)| seen == id))
            {
                return rect;
            }
            cap.assert_not_expired(format!(
                "{what}; mapped now: {:?}; log tail:\n{}",
                self.popups(),
                self.log()
                    .lines()
                    .rev()
                    .take(8)
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Open the menu by holding button 3 at the opening point. The popup
    /// mapping is the positive receipt; the row fails at the cap, never on a
    /// blind wait.
    fn press_open(&self, margin_x: i32, margin_y: i32) -> [i32; 4] {
        self.input_ready(margin_x, margin_y);
        let before = self.popups();
        self.point(OPEN_X, OPEN_Y);
        self.xdotool(&["mousedown", "3"]);
        self.wait_new_popup(&before, "holding button 3 on the text must open a menu")
    }

    /// Open the menu with a quick click 3. GTK 3.24's menu shell swallows a
    /// release within `MENU_SHELL_TIMEOUT` (500 ms, `gtk/gtkmenushell.c`) of
    /// the popup's activation, so this click leaves the menu up: the row
    /// observes that, it does not wait for it.
    fn click_open(&self, margin_x: i32, margin_y: i32) -> [i32; 4] {
        self.input_ready(margin_x, margin_y);
        let before = self.popups();
        self.point(OPEN_X, OPEN_Y);
        self.xdotool(&["click", "3"]);
        self.wait_new_popup(&before, "a quick click 3 on the text must open a menu")
    }

    /// A point `numer/denom` of the way down `popup`: the fraction of the
    /// popup height is the only row geometry both toolkits publish, and the
    /// fixture's menu is the title row followed by its three items.
    fn row(popup: [i32; 4], numer: i32, denom: i32) -> (i32, i32) {
        (popup[0] + popup[2] / 2, popup[1] + popup[3] * numer / denom)
    }

    /// Put the pointer on a row in root coordinates and let the toolkit see
    /// it: a motion just inside the row, a pause, the motion onto it, and a
    /// pause. The ordered motions guarantee a motion was processed before
    /// whatever release or click follows, and the 0.8 s gesture is what makes
    /// a release read as a choice: GTK ignores releases within its 500 ms
    /// quick-click window (`gtk/gtkmenushell.c`, `MENU_SHELL_TIMEOUT`) and
    /// treats them as the opening click.
    fn hover_row(&self, popup: [i32; 4], numer: i32, denom: i32) {
        let (x, y) = Self::row(popup, numer, denom);
        self.xdotool(&[
            "mousemove",
            &(x - 4).to_string(),
            &(y - 3).to_string(),
            "sleep",
            "0.2",
            "mousemove",
            &x.to_string(),
            &y.to_string(),
            "sleep",
            "0.6",
        ]);
    }
}

/// The integers that follow `label`, up to `)`. `window-fringes` prints a
/// third element, `nil` for fringes inside the margins, which is not one.
fn int_list<'a>(log: &'a str, label: &str) -> Vec<i32> {
    let rest = &log[log.find(label).expect("EDGES lists the label")..];
    let body = &rest[rest.find('(').unwrap() + 1..rest.find(')').unwrap()];
    body.split_whitespace()
        .map_while(|token| token.parse().ok())
        .collect()
}

fn observe(editor: &Editor) -> Grab {
    let mut grab = Grab::default();

    // posn-at-x-y in the left margin. `inside` starts at the text; the margin
    // lies between the window edge and the text, outside the fringe.
    let log = editor.log();
    let inside = int_list(&log, "inside=");
    let fringes = int_list(&log, "fringes=");
    let margin_x = (inside[0] - fringes[0]) / 2;
    let margin_y = inside[1] + 30;
    let clicks = editor.click_events();
    editor.click_text(margin_x, margin_y);
    wait_positive("the margin click must be processed", || {
        editor.click_events() > clicks
    });
    grab.margin_click_area = last_field(&editor.log(), "EVENT area=");
    grab.margin_posn_at_x_y_area = last_field(&editor.log(), "posn-at-x-y area=");
    editor.settle();

    // Hold button 3 on the text, drag onto a plain item, release 3. The
    // selection and the close are positive receipts; the selection proves the
    // release reached the toolkit's grab.
    let before = editor.selects();
    let popup = editor.press_open(margin_x, margin_y);
    editor.hover_row(popup, 5, 8);
    editor.xdotool(&["mouseup", "3"]);
    wait_positive("the release must select the item", || {
        editor.selects() > before
    });
    wait_positive("the release must close the menu", || {
        editor.popups().is_empty()
    });
    grab.drag_release_selects = editor.selects() == before + 1;
    grab.drag_release_closes = editor.popups().is_empty();
    editor.settle();

    // Hold button 3, drag across an item, then out onto the frame, and
    // release. The toolkit owns the release: the menu closes with no choice,
    // and the unchanged `EVENT` count proves the release never reached Lisp
    // (it is read after the close receipt, and X events are ordered).
    let before = editor.selects();
    let popup = editor.press_open(margin_x, margin_y);
    let clicks = editor.click_events();
    editor.hover_row(popup, 5, 8);
    editor.point(400, 400);
    editor.xdotool(&["mouseup", "3"]);
    wait_positive("releasing outside must close the menu", || {
        editor.popups().is_empty()
    });
    grab.drag_release_outside_closes = editor.popups().is_empty();
    grab.drag_release_outside_selects = editor.selects() != before;
    assert_eq!(
        editor.click_events(),
        clicks,
        "the outside release must not reach Lisp; log tail:\n{}",
        editor
            .log()
            .lines()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .join("\n")
    );
    editor.settle();

    // A quick click 3 leaves the menu up (GTK's quick-release window), and
    // Escape closes that very menu: the close receipt proves the click left a
    // live menu rather than nothing.
    let before = editor.selects();
    editor.click_open(margin_x, margin_y);
    grab.quick_click_keeps_menu_open = !editor.popups().is_empty();
    grab.quick_click_selects = editor.selects() != before;
    editor.xdotool(&["key", "--clearmodifiers", "Escape"]);
    wait_positive("Escape must close the quick-clicked menu", || {
        editor.popups().is_empty()
    });
    grab.escape_closes = editor.popups().is_empty();
    grab.escape_selects = editor.selects() != before;
    editor.settle();

    // While button 3 is held, the toolkit swallows a click 1 on the frame:
    // the release of button 3 then closes the menu, and the unchanged `EVENT`
    // count proves the click never reached Lisp.
    let before = editor.selects();
    let popup = editor.press_open(margin_x, margin_y);
    let clicks = editor.click_events();
    editor.click_text(400, 400);
    editor.xdotool(&["mouseup", "3"]);
    wait_positive(
        "the release after the swallowed click must close the menu",
        || editor.popups().is_empty(),
    );
    grab.outside_click_is_consumed = editor.click_events() == clicks;
    grab.outside_release_closes = editor.popups().is_empty();
    assert_eq!(
        editor.selects(),
        before,
        "a swallowed click must not choose an item"
    );
    editor.settle();

    // A nested submenu: hovering the parent maps it, moving onto an item
    // unmaps it, and a click then selects the item. The selection proves the
    // parent holds the pointer grab again (the submenu gave it up when it
    // closed). The parent row is found by waiting for the nested popup, since
    // the toolkit does not publish row geometry.
    let before = editor.selects();
    let popup = editor.press_open(margin_x, margin_y);
    let parent = editor.popups();
    let mut found: Option<(i32, i32)> = None;
    for candidate in [(3, 8), (7, 8), (1, 2), (9, 16), (11, 16)] {
        editor.hover_row(popup, candidate.0, candidate.1);
        let cap = HangCap::from_secs(5);
        loop {
            if editor.has_new_popup(&parent) {
                found = Some(candidate);
                break;
            }
            if cap.is_expired() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        if found.is_some() {
            break;
        }
    }
    grab.submenu_opens = found.is_some();
    if let Some(found) = found {
        let (numer, denom) = [(5, 8), (7, 8)]
            .into_iter()
            .find(|row| *row != found)
            .expect("a row distinct from the submenu parent");
        editor.hover_row(popup, numer, denom);
        wait_positive("moving onto the item must close the nested menu", || {
            !editor.has_new_popup(&parent)
        });
        grab.submenu_closes = !editor.has_new_popup(&parent);
        editor.xdotool(&["click", "3"]);
        wait_positive(
            "the parent item must select after the submenu closed",
            || editor.selects() > before,
        );
        wait_positive("the parent menu must close after the selection", || {
            editor.popups().is_empty()
        });
        grab.submenu_reacquires_grab = editor.selects() == before + 1;
    }
    editor.settle();
    grab
}

/// The first word after `prefix` on the last line that carries it: the area
/// symbol of an `EVENT area=...` or `... posn-at-x-y area=...` line.
fn last_field(log: &str, prefix: &str) -> String {
    log.lines()
        .rev()
        .find_map(|line| {
            line.split_once(prefix)
                .map(|(_, rest)| rest.trim().split_whitespace().next().unwrap_or(""))
        })
        .expect("the fixture logs the click")
        .to_owned()
}

fn run_leg(root: &Path, program: &Path, backend: &[(&str, &str)]) -> Grab {
    let artifacts = neomacs_test_env::TestScratchDir::new("gui-popup-menu-grab")
        .expect("create owned GUI scratch");
    fs::create_dir_all(&artifacts).unwrap();
    let session =
        start_local_xvfb_with_size(&artifacts, 1280, 800).expect("start the private Xvfb display");
    let editor = start(&session, root, &artifacts, program, backend);
    let grab = observe(&editor);
    fs::write(&editor.stop, "stop").unwrap();
    grab
}

fn neomacs_binary(root: &Path) -> PathBuf {
    std::env::var_os("NEOMACS_GUI_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target/release-fast/neomacs"))
}

#[test]
// Prerequisites: GNU GUI Emacs (the attested linux-gtk3 oracle), Xvfb,
// xdotool and xwininfo.
fn x11_popup_menu_holds_the_pointer_like_gnu() {
    let root = neomacs_infra::crate_root!().join("../..");
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set NEOVM_FORCE_ORACLE_PATH to the pinned linux-gtk3 GNU Emacs 31.1 oracle"
    );

    let gnu = run_leg(&root, &oracle.executable_path(), &[("GDK_BACKEND", "x11")]);
    // The contract, on GNU's own leg.
    let expected = Grab {
        drag_release_selects: true,
        drag_release_closes: true,
        drag_release_outside_closes: true,
        drag_release_outside_selects: false,
        quick_click_keeps_menu_open: true,
        quick_click_selects: false,
        escape_closes: true,
        escape_selects: false,
        outside_click_is_consumed: true,
        outside_release_closes: true,
        submenu_opens: true,
        submenu_closes: true,
        submenu_reacquires_grab: true,
        margin_click_area: "left-margin".to_owned(),
        margin_posn_at_x_y_area: "left-margin".to_owned(),
    };
    assert_eq!(gnu, expected, "GNU must show the contract this row pins");

    let binary = neomacs_binary(&root);
    assert!(
        binary.exists(),
        "build {binary:?} before running the popup menu grab oracle"
    );
    let neo = run_leg(
        &root,
        &binary,
        &[("WINIT_UNIX_BACKEND", "x11"), ("WGPU_BACKEND", "vulkan")],
    );
    assert_eq!(neo, gnu, "Neomacs must hold the pointer like GNU does");
}
