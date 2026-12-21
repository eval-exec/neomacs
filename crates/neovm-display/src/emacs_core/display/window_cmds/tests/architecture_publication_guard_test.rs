//! Lisp geometry may read a redisplay publication only from the exact items
//! below. The scan follows the crate module graph (`mod`, `#[path]`, and
//! `include!`) from `src/lib.rs`, skipping `cfg(test)` and
//! `cfg(any(test, feature = "test-support"))`. A directory named `tests` is
//! scanned when a real module declares it.
//!
//! `hidden_include_hit` classifies an `include` hidden in a macro token
//! stream. A literal `include!("...")` is parsed and scanned. A non-literal,
//! a `use` alias, or a bare `include` ident fails closed.
//!
//! Forbidden idents inside macro bodies (`format!`, `matches!`, `macro_rules`
//! that call `redisplay_snapshot`) are not scanned. That token walk is a
//! follow-up.
#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use std::fs;
use std::path::{Component, Path, PathBuf};

use syn::ext::IdentExt;
use syn::visit::{self, Visit};
use syn::{Expr, Member, Pat};

#[path = "../../../../../../neovm-core/src/emacs_core/tests/architecture/hidden_include_scan.rs"]
mod architecture_hidden_include_scan;

use architecture_hidden_include_scan::{HiddenIncludeHit, hidden_include_hit};

const LIVE: &str = "emacs_core::window_cmds::live_geometry";
const CMDS: &str = "emacs_core::window_cmds";
const EXT: &str = "window::display_ext";
const HSCROLL: &str = "emacs_core::hscroll";

const CALLS: &[&str] = &[
    "redisplay_snapshot",
    "published_window_regions",
    "shared_redisplay_snapshot",
    "redisplay_cache_get",
];
const FIELDS: &[&str] = &[
    "regions",
    "redisplay_cache",
    "scroll_carried_cache",
    "mode_line_height",
    "header_line_height",
    "tab_line_height",
];

struct Allowed {
    module: &'static str,
    impl_ty: &'static str,
    fns: &'static [&'static str],
    tokens: &'static [&'static str],
}

const fn item(
    module: &'static str,
    impl_ty: &'static str,
    fns: &'static [&'static str],
    tokens: &'static [&'static str],
) -> Allowed {
    Allowed {
        module,
        impl_ty,
        fns,
        tokens,
    }
}

