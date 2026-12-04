//! Peer 5833 (b): every boot-extra allowlist row is a citation, and the
//! citation is checked against the pinned GNU source rather than trusted.
//!
//! The boot-extra list in `neovm_value::intern` exists because a startup
//! obarray member can come from a preloaded Lisp read or a C `syms_of_*`
//! interning call, not from a compiled `DEFSYM`. That is a compatibility
//! claim about GNU 31.1 at
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`, so each row carries
//! `(source_file, source_line, source_needle)` and this test re-reads the
//! checkout:
//!
//! * the checkout HEAD must be the pinned commit;
//! * the cited LF line must still contain the needle; literal origins name
//!   the full spelling, coding subsidiaries name an exact preloaded base;
//! * generated coding names retain the NIL-EOL and base-copy/suffix/intern path;
//! * for `src/font.c` rows, the style-name tables must still be interned by
//!   `build_style_table`;
//! * for `lisp/` rows, `loadup.el` must still preload the citing file.
//!
//! `GNU_EMACS_SOURCE` names the checkout. Without it the test reports SKIP:
//! verifying a citation needs the source, and substituting another checkout
//! would check the wrong release. The long-term design (recorded in the
//! pull request) generates the boot-extra set from the pinned loadup closure,
//! which removes the hand citations this test protects.

use super::{GNU_BOOT_EXTRA_DEFSYMS, GnuBootSpellingOrigin};
use std::path::PathBuf;
use std::process::Command;

/// The canonical oracle commit from `parity-reference.toml`.
const PINNED_COMMIT: &str = "a360712c9d272d950d8d8255ef74570f7e90b7d9";

fn pinned_source_root() -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var_os("GNU_EMACS_SOURCE")?);
    assert!(
        root.is_dir(),
        "GNU_EMACS_SOURCE must name the pinned emacs-31.1 checkout, got {}",
        root.display()
    );
    Some(root)
}

#[test]
fn boot_extra_citations_drift_from_the_pinned_source() {
    let Some(root) = pinned_source_root() else {
        eprintln!(
            "SKIP boot_extra_citations_drift_from_the_pinned_source: \
             set GNU_EMACS_SOURCE to the pinned emacs-31.1 checkout"
        );
        return;
    };

    let head = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("git rev-parse the GNU source checkout");
    assert!(
        head.status.success(),
        "git rev-parse failed for {}: {}",
        root.display(),
        String::from_utf8_lossy(&head.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&head.stdout).trim(),
        PINNED_COMMIT,
        "the citation check must run against the pinned GNU 31.1 commit"
    );

    let rows = GNU_BOOT_EXTRA_DEFSYMS;
    assert!(
        rows.len() >= 18,
        "the cited boot-extra allowlist shrank to {} rows",
        rows.len()
    );

    let loadup = std::fs::read_to_string(root.join("lisp/loadup.el"))
        .expect("read lisp/loadup.el from the pinned checkout");
    let font_c = std::fs::read_to_string(root.join("src/font.c"))
        .expect("read src/font.c from the pinned checkout");

    let mut seen: Vec<&str> = Vec::with_capacity(rows.len());
    for row in rows {
        assert!(
            !seen.contains(&row.spelling),
            "duplicate boot-extra row for {}",
            row.spelling
        );
        seen.push(row.spelling);
        assert!(
            row.has_valid_citation_shape(),
            "{}: the cited needle {:?} does not prove its spelling origin",
            row.spelling,
            row.source_needle
        );
        let path = root.join(row.source_file);
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "{}: cited file {} unreadable: {e}",
                row.spelling, row.source_file
            )
        });
        let line = text
            .lines()
            .nth(row.source_line as usize - 1)
            .unwrap_or_else(|| {
                panic!(
                    "{}: {} has fewer than {} lines",
                    row.spelling, row.source_file, row.source_line
                )
            });
        assert!(
            line.contains(row.source_needle),
            "{}: {}:{} no longer contains {:?}\n  actual: {}",
            row.spelling,
            row.source_file,
            row.source_line,
            row.source_needle,
            line.trim_end()
        );

        if let GnuBootSpellingOrigin::CodingSubsidiary { base } = row.origin {
            assert_coding_subsidiary_source(&root, &text, row, base);
        }

        // The font style tables are interned by one loop, not by a DEFSYM;
        // the per-row cite locates the name string, this proves the table is
        // still what startup reads.
        if row.source_file == "src/font.c" {
            assert!(
                font_c.contains("intern_c_string (entry[i].names[j])"),
                "{}: src/font.c no longer interns the style-table name strings",
                row.spelling
            );
        }

        // A bare or quoted symbol in a Lisp file is only a startup member if
        // loadup preloads that file.
        if let Some(stem) = row
            .source_file
            .strip_prefix("lisp/")
            .and_then(|path| path.strip_suffix(".el"))
        {
            let load_form = format!("(load \"{stem}\")");
            assert!(
                loadup.contains(&load_form),
                "{}: lisp/loadup.el no longer preloads {}",
                row.spelling,
                row.source_file
            );
        }
    }
}

/// Read one bounded source form without evaluating Lisp. Keep complete
/// top-level expression spans so strings/comments cannot masquerade as plist
/// keys or nil values. The cited declarations use ordinary character literals.
fn coding_definition_at_line(text: &str, line: u32) -> Option<(&str, Vec<&str>)> {
    let offset = text
        .split_inclusive('\n')
        .take(line.checked_sub(1)? as usize)
        .map(str::len)
        .sum::<usize>();
    let source = text.get(offset..)?.trim_start_matches([' ', '\t']);
    if !source.starts_with('(') {
        return None;
    }
    let bytes = source.as_bytes();
    let mut depth = 0usize;
    let mut string = false;
    let mut escaped = false;
    let mut comment = false;
    let mut token_start = None;
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < bytes.len().min(64 * 1024) {
        let byte = bytes[i];
        if comment {
            if byte == b'\n' {
                comment = false;
            }
        } else if string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                string = false;
                if depth == 1 {
                    tokens.push(&source[token_start.take()?..=i]);
                }
            }
        } else {
            match byte {
                b';' => {
                    if depth == 1
                        && let Some(start) = token_start.take()
                    {
                        tokens.push(&source[start..i]);
                    }
                    comment = true;
                }
                b'"' => {
                    if depth == 1 {
                        if let Some(start) = token_start.take() {
                            tokens.push(&source[start..i]);
                        }
                        token_start = Some(i);
                    }
                    string = true;
                }
                b'(' => {
                    if depth == 1 {
                        token_start.get_or_insert(i);
                    }
                    depth += 1;
                }
                b')' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        if let Some(start) = token_start.take() {
                            tokens.push(&source[start..i]);
                        }
                        return Some((&source[..=i], tokens));
                    }
                    if depth == 1 {
                        tokens.push(&source[token_start.take()?..=i]);
                    }
                }
                // Escaped symbol syntax is outside the cited declaration
                // subset; reject it instead of misreading an escaped paren.
                b'\\' => return None,
                b'?' => {
                    if depth == 1 {
                        token_start.get_or_insert(i);
                    }
                    let next = source.get(i + 1..)?.chars().next()?;
                    i += next.len_utf8();
                    if next == '\\' {
                        let escaped_char = source.get(i + 1..)?.chars().next()?;
                        // Modifier/Unicode escape grammars are outside this
                        // source scanner. Fail closed rather than count a
                        // later escaped parenthesis as a form delimiter.
                        if escaped_char.is_ascii_alphabetic()
                            && !matches!(
                                escaped_char,
                                'n' | 'r' | 't' | 'b' | 'f' | 'v' | 'e' | 'a' | 's' | 'd'
                            )
                            || escaped_char == '^'
                        {
                            return None;
                        }
                        i += escaped_char.len_utf8();
                    }
                }
                byte if byte.is_ascii_whitespace() => {
                    if depth == 1
                        && let Some(start) = token_start.take()
                    {
                        tokens.push(&source[start..i]);
                    }
                }
                _ => {
                    if depth == 1 {
                        token_start.get_or_insert(i);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn assert_coding_subsidiary_source(
    root: &std::path::Path,
    text: &str,
    row: &super::GnuBootExtraDefsym,
    base: &str,
) {
    let (_, tokens) = coding_definition_at_line(text, row.source_line)
        .expect("complete bounded coding definition at cited LF line");
    assert_eq!(tokens.first().copied(), Some("define-coding-system"));
    assert_eq!(
        tokens.get(1).and_then(|token| token.strip_prefix('\'')),
        Some(base)
    );
    for (index, token) in tokens.iter().enumerate() {
        if *token == ":eol-type" {
            assert_eq!(
                tokens.get(index + 1).copied(),
                Some("nil"),
                "{}: a fixed EOL definition does not generate subsidiaries",
                row.spelling
            );
        }
    }
    let coding = std::fs::read_to_string(root.join("src/coding.c")).expect("read pinned coding.c");
    let generator = coding
        .split_once("make_subsidiaries (Lisp_Object base)\n{")
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .map(|(body, _)| body)
        .expect("bounded make_subsidiaries body");
    for needle in [
        "static char const suffixes[][8] = { \"-unix\", \"-dos\", \"-mac\" };",
        "base_name_len = SBYTES (SYMBOL_NAME (base));",
        "memcpy (buf, SDATA (SYMBOL_NAME (base)), base_name_len);",
        "make_nil_vector (3)",
        "for (int i = 0; i < 3; i++)",
        "strcpy (buf + base_name_len, suffixes[i]);",
        "ASET (subsidiaries, i, intern (buf));",
    ] {
        assert!(
            generator.contains(needle),
            "subsidiary generator drift: {needle}"
        );
    }
    assert!(coding.contains("Lisp_Object eol_type = args[coding_arg_eol_type];"));
    assert!(
        coding.contains("if (NILP (eol_type))\n    {\n      eol_type = make_subsidiaries (name);")
    );
    let mule = std::fs::read_to_string(root.join("lisp/international/mule.el"))
        .expect("read pinned mule.el");
    assert!(mule.contains(":eol-type)))"));
    assert!(mule.contains(
        "(dolist (slot common-attrs)\n      (setcdr slot (plist-get props (car slot))))"
    ));
    assert!(mule.contains("(apply #'define-coding-system-internal\n\t   name (mapcar #'cdr (append common-attrs spec-attrs)))"));
}

#[test]
fn boot_extra_origin_shape_is_explicit_and_fail_closed() {
    use super::{GnuBootExtraDefsym, GnuBootSpellingOrigin};
    let row = GnuBootExtraDefsym {
        spelling: "example-dos",
        origin: GnuBootSpellingOrigin::CodingSubsidiary { base: "example" },
        host_mask: 1,
        source_file: "lisp/example.el",
        source_line: 1,
        source_needle: "(define-coding-system 'example",
    };
    assert!(row.has_valid_citation_shape());
    for suffix in ["example-unix", "example-dos", "example-mac"] {
        assert!(
            GnuBootExtraDefsym {
                spelling: suffix,
                ..row
            }
            .has_valid_citation_shape()
        );
    }
    for invalid in [
        GnuBootExtraDefsym {
            origin: GnuBootSpellingOrigin::Literal,
            ..row
        },
        GnuBootExtraDefsym {
            origin: GnuBootSpellingOrigin::CodingSubsidiary { base: "" },
            ..row
        },
        GnuBootExtraDefsym {
            spelling: "examples-dos",
            ..row
        },
        GnuBootExtraDefsym {
            spelling: "example-dos-dos",
            ..row
        },
        GnuBootExtraDefsym {
            spelling: "example-unknown",
            ..row
        },
        GnuBootExtraDefsym {
            spelling: "example",
            ..row
        },
        GnuBootExtraDefsym {
            source_file: "src/example.c",
            ..row
        },
        GnuBootExtraDefsym {
            source_needle: "(define-coding-system 'examples",
            ..row
        },
        GnuBootExtraDefsym {
            source_line: 0,
            ..row
        },
    ] {
        assert!(!invalid.has_valid_citation_shape(), "{invalid:?}");
    }
    assert!(
        GnuBootExtraDefsym {
            spelling: "example-dos-mac",
            origin: GnuBootSpellingOrigin::CodingSubsidiary {
                base: "example-dos"
            },
            source_needle: "(define-coding-system 'example-dos",
            ..row
        }
        .has_valid_citation_shape()
    );
    assert!(
        GnuBootExtraDefsym {
            spelling: "example",
            origin: GnuBootSpellingOrigin::Literal,
            ..row
        }
        .has_valid_citation_shape()
    );
}

#[test]
fn coding_source_scanner_keeps_complete_expressions_and_ignores_comment_text() {
    let text = "\n(define-coding-system 'example \"doc ) :eol-type dos\"\n ; ) :eol-type dos\n :mnemonic ?\\( :charset-list '(ascii) :eol-type nil)\n(next)";
    let (form, tokens) = coding_definition_at_line(text, 2).expect("balanced source definition");
    assert!(form.ends_with(":eol-type nil)"));
    assert_eq!(
        tokens.iter().filter(|token| **token == ":eol-type").count(),
        1
    );
    assert_eq!(tokens.last().copied(), Some("nil"));
    assert!(coding_definition_at_line("(unclosed \"string", 1).is_none());
    assert!(
        coding_definition_at_line(
            r#"(define-coding-system 'example "d" :mnemonic ?\C-\) :eol-type dos)"#,
            1
        )
        .is_none()
    );
}
