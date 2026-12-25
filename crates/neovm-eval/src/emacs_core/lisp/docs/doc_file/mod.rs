//! Deterministic `etc/DOC` materializer backed by GNU Emacs 31.1's compiled-in
//! symbol-origin index and docstring tables.
//!
//! GNU Emacs builds `etc/DOC` via `lib-src/make-docfile` with `^_S<object>\n`
//! section markers followed by `^_F<subr>\n<doc>` and `^_V<var>\n<doc>`
//! records (`src/doc.c:543-566`, `lisp/help-fns.el:359-393`). Because Neomacs
//! carries the GNU 31.1 subr and variable docstrings in `subr_docs::gnu_table`
//! and `var_docs::gnu_table`, pairing those tables with the compact
//! `GNU_DOC_SECTIONS` index lets `cargo xtask fresh-build` emit a complete,
//! deterministic `etc/DOC` with zero duplicated docstring text.

use std::borrow::Cow;
use std::cfg_select;
use std::fs;
use std::io;
use std::path::Path;

use rustc_hash::FxHashMap;

use crate::emacs_core::{subr_docs, var_docs};

mod gnu_index;

/// Target host build profile mirrored in GNU Emacs 31.1's `buildobj.h`
/// (`src/Makefile.in:450-472, 673-678`, `src/doc.c:543-552`).
///
/// While `etc/DOC` is intentionally platform-independent and lists all 135
/// `SOME_MACHINE_OBJECTS` + `doc_obj` sections (`src/Makefile.in:658-667`),
/// `build-files` contains only the objects linked for the host target so
/// `help-C-file-name` (`lisp/help-fns.el:377-390`) resolves duplicated symbols
/// such as `file-system-info` and `x-create-frame` to the host's C/ObjC file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocHostPlatform {
    LinuxGtk3,
    MacOsNs,
    WindowsW32,
}

impl DocHostPlatform {
    /// Host platform matching the current compilation target.
    pub const fn current() -> Self {
        cfg_select! {
            target_os = "macos" => Self::MacOsNs,
            windows => Self::WindowsW32,
            _ => Self::LinuxGtk3,
        }
    }

    /// Host object-file list corresponding to GNU Emacs 31.1 `buildobj.h`.
    pub const fn build_files(self) -> &'static [&'static str] {
        match self {
            Self::LinuxGtk3 => LINUX_GTK3_BUILD_FILES,
            Self::MacOsNs => MACOS_NS_BUILD_FILES,
            Self::WindowsW32 => WINDOWS_W32_BUILD_FILES,
        }
    }
}

/// GNU Emacs 31.1 `buildobj.h` for Linux GTK3 (`linux-gtk3` oracle profile).
const LINUX_GTK3_BUILD_FILES: &[&str] = &[
    "dispnew.o",
    "frame.o",
    "scroll.o",
    "xdisp.o",
    "menu.o",
    "xmenu.o",
    "window.o",
    "charset.o",
    "coding.o",
    "category.o",
    "ccl.o",
    "character.o",
    "chartab.o",
    "bidi.o",
    "cm.o",
    "term.o",
    "terminal.o",
    "xfaces.o",
    "xterm.o",
    "xfns.o",
    "xselect.o",
    "xrdb.o",
    "xsmfns.o",
    "xsettings.o",
    "gtkutil.o",
    "emacsgtkfixed.o",
    "dbusbind.o",
    "emacs.o",
    "keyboard.o",
    "macros.o",
    "keymap.o",
    "sysdep.o",
    "bignum.o",
    "buffer.o",
    "filelock.o",
    "insdel.o",
    "marker.o",
    "minibuf.o",
    "fileio.o",
    "dired.o",
    "cmds.o",
    "casetab.o",
    "casefiddle.o",
    "indent.o",
    "search.o",
    "regex-emacs.o",
    "undo.o",
    "alloc.o",
    "pdumper.o",
    "data.o",
    "doc.o",
    "editfns.o",
    "callint.o",
    "eval.o",
    "floatfns.o",
    "fns.o",
    "sort.o",
    "font.o",
    "print.o",
    "lread.o",
    "emacs-module.o",
    "syntax.o",
    "bytecode.o",
    "comp.o",
    "dynlib.o",
    "process.o",
    "gnutls.o",
    "callproc.o",
    "region-cache.o",
    "sound.o",
    "timefns.o",
    "atimer.o",
    "doprnt.o",
    "intervals.o",
    "textprop.o",
    "composite.o",
    "xml.o",
    "lcms.o",
    "inotify.o",
    "profiler.o",
    "decompress.o",
    "thread.o",
    "systhread.o",
    "sqlite.o",
    "treesit.o",
    "itree.o",
    "json.o",
    "xfont.o",
    "ftfont.o",
    "ftcrfont.o",
    "hbfont.o",
    "fontset.o",
    "fringe.o",
    "image.o",
    "textconv.o",
    "xgselect.o",
    "terminfo.o",
];

