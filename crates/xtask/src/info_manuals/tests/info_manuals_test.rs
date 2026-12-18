#![expect(
    clippy::disallowed_methods,
    reason = "test module: scratch files under a tempdir"
)]

use std::collections::BTreeMap;

use super::*;

const A_TEXI: &str = "\\input texinfo\n@setfilename a.info\n@dircategory Fixture\n@direntry\n* A: (a). Manual A.\n@end direntry\n@include docstyle.texi\n@include emacsver.texi\n@include windows.texi\n@include nested.texi\n@node Top\n@top A\nVersion @value{EMACSVER}. @image{hierarchy}\n@bye\n";
const B_TEXI: &str = "\\input texinfo\n@setfilename b.info\n@dircategory Fixture\n@direntry\n* B: (b). Manual B.\n@end direntry\n@include docstyle.texi\n@ifset standalone\n@include optional.texi\n@end ifset\n@node Top\n@top B\n@bye\n";
const ORG: &str = "#+title: Fixture\n#+setupfile: org-setup.org\n#+texinfo: @include doclicense.texi\n* Intro\nHello.\n";
/// What the editor writes for `ORG`.
const EXPORTED_ORG: &str = "\\input texinfo\n@setfilename org.info\n@dircategory Fixture\n@direntry\n* Org: (org). Manual Org.\n@end direntry\n@include doclicense.texi\n@node Top\n@top Org\nHello.\n@bye\n";
const INVENTORY: &str = "a.info\nb.info\norg.info\n";
/// doc/misc/Makefile.in:189-190 (`need_emacsver`), plus the three
/// principal manuals, whose source lists name `emacsver.texi`.
const GNU_EMACSVER_MANUALS: [&str; 16] = [
    "calc",
    "cl",
    "dired-x",
    "efaq",
    "efaq-w32",
    "erc",
    "forms",
    "ido",
    "newsticker",
    "reftex",
    "remember",
    "use-package",
    "woman",
    "emacs",
    "elisp",
    "eintr",
];

fn put(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

/// A documentation tree laid out like the repository's: two Texinfo
/// manuals and one exported from Org.  `a` reaches a file through two
/// includes, the version file, a file named like one in another manual's
/// directory and an image text; `b` has a conditional include whose file
/// is absent.
struct Fixture {
    root: tempfile::TempDir,
    docs: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let docs = root.path().join("docs");
        put(
            &docs.join("emacs/emacsver.texi.in"),
            "@set EMACSVER @version@\n",
        );
        put(&docs.join("emacs/docstyle.texi"), "@c document style\n");
        put(
            &docs.join("emacs/windows.texi"),
            "The Emacs manual's chapter.\n",
        );
        put(&docs.join("emacs/gpl.texi"), "General Public License.\n");
        put(&docs.join("misc/doclicense.texi"), "License.\n");
        put(
            &docs.join("misc/windows.texi"),
            "The manual's own chapter.\n",
        );
        put(&docs.join("misc/deep.texi"), "Deep.\n");
        put(
            &docs.join("misc/nested.texi"),
            "@c nested\n@include deep.texi\n",
        );
        put(&docs.join("misc/hierarchy.txt"), "hierarchy as text\n");
        put(&docs.join("misc/a.texi"), A_TEXI);
        put(&docs.join("misc/b.texi"), B_TEXI);
        put(&docs.join("misc/org.org"), ORG);
        put(&docs.join("misc/org-setup.org"), "#+options: toc:nil\n");
        put(
            &root.path().join(
                ::neomacs_test_env::RelativeTestPath::new(ORG_EXPORTER)
                    .expect("relative test fixture path"),
            ),
            ";; ox-texinfo\n",
        );
        let home = root.path().join("home");
        fs::create_dir_all(&home).unwrap();
        Self { root, docs, home }
    }

    fn repo(&self) -> &Path {
        self.root.path()
    }

    fn docs(&self) -> PathBuf {
        self.docs.clone()
    }

    fn output(&self) -> PathBuf {
        self.repo().join("info")
    }

    /// The repository is the runtime too, as in a default build.
    fn tree(&self) -> Tree<'_> {
        Tree {
            docs: &self.docs,
            repo: self.repo(),
            runtime: self.repo(),
            home: Some(&self.home),
        }
    }

    fn publication<'a>(&'a self, version: &'a str) -> Publication<'a> {
        Publication {
            tree: self.tree(),
            version,
            tools: host_tools().unwrap(),
        }
    }

    fn plan<'a>(
        &self,
        manuals: &'a [Manual],
        selection: InfoSelection,
        version: Option<&str>,
    ) -> InfoPlan<'a> {
        plan(manuals, self.tree(), &self.output(), selection, version).unwrap()
    }

    fn recompiled(&self, plan: &InfoPlan<'_>) -> Vec<String> {
        plan.recompiled()
            .map(|index| plan.manuals[index].name.clone())
            .collect()
    }

    fn stamp(&self) -> String {
        read(&self.output().join(INPUTS))
    }

    /// A first build of every manual, with the editor's export and version
    /// file standing in for the editor.
    fn publish_all(&self, version: &str) {
        let manuals = inventory(&self.docs(), INVENTORY).unwrap();
        let mut plan = self.plan(&manuals, InfoSelection::All, Some(version));
        self.publish(&mut plan, version);
    }

    fn publish(&self, plan: &mut InfoPlan<'_>, version: &str) {
        self.publish_export(plan, version, EXPORTED_ORG).unwrap();
    }

    /// What `build` does after planning, with `exported` standing in for
    /// what the editor exports.
    fn publish_export(&self, plan: &mut InfoPlan<'_>, version: &str, exported: &str) -> Result<()> {
        let generated = self.repo().join("generated");
        put(
            &generated.join("emacsver.texi"),
            &render_version("@set EMACSVER @version@\n", version),
        );
        // As in the build's private staging directory: an export is
        // there only when the plan asked for it.
        let export = generated.join("org.texi");
        let _ = fs::remove_file(&export);
        if plan.needs_export() {
            put(&export, exported);
            record_exports(plan, &generated, self.tree(), version)?;
        }
        compile_and_publish(
            plan.manuals,
            &generated,
            &self.repo().join("stage"),
            &self.output(),
            plan,
            &self.publication(version),
        )
    }
}

fn recorded<'a>(plan: &'a InfoPlan<'_>, name: &str) -> &'a Recorded {
    let index = plan
        .manuals
        .iter()
        .position(|manual| manual.name == name)
        .unwrap();
    &plan.recorded[index]
}

/// The prerequisites a plan records for a manual, as the stamp names them.
fn keys(plan: &InfoPlan<'_>, repo: &Path, name: &str) -> BTreeSet<String> {
    recorded(plan, name)
        .inputs
        .iter()
        .map(|(input, _)| input_key(repo, input))
        .collect()
}

#[test]
fn info_inventory_matches_gnu_release_targets() {
    let all = inventory(Path::new("docs"), INFO_FILES).unwrap();
    assert_eq!(all.len(), 66);
    assert_eq!(
        all.iter().find(|m| m.name == "ccmode").unwrap().source,
        ManualSource::Texi(Path::new("docs/misc/cc-mode.texi").to_path_buf())
    );
    assert_eq!(
        all.iter().find(|m| m.name == "info").unwrap().source,
        ManualSource::Texi(Path::new("docs/misc/info.texi").to_path_buf())
    );
    assert_eq!(
        all.iter().find(|m| m.name == "semantic").unwrap().source,
        ManualSource::Texi(Path::new("docs/misc/semantic.texi").to_path_buf())
    );
    assert_eq!(
        all.iter().find(|m| m.name == "gnus").unwrap().source,
        ManualSource::Texi(Path::new("docs/misc/gnus.texi").to_path_buf())
    );
    let exported: Vec<&str> = all
        .iter()
        .filter(|manual| manual.is_exported())
        .map(|manual| manual.name.as_str())
        .collect();
    assert_eq!(exported, ["modus-themes", "org"]);
}

