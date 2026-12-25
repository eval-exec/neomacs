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

use std::fs;
use std::io;
use std::path::Path;

use rustc_hash::FxHashMap;

use crate::emacs_core::{subr_docs, var_docs};

mod gnu_index;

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

/// All GNU `^_S<object>` build-file names in deterministic section order.
pub fn build_files() -> impl Iterator<Item = &'static str> {
    gnu_index::GNU_DOC_SECTIONS
        .iter()
        .map(|section| section.object_file)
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
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, rendered)?;
    Ok(DocFileWriteOutcome::Written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendered_etc_doc_contains_build_files_and_car_in_data_o() {
        let bytes = render_etc_doc();
        let text = String::from_utf8_lossy(&bytes);
        let car_needle = "\x1fFcar\n";
        let car_pos = text.find(car_needle).expect("car record in etc/DOC");
        let section_pos = text[..car_pos]
            .rfind("\x1fS")
            .expect("preceding ^_S section");
        let section_end = text[section_pos + 2..]
            .find('\n')
            .map(|rel| section_pos + 2 + rel)
            .expect("section newline");
        assert_eq!(&text[section_pos + 2..section_end], "data.o");
        assert!(build_files().any(|file| file == "data.o"));
    }
}