/// GNU Emacs 31.1 `buildobj.h` for macOS Nextstep (`macos-ns` oracle profile).
const MACOS_NS_BUILD_FILES: &[&str] = &[
    "dispnew.o",
    "frame.o",
    "scroll.o",
    "xdisp.o",
    "menu.o",
    "window.o",
    "charset.o",
    "coding.o",
    "category.o",
    "ccl.o",
    "character.o",
    "chartab.o",
    "bidi.o",
    "cm.o",
    "term.o",
    "terminal.o",
    "xfaces.o",
    "emacs.o",
    "keyboard.o",
    "macros.o",
    "keymap.o",
    "sysdep.o",
    "bignum.o",
    "buffer.o",
    "filelock.o",
    "insdel.o",
    "marker.o",
    "minibuf.o",
    "fileio.o",
    "dired.o",
    "cmds.o",
    "casetab.o",
    "casefiddle.o",
    "indent.o",
    "search.o",
    "regex-emacs.o",
    "undo.o",
    "alloc.o",
    "pdumper.o",
    "data.o",
    "doc.o",
    "editfns.o",
    "callint.o",
    "eval.o",
    "floatfns.o",
    "fns.o",
    "sort.o",
    "font.o",
    "print.o",
    "lread.o",
    "emacs-module.o",
    "syntax.o",
    "bytecode.o",
    "comp.o",
    "dynlib.o",
    "process.o",
    "gnutls.o",
    "callproc.o",
    "region-cache.o",
    "sound.o",
    "timefns.o",
    "atimer.o",
    "doprnt.o",
    "intervals.o",
    "textprop.o",
    "composite.o",
    "xml.o",
    "lcms.o",
    "kqueue.o",
    "profiler.o",
    "decompress.o",
    "thread.o",
    "systhread.o",
    "sqlite.o",
    "treesit.o",
    "itree.o",
    "json.o",
    "fontset.o",
    "fringe.o",
    "image.o",
    "nsterm.o",
    "nsfns.o",
    "nsmenu.o",
    "nsselect.o",
    "nsimage.o",
    "macfont.o",
    "terminfo.o",
];

/// GNU Emacs 31.1 `buildobj.h` for Windows W32 (`windows-w32` oracle profile).
const WINDOWS_W32_BUILD_FILES: &[&str] = &[
    "dispnew.o",
    "frame.o",
    "scroll.o",
    "xdisp.o",
    "menu.o",
    "window.o",
    "charset.o",
    "coding.o",
    "category.o",
    "ccl.o",
    "character.o",
    "chartab.o",
    "bidi.o",
    "cm.o",
    "term.o",
    "terminal.o",
    "xfaces.o",
    "emacs.o",
    "keyboard.o",
    "macros.o",
    "keymap.o",
    "sysdep.o",
    "bignum.o",
    "buffer.o",
    "filelock.o",
    "insdel.o",
    "marker.o",
    "minibuf.o",
    "fileio.o",
    "dired.o",
    "cmds.o",
    "casetab.o",
    "casefiddle.o",
    "indent.o",
    "search.o",
    "regex-emacs.o",
    "undo.o",
    "alloc.o",
    "pdumper.o",
    "data.o",
    "doc.o",
    "editfns.o",
    "callint.o",
    "eval.o",
    "floatfns.o",
    "fns.o",
    "sort.o",
    "font.o",
    "print.o",
    "lread.o",
    "emacs-module.o",
    "syntax.o",
    "bytecode.o",
    "comp.o",
    "dynlib.o",
    "process.o",
    "gnutls.o",
    "callproc.o",
    "region-cache.o",
    "sound.o",
    "timefns.o",
    "atimer.o",
    "doprnt.o",
    "intervals.o",
    "textprop.o",
    "composite.o",
    "xml.o",
    "lcms.o",
    "w32notify.o",
    "profiler.o",
    "decompress.o",
    "thread.o",
    "systhread.o",
    "sqlite.o",
    "treesit.o",
    "itree.o",
    "json.o",
    "w32fns.o",
    "w32menu.o",
    "w32reg.o",
    "w32font.o",
    "w32term.o",
    "w32xfns.o",
    "w32select.o",
    "w32uniscribe.o",
    "w32dwrite.o",
    "w32cygwinx.o",
    "w32.o",
    "w32console.o",
    "w32heap.o",
    "w32image.o",
    "w32inevt.o",
    "w32proc.o",
    "fontset.o",
    "fringe.o",
    "image.o",
];