#[test]
fn prerequisites_follow_includes_as_makeinfo_resolves_them() {
    let fixture = Fixture::new();
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let mut prerequisites = Prerequisites::new(fixture.tree(), Some("31.1"), &manuals);
    let inputs =
        |name: &str, exports: &[Reference], prerequisites: &mut Prerequisites| -> BTreeSet<Input> {
            let manual = manuals.iter().find(|manual| manual.name == name).unwrap();
            prerequisites
                .inputs(manual, exports)
                .unwrap()
                .into_iter()
                .collect()
        };

    let a = inputs("a", &[], &mut prerequisites);
    for expected in [
        "docs/misc/a.texi",
        // The working directory precedes the -I directories.
        "docs/misc/windows.texi",
        "docs/misc/nested.texi",
        // Reached through nested.texi.
        "docs/misc/deep.texi",
        // GNU's general rule, whatever a manual includes.
        "docs/misc/doclicense.texi",
        "docs/emacs/docstyle.texi",
        // The text Info output inserts for the image.
        "docs/misc/hierarchy.txt",
    ] {
        assert!(
            a.contains(&Input::File(fixture.repo().join(expected))),
            "{expected} is a prerequisite of a: {a:?}"
        );
    }
    assert!(a.contains(&Input::EmacsVersion), "{a:?}");
    assert!(!a.contains(&Input::File(fixture.docs().join("emacs/windows.texi"))));

    let b = inputs("b", &[], &mut prerequisites);
    assert!(b.contains(&Input::File(fixture.docs().join("misc/b.texi"))));
    assert!(!b.contains(&Input::EmacsVersion), "{b:?}");

    // Before an export, and after one whose Texinfo reads no other file.
    let org = inputs("org", &[], &mut prerequisites);
    for expected in [
        "docs/misc/org.org",
        // doc/misc/Makefile.in:261-265: foo.texi depends on foo-setup.org.
        "docs/misc/org-setup.org",
        // doc/misc/Makefile.in:250.
        ORG_EXPORTER,
        ORG_VERSION_SOURCE,
        "docs/misc/doclicense.texi",
        "docs/emacs/docstyle.texi",
    ] {
        assert!(
            org.contains(&Input::File(fixture.repo().join(expected))),
            "{expected} is a prerequisite of org: {org:?}"
        );
    }
    assert!(!org.contains(&Input::EmacsVersion), "{org:?}");

    // What the stamp kept of the export is resolved like any other
    // reference of a Texinfo file.
    let org = inputs(
        "org",
        &[
            Reference::Include("windows.texi".to_owned()),
            Reference::Include("emacsver.texi".to_owned()),
            Reference::ImageText("hierarchy.txt".to_owned()),
        ],
        &mut prerequisites,
    );
    for expected in ["docs/misc/windows.texi", "docs/misc/hierarchy.txt"] {
        assert!(
            org.contains(&Input::File(fixture.repo().join(expected))),
            "{expected} is not a prerequisite of org: {org:?}"
        );
    }
    assert!(org.contains(&Input::EmacsVersion), "{org:?}");
}

#[test]
fn an_include_resolves_from_the_working_directory_then_the_include_path() {
    let fixture = Fixture::new();
    let path = IncludePath::new(&fixture.docs(), &fixture.docs().join("misc"));
    assert_eq!(
        path.resolve("windows.texi"),
        Input::File(fixture.docs().join("misc/windows.texi"))
    );
    assert_eq!(
        path.resolve("docstyle.texi"),
        Input::File(fixture.docs().join("emacs/docstyle.texi"))
    );
    assert_eq!(path.resolve("emacsver.texi"), Input::EmacsVersion);
    // Not in the tree: recorded where makeinfo looked for it.
    assert_eq!(
        path.resolve("optional.texi"),
        Input::File(fixture.docs().join("misc/optional.texi"))
    );
    // texi2any's locate_include_file uses such a path as it stands.
    assert_eq!(
        path.resolve("./windows.texi"),
        Input::File(fixture.docs().join("misc/./windows.texi"))
    );

    // So an explicit path is not searched for when its target is absent,
    // even though another directory on the include path has a file of
    // that name: the absent target is the prerequisite.
    put(&fixture.docs().join("emacs/absent.texi"), "Elsewhere.\n");
    let source = fixture.docs().join("misc/explicit.texi");
    put(&source, "@include ./absent.texi\n");
    let mut prerequisites = Prerequisites::new(fixture.tree(), Some("31.1"), &[]);
    let inputs = prerequisites.texi_inputs(&source, &path).unwrap();
    let recorded: BTreeMap<String, String> = inputs
        .iter()
        .map(|input| {
            (
                input_key(fixture.repo(), input),
                prerequisites.digest(input).unwrap().unwrap(),
            )
        })
        .collect();
    assert_eq!(recorded["docs/misc/absent.texi"], ABSENT);
    assert!(
        !recorded.contains_key("docs/emacs/absent.texi"),
        "{recorded:?}"
    );
}

#[test]
fn texinfo_and_org_directives_are_read_for_the_files_they_name() {
    let references = texinfo_references(
        "@include plain.texi @c trailing comment\n   @verbatiminclude quoted.txt\n@example\n@image{hierarchy, 2in, alt}\n@image{ spaced }\n@end example\n",
    );
    assert_eq!(
        references,
        [
            Reference::Include("plain.texi".to_owned()),
            Reference::VerbatimInclude("quoted.txt".to_owned()),
            Reference::ImageText("hierarchy.txt".to_owned()),
            Reference::ImageText("spaced.txt".to_owned()),
        ]
    );

    // The bodies of raw environments are not directives.  A macro's body
    // is read: what it holds takes effect where the macro is used.
    assert_eq!(
        texinfo_references(
            "@verbatim\n@include .\n@end verbatim\n@ignore\n@include a.texi\n@end ignore\n@include b.texi\n@macro note{x}\n@include c.texi\n@end macro\n@tex\n@image{d}\n@end tex\n@include e.texi\n"
        ),
        [
            Reference::Include("b.texi".to_owned()),
            Reference::Include("c.texi".to_owned()),
            Reference::Include("e.texi".to_owned()),
        ]
    );

    let include = |path: &str, org: bool| OrgInclude {
        path: path.to_owned(),
        org,
    };
    assert_eq!(
        org_includes(
            "#+SETUPFILE: \"org setup.org\"\n#+include: extra.org src\n#+Texinfo: @include doclicense.texi\n#+texinfo: @noindent\n#+title: not a file\n#+include:\n"
        ),
        [include("org setup.org", true), include("extra.org", false)]
    );
    // An include is Org content whatever the file is called, unless more
    // than keyword arguments follow its name: `example`, `export` and
    // `src` put the file in that block, and any other word names a block
    // to wrap it in.  A `::` location is not part of the name, and an
    // unquoted name is not mistaken for a block.
    assert_eq!(
        org_includes(
            "#+include: \"chapter.inc\"\n#+INCLUDE: chapter.inc example\n#+include: \"a.org\" :lines \"5-10\" src emacs-lisp\n#+include: \"b.org\" :minlevel 2\n#+include: \"chapter.org::*Intro\"\n#+include: chapter.org::#custom-id\n#+include: \"sample.txt\" sidebar\n#+include: example\n#+include: \"two words.org\" export texinfo\n#+include: \"c.org\" :only-contents\n#+setupfile: \"setup.inc\"\n"
        ),
        [
            include("chapter.inc", true),
            include("chapter.inc", false),
            include("a.org", false),
            include("b.org", true),
            include("chapter.org", true),
            include("chapter.org", true),
            include("sample.txt", false),
            include("example", true),
            include("two words.org", false),
            include("c.org", true),
            include("setup.inc", true),
        ]
    );
    assert_eq!(
        first_argument("\"two words.org\" minlevel=1"),
        "two words.org"
    );

    // The stamp writes a reference as the same reference reads back.
    for reference in [
        Reference::Include("a.texi".to_owned()),
        Reference::VerbatimInclude("b.txt".to_owned()),
        Reference::ImageText("c.txt".to_owned()),
    ] {
        let line = reference.stamp_line();
        assert_eq!(
            Reference::from_stamp(&line["export ".len()..]),
            Some(reference)
        );
    }
    assert_eq!(Reference::from_stamp("include "), None);
    assert_eq!(Reference::from_stamp("chapter a.texi"), None);
}

/// The stage must never open a frame.  An editor started without batch
/// mode sits in the event loop, and the build never returns.
#[test]
fn the_editor_always_runs_in_batch_mode() {
    let args: Vec<_> = editor_command(
        Path::new("neomacs"),
        Path::new("runtime"),
        Path::new("docs"),
    )
    .get_args()
    .map(|arg| arg.to_string_lossy().into_owned())
    .collect();
    assert_eq!(args, ["--batch", "-Q"]);
}

/// GNU's rule sets `load-prefer-newer` before it loads the exporter
/// (doc/misc/Makefile.in:243), so the editor takes the newer of its `.el`
/// and `.elc`: the source the record of an exported manual names.
#[test]
fn the_export_loads_the_newer_exporter_source() {
    let fixture = Fixture::new();
    let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
    let args: Vec<_> = export_command(
        Path::new("neomacs"),
        fixture.repo(),
        &fixture.docs(),
        &fixture.repo().join("generated"),
        &manuals,
    )
    .get_args()
    .map(|arg| arg.to_string_lossy().into_owned())
    .collect();
    let position = |argument: &str| {
        args.iter()
            .position(|arg| arg == argument)
            .unwrap_or_else(|| panic!("{argument} is not passed: {args:?}"))
    };
    assert!(position("(setq load-prefer-newer t)") < position("ox-texinfo"));
}

#[cfg(unix)]
#[test]
fn a_failing_editor_report_its_diagnostic() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let editor = fixture.repo().join("failing-editor");
    put(
        &editor,
        "#!/bin/sh\nprintf 'stand-in editor: %s\\n' \"$1\" >&2\nexit 3\n",
    );
    let mut permissions = fs::metadata(&editor).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&editor, permissions).unwrap();

    let error = editor_version(&editor, fixture.repo(), &fixture.docs())
        .unwrap_err()
        .to_string();
    assert!(error.contains("stand-in editor: --batch"), "{error}");
}