/// Exact items. A nested function, or the same name on another impl, does
/// not match. `redisplay_cache_get` has no entry: the round-3 getter is gone
/// and a new call fails.
const ALLOWED: &[Allowed] = &[
    item(
        LIVE,
        "",
        &["chrome_height_pixels"],
        &[
            "redisplay_snapshot",
            "published_window_regions",
            "regions",
            "mode_line_height",
            "header_line_height",
            "tab_line_height",
        ],
    ),
    item(
        LIVE,
        "",
        &["chrome_height_pixels", "published_window_regions"],
        &["redisplay_snapshot", "regions"],
    ),
    item(
        LIVE,
        "",
        &["scroll_bar_fit_chrome"],
        &["ScrollBarFitChrome"],
    ),
    item(CMDS, "", &["scroll_origin"], &["shared_redisplay_snapshot"]),
    // GNU `hscroll_window_tree` reads `w->current_matrix`, the rows the
    // redisplay just produced; the shared snapshot IS that matrix for the
    // window, and the unit only decides when to scroll (src/xdisp.c:16745).
    item(
        HSCROLL,
        "",
        &["update_auto_hscroll_after_layout"],
        &["shared_redisplay_snapshot"],
    ),
    item(
        CMDS,
        "",
        &["plan_scroll_by_screen_lines"],
        &["shared_redisplay_snapshot"],
    ),
    item(
        CMDS,
        "",
        &["builtin_window_lines_pixel_dimensions"],
        &["mode_line_height"],
    ),
    item(
        EXT,
        "Frame",
        &["window_part_geometry"],
        &["redisplay_snapshot"],
    ),
    item(
        EXT,
        "Frame",
        &["retained_tty_posn_extent"],
        &["redisplay_snapshot"],
    ),
    item(
        EXT,
        "FrameManager",
        &["other_window_buffer_changed", "changed"],
        &["redisplay_snapshot"],
    ),
    item(
        EXT,
        "FramePixelwiseResizePlan",
        &["compute"],
        &[
            "redisplay_snapshot",
            "regions",
            "mode_line_height",
            "header_line_height",
            "tab_line_height",
        ],
    ),
    // Display-engine readers that already existed when the scan grew to the
    // whole crate. Each line is one item. A new function, including one with
    // the same name on another impl, is not in this list.
    item(
        "emacs_core::xdisp::motion::paging",
        "",
        &["build_spliced_carried_snapshot"],
        &[
            "regions",
            "mode_line_height",
            "header_line_height",
            "tab_line_height",
        ],
    ),
    item(
        "emacs_core::xdisp",
        "",
        &["builtin_fringe_bitmaps_at_pos"],
        &["redisplay_snapshot"],
    ),
    item(
        "emacs_core::xdisp",
        "",
        &["window_line_height_impl"],
        &["redisplay_snapshot"],
    ),
    item(
        "emacs_core::xdisp",
        "",
        &["snapshot_tab_line_row"],
        &["tab_line_height"],
    ),
    item(
        "emacs_core::xdisp",
        "",
        &["snapshot_header_line_row"],
        &["header_line_height", "tab_line_height"],
    ),
    item(
        "emacs_core::xdisp",
        "",
        &["snapshot_mode_line_row"],
        &["mode_line_height"],
    ),
    item(
        "emacs_core::xdisp",
        "",
        &["live_position_visibility_with_snapshot"],
        &["redisplay_snapshot", "regions", "mode_line_height"],
    ),
    item(
        "emacs_core::xdisp",
        "",
        &["resolve_exact_visible_metrics"],
        &["redisplay_snapshot"],
    ),
    item(
        "emacs_core::xdisp",
        "",
        &["posn_at_x_y_impl"],
        &["redisplay_snapshot", "regions"],
    ),
    item(
        "window::display",
        "neovm_eval::emacs_core::eval::Context",
        &["gnu_current_matrix_snapshot"],
        &["redisplay_snapshot"],
    ),
    item(
        "window::display",
        "neovm_eval::emacs_core::eval::Context",
        &["fresh_window_display_snapshot_for_span"],
        &["redisplay_snapshot"],
    ),
    item(
        "window::display",
        "neovm_eval::emacs_core::eval::Context",
        &["fresh_viewport_display_snapshot"],
        &["shared_redisplay_snapshot"],
    ),
    item(
        "window::display",
        "neovm_eval::emacs_core::eval::Context",
        &["fresh_viewport_or_scroll_carried_snapshot_for"],
        &["shared_redisplay_snapshot"],
    ),
    item(
        "window::display",
        "neovm_eval::emacs_core::eval::Context",
        &["fresh_viewport_or_scroll_carried_snapshot_for_motion"],
        &["shared_redisplay_snapshot"],
    ),
    item(
        "window::display",
        "neovm_eval::emacs_core::eval::Context",
        &["fresh_published_redisplay_snapshot_for_motion_span"],
        &["shared_redisplay_snapshot"],
    ),
    item(
        "window::display",
        "neovm_eval::emacs_core::eval::Context",
        &["retained_position_rows_fresh_ignoring_point_for_span"],
        &["redisplay_snapshot"],
    ),
    item(
        "window::geometry",
        "PublishedWindowRegions<a>",
        &["chrome_height_pixels"],
        &["regions"],
    ),
    item(
        "window::geometry",
        "SnapshotWindowGeometry<a>",
        &["new"],
        &["regions"],
    ),
    item(
        "window::geometry",
        "SnapshotWindowGeometry<a>",
        &["regions"],
        &["regions"],
    ),
    item(
        "window::geometry",
        "SnapshotWindowGeometry<a>",
        &["text_body_origin_in_window"],
        &["regions"],
    ),
    // x_popup_menu_1 needs the publication the posn was written against; a
    // window the frame has not published yet falls back to the geometry
    // `coordinates_in_window` reads (src/window.c:1455-1462).
    item(
        "emacs_core::display",
        "PopupPosition",
        &["frame_point"],
        &["redisplay_snapshot"],
    ),
    // The posn producer composes a payload from both corners of this
    // publication geometry and rounds once (make_lispy_position,
    // src/keyboard.c:5878-5975).
    item(
        "window::geometry",
        "SnapshotWindowGeometry<a>",
        &["posn_origins"],
        &["regions"],
    ),
];

#[test]
fn architecture_window_cmds_publication_reads_stay_inside_chrome_height() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs");
    let violations = scan_crate(&root);
    assert!(
        violations.is_empty(),
        "publication reads outside the exact-item allowlist:\n{}",
        violations.join("\n")
    );
}