/// Entry kind inside a GNU `etc/DOC` file (`^_F` vs `^_V`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocEntryKind {
    Function,
    Variable,
}

impl DocEntryKind {
    const fn marker_byte(self) -> u8 {
        match self {
            Self::Function => b'F',
            Self::Variable => b'V',
        }
    }
}

/// One `^_S<object_file>` section from GNU Emacs 31.1's `etc/DOC`.
#[derive(Clone, Copy, Debug)]
pub struct DocSourceSection {
    pub object_file: &'static str,
    pub entries: &'static [(DocEntryKind, &'static str)],
}

/// Outcome of writing `etc/DOC` with byte-preserving mtime hygiene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocFileWriteOutcome {
    Written,
    Unchanged,
}

/// Host GNU `buildobj.h` object-file names for `build-files`
/// (`src/doc.c:543-552`).
pub fn build_files() -> impl Iterator<Item = &'static str> {
    DocHostPlatform::current().build_files().iter().copied()
}

/// Escape control bytes that are delimiters in GNU's `etc/DOC` stream
/// (`lib-src/make-docfile.c:put_char`).
fn push_escaped_doc(out: &mut Vec<u8>, text: &str) {
    for &byte in text.as_bytes() {
        match byte {
            0x01 => out.extend_from_slice(&[0x01, 0x01]),
            0x1f => out.extend_from_slice(&[0x01, b'_']),
            0x00 => out.extend_from_slice(&[0x01, b'0']),
            _ => out.push(byte),
        }
    }
}

/// Materialize the full GNU-format `etc/DOC` byte stream from the compiled-in
/// section index and docstring tables.
pub fn render_etc_doc() -> Vec<u8> {
    let subr_map: FxHashMap<&'static str, &'static str> = subr_docs::gnu_table::GNU_SUBR_DOCS
        .iter()
        .copied()
        .collect();
    let var_map: FxHashMap<&'static str, &'static str> =
        var_docs::gnu_table::GNU_VAR_DOCS.iter().copied().collect();

    let mut out = Vec::with_capacity(1_024 * 1_024);
    for section in gnu_index::GNU_DOC_SECTIONS {
        out.push(0x1f);
        out.push(b'S');
        out.extend_from_slice(section.object_file.as_bytes());
        out.push(b'\n');

        for &(kind, name) in section.entries {
            out.push(0x1f);
            out.push(kind.marker_byte());
            out.extend_from_slice(name.as_bytes());
            out.push(b'\n');
            let doc = match kind {
                DocEntryKind::Function => subr_map.get(name).copied(),
                DocEntryKind::Variable => var_map.get(name).copied(),
            };
            if let Some(text) = doc {
                push_escaped_doc(&mut out, text);
            }
        }
    }
    out
}