#[test]
fn without_a_published_set_every_manual_is_compiled() {
    let fixture = Fixture::new();
    let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["a", "b", "org"]);
    assert!(!plan.compared);
    assert!(plan.exports_org());
    let repo = fixture.repo();
    for key in ["docs/misc/a.texi", "docs/misc/hierarchy.txt", EMACSVER] {
        assert!(
            keys(&plan, repo, "a").contains(key),
            "{key} is not recorded"
        );
    }
    for key in [ORG_EXPORTER, ORG_VERSION_SOURCE] {
        assert!(
            keys(&plan, repo, "org").contains(key),
            "{key} is not recorded"
        );
    }
}

#[test]
fn an_unchanged_tree_recompiles_nothing() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert!(plan.is_noop());
    assert_eq!(
        plan.freshness,
        [Freshness::Current, Freshness::Current, Freshness::Current]
    );
    assert!(!plan.exports_org());
}

#[test]
fn bootstrap_clean_compiles_every_manual_of_a_published_set() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["a", "b", "org"]);
    assert!(plan.exports_org());
    fixture.publish(&mut plan, "31.1");
    assert!(
        fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .is_noop()
    );
}

#[test]
fn only_the_manuals_whose_prerequisites_changed_are_recompiled() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let misc = docs.join("misc");

    put(
        &misc.join("b.texi"),
        &B_TEXI.replace("@top B", "@top B, edited"),
    );
    let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["b"]);
    assert_eq!(plan.reasons[&1], "docs/misc/b.texi changed");
    assert!(!plan.exports_org());
    fixture.publish(&mut plan, "31.1");
    assert!(
        fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .is_noop()
    );

    // Reached through nested.texi.
    put(&misc.join("deep.texi"), "Deep, edited.\n");
    assert_eq!(
        fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
        ["a"]
    );

    // GNU's general rule gives it to every manual in docs/misc.
    put(&misc.join("doclicense.texi"), "License, edited.\n");
    assert_eq!(
        fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
        ["a", "b", "org"]
    );
}

#[test]
fn a_new_editor_version_is_a_changed_emacsver_file() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.2"));
    assert_eq!(fixture.recompiled(&plan), ["a"]);
    assert_eq!(plan.reasons[&0], "emacsver.texi (emacs-version) changed");
}

#[test]
fn without_the_editor_version_emacsver_manuals_are_left_unverified() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
    let plan = fixture.plan(&manuals, InfoSelection::Stale, None);
    assert_eq!(
        plan.freshness,
        [
            Freshness::Unverified,
            Freshness::Current,
            Freshness::Current
        ]
    );
    assert_eq!(plan.unverified(), 1);
    assert!(plan.is_noop());
    assert!(
        recorded(&plan, "a")
            .inputs
            .iter()
            .all(|(input, _)| *input != Input::EmacsVersion)
    );
}

#[test]
fn a_manual_is_recompiled_when_its_prerequisite_or_published_file_is_missing() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();

    // `optional.texi` was absent when `b` was published.
    put(&docs.join("misc/optional.texi"), "Optional.\n");
    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["b"]);
    assert_eq!(plan.reasons[&1], "docs/misc/optional.texi changed");
    fs::remove_file(docs.join("misc/optional.texi")).unwrap();

    fs::remove_file(fixture.output().join("a.info")).unwrap();
    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["a"]);
    assert_eq!(plan.reasons[&0], "a.info is not published");
}

/// A manual is compared with its own prerequisites.  Two manuals can
/// record the same file, and then a digest that matches for one of them
/// says nothing about the other.
#[test]
fn an_include_that_now_resolves_to_another_file_recompiles_its_manual() {
    let fixture = Fixture::new();
    let docs = fixture.docs();
    put(
        &docs.join("emacs/emacs.texi"),
        "\\input texinfo\n@setfilename emacs.info\n@dircategory Fixture\n@direntry\n* Emacs: (emacs). Fixture.\n@end direntry\n@node Top\n@top Emacs\n@include deep.texi\n@bye\n",
    );
    put(
        &docs.join("emacs/deep.texi"),
        "Deep, as the Emacs manual has it.\n",
    );
    let manuals = inventory(&docs, "a.info\nemacs.info\n").unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    fixture.publish(&mut plan, "31.1");
    assert!(read(&fixture.output().join("a.info")).contains("Deep."));
    assert!(
        fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .is_noop()
    );

    // `a` reaches docs/misc/deep.texi through nested.texi.  Once that file
    // is gone, makeinfo takes the one on the include path, which the Emacs
    // manual already records with an unchanged digest.
    fs::remove_file(docs.join("misc/deep.texi")).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["a"]);
    assert_eq!(
        plan.reasons[&0],
        "docs/misc/deep.texi is no longer a prerequisite"
    );
    fixture.publish(&mut plan, "31.1");
    assert!(read(&fixture.output().join("a.info")).contains("Deep, as the Emacs manual has it."));
    assert!(
        fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .is_noop()
    );
}

/// The export, not the Org source, decides what an exported manual reads.
#[test]
fn an_exported_manual_records_what_its_texinfo_reads() {
    let fixture = Fixture::new();
    let docs = fixture.docs();
    // Another manual records the same file.
    put(
        &docs.join("misc/a.texi"),
        &A_TEXI.replace("@bye", "@include gpl.texi\n@bye"),
    );
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let stale = || fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));

    // The export includes a file that the Org source does not announce.
    let export = EXPORTED_ORG.replace(
        "@include doclicense.texi",
        "@include doclicense.texi\n@include gpl.texi",
    );
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    fixture.publish_export(&mut plan, "31.1", &export).unwrap();
    let org_keys = keys(&plan, fixture.repo(), "org");
    assert!(
        org_keys.contains("docs/emacs/gpl.texi"),
        "org does not read gpl.texi: {org_keys:?}"
    );
    assert_eq!(
        recorded(&plan, "org").exports,
        [
            Reference::Include("doclicense.texi".to_owned()),
            Reference::Include("gpl.texi".to_owned())
        ]
    );
    assert!(stale().is_noop());

    // So a change to it reaches the exported manual, and only the manuals
    // that read it.
    put(
        &docs.join("emacs/gpl.texi"),
        "General Public License, edited.\n",
    );
    let mut plan = stale();
    assert_eq!(fixture.recompiled(&plan), ["a", "org"]);
    assert!(plan.exports_org());
    fixture.publish(&mut plan, "31.1");
    assert!(stale().is_noop());
}

#[test]
fn cyclic_includes_are_expanded_once() {
    let fixture = Fixture::new();
    put(
        &fixture.docs().join("misc/deep.texi"),
        "Deep.\n@include nested.texi\n@include deep.texi\n",
    );
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    let a = keys(&plan, fixture.repo(), "a");
    for key in ["docs/misc/deep.texi", "docs/misc/nested.texi"] {
        assert!(a.contains(key), "{key} is not a prerequisite of a");
    }
    assert_eq!(
        recorded(&plan, "a").inputs.len(),
        a.len(),
        "a prerequisite is recorded twice"
    );
}

#[test]
fn a_verbatim_include_is_recorded_without_being_read_for_directives() {
    let fixture = Fixture::new();
    let misc = fixture.docs().join("misc");
    // Text makeinfo inserts as it is, which happens to look like a
    // directive naming a directory.
    put(&misc.join("sample.txt"), "@include examples\n");
    fs::create_dir(misc.join("examples")).unwrap();
    put(
        &misc.join("a.texi"),
        &A_TEXI.replace("@bye", "@verbatiminclude sample.txt\n@bye"),
    );
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    let a = keys(&plan, fixture.repo(), "a");
    assert!(a.contains("docs/misc/sample.txt"), "{a:?}");
    // What the inserted text says is not a directive: the directory it
    // names is not a prerequisite.
    assert!(!a.contains("docs/misc/examples"), "{a:?}");
    fixture.publish(&mut plan, "31.1");
    assert!(read(&fixture.output().join("a.info")).contains("@include examples"));

    // The inserted text is still a prerequisite.
    put(&misc.join("sample.txt"), "@include examples, edited\n");
    assert_eq!(
        fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
        ["a"]
    );
}

/// makeinfo resolves `@include @value{chapter}`; the planner cannot.
#[test]
fn an_include_the_planner_cannot_resolve_keeps_its_manual_stale() {
    let fixture = Fixture::new();
    put(
        &fixture.docs().join("misc/a.texi"),
        &A_TEXI.replace(
            "@include nested.texi",
            "@set chapter nested.texi\n@include @value{chapter}",
        ),
    );
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    fixture.publish(&mut plan, "31.1");

    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["a"]);
    assert_eq!(
        plan.reasons[&0],
        "includes @value{chapter}, which the planner cannot resolve"
    );
    assert!(!fixture.stamp().contains("@value"));
}