#[test]
fn architecture_publication_guard_rejects_a_synthetic_mutation() {
    let allowed = r#"
        fn chrome_height_pixels() {
            fn published_window_regions() {
                frame.redisplay_snapshot(wid);
                let _ = &snapshot.regions;
            }
            frame.redisplay_snapshot(wid);
            let _ = snapshot.mode_line_height
                + snapshot.header_line_height
                + snapshot.tab_line_height;
            published_window_regions();
        }
    "#;
    assert!(
        publication_violations(LIVE, allowed)
            .expect("allowed sample")
            .is_empty(),
        "chrome_height_pixels and its nested helper must stay legal"
    );

    for sample in [
        "fn other() { frame.redisplay_snapshot(wid); }",
        "fn other() { published_window_regions(frames, fid, wid); }",
        "fn other() { let _ = snapshot.regions.text_body; }",
        "fn other() { frame.shared_redisplay_snapshot(wid); }",
        "fn other() { frame.redisplay_cache_get(wid); }",
        "fn chrome_height_pixels() {} fn extra() { frame.redisplay_snapshot(wid); }",
        "fn scroll_bar_height_fits() { fn chrome_height_pixels() { frame.redisplay_snapshot(wid); } }",
        "impl Pub { fn chrome_height_pixels(&self) { self.0.redisplay_snapshot(wid); } }",
    ] {
        let violations = publication_violations(LIVE, sample).expect("mutation");
        assert!(!violations.is_empty(), "mutation was accepted:\n{sample}");
    }

    // A trait method and a semicolon prototype have no body. The scan must
    // not steal the next `{` or the enclosing `}`, and must not let the
    // prototype's name shield a later read.
    for sample in [
        "trait T { fn frame_of(self); }\nfn extra() { frame.redisplay_snapshot(wid); }",
        "fn chrome_height_pixels();\nfn extra() { frame.redisplay_snapshot(wid); }",
        "fn declared();\nfn extra() { published_window_regions(); }",
    ] {
        let violations = publication_violations(LIVE, sample).expect("declaration");
        assert!(
            !violations.is_empty(),
            "bodiless fn hid a later read:\n{sample}"
        );
    }
    assert!(
        publication_violations(LIVE, "trait T { fn frame_of(self); }")
            .expect("clean trait")
            .is_empty()
    );
    assert!(publication_violations(LIVE, "fn chrome_height_pixels() {").is_err());
    assert!(publication_violations(LIVE, "").expect("empty").is_empty());
}

#[test]
fn architecture_publication_guard_rejects_alias_path_and_destructure() {
    let alias =
        "fn other() { let cache = &frame.redisplay_cache; cache.get(&wid).map(|s| &s.regions)?; }";
    assert!(
        !publication_violations(LIVE, alias)
            .expect("alias")
            .is_empty(),
        "a field alias of redisplay_cache was accepted"
    );

    let other_file = "fn chrome_height_pixels() { frame.redisplay_snapshot(wid); }";
    assert!(
        !publication_violations("window_cmds::sneaky", other_file)
            .expect("other file")
            .is_empty(),
        "the function name alone was enough to allow a read"
    );

    let multiline = "fn other() {\n    let _ = snapshot\n        .regions\n        .text_body;\n    frame.shared_redisplay_snapshot(wid);\n}\n";
    assert!(
        !publication_violations(LIVE, multiline)
            .expect("multiline")
            .is_empty(),
        "a multiline regions chain was accepted"
    );

    let destructure = "fn other() { let WindowDisplaySnapshot { regions, .. } = &**s; }";
    assert!(
        !publication_violations(LIVE, destructure)
            .expect("destructure")
            .is_empty(),
        "destructuring regions was accepted"
    );

    let round3 = r#"
        fn fit_scroll_bar_chrome_pixels() {
            let snapshot = frame.shared_redisplay_snapshot(wid).unwrap();
            let _ = snapshot.mode_line_height
                + snapshot.header_line_height
                + snapshot.tab_line_height;
        }
    "#;
    let round3_hits = publication_violations(EXT, round3).expect("round-3");
    assert!(
        round3_hits
            .iter()
            .any(|hit| hit.contains("token=shared_redisplay_snapshot"))
            && round3_hits
                .iter()
                .any(|hit| hit.contains("token=mode_line_height")),
        "round-3 bug via shared_redisplay_snapshot was accepted:\n{}",
        round3_hits.join("\n")
    );

    let carried =
        "fn other() { frame.scroll_carried_cache.get(&wid).map(|s| s.mode_line_height); }";
    let carried_hits = publication_violations(CMDS, carried).expect("carried");
    assert!(
        carried_hits
            .iter()
            .any(|hit| hit.contains("token=scroll_carried_cache"))
            && carried_hits
                .iter()
                .any(|hit| hit.contains("token=mode_line_height")),
        "scroll-carried chrome read was accepted:\n{}",
        carried_hits.join("\n")
    );

    let getter = "fn other() { frame.redisplay_cache_get(wid); }";
    assert!(
        publication_violations(CMDS, getter)
            .expect("getter")
            .iter()
            .any(|hit| hit.contains("token=redisplay_cache_get")),
        "redisplay_cache_get was accepted"
    );

    assert!(
        publication_violations(
            EXT,
            "impl FramePixelwiseResizePlan { fn compute() { let _ = snapshot.regions.text_body; frame.redisplay_snapshot(id); } }"
        )
        .expect("display engine reader")
        .is_empty(),
        "FramePixelwiseResizePlan::compute must stay legal"
    );
    assert!(
        !publication_violations(
            EXT,
            "fn compute() { let _ = snapshot.regions.text_body; frame.redisplay_snapshot(id); }"
        )
        .expect("bare compute")
        .is_empty(),
        "a free fn named compute inherited the impl item"
    );
    assert!(
        !publication_violations(EXT, "fn changed() { let _ = snapshot.regions; }")
            .expect("bare changed")
            .is_empty(),
        "a free fn named changed inherited the nested helper"
    );
    assert!(
        publication_violations(
            EXT,
            "impl FrameManager { fn other_window_buffer_changed() { fn changed() { frame.redisplay_snapshot(id); } } }"
        )
        .expect("nested changed")
        .is_empty(),
        "the nested changed helper must stay legal"
    );
    assert!(
        publication_violations(
            CMDS,
            "fn scroll_origin() { frame.shared_redisplay_snapshot(wid); }"
        )
        .expect("scroll origin")
        .is_empty(),
        "scroll_origin's shared snapshot read must stay legal"
    );
    assert!(
        !publication_violations(
            CMDS,
            "fn scroll_origin() { frame.redisplay_snapshot(wid); }"
        )
        .expect("scroll origin snapshot")
        .is_empty(),
        "scroll_origin was allowlisted for every publication token"
    );
    assert!(
        !publication_violations(
            EXT,
            "fn prepare_display_presentation() { frame.redisplay_snapshot(id); }"
        )
        .expect("unlisted display reader")
        .is_empty(),
        "a display_ext function outside the allowlist was accepted"
    );

    assert!(
        publication_violations(
            LIVE,
            "fn scroll_bar_fit_chrome() { Ok(ScrollBarFitChrome { pixels: sum }) }"
        )
        .expect("fit constructor")
        .is_empty(),
        "the live_geometry constructor must stay legal"
    );
    assert!(
        !publication_violations(
            LIVE,
            "impl ScrollBarFitChrome { fn from_raw(pixels: i64) -> Self { Self { pixels } } }"
        )
        .expect("self constructor")
        .is_empty(),
        "a second constructor via Self was accepted"
    );
    assert!(
        publication_violations(
            "window::geometry",
            "impl PublishedWindowRegions<'a> { fn chrome_height_pixels(&self) { let _ = self.regions.mode_line; } }"
        )
        .expect("geometry chrome")
        .is_empty(),
        "PublishedWindowRegions::chrome_height_pixels must stay legal"
    );
    assert!(
        !publication_violations(
            "window::geometry",
            "impl PublishedWindowRegions<'a> { fn other(&self) { let _ = self.regions; } }"
        )
        .expect("geometry other")
        .is_empty(),
        "a sibling on PublishedWindowRegions inherited chrome_height_pixels"
    );
    assert!(
        !publication_violations(
            "window::display",
            "impl neovm_eval::emacs_core::eval::Context { fn other(&self) { frame.shared_redisplay_snapshot(wid); } }"
        )
        .expect("context other")
        .is_empty(),
        "Context's shared snapshot allowlist covered a new method"
    );
}