/// Write `etc/DOC` to `path`, skipping the write if the existing file already
/// holds identical bytes.
pub fn write_etc_doc_if_changed(path: &Path) -> io::Result<DocFileWriteOutcome> {
    let rendered = render_etc_doc();
    if let Ok(existing) = fs::read(path)
        && existing == rendered
    {
        return Ok(DocFileWriteOutcome::Unchanged);
    }
    let publish_path = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            fs::create_dir_all(parent)?;
            Cow::Borrowed(path)
        }
        Some(_) => Cow::Owned(Path::new(".").join(path)),
        None => Cow::Borrowed(path),
    };
    neomacs_atomic_publish::write_public_atomically(&publish_path, &rendered)?;
    Ok(DocFileWriteOutcome::Written)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mirror `help-C-file-name` (`lisp/help-fns.el:377-390`): find the first
    /// `^_F<sym>\n` or `^_V<sym>\n` entry whose enclosing `^_S<object>` is a
    /// member of `platform.build_files()`.
    fn resolve_c_object<'a>(
        doc_text: &'a str,
        kind: DocEntryKind,
        name: &str,
        platform: DocHostPlatform,
    ) -> Option<&'a str> {
        let needle = format!("\x1f{}{name}\n", kind.marker_byte() as char);
        let host_files = platform.build_files();
        let mut cursor = 0;
        while let Some(rel) = doc_text[cursor..].find(&needle) {
            let match_pos = cursor + rel;
            let section_pos = doc_text[..match_pos].rfind("\x1fS")?;
            let section_end = section_pos + 2 + doc_text[section_pos + 2..].find('\n')?;
            let obj = &doc_text[section_pos + 2..section_end];
            if host_files.contains(&obj) {
                return Some(obj);
            }
            cursor = match_pos + needle.len();
        }
        None
    }

    #[test]
    fn rendered_etc_doc_resolves_host_build_files_per_platform() {
        let bytes = render_etc_doc();
        let text = String::from_utf8_lossy(&bytes);

        // Linux: `dosfns.o`, `nsfns.o`, and `w32fns.o` are excluded from `build-files`,
        // so `file-system-info` resolves to `fileio.o` and `x-create-frame` to `xfns.o`.
        assert!(
            !DocHostPlatform::LinuxGtk3
                .build_files()
                .contains(&"dosfns.o")
        );
        assert!(
            !DocHostPlatform::LinuxGtk3
                .build_files()
                .contains(&"nsfns.o")
        );
        assert!(
            !DocHostPlatform::LinuxGtk3
                .build_files()
                .contains(&"w32fns.o")
        );
        assert_eq!(
            resolve_c_object(
                &text,
                DocEntryKind::Function,
                "car",
                DocHostPlatform::LinuxGtk3
            ),
            Some("data.o")
        );
        assert_eq!(
            resolve_c_object(
                &text,
                DocEntryKind::Function,
                "file-system-info",
                DocHostPlatform::LinuxGtk3
            ),
            Some("fileio.o")
        );
        assert_eq!(
            resolve_c_object(
                &text,
                DocEntryKind::Function,
                "x-create-frame",
                DocHostPlatform::LinuxGtk3
            ),
            Some("xfns.o")
        );

        // macOS: `x-create-frame` resolves to `nsfns.o` (`src/nsfns.m`),
        // `file-system-info` to `fileio.o`, and `system-move-file-to-trash` to `nsfns.o`.
        assert!(!DocHostPlatform::MacOsNs.build_files().contains(&"dosfns.o"));
        assert!(!DocHostPlatform::MacOsNs.build_files().contains(&"xfns.o"));
        assert_eq!(
            resolve_c_object(
                &text,
                DocEntryKind::Function,
                "file-system-info",
                DocHostPlatform::MacOsNs
            ),
            Some("fileio.o")
        );
        assert_eq!(
            resolve_c_object(
                &text,
                DocEntryKind::Function,
                "x-create-frame",
                DocHostPlatform::MacOsNs
            ),
            Some("nsfns.o")
        );
        assert_eq!(
            resolve_c_object(
                &text,
                DocEntryKind::Function,
                "system-move-file-to-trash",
                DocHostPlatform::MacOsNs
            ),
            Some("nsfns.o")
        );

        // Windows: `w32fns.o` owns `file-system-info` and `x-create-frame`; `dosfns.o` is excluded.
        assert!(
            !DocHostPlatform::WindowsW32
                .build_files()
                .contains(&"dosfns.o")
        );
        assert!(
            !DocHostPlatform::WindowsW32
                .build_files()
                .contains(&"xfns.o")
        );
        assert_eq!(
            resolve_c_object(
                &text,
                DocEntryKind::Function,
                "file-system-info",
                DocHostPlatform::WindowsW32
            ),
            Some("w32fns.o")
        );
        assert_eq!(
            resolve_c_object(
                &text,
                DocEntryKind::Function,
                "x-create-frame",
                DocHostPlatform::WindowsW32
            ),
            Some("w32fns.o")
        );

        assert!(build_files().any(|file| file == "data.o"));
        assert!(!build_files().any(|file| file == "dosfns.o"));
    }

    #[test]
    fn write_etc_doc_if_changed_publishes_atomically_and_is_idempotent() {
        use std::io::Read;

        let dir = tempfile::tempdir().expect("create tempdir");
        let doc_path = dir.path().join("etc").join("DOC");

        assert_eq!(
            write_etc_doc_if_changed(&doc_path).expect("initial write"),
            DocFileWriteOutcome::Written
        );
        let first_bytes = fs::read(&doc_path).expect("read written DOC");
        assert_eq!(first_bytes, render_etc_doc());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&doc_path)
                .expect("stat DOC")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o644, "installed etc/DOC must be world-readable");
        }

        assert_eq!(
            write_etc_doc_if_changed(&doc_path).expect("idempotent rewrite"),
            DocFileWriteOutcome::Unchanged
        );

        neomacs_atomic_publish::write_public_atomically(&doc_path, b"stale")
            .expect("seed stale DOC");
        let mut open_stale = fs::File::open(&doc_path).expect("open stale DOC");
        assert_eq!(
            write_etc_doc_if_changed(&doc_path).expect("replace stale DOC"),
            DocFileWriteOutcome::Written
        );

        let mut stale_bytes = Vec::new();
        open_stale
            .read_to_end(&mut stale_bytes)
            .expect("read open stale handle");
        assert_eq!(
            stale_bytes, b"stale",
            "atomic replacement must not truncate an open reader's inode"
        );
        assert_eq!(fs::read(&doc_path).expect("read replaced DOC"), first_bytes);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&doc_path)
                .expect("stat replaced DOC")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o644, "replaced etc/DOC must remain world-readable");
        }
    }
}