/// texi2any resolves `@verbatiminclude @value{sample}` too.
#[test]
fn a_verbatim_include_the_planner_cannot_resolve_keeps_its_manual_stale() {
    let fixture = Fixture::new();
    put(
        &fixture.docs().join("misc/a.texi"),
        &A_TEXI.replace(
            "@bye",
            "@set sample nested.texi\n@verbatiminclude @value{sample}\n@bye",
        ),
    );
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    fixture.publish(&mut plan, "31.1");

    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["a"]);
    assert_eq!(
        plan.reasons[&0],
        "includes @value{sample}, which the planner cannot resolve"
    );
    assert!(!fixture.stamp().contains("@value"));
}

#[test]
fn a_published_file_that_is_missing_or_changed_is_published_again() {
    let fixture = Fixture::new();
    let docs = fixture.docs();
    let mut manuals = inventory(&docs, INVENTORY).unwrap();
    manuals[0].assets.push(docs.join("misc/hierarchy.txt"));
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    fixture.publish(&mut plan, "31.1");
    let asset = fixture.output().join("hierarchy.txt");
    assert_eq!(read(&asset), "hierarchy as text\n");
    let plan = || fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    let republish = || {
        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        fixture.publish(&mut plan, "31.1");
        assert!(
            fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .is_noop()
        );
    };

    fs::remove_file(&asset).unwrap();
    let stale = plan();
    assert_eq!(fixture.recompiled(&stale), ["a"]);
    assert_eq!(stale.reasons[&0], "hierarchy.txt is not published");
    republish();

    let published = fixture.output().join("a.info");
    let original = read(&published);
    put(
        &published,
        &format!("{original}changed after publication\n"),
    );
    let stale = plan();
    assert_eq!(fixture.recompiled(&stale), ["a"]);
    assert_eq!(
        stale.reasons[&0],
        "a.info was changed after it was published"
    );
    republish();
    assert_eq!(read(&published), original);

    put(&published, "");
    let stale = plan();
    assert_eq!(stale.reasons[&0], "a.info is not published");
    republish();

    // The index alone, without a compilation.
    put(&fixture.output().join("dir"), "damaged index\n");
    let stale = plan();
    assert!(fixture.recompiled(&stale).is_empty());
    assert!(stale.index_stale);
    republish();
    assert!(read(&fixture.output().join("dir")).contains("A: (a)"));
}

#[cfg(unix)]
#[test]
fn a_symlinked_manual_is_published_again_as_a_file() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
    let link = fixture.output().join("b.info");
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(fixture.output().join("a.info"), &link).unwrap();

    let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["b"]);
    assert_eq!(plan.reasons[&1], "b.info is not published");
    fixture.publish(&mut plan, "31.1");
    assert!(fs::symlink_metadata(&link).unwrap().is_file());
    assert!(
        fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .is_noop()
    );
}

/// The stamp must describe what the published manuals were built from.
#[test]
fn prerequisites_changed_after_planning_are_not_published() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let before = read(&fixture.output().join("b.info"));
    let stamp = fixture.stamp();

    put(
        &docs.join("misc/b.texi"),
        &B_TEXI.replace("@top B", "@top B, edited"),
    );
    let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["b"]);

    // A prerequisite of a manual the plan keeps changes before the set
    // is published.
    put(
        &docs.join("misc/deep.texi"),
        "Deep, edited during the build.\n",
    );
    let error = fixture
        .publish_export(&mut plan, "31.1", EXPORTED_ORG)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "docs/misc/deep.texi changed while the Info manuals were built; nothing was published"
        ),
        "{error}"
    );
    assert_eq!(read(&fixture.output().join("b.info")), before);
    assert_eq!(fixture.stamp(), stamp);

    // The next build sees both changes.
    assert_eq!(
        fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
        ["a", "b"]
    );
}

/// The plan verifies a kept manual when it runs; the publish copies it
/// later.
#[test]
fn a_kept_manual_changed_after_planning_is_not_published() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let stamp = fixture.stamp();

    put(
        &docs.join("misc/b.texi"),
        &B_TEXI.replace("@top B", "@top B, edited"),
    );
    let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["b"]);

    let a = fixture.output().join("a.info");
    put(&a, &format!("{}\n", read(&a)));
    let error = fixture
        .publish_export(&mut plan, "31.1", EXPORTED_ORG)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "a.info: a.info changed while the Info manuals were built; nothing was published"
        ),
        "{error}"
    );
    assert_eq!(fixture.stamp(), stamp);

    // The next build sees both.
    assert_eq!(
        fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
        ["a", "b"]
    );
}

/// The editor reads the Org source during the export, which is after the
/// plan and before the export's references are recorded.
#[test]
fn an_org_source_edited_after_planning_is_not_published() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let before = read(&fixture.output().join("org.info"));
    let stamp = fixture.stamp();

    put(&docs.join("misc/org-setup.org"), "#+options: toc:t\n");
    let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["org"]);

    // The export stands for what the editor wrote before this edit.
    put(
        &docs.join("misc/org.org"),
        &ORG.replace("Hello", "Hello, saved during the export"),
    );
    let error = fixture
        .publish_export(&mut plan, "31.1", EXPORTED_ORG)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "org.info: docs/misc/org.org changed while the Info manuals were built; nothing was published"
        ),
        "{error}"
    );
    assert_eq!(read(&fixture.output().join("org.info")), before);
    assert_eq!(fixture.stamp(), stamp);
}

/// Two manuals can record one file with different digests: one as planned,
/// one from an export recorded after an edit.  Both are compared.
#[test]
fn every_recorded_digest_is_compared_before_publication() {
    let fixture = Fixture::new();
    let docs = fixture.docs();
    put(
        &docs.join("misc/z.texi"),
        "\\input texinfo\n@setfilename z.info\n@dircategory Fixture\n@direntry\n* Z: (z). Manual Z.\n@end direntry\n@node Top\n@top Z\n@include gpl.texi\n@bye\n",
    );
    let manuals = inventory(&docs, "org.info\nz.info\n").unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));

    put(
        &docs.join("emacs/gpl.texi"),
        "General Public License, edited during the build.\n",
    );
    let export = EXPORTED_ORG.replace(
        "@include doclicense.texi",
        "@include doclicense.texi\n@include gpl.texi",
    );
    let error = fixture
        .publish_export(&mut plan, "31.1", &export)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "z.info: docs/emacs/gpl.texi changed while the Info manuals were built; nothing was published"
        ),
        "{error}"
    );
    assert!(!fixture.output().exists());
}

/// Which file an include resolves to depends on what is in the tree.
#[test]
fn an_include_that_resolves_differently_after_planning_is_not_published() {
    let fixture = Fixture::new();
    let docs = fixture.docs();
    put(
        &docs.join("emacs/extra.texi"),
        "Extra, as the Emacs directory has it.\n",
    );
    put(
        &docs.join("misc/a.texi"),
        &A_TEXI.replace("@bye", "@include extra.texi\n@bye"),
    );
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    assert!(keys(&plan, fixture.repo(), "a").contains("docs/emacs/extra.texi"));

    // A file that now comes first on the include path.
    put(
        &docs.join("misc/extra.texi"),
        "Extra, in the manual's own directory.\n",
    );
    let error = fixture
        .publish_export(&mut plan, "31.1", EXPORTED_ORG)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "a.info: docs/emacs/extra.texi changed while the Info manuals were built; nothing was published"
        ),
        "{error}"
    );
    assert!(!fixture.output().exists());
}

#[test]
fn a_stamp_without_the_version_entry_does_not_verify_its_manual() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
    let version_line = fixture
        .stamp()
        .lines()
        .find(|line| line.ends_with(EMACSVER))
        .unwrap()
        .to_owned();
    let text = fixture
        .stamp()
        .lines()
        .filter(|line| *line != version_line)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(fixture.output().join(INPUTS), &text).unwrap();

    // Without a version to compare, the entry itself is still missing.
    let plan = fixture.plan(&manuals, InfoSelection::Stale, None);
    assert_eq!(fixture.recompiled(&plan), ["a"]);
    assert_eq!(
        plan.reasons[&0],
        "emacsver.texi (emacs-version) is a new prerequisite"
    );
}

#[cfg(unix)]
#[test]
fn a_symlinked_stamp_or_manifest_is_not_trusted() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
    let kept = fixture.repo().join("kept");
    for name in [MANIFEST, INPUTS] {
        let path = fixture.output().join(name);
        fs::rename(&path, &kept).unwrap();
        std::os::unix::fs::symlink(&kept, &path).unwrap();

        assert!(
            !fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .compared,
            "{name} was followed"
        );
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish(&mut plan, "31.1");
        assert!(fs::symlink_metadata(&path).unwrap().is_file());
        fs::remove_file(&kept).unwrap();
    }
}