#[test]
fn architecture_publication_guard_follows_the_module_graph() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("src");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("lib.rs"),
        r#"
        mod window_cmds;
        #[path = "outside.rs"]
        mod display_hole;
        #[cfg(test)]
        #[path = "tests_only.rs"]
        mod tests_only;
        include!("included.rs");
        macro_rules! load_hidden {
            () => { include!("macro_hidden.rs"); };
        }
        "#,
    )
    .unwrap();
    fs::create_dir(root.join("window_cmds")).unwrap();
    fs::create_dir_all(root.join("window_cmds/sub/tests")).unwrap();
    fs::write(
        root.join("window_cmds/mod.rs"),
        "#[path = \"sub/tests/hidden.rs\"]\nmod hidden;\n",
    )
    .unwrap();
    fs::write(
        root.join("window_cmds/sub/tests/hidden.rs"),
        "fn other() { let _ = snapshot.regions; }\n",
    )
    .unwrap();
    fs::write(
        root.join("outside.rs"),
        "fn other() { frame.redisplay_snapshot(wid); }\n",
    )
    .unwrap();
    fs::write(
        root.join("tests_only.rs"),
        "fn other() { frame.redisplay_snapshot(wid); }\n",
    )
    .unwrap();
    fs::write(
        root.join("included.rs"),
        "fn other() { frame.redisplay_cache_get(wid); }\n",
    )
    .unwrap();
    fs::write(
        root.join("macro_hidden.rs"),
        "fn other() { frame.shared_redisplay_snapshot(wid); }\n",
    )
    .unwrap();
    fs::write(
        root.join("undeclared.rs"),
        "fn other() { frame.redisplay_snapshot(wid); }\n",
    )
    .unwrap();

    let violations = scan_crate(&root.join("lib.rs"));
    let text = violations.join("\n");
    assert!(
        text.contains("window_cmds::hidden") && text.contains("token=regions"),
        "a module under a tests directory was skipped:\n{text}"
    );
    assert!(
        text.contains("display_hole") && text.contains("token=redisplay_snapshot"),
        "a #[path] module was skipped:\n{text}"
    );
    assert!(
        text.contains("token=redisplay_cache_get"),
        "include! was not scanned:\n{text}"
    );
    assert!(
        text.contains("token=shared_redisplay_snapshot"),
        "include! hidden in a macro was not scanned:\n{text}"
    );
    assert!(
        !text.contains("tests_only"),
        "a cfg(test) module was scanned:\n{text}"
    );
    assert!(
        !text.contains("undeclared"),
        "a file that is not a module was scanned:\n{text}"
    );

    fs::write(
        root.join("lib.rs"),
        "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\"));\n",
    )
    .unwrap();
    let hidden = scan_crate(&root.join("lib.rs"));
    assert!(
        hidden
            .iter()
            .any(|hit| hit.contains("token=non_literal_include")),
        "a non-literal include! was followed or ignored:\n{}",
        hidden.join("\n")
    );
}

