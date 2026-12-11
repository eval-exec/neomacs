//! Lisp window geometry may read a redisplay publication only from
//! `chrome_height_pixels`. The read is nested in that function. A later
//! builtin that calls `redisplay_snapshot`, names `published_window_regions`,
//! or walks `.regions.` is a return of the bug this guard exists to close.

use std::fs;
use std::path::Path;

#[test]
fn architecture_window_cmds_publication_reads_stay_inside_chrome_height() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emacs_core/display/window_cmds");
    let violations = scan_production_tree(&root).expect("publication guard");
    assert!(
        violations.is_empty(),
        "publication reads outside chrome_height_pixels:\n{}",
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
            published_window_regions();
        }
        fn other() {
            frame.shared_redisplay_snapshot(wid);
        }
    "#;
    assert!(
        publication_violations(allowed)
            .expect("allowed sample")
            .is_empty(),
        "chrome and shared_redisplay_snapshot must stay legal"
    );

    for sample in [
        "fn other() { frame.redisplay_snapshot(wid); }",
        "fn other() { published_window_regions(frames, fid, wid); }",
        "fn other() { let _ = snapshot.regions.text_body; }",
        "fn chrome_height_pixels() {} fn extra() { frame.redisplay_snapshot(wid); }",
    ] {
        let violations = publication_violations(sample).expect("mutation");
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
        let violations = publication_violations(sample).expect("declaration");
        assert!(
            !violations.is_empty(),
            "bodiless fn hid a later read:\n{sample}"
        );
    }
    assert!(
        publication_violations("trait T { fn frame_of(self); }")
            .expect("clean trait")
            .is_empty()
    );

    assert!(publication_violations("fn chrome_height_pixels() {").is_err());
    assert!(publication_violations("").expect("empty").is_empty());
}

fn scan_production_tree(root: &Path) -> Result<Vec<String>, String> {
    if !root.is_dir() {
        return Err(format!("missing window_cmds root {}", root.display()));
    }
    let mut violations = Vec::new();
    let mut files = Vec::new();
    collect_rs(root, &mut files)?;
    if files.is_empty() {
        return Err(format!("no production sources under {}", root.display()));
    }
    for path in files {
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("unreadable {}: {error}", path.display()))?;
        let found = publication_violations(&source)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        for violation in found {
            violations.push(format!("{}: {violation}", path.display()));
        }
    }
    Ok(violations)
}

fn collect_rs(dir: &Path, out: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|error| format!("unreadable {}: {error}", dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("unreadable entry under {}: {error}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|name| name.to_str()) == Some("tests") {
                continue;
            }
            collect_rs(&path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
    Ok(())
}

fn publication_violations(source: &str) -> Result<Vec<String>, String> {
    let blanked = blank_comments_and_strings(source);
    let bytes = blanked.as_bytes();
    let mut i = 0;
    let mut depth: i32 = 0;
    let mut stack: Vec<(String, i32)> = Vec::new();
    let mut violations = Vec::new();
    while i < bytes.len() {
        if is_ident_word(bytes, i, b"fn") {
            let mut name_at = i + 2;
            while name_at < bytes.len() && bytes[name_at].is_ascii_whitespace() {
                name_at += 1;
            }
            let name_end = name_at
                + bytes[name_at..]
                    .iter()
                    .take_while(|byte| is_ident(**byte))
                    .count();
            if name_end == name_at {
                return Err("fn without a name".to_string());
            }
            let name = blanked[name_at..name_end].to_string();
            // A trait method or prototype ends at `;` or at the enclosing
            // `}`. Taking the next `{` as this function's body swallows that
            // closer and hides every read until the stolen brace closes.
            let mut cursor = name_end;
            let mut signature_depth = 0i32;
            let mut body = None;
            while cursor < bytes.len() {
                match bytes[cursor] {
                    b'{' if signature_depth == 0 => {
                        body = Some(cursor);
                        break;
                    }
                    b'{' => signature_depth += 1,
                    b'}' if signature_depth == 0 => break,
                    b'}' => signature_depth -= 1,
                    b';' if signature_depth == 0 => break,
                    _ => {}
                }
                cursor += 1;
            }
            if let Some(brace) = body {
                depth += 1;
                stack.push((name, depth));
                i = brace + 1;
                continue;
            }
            if cursor >= bytes.len() && signature_depth != 0 {
                return Err(format!("unclosed fn {name}"));
            }
            i = if cursor < bytes.len() && bytes[cursor] == b';' {
                cursor + 1
            } else {
                cursor
            };
            continue;
        }
        if bytes[i] == b'{' {
            depth += 1;
            i += 1;
            continue;
        }
        if bytes[i] == b'}' {
            if depth == 0 {
                return Err("unbalanced closing brace".to_string());
            }
            stack.retain(|(_, opened)| *opened != depth);
            depth -= 1;
            i += 1;
            continue;
        }
        if let Some(token) = forbidden_at(bytes, i) {
            let inside_chrome = stack.iter().any(|(name, _)| name == "chrome_height_pixels");
            if !inside_chrome {
                let line = blanked[..i].bytes().filter(|byte| *byte == b'\n').count() + 1;
                violations.push(format!("line {line}: {token}"));
            }
            i += token.len();
            continue;
        }
        i += 1;
    }
    if depth != 0 {
        return Err("unbalanced braces".to_string());
    }
    Ok(violations)
}

fn forbidden_at(bytes: &[u8], i: usize) -> Option<&'static str> {
    if is_ident_word(bytes, i, b"redisplay_snapshot") {
        Some("redisplay_snapshot")
    } else if is_ident_word(bytes, i, b"published_window_regions") {
        Some("published_window_regions")
    } else if bytes[i..].starts_with(b".regions.") {
        Some(".regions.")
    } else {
        None
    }
}

fn is_ident_word(bytes: &[u8], i: usize, word: &[u8]) -> bool {
    if i + word.len() > bytes.len() || &bytes[i..i + word.len()] != word {
        return false;
    }
    let before_ok = i == 0 || !is_ident(bytes[i - 1]);
    let after = i + word.len();
    let after_ok = after == bytes.len() || !is_ident(bytes[after]);
    before_ok && after_ok
}

fn is_ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn blank_comments_and_strings(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            out.push(' ');
            out.push(' ');
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                push_blank(&mut out, bytes[i]);
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            out.push(' ');
            out.push(' ');
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                push_blank(&mut out, bytes[i]);
                i += 1;
            }
            if i + 1 < bytes.len() {
                out.push(' ');
                out.push(' ');
                i += 2;
            }
            continue;
        }
        if bytes[i] == b'"' {
            push_blank(&mut out, bytes[i]);
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    push_blank(&mut out, bytes[i]);
                    push_blank(&mut out, bytes[i + 1]);
                    i += 2;
                    continue;
                }
                let done = bytes[i] == b'"';
                push_blank(&mut out, bytes[i]);
                i += 1;
                if done {
                    break;
                }
            }
            continue;
        }
        if bytes[i] < 0x80 {
            out.push(bytes[i] as char);
            i += 1;
        } else {
            let ch = source[i..].chars().next().unwrap_or('\u{FFFD}');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn push_blank(out: &mut String, byte: u8) {
    out.push(if byte == b'\n' { '\n' } else { ' ' });
}