#[test]
fn a_dry_run_reports_each_repair_and_what_it_cannot_verify() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let binary = Path::new("neomacs");
    let describe =
        |selection| dry_run_description(&fixture.plan(&manuals, selection, None), binary);
    let cannot_query = "whose value --dry-run does not query";

    assert_eq!(
        describe(InfoSelection::Stale),
        [format!(
            "  INFO  3 manuals and info/dir are up to date; 1 include emacsver.texi, {cannot_query}"
        )]
    );
    assert_eq!(
        describe(InfoSelection::All),
        ["  export Org manuals with neomacs; compile 3 unsplit manuals with makeinfo/install-info"]
    );

    // Repairs that compile nothing.  What would be kept unverified is
    // still said.
    fs::remove_file(fixture.output().join("dir")).unwrap();
    put(&fixture.output().join("notes.info"), "stray");
    assert_eq!(
        describe(InfoSelection::Stale),
        [
            "  INFO  regenerate the directory index".to_owned(),
            "  INFO  remove notes.info from the published set".to_owned(),
            format!(
                "  INFO  1 of the manuals that would be kept include emacsver.texi, {cannot_query}"
            ),
        ]
    );

    // What would be kept is said separately from what would be compiled.
    put(
        &docs.join("misc/b.texi"),
        &B_TEXI.replace("@top B", "@top B, edited"),
    );
    assert_eq!(
        describe(InfoSelection::Stale),
        [
            "  compile 1 unsplit manuals with makeinfo/install-info".to_owned(),
            "  INFO  regenerate the directory index".to_owned(),
            "  INFO  remove notes.info from the published set".to_owned(),
            format!(
                "  INFO  1 of the manuals that would be kept include emacsver.texi, {cannot_query}"
            ),
        ]
    );
}

#[test]
fn an_org_include_is_followed_by_its_mode() {
    let fixture = Fixture::new();
    let misc = fixture.docs().join("misc");
    put(&misc.join("chapter.inc"), "#+include: \"details.org\"\n");
    put(&misc.join("details.org"), "Details.\n");
    put(&misc.join("literal.org"), "#+include: \"elsewhere.org\"\n");
    put(&misc.join("elsewhere.org"), "Elsewhere.\n");
    // An include is Org content whatever the file is called, unless it
    // names a block type.
    put(
        &misc.join("org.org"),
        &format!("{ORG}#+include: \"chapter.inc\"\n#+include: \"literal.org\" example\n"),
    );
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    let org = keys(&plan, fixture.repo(), "org");
    for key in [
        "docs/misc/chapter.inc",
        "docs/misc/details.org",
        "docs/misc/literal.org",
    ] {
        assert!(
            org.contains(key),
            "{key} is not a prerequisite of org: {org:?}"
        );
    }
    // Inserted into the block, so not read for more.
    assert!(!org.contains("docs/misc/elsewhere.org"), "{org:?}");
}

#[test]
fn an_org_include_names_its_file_without_its_selector() {
    let fixture = Fixture::new();
    let misc = fixture.docs().join("misc");
    put(
        &misc.join("chapter.org"),
        "* Intro\n#+include: \"details.org\"\n",
    );
    put(&misc.join("details.org"), "Details.\n");
    put(
        &misc.join("org.org"),
        &format!("{ORG}#+include: \"chapter.org::*Intro\"\n"),
    );
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    fixture.publish(&mut plan, "31.1");
    let org = keys(&plan, fixture.repo(), "org");
    for key in ["docs/misc/chapter.org", "docs/misc/details.org"] {
        assert!(
            org.contains(key),
            "{key} is not a prerequisite of org: {org:?}"
        );
    }

    // A change inside the selected part of the file.
    put(&misc.join("details.org"), "Details, edited.\n");
    assert_eq!(
        fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
        ["org"]
    );
}

#[test]
fn an_exported_manual_follows_its_org_sources_and_the_exporter() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let stale = || fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));

    put(
        &docs.join("misc/org.org"),
        &ORG.replace("Hello", "Hello, edited"),
    );
    let mut plan = stale();
    assert_eq!(fixture.recompiled(&plan), ["org"]);
    assert_eq!(plan.reasons[&2], "docs/misc/org.org changed");
    assert!(plan.exports_org());
    fixture.publish(&mut plan, "31.1");

    // doc/misc/Makefile.in:261-265.
    put(&docs.join("misc/org-setup.org"), "#+options: toc:t\n");
    let mut plan = stale();
    assert_eq!(fixture.recompiled(&plan), ["org"]);
    assert_eq!(plan.reasons[&2], "docs/misc/org-setup.org changed");
    fixture.publish(&mut plan, "31.1");

    // doc/misc/Makefile.in:250.
    put(
        &fixture.repo().join(ORG_EXPORTER),
        ";; ox-texinfo, edited\n",
    );
    let mut plan = stale();
    assert_eq!(fixture.recompiled(&plan), ["org"]);
    assert_eq!(plan.reasons[&2], "lisp/org/ox-texinfo.el changed");
    assert!(plan.exports_org());
    fixture.publish(&mut plan, "31.1");

    // The `version` macro of the setup file reads it at export time.
    put(
        &fixture.repo().join(ORG_VERSION_SOURCE),
        ";; Version: 9.9\n",
    );
    let plan = stale();
    assert_eq!(fixture.recompiled(&plan), ["org"]);
    assert_eq!(plan.reasons[&2], "lisp/org/org.el changed");
}

/// The template is read again to write the file makeinfo compiles from.
#[test]
fn a_version_file_edited_after_planning_is_not_published() {
    let fixture = Fixture::new();
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    let generated = fixture.repo().join("generated");
    put(
        &generated.join("emacsver.texi"),
        "@set EMACSVER 31.1, edited during the build\n",
    );
    put(&generated.join("org.texi"), EXPORTED_ORG);
    record_exports(&mut plan, &generated, fixture.tree(), "31.1").unwrap();

    let error = compile_and_publish(
        &manuals,
        &generated,
        &fixture.repo().join("stage"),
        &fixture.output(),
        &plan,
        &fixture.publication("31.1"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains(
            "emacsver.texi changed while the Info manuals were built; nothing was published"
        ),
        "{error}"
    );
    assert!(!fixture.output().exists());
}

/// A prerequisite that cannot be read must not stop the plan: the
/// reference of an export that is already obsolete is walked before the
/// next export runs, and that would never run.  What makeinfo makes of
/// the file is makeinfo's: it reads nothing from a directory.
#[test]
fn an_unreadable_prerequisite_does_not_stop_planning() {
    let fixture = Fixture::new();
    let misc = fixture.docs().join("misc");
    put(&misc.join("old.texi"), "Old.\n");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let export = EXPORTED_ORG.replace(
        "@include doclicense.texi",
        "@include doclicense.texi\n@include old.texi",
    );
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    fixture.publish_export(&mut plan, "31.1", &export).unwrap();

    // The next export does not read the file; the last one did.
    fs::remove_file(misc.join("old.texi")).unwrap();
    fs::create_dir(misc.join("old.texi")).unwrap();
    put(
        &misc.join("org.org"),
        &ORG.replace("Hello", "Hello, edited"),
    );
    let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["org"]);
    fixture.publish(&mut plan, "31.1");
    assert!(
        fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .is_noop()
    );

    // A manual that does read such a file is planned as well.  makeinfo
    // reads nothing from the directory, so the manual is published as
    // makeinfo made it, and the record says what the tree held.
    fs::remove_file(misc.join("deep.texi")).unwrap();
    fs::create_dir(misc.join("deep.texi")).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["a"]);
    assert_eq!(plan.reasons[&0], "docs/misc/deep.texi changed");
    fixture.publish(&mut plan, "31.1");
    assert!(!read(&fixture.output().join("a.info")).contains("Deep."));
    assert!(
        fixture
            .stamp()
            .contains(&format!("input {UNREADABLE}  docs/misc/deep.texi"))
    );
    assert!(
        fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .is_noop()
    );
}

#[cfg(unix)]
#[test]
fn a_symlinked_info_directory_is_not_trusted() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let output = fixture.output();
    let kept = fixture.repo().join("kept");
    fs::rename(&output, &kept).unwrap();
    std::os::unix::fs::symlink(&kept, &output).unwrap();

    assert!(
        !fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .compared
    );
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    fixture.publish(&mut plan, "31.1");
    let published = fs::symlink_metadata(&output).unwrap();
    assert!(published.is_dir());
    assert!(!published.file_type().is_symlink());
}

#[test]
fn raw_texinfo_blocks_are_not_read_for_directives() {
    let fixture = Fixture::new();
    put(
        &fixture.docs().join("misc/a.texi"),
        &A_TEXI.replace(
            "@bye",
            "@verbatim\n@include .\n@end verbatim\n@ignore\n@include never-read.texi\n@end ignore\n@bye",
        ),
    );
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    let a = keys(&plan, fixture.repo(), "a");
    assert!(!a.contains("docs/misc"), "a reads its own directory: {a:?}");
    assert!(!a.contains("docs/misc/never-read.texi"), "{a:?}");
    fixture.publish(&mut plan, "31.1");
    assert!(read(&fixture.output().join("a.info")).contains("@include ."));
    assert!(
        fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .is_noop()
    );
}