fn scan_crate(root: &Path) -> Vec<String> {
    let mut guard = PublicationGuard::new(root.to_path_buf());
    guard.parse_and_visit(root.to_path_buf(), None);
    guard.violations
}

fn publication_violations(module_path: &str, source: &str) -> Result<Vec<String>, String> {
    let file = parse_source(source)?;
    let mut guard = PublicationGuard::new(PathBuf::from("synthetic.rs"));
    if !module_path.is_empty() {
        guard.module = module_path.split("::").map(str::to_string).collect();
    }
    guard.visit_file(&file);
    Ok(guard.violations)
}

fn parse_source(source: &str) -> Result<syn::File, String> {
    match syn::parse_file(source) {
        Ok(file) => Ok(file),
        Err(error) => {
            let recovered = recover_bodiless_fns(source);
            if recovered == source {
                return Err(error.to_string());
            }
            syn::parse_file(&recovered).map_err(|retry| retry.to_string())
        }
    }
}

/// `fn name();` is not a Rust item, but the guard's contract is that a
/// prototype does not shield the next function and does not count as an
/// unclosed body. Blank those lines and parse what remains. An unclosed `{`
/// has no semicolon and still fails the parse.
fn recover_bodiless_fns(source: &str) -> String {
    let mut out = String::new();
    let mut changed = false;
    for line in source.split_inclusive('\n') {
        let body = line.trim().trim_end_matches(['\n', '\r']);
        if body.starts_with("fn ") && body.ends_with(';') && !body.contains('{') {
            changed = true;
            if line.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str(line);
        }
    }
    if changed { out } else { source.to_string() }
}

struct PublicationGuard {
    module: Vec<String>,
    /// File whose source is being parsed. `include!` is relative to this,
    /// including inside an inline module.
    file_key: PathBuf,
    /// Key child `mod` / `#[path]` resolve against. An inline module installs
    /// a synthetic `<name>.rs` key so paths resolve from that module's directory.
    current_key: PathBuf,
    inline_body: bool,
    impl_stack: Vec<String>,
    fn_stack: Vec<String>,
    open_files: Vec<PathBuf>,
    violations: Vec<String>,
}

impl PublicationGuard {
    fn new(file: PathBuf) -> Self {
        let file = normalize_lexical(file);
        Self {
            module: Vec::new(),
            file_key: file.clone(),
            current_key: file,
            inline_body: false,
            impl_stack: Vec::new(),
            fn_stack: Vec::new(),
            open_files: Vec::new(),
            violations: Vec::new(),
        }
    }

    fn hit(&self, token: &str, line: usize) -> String {
        format!(
            "{}\timpl={}\tfn={}\ttoken={token}\tline={line}",
            self.module.join("::"),
            self.impl_stack.last().map(String::as_str).unwrap_or(""),
            self.fn_stack.join("/")
        )
    }

    fn allowlisted(&self, token: &str) -> bool {
        let module = self.module.join("::");
        let impl_ty = self.impl_stack.last().map(String::as_str).unwrap_or("");
        ALLOWED.iter().any(|item| {
            item.module == module
                && item.impl_ty == impl_ty
                && item.fns.len() == self.fn_stack.len()
                && item
                    .fns
                    .iter()
                    .zip(&self.fn_stack)
                    .all(|(want, got)| *want == got)
                && item.tokens.contains(&token)
        })
    }

    fn record(&mut self, span: proc_macro2::Span, token: &str) {
        if self.allowlisted(token) {
            return;
        }
        self.violations.push(self.hit(token, span.start().line));
    }

