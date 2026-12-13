#![cfg(target_os = "linux")]
//! #986: an X11 popup menu holds the pointer the way GNU's toolkit menu does,
//! and `posn-at-x-y` names a margin on a window-system frame.
//!
//! GNU contract, GNU Emacs 31.1 a360712c9d:
//! - `x_popup_menu_1` hands the popup to the toolkit with the button that
//!   opened it (`create_and_show_popup_menu`, `src/xmenu.c:1547-1580`: the
//!   grabbed button, "If keys aren't grabbed (i.e., a mouse up event), use
//!   0"). The toolkit owns the grab from then on: the release event "is not
//!   passed to Emacs event loop" (`src/xmenu.c:1595-1597`).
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
//! observable ("the quick click kept the menu open", "the dismissing click
//! ran no Lisp") is proved by the next positive step, since X events arrive
//! in order. No sleep stands in for a state.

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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Grab {
    /// Press 3 on the text, drag onto the lower item, release 3.
    drag_release_selects: bool,
    drag_release_closes: bool,
    /// Press 3 on the text, drag outside onto the frame, release 3.
    drag_release_outside_closes: bool,
    drag_release_outside_selects: bool,
    /// A plain click 3 at the opening point.
    quick_click_keeps_menu_open: bool,
    quick_click_selects: bool,
    /// A plain click 3 in the left margin (where `tab+header` shifts the popup
    /// up so the pointer lands over an item row).
    margin_quick_click_keeps_menu_open: bool,
    margin_quick_click_selects: bool,
    /// Menu open, click 1 on the lower item.
    click_1_on_item_selects: bool,
    click_1_on_item_closes: bool,
    /// Menu open, press 1 outside on the frame, drag onto the lower item, release 1.
    outside_press_drag_in_selects: bool,
    outside_press_drag_in_closes: bool,
    /// Menu open, press 3 and release 3 on the lower item.
    release_3_on_item_selects: bool,
    release_3_on_item_closes: bool,
    /// A nested submenu opened and closed; the parent then still responds.
    submenu_reacquires_grab: bool,
    /// Menu open, Escape.
    escape_closes: bool,
    escape_selects: bool,
    /// Menu open, click 1 on the root window outside every window.
    outside_click_closes: bool,
    outside_click_selects: bool,
    /// Menu open, click 1 on the frame's own text: the click that dismisses
    /// the menu must not reach Lisp.
    dismissing_click_is_consumed: bool,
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
            cap.assert_not_expired(what);
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Open the menu with a click 3 at the opening point and return its rect.
    /// Opening is the positive receipt; the row fails at the cap, never on a
    /// blind wait.
    fn open_menu(&self) -> [i32; 4] {
        let before = self.popups();
        self.point(OPEN_X, OPEN_Y);
        self.xdotool(&["click", "3"]);
        self.wait_new_popup(&before, "a click 3 on the text must open a menu")
    }

    /// A point on the lower selectable item of `popup`: the row at three
    /// quarters of the height is the second item in both toolkits.
    fn lower_item(popup: [i32; 4]) -> (i32, i32) {
        (popup[0] + popup[2] / 2, popup[1] + popup[3] * 3 / 4)
    }

    /// Put the pointer on `popup`'s lower item in root coordinates. The two
    /// motions are delivered in order, so the toolkit sees a motion before
    /// whatever release or click follows.
    fn hover_lower_item(&self, popup: [i32; 4]) {
        let (x, y) = Self::lower_item(popup);
        // Approach from just inside the row so the toolkit sees a motion.
        self.xdotool(&["mousemove", &(x - 4).to_string(), &(y - 3).to_string()]);
        self.xdotool(&["mousemove", &x.to_string(), &y.to_string()]);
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

    // Press 3 on the text, drag onto the lower item, release 3. The selection
    // and the close are positive receipts; the selection proves the release
    // reached the toolkit's grab.
    let before = editor.selects();
    let popup_before = editor.popups();
    editor.point(OPEN_X, OPEN_Y);
    editor.xdotool(&["mousedown", "3"]);
    let popup = editor.wait_new_popup(
        &popup_before,
        "pressing button 3 on the text must open a menu",
    );
    editor.hover_lower_item(popup);
    editor.xdotool(&["mouseup", "3"]);
    wait_positive("the release must select the lower item", || {
        editor.selects() > before
    });
    wait_positive("the release must close the menu", || {
        editor.popups().is_empty()
    });
    grab.drag_release_selects = editor.selects() == before + 1;
    grab.drag_release_closes = editor.popups().is_empty();
    editor.settle();

    // Press 3 on the text, drag outside onto the frame, release 3: closes with
    // no selection. The close is the positive receipt; a selection would have
    // been logged before it (X events arrive in order).
    let before = editor.selects();
    let popup_before = editor.popups();
    editor.point(OPEN_X, OPEN_Y);
    editor.xdotool(&["mousedown", "3"]);
    editor.wait_new_popup(
        &popup_before,
        "button 3 must open a menu before dragging out",
    );
    editor.point(400, 400);
    editor.xdotool(&["mouseup", "3"]);
    wait_positive("releasing outside must close the menu", || {
        editor.popups().is_empty()
    });
    grab.drag_release_outside_closes = editor.popups().is_empty();
    grab.drag_release_outside_selects = editor.selects() != before;
    editor.settle();

    // A plain click 3 in the left margin: the popup shifts up by tab+header so
    // the pointer lands over an item row, yet an unmoved opening release keeps
    // the menu open without selecting.
    let before = editor.selects();
    let popup_before = editor.popups();
    editor.point(margin_x, margin_y);
    editor.xdotool(&["click", "3"]);
    editor.wait_new_popup(&popup_before, "a margin click 3 must open a menu");
    grab.margin_quick_click_keeps_menu_open = true;
    grab.margin_quick_click_selects = editor.selects() != before;
    editor.settle();

    // A plain click 3 at the opening point: the pointer rests on the title
    // row, which is not selectable, so the menu stays and nothing is chosen.
    // Its being on display is proved by the next positive step: the click 1
    // below selects that very menu's lower item.
    let before = editor.selects();
    let popup_before = editor.popups();
    editor.point(OPEN_X, OPEN_Y);
    editor.xdotool(&["click", "3"]);
    let quick_popup =
        editor.wait_new_popup(&popup_before, "a quick click 3 must leave the menu open");
    grab.quick_click_keeps_menu_open = true;
    grab.quick_click_selects = editor.selects() != before;

    // Click 1 on the lower item of the menu the previous line left open.
    let before = editor.selects();
    editor.hover_lower_item(quick_popup);
    editor.xdotool(&["click", "1"]);
    wait_positive("click 1 on the displayed item must select it", || {
        editor.selects() > before
    });
    wait_positive("click 1 on an item must close the menu", || {
        editor.popups().is_empty()
    });
    grab.click_1_on_item_selects = editor.selects() == before + 1;
    grab.click_1_on_item_closes = editor.popups().is_empty();
    editor.settle();

    // Menu open: press 1 outside on the frame, drag onto the lower item, release 1.
    let before = editor.selects();
    let popup = editor.open_menu();
    editor.point(400, 400);
    editor.xdotool(&["mousedown", "1"]);
    editor.hover_lower_item(popup);
    editor.xdotool(&["mouseup", "1"]);
    wait_positive("an outside press dragged in must select the item", || {
        editor.selects() > before
    });
    wait_positive("an outside press dragged in must close the menu", || {
        editor.popups().is_empty()
    });
    grab.outside_press_drag_in_selects = editor.selects() == before + 1;
    grab.outside_press_drag_in_closes = editor.popups().is_empty();
    editor.settle();

    // Press 3 and release 3 on the lower item.
    let before = editor.selects();
    let popup = editor.open_menu();
    editor.hover_lower_item(popup);
    editor.xdotool(&["mousedown", "3"]);
    editor.xdotool(&["mouseup", "3"]);
    wait_positive("press/release 3 on the item must select it", || {
        editor.selects() > before
    });
    wait_positive("press/release 3 on the item must close the menu", || {
        editor.popups().is_empty()
    });
    grab.release_3_on_item_selects = editor.selects() == before + 1;
    grab.release_3_on_item_closes = editor.popups().is_empty();
    editor.settle();

    // A nested submenu must return the grab to its parent when it closes.
    // Hover the Submenu parent so the nested menu maps, move back onto a
    // selectable parent item and wait for the nested one to close, then click:
    // the selection proves the parent still holds the grab (FU1).
    let before = editor.selects();
    let popup = editor.open_menu();
    let before_nested = editor.popups();
    let (submenu_x, submenu_y) = (popup[0] + popup[2] / 2, popup[1] + popup[3] * 7 / 8);
    editor.xdotool(&["mousemove", &submenu_x.to_string(), &submenu_y.to_string()]);
    let nested = editor.wait_new_popup(
        &before_nested,
        "hovering the Submenu parent must open the nested menu",
    );
    // Move back onto the lower selectable item; the nested menu closes.
    editor.hover_lower_item(popup);
    wait_positive("moving off the submenu must close the nested menu", || {
        !editor.popups().iter().any(|(_, rect)| *rect == nested)
    });
    editor.xdotool(&["click", "1"]);
    wait_positive(
        "the parent item must select after the submenu closed",
        || editor.selects() > before,
    );
    wait_positive("the parent menu must close after the selection", || {
        editor.popups().is_empty()
    });
    grab.submenu_reacquires_grab = editor.selects() == before + 1;
    editor.settle();

    // Escape closes the menu and chooses nothing.
    let before = editor.selects();
    editor.open_menu();
    editor.xdotool(&["key", "--clearmodifiers", "Escape"]);
    wait_positive("Escape must close the menu", || editor.popups().is_empty());
    grab.escape_closes = editor.popups().is_empty();
    grab.escape_selects = editor.selects() != before;
    editor.settle();

    // A click on the root window, outside every window, dismisses the menu.
    let before = editor.selects();
    editor.open_menu();
    editor.xdotool(&["mousemove", "1100", "700", "click", "1"]);
    wait_positive("an outside click must dismiss the menu", || {
        editor.popups().is_empty()
    });
    grab.outside_click_closes = editor.popups().is_empty();
    grab.outside_click_selects = editor.selects() != before;
    editor.settle();

    // A click on the frame's own text dismisses the menu, and the dismissing
    // click is consumed: it reaches neither the `[mouse-1]` binding nor the
    // `[down-mouse-3]` binding that would open a new menu. The menu closing is
    // the positive receipt that the click was delivered; no new `EVENT` line
    // beside it is the ordered negative.
    let before = editor.selects();
    let clicks = editor.click_events();
    editor.open_menu();
    editor.click_text(400, 400);
    wait_positive("the dismissing click must close the menu", || {
        editor.popups().is_empty()
    });
    grab.dismissing_click_is_consumed =
        editor.popups().is_empty() && editor.click_events() == clicks && editor.selects() == before;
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
        margin_quick_click_keeps_menu_open: true,
        margin_quick_click_selects: false,
        click_1_on_item_selects: true,
        click_1_on_item_closes: true,
        outside_press_drag_in_selects: true,
        outside_press_drag_in_closes: true,
        release_3_on_item_selects: true,
        release_3_on_item_closes: true,
        submenu_reacquires_grab: true,
        escape_closes: true,
        escape_selects: false,
        outside_click_closes: true,
        outside_click_selects: false,
        dismissing_click_is_consumed: true,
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