/// A file an export generates exists only while a build runs, and comes
/// first on the include path then.
#[test]
fn a_manual_that_reads_an_exported_texinfo_is_always_compiled() {
    let fixture = Fixture::new();
    let docs = fixture.docs();
    put(
        &docs.join("misc/a.texi"),
        &A_TEXI.replace("@bye", "@verbatiminclude org.texi\n@bye"),
    );
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    fixture.publish(&mut plan, "31.1");

    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["a"]);
    assert_eq!(
        plan.reasons[&0],
        "reads org.texi, which an export generates"
    );
    assert!(plan.needs_export());
    assert!(!plan.exports_org());
    // So the export runs for it, and makeinfo finds the file.
    let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    fixture.publish(&mut plan, "31.1");
}

/// The export runs on the runtime, whose Lisp tree is the one the editor
/// loads the exporter from.
#[test]
fn the_exporter_is_recorded_from_the_runtime_root() {
    let fixture = Fixture::new();
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let runtime = fixture.repo().join("runtime");
    put(
        &runtime.join(ORG_EXPORTER),
        ";; ox-texinfo, as the runtime has it\n",
    );
    let tree = Tree {
        docs: &docs,
        repo: fixture.repo(),
        runtime: &runtime,
        home: Some(&fixture.home),
    };
    let output = runtime.join("info");
    let mut first = plan(&manuals, tree, &output, InfoSelection::All, Some("31.1")).unwrap();
    let generated = fixture.repo().join("generated");
    put(&generated.join("emacsver.texi"), "@set EMACSVER 31.1\n");
    put(&generated.join("org.texi"), EXPORTED_ORG);
    record_exports(&mut first, &generated, tree, "31.1").unwrap();
    compile_and_publish(
        &manuals,
        &generated,
        &fixture.repo().join("stage"),
        &output,
        &first,
        &Publication {
            tree,
            version: "31.1",
            tools: host_tools().unwrap(),
        },
    )
    .unwrap();

    // The repository's copy is not the one this export loads.
    put(
        &fixture.repo().join(ORG_EXPORTER),
        ";; ox-texinfo, edited in the repository\n",
    );
    assert!(
        plan(&manuals, tree, &output, InfoSelection::Stale, Some("31.1"))
            .unwrap()
            .is_noop()
    );

    put(
        &runtime.join(ORG_EXPORTER),
        ";; ox-texinfo, edited in the runtime\n",
    );
    let stale = plan(&manuals, tree, &output, InfoSelection::Stale, Some("31.1")).unwrap();
    assert_eq!(fixture.recompiled(&stale), ["org"]);
    assert_eq!(stale.reasons[&2], "runtime/lisp/org/ox-texinfo.el changed");
}

/// A file can be included as a block and as Org content.  Recording it
/// for the block must not keep its own includes from being read, in
/// either order.
#[test]
fn an_org_file_read_both_ways_is_followed() {
    let fixture = Fixture::new();
    let misc = fixture.docs().join("misc");
    put(&misc.join("chapter.org"), "#+include: \"details.org\"\n");
    put(&misc.join("details.org"), "Details.\n");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let prerequisites = |includes: &str| {
        put(&misc.join("org.org"), &format!("{ORG}{includes}"));
        let plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        keys(&plan, fixture.repo(), "org")
    };

    for includes in [
        "#+include: \"chapter.org\" example\n#+include: \"chapter.org\"\n",
        "#+include: \"chapter.org\"\n#+include: \"chapter.org\" example\n",
    ] {
        let org = prerequisites(includes);
        assert!(
            org.contains("docs/misc/details.org"),
            "{includes:?}: {org:?}"
        );
    }

    // Included only as a block, it is hashed and not expanded.
    let org = prerequisites("#+include: \"chapter.org\" example\n");
    assert!(org.contains("docs/misc/chapter.org"), "{org:?}");
    assert!(!org.contains("docs/misc/details.org"), "{org:?}");
}

#[test]
fn a_home_relative_org_include_is_read_from_the_home_directory() {
    let fixture = Fixture::new();
    put(&fixture.home.join("chapter.org"), "* Chapter\n");
    put(
        &fixture.docs().join("misc/org.org"),
        &format!("{ORG}#+include: \"~/chapter.org\"\n"),
    );
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    let org = keys(&plan, fixture.repo(), "org");
    assert!(org.contains("home/chapter.org"), "{org:?}");

    // The exporter substitutes environment variables in a name, which
    // the planner cannot follow.
    put(
        &fixture.docs().join("misc/org.org"),
        &format!("{ORG}#+include: \"$MANUAL/chapter.org\"\n"),
    );
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    fixture.publish(&mut plan, "31.1");
    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["org"]);
    assert_eq!(
        plan.reasons[&2],
        "includes $MANUAL/chapter.org, which the planner cannot resolve"
    );
}

/// `expand-file-name` removes `missing/..` although `missing` is not in
/// the tree, under `~` as elsewhere.  A path read as it is written would
/// be found absent.
#[test]
fn an_org_include_path_is_simplified_without_looking_at_the_tree() {
    let fixture = Fixture::new();
    let misc = fixture.docs().join("misc");
    put(&misc.join("chapter.org"), "* Chapter\n");
    put(&misc.join("again.org"), "Again.\n");
    put(&fixture.home.join("second.org"), "* Second\n");
    put(
        &misc.join("org.org"),
        &format!(
            "{ORG}#+include: \"missing/../chapter.org\"\n#+include: \"././again.org\"\n#+include: \"~/missing/../second.org\"\n"
        ),
    );
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    let org = keys(&plan, fixture.repo(), "org");
    for key in [
        "docs/misc/chapter.org",
        "docs/misc/again.org",
        "home/second.org",
    ] {
        assert!(
            org.contains(key),
            "{key} is not a prerequisite of org: {org:?}"
        );
    }
    assert!(!org.iter().any(|key| key.contains("missing")), "{org:?}");
}

/// A computed name can stand for a file an export generates.  The planner
/// cannot know which, so the export is made to run for that manual.
#[test]
fn a_computed_name_requests_the_export_it_may_read() {
    let fixture = Fixture::new();
    let docs = fixture.docs();
    put(
        &docs.join("misc/a.texi"),
        &A_TEXI.replace(
            "@bye",
            "@set sample org.texi\n@verbatiminclude @value{sample}\n@bye",
        ),
    );
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
    fixture.publish(&mut plan, "31.1");

    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert!(plan.needs_export());
    assert!(!plan.exports_org());
    // The fixture stages an export only when the plan asks for one, as
    // the build does: makeinfo finds the file because the plan did.
    let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    fixture.publish(&mut plan, "31.1");
}

#[test]
fn a_stamp_beside_another_inventory_compiles_every_manual() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    fs::write(fixture.output().join(MANIFEST), "a.info\n").unwrap();
    let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["a", "b", "org"]);
    assert!(!plan.compared);
}

#[test]
fn a_stamp_that_is_missing_or_malformed_compiles_every_manual() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
    let valid = fixture.stamp();
    let digest = "0".repeat(64);
    let rest = valid.lines().skip(1).collect::<Vec<_>>().join("\n");
    let without = |prefix: &str| {
        valid
            .lines()
            .filter(|line| !line.starts_with(prefix))
            .map(String::from)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    };
    let first_input = valid
        .lines()
        .find(|line| line.starts_with("input "))
        .unwrap()
        .to_owned();
    let first_input = first_input.as_str();
    for text in [
        String::new(),
        format!("NEOMACS-INFO-INPUTS v2\n{rest}"),
        // The stamp is per manual; a bare list of digests is not one.
        format!("{INPUTS_HEADER}\n{digest}  docs/misc/a.texi\nindex {digest}\n"),
        without("index "),
        without("output "),
        without("manual org"),
        valid.replace("manual b", "manual a"),
        format!("{INPUTS_HEADER}\nmystery x\n{rest}"),
        valid.replacen(
            first_input,
            &format!("input not-a-digest{}", &first_input["input ".len() + 64..]),
            1,
        ),
        format!("{valid}{first_input}\n"),
        format!("{valid}index {digest}\n"),
    ] {
        fs::write(fixture.output().join(INPUTS), &text).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(
            fixture.recompiled(&plan),
            ["a", "b", "org"],
            "stamp {text:?} was accepted"
        );
        assert!(!plan.compared, "stamp {text:?} was accepted");
    }
    fs::remove_file(fixture.output().join(INPUTS)).unwrap();
    assert!(
        !fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .compared
    );
}

#[test]
fn the_stamp_round_trips_what_each_manual_was_built_from() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();
    let repo = fixture.repo();
    let text = fixture.stamp();
    let published = parse_stamp(&text, &manuals).unwrap();
    assert_eq!(published.manuals.len(), manuals.len());

    // Each block names the file published for its manual, and exactly the
    // prerequisites a plan of the same tree records for it.
    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    for (index, manual) in manuals.iter().enumerate() {
        let block = &published.manuals[&manual.name];
        assert_eq!(
            block.output,
            sha256_hex(&fs::read(fixture.output().join(manual.info_file())).unwrap()),
            "{}",
            manual.name
        );
        let planned: BTreeMap<String, String> = plan.recorded[index]
            .inputs
            .iter()
            .map(|(input, digest)| (input_key(repo, input), digest.clone()))
            .collect();
        assert_eq!(block.inputs, planned, "{}", manual.name);
    }
    assert_eq!(
        published.index,
        sha256_hex(&fs::read(fixture.output().join("dir")).unwrap())
    );
    assert_eq!(
        published.manuals["org"].exports,
        [Reference::Include("doclicense.texi".to_owned())]
    );

    // Fixed order, so a set can be compared by its stamp.
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], INPUTS_HEADER);
    assert_eq!(lines[1], "manual a");
    assert_eq!(
        lines[lines.len() - 1],
        &format!("index {}", published.index)
    );
    assert!(lines.iter().all(|line| !line.is_empty()));
    let mut previous = String::new();
    for line in lines {
        if let Some((_, key)) = line.split_once("input ") {
            let key = key.split_once("  ").unwrap().1;
            assert!(previous.as_str() < key, "{key} follows {previous}");
            previous = key.to_owned();
        }
        if line.starts_with("manual ") {
            previous = String::new();
        }
    }
}