    fn parse_and_visit(&mut self, file: PathBuf, module_name: Option<String>) {
        let file = normalize_lexical(file);
        if self.open_files.iter().any(|open| open == &file) {
            self.violations.push(format!(
                "{} {}",
                self.hit("module_cycle", 0),
                file.display()
            ));
            return;
        }
        let source = match fs::read_to_string(&file) {
            Ok(source) => source,
            Err(error) => {
                self.violations.push(format!(
                    "{}\timpl=\tfn=\ttoken=missing_module\tline=0\t{error}",
                    file.display()
                ));
                return;
            }
        };
        let parsed = match syn::parse_file(&source) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.violations.push(format!(
                    "{}\timpl=\tfn=\ttoken=parse_error\tline=0\t{error}",
                    file.display()
                ));
                return;
            }
        };
        let saved_file = self.file_key.clone();
        let saved_current = self.current_key.clone();
        let saved_inline = self.inline_body;
        let pushed = module_name.is_some();
        if let Some(name) = module_name {
            self.module.push(name);
        }
        self.file_key = file.clone();
        self.current_key = file.clone();
        self.inline_body = false;
        self.open_files.push(file);
        self.visit_file(&parsed);
        self.open_files.pop();
        self.file_key = saved_file;
        self.current_key = saved_current;
        self.inline_body = saved_inline;
        if pushed {
            self.module.pop();
        }
    }

    fn load_child(&mut self, module: &syn::ItemMod) {
        let name = module.ident.unraw().to_string();
        let path_lit = path_attr_literal(&module.attrs);
        let target = resolve_mod_file(
            &self.current_key,
            &name,
            path_lit.as_deref(),
            self.inline_body,
        );
        if !target.is_file() {
            self.violations.push(format!(
                "{}\timpl=\tfn=\ttoken=missing_module\tline={}\t{}",
                self.module.join("::"),
                module.ident.span().start().line,
                target.display()
            ));
            return;
        }
        self.parse_and_visit(target, Some(name));
    }

    fn follow_include_literal(&mut self, relative: &str, line: usize) {
        let dir = self
            .file_key
            .parent()
            .unwrap_or(&self.file_key)
            .to_path_buf();
        let target = normalize_lexical(dir.join(relative));
        if !target.is_file() {
            self.violations.push(format!(
                "{} {}",
                self.hit("missing_include", line),
                target.display()
            ));
            return;
        }
        // Included tokens stay in this module. Nested `include!` resolves
        // against the included file; `mod` inside it resolves against that
        // file too, which is the file now being parsed.
        self.parse_and_visit(target, None);
    }

    fn note_include_tokens(&mut self, tokens: &proc_macro2::TokenStream, line: usize) {
        if let Some(relative) = plain_include_literal(tokens) {
            self.follow_include_literal(&relative, line);
            return;
        }
        let buffer = syn::buffer::TokenBuffer::new2(tokens.clone());
        match hidden_include_hit(buffer.begin()) {
            None => {}
            Some(HiddenIncludeHit::Bang) => {
                let paths = nested_include_literals(tokens);
                if paths.is_empty() {
                    self.violations.push(self.hit("non_literal_include", line));
                    return;
                }
                for relative in paths {
                    self.follow_include_literal(&relative, line);
                }
            }
            Some(HiddenIncludeHit::UseAlias | HiddenIncludeHit::BareIdent) => {
                self.violations.push(self.hit("hidden_include", line));
            }
        }
    }
}

impl<'ast> Visit<'ast> for PublicationGuard {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if attrs_are_test_only(&node.attrs) {
            return;
        }
        if cfg_attr_sets_path(&node.attrs) {
            self.violations
                .push(self.hit("cfg_attr_path", node.ident.span().start().line));
        }
        let path_lit = path_attr_literal(&node.attrs);
        if node.content.is_none() {
            self.load_child(node);
        }
        if let Some((_, items)) = &node.content {
            let saved_current = self.current_key.clone();
            let saved_inline = self.inline_body;
            let name = node.ident.unraw().to_string();
            self.current_key = if let Some(relative) = &path_lit {
                resolve_mod_file(&saved_current, &name, Some(relative), saved_inline)
            } else {
                module_directory(&saved_current).join(format!("{name}.rs"))
            };
            self.inline_body = true;
            self.module.push(name);
            for item in items {
                self.visit_item(item);
            }
            self.module.pop();
            self.current_key = saved_current;
            self.inline_body = saved_inline;
        }
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        if attrs_are_test_only(&node.attrs) {
            return;
        }
        self.fn_stack.push(node.sig.ident.unraw().to_string());
        visit::visit_item_fn(self, node);
        self.fn_stack.pop();
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        if attrs_are_test_only(&node.attrs) {
            return;
        }
        self.fn_stack.push(node.sig.ident.unraw().to_string());
        visit::visit_impl_item_fn(self, node);
        self.fn_stack.pop();
    }

    fn visit_trait_item_fn(&mut self, node: &'ast syn::TraitItemFn) {
        if attrs_are_test_only(&node.attrs) {
            return;
        }
        self.fn_stack.push(node.sig.ident.unraw().to_string());
        visit::visit_trait_item_fn(self, node);
        self.fn_stack.pop();
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        if attrs_are_test_only(&node.attrs) {
            return;
        }
        self.impl_stack.push(type_key(&node.self_ty));
        visit::visit_item_impl(self, node);
        self.impl_stack.pop();
    }

    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        if attrs_are_test_only(&node.attrs) {
            return;
        }
        if use_tree_names_include(&node.tree) {
            self.violations
                .push(self.hit("hidden_include", node.use_token.span.start().line));
        }
        visit::visit_item_use(self, node);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let line = mac.bang_token.span.start().line;
        if mac.path.is_ident("include") {
            if let Some(relative) = plain_include_literal(&mac.tokens) {
                self.follow_include_literal(&relative, line);
            } else {
                self.violations.push(self.hit("non_literal_include", line));
            }
            return;
        }
        let buffer = syn::buffer::TokenBuffer::new2(mac.tokens.clone());
        if hidden_include_hit(buffer.begin()).is_some() {
            self.note_include_tokens(&mac.tokens, line);
        }
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::MethodCall(call) => {
                let name = call.method.unraw().to_string();
                if CALLS.contains(&name.as_str()) {
                    self.record(call.method.span(), &name);
                }
            }
            Expr::Path(path) => {
                if let Some(segment) = path.path.segments.last() {
                    let name = segment.ident.unraw().to_string();
                    if CALLS.contains(&name.as_str()) {
                        self.record(segment.ident.span(), &name);
                    }
                }
            }
            Expr::Field(field) => {
                if let Member::Named(name) = &field.member {
                    let text = name.unraw().to_string();
                    if FIELDS.contains(&text.as_str()) {
                        self.record(name.span(), &text);
                    }
                }
            }
            Expr::Struct(ctor) => {
                if let Some(segment) = ctor.path.segments.last() {
                    let name = segment.ident.unraw();
                    // `Self { pixels }` inside `impl ScrollBarFitChrome` is the
                    // same constructor as the type name. The cfg(test) helper
                    // is not visited.
                    let in_chrome_impl = self
                        .impl_stack
                        .last()
                        .is_some_and(|ty| ty == "ScrollBarFitChrome");
                    if name == "ScrollBarFitChrome" || (name == "Self" && in_chrome_impl) {
                        self.record(segment.ident.span(), "ScrollBarFitChrome");
                    }
                }
            }
            _ => {}
        }
        visit::visit_expr(self, expr);
    }

    fn visit_pat(&mut self, pat: &'ast Pat) {
        if let Pat::Struct(pat) = pat {
            for field in &pat.fields {
                if let Member::Named(name) = &field.member {
                    let text = name.unraw().to_string();
                    if FIELDS.contains(&text.as_str()) {
                        self.record(name.span(), &text);
                    }
                }
            }
        }
        visit::visit_pat(self, pat);
    }
}