#[test]
fn a_missing_index_or_a_stray_file_republishes_without_recompiling() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();

    put(&fixture.output().join("notes.info"), "stray");
    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert!(fixture.recompiled(&plan).is_empty());
    assert_eq!(plan.foreign, ["notes.info"]);
    assert!(!plan.is_noop());

    fs::remove_file(fixture.output().join("dir")).unwrap();
    let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert!(plan.index_stale);
    assert!(!plan.is_noop());

    // The plan keeps every manual, so no compiler is run.
    let mut publication = fixture.publication("31.1");
    publication.tools.makeinfo = OsString::from("no-such-makeinfo");
    compile_and_publish(
        &manuals,
        &fixture.repo().join("generated"),
        &fixture.repo().join("stage"),
        &fixture.output(),
        &plan,
        &publication,
    )
    .unwrap();
    assert!(file_digest(&fixture.output().join("dir")).is_some());
    assert!(file_digest(&fixture.output().join("a.info")).is_some());
    assert!(!fixture.output().join("notes.info").exists());
    assert!(
        fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .is_noop()
    );
}

#[test]
fn a_partial_publish_carries_current_manuals_over() {
    let fixture = Fixture::new();
    fixture.publish_all("31.1");
    let a = read(&fixture.output().join("a.info"));
    let docs = fixture.docs();
    let manuals = inventory(&docs, INVENTORY).unwrap();

    put(
        &docs.join("misc/b.texi"),
        &B_TEXI.replace("@top B", "@top B, edited"),
    );
    let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
    assert_eq!(fixture.recompiled(&plan), ["b"]);
    fixture.publish(&mut plan, "31.1");

    assert_eq!(read(&fixture.output().join("a.info")), a);
    assert!(read(&fixture.output().join("b.info")).contains("B, edited"));
    assert!(read(&fixture.output().join("dir")).contains("B: (b)"));
    assert_eq!(read(&fixture.output().join(MANIFEST)), INVENTORY);
    assert!(
        fixture
            .plan(&manuals, InfoSelection::Stale, Some("31.1"))
            .is_noop()
    );
}

/// GNU maintains its extra dependencies by hand; the prerequisites here
/// must cover them.  Absent ones are recorded too: `tramp.texi` guards
/// `@include trampinst.texi` with `@ifset installchapter`.  A file appearing
/// for one changes the Info output.  What a raw block only shows is not read.
#[test]
fn prerequisites_cover_the_lists_gnu_maintains_by_hand() {
    let repo = crate::repository_root();
    let docs = repo.join("docs");
    let manuals = inventory(&docs, INFO_FILES).unwrap();
    let mut prerequisites = Prerequisites::new(
        Tree {
            docs: &docs,
            repo: &repo,
            runtime: &repo,
            home: None,
        },
        Some("31.1"),
        &manuals,
    );
    let mut inputs = BTreeMap::new();
    for manual in &manuals {
        inputs.insert(
            manual.name.as_str(),
            prerequisites.inputs(manual, &[]).unwrap(),
        );
    }
    let has = |manual: &str, relative: &str| {
        assert!(
            inputs[manual].contains(&Input::File(repo.join(relative))),
            "{manual} does not read {relative}"
        );
    };

    for name in GNU_EMACSVER_MANUALS {
        assert!(
            inputs[name].contains(&Input::EmacsVersion),
            "{name} includes emacsver.texi"
        );
    }
    // doc/misc/Makefile.in:155: the general rule.
    for manual in &manuals {
        if manual.directory() == docs.join("misc") {
            has(&manual.name, "docs/misc/doclicense.texi");
            has(&manual.name, "docs/emacs/docstyle.texi");
        }
    }
    // doc/misc/Makefile.in:195-197 and 234: the extras.
    has("gnus", "docs/misc/gnus-faq.texi");
    has("semantic", "docs/misc/sem-user.texi");
    has("tramp", "docs/misc/trampver.texi");
    // doc/misc/Makefile.in:250 and 261-265: the exported manuals.
    for name in ["org", "modus-themes"] {
        has(name, &format!("docs/misc/{name}.org"));
        has(name, ORG_EXPORTER);
    }
    has("org", "docs/misc/org-setup.org");
    // Read at export time by org-setup.org's `version` macro, and by that
    // manual only: modus-themes.org defines its versions itself.
    has("org", ORG_VERSION_SOURCE);
    assert!(
        !inputs["modus-themes"].contains(&Input::File(repo.join(ORG_VERSION_SOURCE))),
        "modus-themes reads {}",
        ORG_VERSION_SOURCE
    );
    // What the extras for gnus.info do not name.
    has("gnus", "docs/misc/emacs-mime.texi");
    // The text Info output inserts for the image.
    has("elisp", "docs/lispref/elisp_type_hierarchy.txt");

    let mut absent = BTreeSet::new();
    for input in inputs.values().flatten() {
        // A stamp names a prerequisite by its repository path.
        let key = input_key(&repo, input);
        assert!(!key.starts_with('/'), "{} is outside the repository", key);
        if prerequisites.digest(input).unwrap().as_deref() == Some(ABSENT) {
            absent.insert(key);
        }
    }
    assert_eq!(
        absent,
        BTreeSet::from(["docs/misc/trampinst.texi".to_owned()])
    );
    // The Lisp intro's images sit in `@tex` blocks for the printed
    // figures (emacs-lisp-intro.texi:9581-9584); Info output prints the
    // text figures beside them, so their files are not read.
    assert!(
        !inputs["eintr"].contains(&Input::File(repo.join("docs/lispintro/cons-1.txt"))),
        "eintr does not read cons-1.txt for Info output"
    );
}

#[test]
fn info_generation_handles_includes_version_encoding_and_index() {
    let tools = host_tools().unwrap();
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("fixture.texi");
    fs::write(root.path().join("emacsver.texi"), "@set EMACSVER 31.1\n").unwrap();
    fs::write(
        root.path().join("nested.texi"),
        "Version @value{EMACSVER}: café\n",
    )
    .unwrap();
    fs::write(&source, "\\input texinfo\n@setfilename fixture.info\n@documentencoding UTF-8\n@dircategory Fixture\n@direntry\n* Fixture: (fixture). Test manual.\n@end direntry\n@include emacsver.texi\n@node Top\n@top Fixture\n@include nested.texi\n@bye\n").unwrap();
    let output = root.path().join("info");
    fs::create_dir(&output).unwrap();
    fs::write(output.join("stale.info"), "old output").unwrap();
    let image = root.path().join("fixture.jpg");
    fs::write(&image, "image fixture").unwrap();
    let manuals = [Manual {
        name: "fixture".into(),
        source: ManualSource::Texi(source.clone()),
        assets: vec![image],
    }];
    let tree = Tree {
        docs: root.path(),
        repo: root.path(),
        runtime: root.path(),
        home: None,
    };
    let publication = Publication {
        tree,
        version: "31.1",
        tools,
    };
    let first = plan(&manuals, tree, &output, InfoSelection::All, Some("31.1")).unwrap();
    compile_and_publish(
        &manuals,
        root.path(),
        &root.path().join("stage"),
        &output,
        &first,
        &publication,
    )
    .unwrap();
    let text = read(&output.join("fixture.info"));
    assert!(text.contains("Node: Top"));
    assert!(!output.join("stale.info").exists());
    assert!(text.contains("Version 31.1: café"));
    assert_eq!(read(&output.join("fixture.jpg")), "image fixture");
    assert!(read(&output.join("dir")).contains("Fixture: (fixture)"));
    assert_eq!(read(&output.join(MANIFEST)), "fixture.info\n");
    // The stamp names the on-disk version file the include resolved to,
    // the asset published beside the manual, and the files published.
    let published = parse_stamp(&read(&output.join(INPUTS)), &manuals).unwrap();
    let fixture = &published.manuals["fixture"];
    assert_eq!(
        fixture.output,
        sha256_hex(&fs::read(output.join("fixture.info")).unwrap())
    );
    assert_eq!(
        fixture.assets,
        BTreeMap::from([("fixture.jpg".to_owned(), sha256_hex(b"image fixture"))])
    );
    assert_eq!(
        fixture.inputs,
        BTreeMap::from([
            (
                "emacsver.texi".to_owned(),
                sha256_hex(b"@set EMACSVER 31.1\n")
            ),
            ("fixture.jpg".to_owned(), sha256_hex(b"image fixture")),
            (
                "nested.texi".to_owned(),
                sha256_hex("Version @value{EMACSVER}: café\n".as_bytes())
            ),
            (
                "fixture.texi".to_owned(),
                sha256_hex(&fs::read(&source).unwrap())
            ),
        ])
    );
    assert_eq!(
        published.index,
        sha256_hex(&fs::read(output.join("dir")).unwrap())
    );
    // What was published is what the stamp says it is.
    assert!(
        plan(&manuals, tree, &output, InfoSelection::Stale, Some("31.1"))
            .unwrap()
            .is_noop()
    );
}

#[test]
fn info_failed_compilation_does_not_replace_existing_manuals() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("info");
    fs::create_dir(&old).unwrap();
    fs::write(old.join("elisp.info"), "existing manual").unwrap();
    let source = root.path().join("bad.texi");
    fs::write(&source, "\\input texinfo\n@setfilename bad.info\n@node Top\n@top Bad\n@include nonexistent-file.texi\n@bye\n").unwrap();
    let manuals = [Manual {
        name: "bad".into(),
        source: ManualSource::Texi(source),
        assets: Vec::new(),
    }];
    let tree = Tree {
        docs: root.path(),
        repo: root.path(),
        runtime: root.path(),
        home: None,
    };
    let plan = plan(&manuals, tree, &old, InfoSelection::All, Some("31.1")).unwrap();
    let publication = Publication {
        tree,
        version: "31.1",
        tools: host_tools().unwrap(),
    };
    assert!(
        compile_and_publish(
            &manuals,
            root.path(),
            &root.path().join("stage"),
            &old,
            &plan,
            &publication,
        )
        .is_err()
    );
    assert_eq!(read(&old.join("elisp.info")), "existing manual");
    assert!(!old.join("bad.info").exists());
    assert!(!old.join(INPUTS).exists());
}

#[test]
fn info_failed_publish_restores_previous_directory() {
    let root = tempfile::tempdir().unwrap();
    let old = root.path().join("info");
    fs::create_dir(&old).unwrap();
    fs::write(old.join("elisp.info"), "previous manual").unwrap();
    assert!(publish(&root.path().join("missing-stage"), &old).is_err());
    assert_eq!(read(&old.join("elisp.info")), "previous manual");
}

/// '@' at end of line is the Texinfo @NL command, and CRLF makes it '@\r'.
/// macOS uses /bin/bash 3.2; the script must run there without bash 4.
/// On Windows dev hosts the test runs `bash` from PATH, so it is Git Bash or WSL depending on PATH.
#[test]
fn info_manual_sources_use_lf_line_endings() {
    let repo = crate::repository_root();
    let script = repo.join("scripts/check-info-manual-eol.sh");
    let bash = manual_eol_bash();
    let listed = std::process::Command::new(&bash)
        .arg(&script)
        .arg("--list-entries")
        .current_dir(&repo)
        .output()
        .unwrap_or_else(|error| panic!("run {}: {error}", bash.display()));
    assert!(
        listed.status.success(),
        "--list-entries failed: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let expected = inventory_entry_list(&repo);
    assert_eq!(
        String::from_utf8(listed.stdout).unwrap(),
        expected,
        "check-info-manual-eol.sh --list-entries drifted from inventory()"
    );
    let sources = std::process::Command::new(&bash)
        .arg(&script)
        .arg("--list-sources")
        .current_dir(&repo)
        .output()
        .unwrap_or_else(|error| panic!("run {}: {error}", bash.display()));
    assert!(
        sources.status.success(),
        "--list-sources failed: {}",
        String::from_utf8_lossy(&sources.stderr)
    );
    let source_list = String::from_utf8(sources.stdout).unwrap();
    for manual in inventory(&repo.join("docs"), INFO_FILES).unwrap() {
        for asset in &manual.assets {
            let rel = repo_rel(&repo, asset);
            assert!(
                source_list.lines().any(|line| line == rel),
                "walker omitted inventory asset {rel}"
            );
        }
    }
    let status = std::process::Command::new(&bash)
        .arg(&script)
        .current_dir(&repo)
        .status()
        .unwrap_or_else(|error| panic!("run {}: {error}", bash.display()));
    assert!(
        status.success(),
        "Info manual sources must have git attribute eol=lf ({})",
        script.display()
    );
}

fn manual_eol_bash() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from("/bin/bash")
    } else {
        PathBuf::from("bash")
    }
}

fn repo_rel(repo: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(repo).unwrap_or(path);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// The paths the stage reads a manual from, as `--list-entries` prints
/// them.  `generated` is the private directory `build` exports into.
fn inventory_entry_list(repo: &Path) -> String {
    let mut listed = String::new();
    for manual in inventory(&repo.join("docs"), INFO_FILES).unwrap() {
        let source = match &manual.source {
            ManualSource::Texi(path) => repo_rel(repo, path),
            ManualSource::Org(_) => format!("generated/{}.texi", manual.name),
        };
        listed.push_str(&source);
        listed.push('\n');
    }
    listed
}

#[test]
fn windows_msys2_auto_detects_usr_bin_makeinfo_via_sibling_perl() {
    let scratch = tempfile::tempdir().unwrap();
    let msys = scratch.path().join("msys64");
    let usr_bin = msys.join("usr").join("bin");
    fs::create_dir_all(&usr_bin).unwrap();
    let makeinfo = usr_bin.join("makeinfo");
    let perl = usr_bin.join("perl.exe");
    let install_info = usr_bin.join("install-info.exe");
    fs::write(&makeinfo, b"#!/usr/bin/perl\n").unwrap();
    fs::write(&perl, b"").unwrap();
    fs::write(&install_info, b"").unwrap();

    let empty_path = scratch.path().join("empty-path");
    fs::create_dir_all(&empty_path).unwrap();

    let resolved_makeinfo = resolve_host_tool(
        None,
        "makeinfo",
        scratch.path(),
        Some(empty_path.as_os_str()),
        std::slice::from_ref(&msys),
        true,
    );
    assert_eq!(resolved_makeinfo, makeinfo.as_os_str());

    let resolved_install = resolve_host_tool(
        None,
        "install-info",
        scratch.path(),
        Some(empty_path.as_os_str()),
        std::slice::from_ref(&msys),
        true,
    );
    assert_eq!(resolved_install, install_info.as_os_str());

    let cmd = texinfo_command_for(&resolved_makeinfo, true).unwrap();
    assert_eq!(cmd.get_program(), perl.as_os_str());
    let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
    assert_eq!(args, vec![makeinfo.as_os_str()]);
}

#[test]
fn windows_msys2_prefers_mingw64_bat_and_honors_env_and_path() {
    let scratch = tempfile::tempdir().unwrap();
    let msys = scratch.path().join("msys64");
    let mingw_bin = msys.join("mingw64").join("bin");
    let usr_bin = msys.join("usr").join("bin");
    fs::create_dir_all(&mingw_bin).unwrap();
    fs::create_dir_all(&usr_bin).unwrap();
    let bat = mingw_bin.join("makeinfo.bat");
    let usr_makeinfo = usr_bin.join("makeinfo");
    let usr_perl = usr_bin.join("perl.exe");
    fs::write(&bat, b"@echo off\n").unwrap();
    fs::write(&usr_makeinfo, b"#!/usr/bin/perl\n").unwrap();
    fs::write(&usr_perl, b"").unwrap();

    // mingw64/bin/makeinfo.bat wins over usr/bin/makeinfo and runs directly.
    let empty_path = scratch.path().join("empty-path");
    fs::create_dir_all(&empty_path).unwrap();
    let resolved = resolve_host_tool(
        None,
        "makeinfo",
        scratch.path(),
        Some(empty_path.as_os_str()),
        std::slice::from_ref(&msys),
        true,
    );
    assert_eq!(resolved, bat.as_os_str());
    let cmd = texinfo_command_for(&resolved, true).unwrap();
    assert_eq!(cmd.get_program(), bat.as_os_str());
    assert_eq!(cmd.get_args().count(), 0);

    // Explicit MAKEINFO env var always wins over auto-detection.
    let explicit = resolve_host_tool(
        Some(usr_makeinfo.clone().into_os_string()),
        "makeinfo",
        scratch.path(),
        Some(empty_path.as_os_str()),
        std::slice::from_ref(&msys),
        true,
    );
    assert_eq!(explicit, usr_makeinfo.as_os_str());

    // Existing makeinfo on PATH wins over MSYS2 auto-detection.
    let path_dir = scratch.path().join("on-path");
    fs::create_dir_all(&path_dir).unwrap();
    fs::write(path_dir.join("makeinfo.exe"), b"").unwrap();
    let on_path = resolve_host_tool(
        None,
        "makeinfo",
        scratch.path(),
        Some(path_dir.as_os_str()),
        std::slice::from_ref(&msys),
        true,
    );
    assert_eq!(on_path, OsString::from("makeinfo"));
}