fn attrs_are_test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(attr_is_test_only)
}

fn attr_is_test_only(attr: &syn::Attribute) -> bool {
    if !attr.path().is_ident("cfg") {
        return false;
    }
    attr.parse_args::<syn::Meta>()
        .ok()
        .is_some_and(|meta| meta_is_test_only(&meta))
}

/// `cfg(test)` and `cfg(any(test, feature = "test-support"))` are test gates.
/// `all(...)` is a test gate when any conjunct is. `any(...)` is a test gate
/// only when every disjunct is, so `cfg(any(windows, test))` stays production.
fn meta_is_test_only(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::NameValue(name_value) => feature_is_test_support(name_value),
        syn::Meta::List(list) if list.path.is_ident("all") => {
            nested_metas(list).is_some_and(|items| items.iter().any(meta_is_test_only))
        }
        syn::Meta::List(list) if list.path.is_ident("any") => nested_metas(list)
            .is_some_and(|items| !items.is_empty() && items.iter().all(meta_is_test_only)),
        _ => false,
    }
}

fn feature_is_test_support(name_value: &syn::MetaNameValue) -> bool {
    if !name_value.path.is_ident("feature") {
        return false;
    }
    match &name_value.value {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(value),
            ..
        }) => value.value() == "test-support",
        _ => false,
    }
}

fn nested_metas(list: &syn::MetaList) -> Option<Vec<syn::Meta>> {
    list.parse_args_with(syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
        .ok()
        .map(|items| items.into_iter().collect())
}

fn cfg_attr_sets_path(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg_attr")
            && match &attr.meta {
                syn::Meta::List(list) => tokens_contain_ident(&list.tokens, "path"),
                syn::Meta::Path(_) | syn::Meta::NameValue(_) => false,
            }
    })
}

fn tokens_contain_ident(stream: &proc_macro2::TokenStream, name: &str) -> bool {
    stream.clone().into_iter().any(|tree| match tree {
        proc_macro2::TokenTree::Ident(ident) => ident.unraw() == name,
        proc_macro2::TokenTree::Group(group) => tokens_contain_ident(&group.stream(), name),
        proc_macro2::TokenTree::Punct(_) | proc_macro2::TokenTree::Literal(_) => false,
    })
}

fn path_attr_literal(attrs: &[syn::Attribute]) -> Option<String> {
    let attr = attrs.iter().find(|attr| attr.path().is_ident("path"))?;
    let value = match &attr.meta {
        syn::Meta::NameValue(name_value) => &name_value.value,
        syn::Meta::List(_) => {
            return attr.parse_args::<syn::LitStr>().ok().map(|lit| lit.value());
        }
        syn::Meta::Path(_) => return None,
    };
    match value {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(lit),
            ..
        }) => Some(lit.value()),
        _ => None,
    }
}

fn normalize_lexical(path: PathBuf) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn module_directory(current_file: &Path) -> PathBuf {
    let dir = current_file.parent().unwrap_or(current_file).to_path_buf();
    if children_live_beside_file(current_file) {
        return dir;
    }
    let mut beside = dir;
    if let Some(stem) = current_file.file_stem() {
        beside.push(stem);
    }
    beside
}

fn children_live_beside_file(current_file: &Path) -> bool {
    let Some(name) = current_file.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if name == "mod.rs" {
        return true;
    }
    let Some(parent) = current_file.parent() else {
        return false;
    };
    (name == "lib.rs" || name == "main.rs") && parent.file_name().is_some_and(|dir| dir == "src")
}

fn resolve_mod_file(
    current_file: &Path,
    mod_name: &str,
    path_lit: Option<&str>,
    inline_body: bool,
) -> PathBuf {
    if let Some(relative) = path_lit {
        let base = if inline_body {
            module_directory(current_file)
        } else {
            current_file.parent().unwrap_or(current_file).to_path_buf()
        };
        return normalize_lexical(base.join(relative));
    }
    let base = module_directory(current_file);
    let as_file = base.join(format!("{mod_name}.rs"));
    if as_file.is_file() {
        return as_file;
    }
    base.join(mod_name).join("mod.rs")
}

fn plain_include_literal(tokens: &proc_macro2::TokenStream) -> Option<String> {
    let meaningful: Vec<_> = tokens
        .clone()
        .into_iter()
        .filter(
            |tree| !matches!(tree, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == ','),
        )
        .collect();
    if meaningful.len() != 1 {
        return None;
    }
    let proc_macro2::TokenTree::Literal(lit) = &meaningful[0] else {
        return None;
    };
    let value = syn::parse_str::<syn::LitStr>(&lit.to_string())
        .ok()?
        .value();
    if value.is_empty() { None } else { Some(value) }
}

fn nested_include_literals(tokens: &proc_macro2::TokenStream) -> Vec<String> {
    let mut out = Vec::new();
    collect_include_literals(tokens, &mut out);
    out
}

fn collect_include_literals(tokens: &proc_macro2::TokenStream, out: &mut Vec<String>) {
    let trees: Vec<_> = tokens.clone().into_iter().collect();
    let mut index = 0;
    while index < trees.len() {
        match &trees[index] {
            proc_macro2::TokenTree::Ident(ident) if ident.unraw() == "include" => {
                if let Some(proc_macro2::TokenTree::Punct(punct)) = trees.get(index + 1)
                    && punct.as_char() == '!'
                    && let Some(proc_macro2::TokenTree::Group(group)) = trees.get(index + 2)
                    && let Some(relative) = plain_include_literal(&group.stream())
                {
                    out.push(relative);
                    index += 3;
                    continue;
                }
            }
            proc_macro2::TokenTree::Group(group) => {
                collect_include_literals(&group.stream(), out);
            }
            proc_macro2::TokenTree::Ident(_)
            | proc_macro2::TokenTree::Punct(_)
            | proc_macro2::TokenTree::Literal(_) => {}
        }
        index += 1;
    }
}

fn use_tree_names_include(tree: &syn::UseTree) -> bool {
    match tree {
        syn::UseTree::Path(path) => use_tree_names_include(&path.tree),
        syn::UseTree::Name(name) => name.ident.unraw() == "include",
        syn::UseTree::Rename(rename) => {
            rename.ident.unraw() == "include" || rename.rename.unraw() == "include"
        }
        syn::UseTree::Glob(_) => false,
        syn::UseTree::Group(group) => group.items.iter().any(use_tree_names_include),
    }
}

fn type_key(ty: &syn::Type) -> String {
    match ty {
        syn::Type::Path(path) => path_key(&path.path),
        syn::Type::Reference(reference) => type_key(&reference.elem),
        syn::Type::Group(group) => type_key(&group.elem),
        syn::Type::Paren(paren) => type_key(&paren.elem),
        syn::Type::Slice(slice) => format!("[{}]", type_key(&slice.elem)),
        syn::Type::Tuple(tuple) => {
            let parts: Vec<_> = tuple.elems.iter().map(type_key).collect();
            format!("({})", parts.join(", "))
        }
        _ => "other".to_string(),
    }
}

fn path_key(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(segment_key)
        .collect::<Vec<_>>()
        .join("::")
}

fn segment_key(segment: &syn::PathSegment) -> String {
    match &segment.arguments {
        syn::PathArguments::None => segment.ident.unraw().to_string(),
        syn::PathArguments::AngleBracketed(args) => {
            let inner: Vec<_> = args
                .args
                .iter()
                .filter_map(|arg| match arg {
                    syn::GenericArgument::Type(ty) => Some(type_key(ty)),
                    syn::GenericArgument::Lifetime(lifetime) => Some(lifetime.ident.to_string()),
                    _ => None,
                })
                .collect();
            format!("{}<{}>", segment.ident.unraw(), inner.join(", "))
        }
        syn::PathArguments::Parenthesized(_) => format!("{}()", segment.ident.unraw()),
    }
}
