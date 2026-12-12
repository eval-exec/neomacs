//! The raw last-error read in `w32_security.rs` has one home: the body of
//! `observe_after_privilege_drop`.
//!
//! GNU `create_symbolic_link` restores the privilege and reverts impersonation
//! before returning (`src/w32.c:1240-1242`). The caller then reads
//! `GetLastError` (`src/w32.c:6188-6189`). The Neomacs function does that read
//! in the closure passed to `observe_after_privilege_drop`, which drops the
//! guard before the closure runs. This module scans the real source on every
//! host. The function is `cfg(windows)`, so the scan is text, not a Windows
//! build.

const W32_SECURITY_RS: &str = include_str!("w32_security.rs");
const PRIVILEGE_WINDOW_RS: &str = include_str!("privilege_window.rs");

const FN_NAME: &str = "create_symbolic_link_with_privilege";
const DROP_CALL: &str = "observe_after_privilege_drop";
const THREAD_LAST_ERROR: &str = "thread_last_error";
/// Token-setup functions in `w32_security.rs` that may call `thread_last_error`.
const TOKEN_SETUP_FNS: &[&str] = &[
    "try_enable_thread_privilege",
    "deny_thread_privilege",
    "remove_privilege_from_current_thread_token",
];

struct Located {
    violations: Vec<String>,
}

/// Fail closed. A missing function, a missing or extra drop call, a closure
/// that is not a block, or an unbalanced delimiter is an error. In the whole
/// file, `GetLastError` and `last_os_error` may appear once, inside that
/// closure's block. A helper, alias, or macro outside the block rejects
/// the audit.
fn audit_privilege_last_error(source: &str) -> Result<(), String> {
    let located = locate_privilege_last_error(source)?;
    if located.violations.is_empty() {
        Ok(())
    } else {
        Err(located.violations.join("\n"))
    }
}

fn locate_privilege_last_error(source: &str) -> Result<Located, String> {
    let blanked = blank_non_code(source)?;
    let (fn_open, fn_close) = function_span(&blanked)?;
    let closure = drop_closure_span(&blanked, fn_open, fn_close)?;
    let mut violations = Vec::new();
    let mut inside = 0usize;
    for name in ["GetLastError", "last_os_error"] {
        for at in ident_hits(&blanked, 0, blanked.len(), name) {
            if at > closure.0 && at < closure.1 {
                inside += 1;
                continue;
            }
            let (line, _col) = line_col(source, at);
            violations.push(format!(
                "{name} at line {line} is outside the {DROP_CALL} closure"
            ));
        }
    }
    if inside != 1 {
        violations.push(format!(
            "last-error read must appear exactly once inside the {DROP_CALL} closure (found {inside})"
        ));
    }
    violations.extend(thread_last_error_call_violations(source, &blanked));
    Ok(Located { violations })
}

fn thread_last_error_call_violations(source: &str, blanked: &str) -> Vec<String> {
    let bodies = module_function_bodies(blanked);
    let mut violations = Vec::new();
    for at in ident_hits(blanked, 0, blanked.len(), THREAD_LAST_ERROR) {
        let (line, _col) = line_col(source, at);
        if is_renamed_alias(blanked, at, THREAD_LAST_ERROR) {
            violations.push(format!(
                "{THREAD_LAST_ERROR} at line {line} is a renamed alias"
            ));
            continue;
        }
        let owner = bodies
            .iter()
            .find(|(_, open, close)| at > *open && at < *close)
            .map(|(name, _, _)| *name);
        match owner {
            Some(name) if TOKEN_SETUP_FNS.contains(&name) => {}
            Some(name) => violations.push(format!(
                "{THREAD_LAST_ERROR} at line {line} in {name} is outside the token-setup allow-list"
            )),
            None => violations.push(format!(
                "{THREAD_LAST_ERROR} at line {line} is outside the token-setup allow-list"
            )),
        }
    }
    violations
}

/// `thread_last_error` has one definition, and that body is the only place
/// `privilege_window.rs` names `GetLastError` or `last_os_error`.
fn audit_thread_last_error_home(source: &str) -> Result<(), String> {
    let blanked = blank_non_code(source)?;
    let defs: Vec<_> = module_function_bodies(&blanked)
        .into_iter()
        .filter(|(name, _, _)| *name == THREAD_LAST_ERROR)
        .collect();
    if defs.len() != 1 {
        return Err(format!(
            "{THREAD_LAST_ERROR} must have exactly one definition (found {})",
            defs.len()
        ));
    }
    let (_, open, close) = defs[0];
    let mut violations = Vec::new();
    for name in ["GetLastError", "last_os_error"] {
        for at in ident_hits(&blanked, 0, blanked.len(), name) {
            let (line, _col) = line_col(source, at);
            if is_renamed_alias(&blanked, at, name) {
                violations.push(format!("{name} at line {line} is a renamed alias"));
                continue;
            }
            if at > open && at < close {
                continue;
            }
            violations.push(format!(
                "{name} at line {line} is outside fn {THREAD_LAST_ERROR}"
            ));
        }
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations.join("\n"))
    }
}

fn is_renamed_alias(blanked: &str, at: usize, name: &str) -> bool {
    let bytes = blanked.as_bytes();
    let mut j = at + name.len();
    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    let rest = &bytes[j..];
    rest.starts_with(b"as") && (rest.len() == 2 || !is_ident_byte(rest[2]))
}

fn module_function_bodies(blanked: &str) -> Vec<(&str, usize, usize)> {
    let bytes = blanked.as_bytes();
    let mut depth = 0i32;
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            depth += 1;
            i += 1;
            continue;
        }
        if bytes[i] == b'}' {
            depth -= 1;
            i += 1;
            continue;
        }
        let at_fn = depth == 0
            && bytes[i..].starts_with(b"fn ")
            && (i == 0 || !is_ident_byte(bytes[i - 1]));
        if !at_fn {
            i += 1;
            continue;
        }
        let name_at = i + 3;
        let mut end = name_at;
        while end < bytes.len() && is_ident_byte(bytes[end]) {
            end += 1;
        }
        let name = &blanked[name_at..end];
        let mut j = end;
        let mut paren = 0i32;
        let mut angle = 0i32;
        let mut open = None;
        while j < bytes.len() {
            match bytes[j] {
                b'(' => paren += 1,
                b')' => paren -= 1,
                b'-' if bytes.get(j + 1) == Some(&b'>') => {
                    j += 2;
                    continue;
                }
                b'<' => angle += 1,
                b'>' => angle -= 1,
                b'{' if paren == 0 && angle == 0 => {
                    open = Some(j);
                    break;
                }
                b';' if paren == 0 && angle == 0 => break,
                _ => {}
            }
            j += 1;
        }
        if let Some(brace) = open {
            if let Ok(close) = matching_delimiter(blanked, brace, '{', '}') {
                out.push((name, brace, close));
                i = close + 1;
                continue;
            }
        }
        i = end.max(i + 1);
    }
    out
}

fn function_span(blanked: &str) -> Result<(usize, usize), String> {
    let mut found: Option<usize> = None;
    let needle = format!("fn {FN_NAME}");
    let mut from = 0;
    while let Some(rel) = blanked[from..].find(&needle) {
        let at = from + rel;
        let before_ok = at == 0 || !is_ident_byte(blanked.as_bytes()[at - 1]);
        let after = at + needle.len();
        let after_ok = after >= blanked.len() || !is_ident_byte(blanked.as_bytes()[after]);
        if before_ok && after_ok {
            if found.is_some() {
                return Err(format!("more than one `{FN_NAME}` (fail closed)"));
            }
            found = Some(at);
        }
        from = at + needle.len();
    }
    let Some(fn_at) = found else {
        return Err(format!(
            "`{FN_NAME}` is not in the scanned source (fail closed)"
        ));
    };
    let body = blanked[fn_at..]
        .find('{')
        .map(|rel| fn_at + rel)
        .ok_or_else(|| format!("`{FN_NAME}` has no body (fail closed)"))?;
    let close = matching_delimiter(blanked, body, '{', '}')?;
    Ok((body, close))
}

fn drop_closure_span(
    blanked: &str,
    fn_open: usize,
    fn_close: usize,
) -> Result<(usize, usize), String> {
    let hits = ident_hits(blanked, fn_open + 1, fn_close, DROP_CALL);
    let [call_at] = hits.as_slice() else {
        return Err(format!(
            "`{FN_NAME}` must call `{DROP_CALL}` exactly once (found {}, fail closed)",
            hits.len()
        ));
    };
    let paren = blanked[*call_at..fn_close]
        .find('(')
        .map(|rel| call_at + rel)
        .ok_or_else(|| format!("`{DROP_CALL}` is not a call (fail closed)"))?;
    let args = call_args(blanked, paren)?;
    let mut closures = Vec::new();
    for (start, end) in args {
        let trimmed = blanked[start..end].trim_start();
        if trimmed.starts_with('|') {
            let abs = end - trimmed.len();
            closures.push((abs, end));
        }
    }
    let [(arg_start, arg_end)] = closures.as_slice() else {
        return Err(format!(
            "`{DROP_CALL}` must take exactly one closure (found {}, fail closed)",
            closures.len()
        ));
    };
    closure_block(blanked, *arg_start, *arg_end)
}

fn closure_block(
    blanked: &str,
    arg_start: usize,
    arg_end: usize,
) -> Result<(usize, usize), String> {
    let bytes = blanked.as_bytes();
    if bytes.get(arg_start) != Some(&b'|') {
        return Err(format!(
            "`{DROP_CALL}` closure does not start with `|` (fail closed)"
        ));
    }
    let params_end = if bytes.get(arg_start + 1) == Some(&b'|') {
        arg_start + 2
    } else {
        let mut depth_paren = 0;
        let mut depth_brack = 0;
        let mut depth_brace = 0;
        let mut found = None;
        for (rel, byte) in bytes[arg_start + 1..arg_end].iter().enumerate() {
            match byte {
                b'(' => depth_paren += 1,
                b')' => depth_paren -= 1,
                b'[' => depth_brack += 1,
                b']' => depth_brack -= 1,
                b'{' => depth_brace += 1,
                b'}' => depth_brace -= 1,
                b'|' if depth_paren == 0 && depth_brack == 0 && depth_brace == 0 => {
                    found = Some(arg_start + 1 + rel + 1);
                    break;
                }
                _ => {}
            }
        }
        found
            .ok_or_else(|| format!("`{DROP_CALL}` closure parameters do not close (fail closed)"))?
    };
    let rest = blanked[params_end..arg_end].trim_start();
    let brace_at = arg_end - rest.len();
    if !rest.starts_with('{') {
        return Err(format!(
            "`{DROP_CALL}` closure body is not a block (fail closed)"
        ));
    }
    let close = matching_delimiter(blanked, brace_at, '{', '}')?;
    Ok((brace_at, close))
}

fn call_args(blanked: &str, paren_open: usize) -> Result<Vec<(usize, usize)>, String> {
    let bytes = blanked.as_bytes();
    let mut args = Vec::new();
    let mut depth_paren = 0;
    let mut depth_brack = 0;
    let mut depth_brace = 0;
    let mut arg_start = paren_open + 1;
    for (rel, byte) in bytes[paren_open..].iter().enumerate() {
        let at = paren_open + rel;
        match byte {
            b'(' => depth_paren += 1,
            b')' => {
                depth_paren -= 1;
                if depth_paren == 0 && depth_brack == 0 && depth_brace == 0 {
                    if blanked[arg_start..at].trim().is_empty() && args.is_empty() {
                        return Ok(args);
                    }
                    args.push((arg_start, at));
                    return Ok(args);
                }
            }
            b'[' => depth_brack += 1,
            b']' => depth_brack -= 1,
            b'{' => depth_brace += 1,
            b'}' => depth_brace -= 1,
            b',' if depth_paren == 1 && depth_brack == 0 && depth_brace == 0 => {
                args.push((arg_start, at));
                arg_start = at + 1;
            }
            _ => {}
        }
        if depth_paren < 0 || depth_brack < 0 || depth_brace < 0 {
            return Err(format!("`{DROP_CALL}` call is unbalanced (fail closed)"));
        }
    }
    Err(format!("`{DROP_CALL}` call does not close (fail closed)"))
}

fn matching_delimiter(
    source: &str,
    open: usize,
    open_b: char,
    close_b: char,
) -> Result<usize, String> {
    let mut depth = 0i32;
    for (rel, ch) in source[open..].char_indices() {
        if ch == open_b {
            depth += 1;
        } else if ch == close_b {
            depth -= 1;
            if depth == 0 {
                return Ok(open + rel);
            }
        }
    }
    Err(format!("unbalanced `{open_b}` (fail closed)"))
}

fn ident_hits(source: &str, from: usize, to: usize, name: &str) -> Vec<usize> {
    let bytes = source.as_bytes();
    let needle = name.as_bytes();
    let mut hits = Vec::new();
    let mut i = from;
    while i + needle.len() <= to {
        if &bytes[i..i + needle.len()] == needle {
            let before_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
            let after = i + needle.len();
            let after_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
            if before_ok && after_ok {
                hits.push(i);
            }
            i = after;
        } else {
            i += 1;
        }
    }
    hits
}

fn line_col(source: &str, byte: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut col = 1usize;
    for (i, ch) in source.char_indices() {
        if i >= byte {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Replace comments and string literals with spaces so a mention in either is
/// not a read. Offsets stay aligned with `source`. An unclosed comment or
/// string is an error.
fn blank_non_code(source: &str) -> Result<String, String> {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < bytes.len() {
        match raw_string_end(bytes, i) {
            RawEnd::NotHere => {}
            RawEnd::Closed(end) => {
                push_spaces(&mut out, end - i);
                i = end;
                continue;
            }
            RawEnd::Unclosed => return Err("unclosed raw string (fail closed)".to_string()),
        }
        if !ident_continues(bytes, i) {
            match quoted_end(bytes, i, b'"') {
                QuoteEnd::NotHere => {}
                QuoteEnd::Closed(end) => {
                    push_spaces(&mut out, end - i);
                    i = end;
                    continue;
                }
                QuoteEnd::Unclosed => return Err("unclosed string (fail closed)".to_string()),
            }
            if let QuoteEnd::Closed(end) = char_literal_end(bytes, i) {
                push_spaces(&mut out, end - i);
                i = end;
                continue;
            }
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let end = bytes[i..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map(|rel| i + rel)
                .unwrap_or(bytes.len());
            push_spaces(&mut out, end - i);
            i = end;
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let Some(rel) = bytes[i + 2..].windows(2).position(|pair| pair == b"*/") else {
                return Err("unclosed block comment (fail closed)".to_string());
            };
            let end = i + 2 + rel + 2;
            push_spaces(&mut out, end - i);
            i = end;
            continue;
        }
        let ch = source[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    if out.len() != source.len() {
        return Err("blanked source changed length (fail closed)".to_string());
    }
    Ok(out)
}

fn ident_continues(bytes: &[u8], i: usize) -> bool {
    i > 0 && is_ident_byte(bytes[i - 1])
}

enum RawEnd {
    NotHere,
    Closed(usize),
    Unclosed,
}

enum QuoteEnd {
    NotHere,
    Closed(usize),
    Unclosed,
}

fn raw_string_end(bytes: &[u8], i: usize) -> RawEnd {
    if ident_continues(bytes, i) {
        return RawEnd::NotHere;
    }
    let mut j = i;
    if bytes.get(j) == Some(&b'b') || bytes.get(j) == Some(&b'c') {
        j += 1;
    }
    if bytes.get(j) != Some(&b'r') {
        return RawEnd::NotHere;
    }
    j += 1;
    let mut hashes = 0usize;
    while bytes.get(j) == Some(&b'#') {
        hashes += 1;
        j += 1;
    }
    if bytes.get(j) != Some(&b'"') {
        return RawEnd::NotHere;
    }
    j += 1;
    if hashes == 0 {
        return match bytes[j..].iter().position(|byte| *byte == b'"') {
            Some(rel) => RawEnd::Closed(j + rel + 1),
            None => RawEnd::Unclosed,
        };
    }
    let mut k = j;
    while k < bytes.len() {
        if bytes[k] == b'"' {
            let hash_end = k + 1 + hashes;
            if hash_end <= bytes.len() && bytes[k + 1..hash_end].iter().all(|byte| *byte == b'#') {
                return RawEnd::Closed(hash_end);
            }
        }
        k += 1;
    }
    RawEnd::Unclosed
}

/// A lifetime `'a` is not a character literal. Only `'x'`, `'\xNN'`,
/// `'\u{...}'`, and a one-byte escape are blanked.
fn char_literal_end(bytes: &[u8], i: usize) -> QuoteEnd {
    if ident_continues(bytes, i) {
        return QuoteEnd::NotHere;
    }
    let mut j = i;
    if bytes.get(j) == Some(&b'b') || bytes.get(j) == Some(&b'c') {
        j += 1;
    }
    if bytes.get(j) != Some(&b'\'') {
        return QuoteEnd::NotHere;
    }
    j += 1;
    if bytes.get(j) == Some(&b'\\')
        && bytes.get(j + 1) == Some(&b'u')
        && bytes.get(j + 2) == Some(&b'{')
    {
        let Some(rel) = bytes[j + 3..].iter().position(|byte| *byte == b'}') else {
            return QuoteEnd::NotHere;
        };
        if rel > 6 {
            return QuoteEnd::NotHere;
        }
        let end = j + 3 + rel;
        if bytes.get(end + 1) == Some(&b'\'') {
            return QuoteEnd::Closed(end + 2);
        }
        return QuoteEnd::NotHere;
    }
    if bytes.get(j) == Some(&b'\\') {
        if bytes.get(j + 1) == Some(&b'x') {
            if j + 4 < bytes.len()
                && bytes[j + 2].is_ascii_hexdigit()
                && bytes[j + 3].is_ascii_hexdigit()
                && bytes.get(j + 4) == Some(&b'\'')
            {
                return QuoteEnd::Closed(j + 5);
            }
            return QuoteEnd::NotHere;
        }
        if let Some(&esc) = bytes.get(j + 1) {
            if esc != b'\n' && bytes.get(j + 2) == Some(&b'\'') {
                return QuoteEnd::Closed(j + 3);
            }
        }
        return QuoteEnd::NotHere;
    }
    if j >= bytes.len() || bytes[j] == b'\'' || bytes[j] == b'\n' {
        return QuoteEnd::NotHere;
    }
    let width = match bytes[j] {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF7 => 4,
        _ => 1,
    };
    if j + width < bytes.len() && bytes[j + width] == b'\'' {
        return QuoteEnd::Closed(j + width + 1);
    }
    QuoteEnd::NotHere
}

fn quoted_end(bytes: &[u8], i: usize, quote: u8) -> QuoteEnd {
    if ident_continues(bytes, i) {
        return QuoteEnd::NotHere;
    }
    let mut j = i;
    if bytes.get(j) == Some(&b'b') || bytes.get(j) == Some(&b'c') {
        j += 1;
    }
    if bytes.get(j) != Some(&quote) {
        return QuoteEnd::NotHere;
    }
    j += 1;
    while j < bytes.len() {
        if bytes[j] == b'\\' {
            if j + 1 >= bytes.len() {
                return QuoteEnd::Unclosed;
            }
            j += 2;
            continue;
        }
        if bytes[j] == quote {
            return QuoteEnd::Closed(j + 1);
        }
        if bytes[j] == b'\n' {
            return QuoteEnd::Unclosed;
        }
        j += 1;
    }
    QuoteEnd::Unclosed
}

fn push_spaces(out: &mut String, n: usize) {
    out.extend(std::iter::repeat(' ').take(n));
}

#[cfg(test)]
mod tests {
    use super::{
        PRIVILEGE_WINDOW_RS, W32_SECURITY_RS, audit_privilege_last_error,
        audit_thread_last_error_home,
    };

    #[test]
    fn create_symbolic_link_with_privilege_reads_last_error_only_in_the_drop_closure() {
        audit_privilege_last_error(W32_SECURITY_RS)
            .unwrap_or_else(|error| panic!("real create_symbolic_link_with_privilege: {error}"));
        audit_thread_last_error_home(PRIVILEGE_WINDOW_RS)
            .unwrap_or_else(|error| panic!("thread_last_error home: {error}"));
    }

    #[test]
    fn seeded_early_last_error_read_is_rejected() {
        let comment_only = r#"
            fn create_symbolic_link_with_privilege() {
                // GetLastError and last_os_error in a comment are not reads.
                observe_after_privilege_drop(guard, created, || {
                    unsafe { GetLastError() }
                });
            }
        "#;
        audit_privilege_last_error(comment_only)
            .unwrap_or_else(|error| panic!("a comment mention is not a read: {error}"));

        let seeded = r#"
            fn create_symbolic_link_with_privilege() {
                let early = unsafe { GetLastError() };
                let _ = io::Error::last_os_error();
                observe_after_privilege_drop(guard, created, || {
                    0
                });
            }
        "#;
        let error = audit_privilege_last_error(seeded)
            .expect_err("seeded early last-error read must be rejected");
        assert!(
            error.contains("GetLastError") && error.contains("outside"),
            "{error}"
        );
        assert!(
            error.contains("last_os_error") && error.contains("outside"),
            "{error}"
        );
    }

    fn with_function(before: &str, body: &str) -> String {
        format!("{before}\nfn create_symbolic_link_with_privilege() {{\n{body}\n}}\n")
    }

    #[test]
    fn helper_last_error_read_outside_the_function_is_rejected() {
        let source = with_function(
            "fn helper() -> u32 { unsafe { GetLastError() } }",
            "let _ = helper();\nobserve_after_privilege_drop(guard, created, || {\n    unsafe { GetLastError() }\n});",
        );
        let error = audit_privilege_last_error(&source)
            .expect_err("a helper that reads last-error must be rejected");
        assert!(
            error.contains("GetLastError") && error.contains("outside"),
            "{error}"
        );
    }

    #[test]
    fn module_scope_last_error_alias_is_rejected() {
        let source = with_function(
            "use windows_sys::Win32::Foundation::GetLastError as gle;",
            "let _ = unsafe { gle() };\nobserve_after_privilege_drop(guard, created, || {\n    unsafe { GetLastError() }\n});",
        );
        let error = audit_privilege_last_error(&source)
            .expect_err("a module-scope last-error alias must be rejected");
        assert!(
            error.contains("GetLastError") && error.contains("outside"),
            "{error}"
        );
    }

    #[test]
    fn macro_last_error_read_outside_the_function_is_rejected() {
        let source = with_function(
            "macro_rules! read_err { () => { unsafe { GetLastError() } }; }",
            "let _ = read_err!();\nobserve_after_privilege_drop(guard, created, || {\n    unsafe { GetLastError() }\n});",
        );
        let error = audit_privilege_last_error(&source)
            .expect_err("a macro that reads last-error must be rejected");
        assert!(
            error.contains("GetLastError") && error.contains("outside"),
            "{error}"
        );
    }

    #[test]
    fn lifetimes_on_one_line_do_not_hide_a_last_error_read() {
        let source = with_function(
            "",
            "let _x: &'a u8 = r; let e = unsafe { GetLastError() }; let _y: &'b u8 = r;\nobserve_after_privilege_drop(guard, created, || {\n    unsafe { GetLastError() }\n});",
        );
        let error = audit_privilege_last_error(&source)
            .expect_err("lifetimes on one line must not hide a last-error read");
        assert!(
            error.contains("GetLastError") && error.contains("outside"),
            "{error}"
        );
    }

    #[test]
    fn missing_privilege_function_is_rejected() {
        let error = audit_privilege_last_error("fn other() {}")
            .expect_err("a missing privilege function must be rejected");
        assert!(error.contains("not in the scanned source"), "{error}");
    }

    #[test]
    fn two_privilege_drop_calls_are_rejected() {
        let source = with_function(
            "",
            "observe_after_privilege_drop(guard, created, || { unsafe { GetLastError() } });\nobserve_after_privilege_drop(guard, created, || { unsafe { GetLastError() } });",
        );
        let error = audit_privilege_last_error(&source)
            .expect_err("two privilege-drop calls must be rejected");
        assert!(error.contains("exactly once"), "{error}");
    }

    #[test]
    fn non_block_privilege_closure_is_rejected() {
        let source = with_function(
            "",
            "observe_after_privilege_drop(guard, created, || unsafe { GetLastError() });",
        );
        let error = audit_privilege_last_error(&source)
            .expect_err("a non-block privilege closure must be rejected");
        assert!(error.contains("not a block"), "{error}");
    }

    #[test]
    fn thread_last_error_before_the_drop_is_rejected() {
        let source = with_function(
            "",
            "let _ = super::privilege_window::thread_last_error();\nobserve_after_privilege_drop(guard, created, || {\n    unsafe { GetLastError() }\n});",
        );
        let error = audit_privilege_last_error(&source)
            .expect_err("thread_last_error before the drop must be rejected");
        assert!(
            error.contains("thread_last_error") && error.contains("allow-list"),
            "{error}"
        );
    }

    #[test]
    fn renamed_thread_last_error_import_is_rejected() {
        let source = with_function(
            "use super::privilege_window::thread_last_error as gle;",
            "let _ = unsafe { gle() };\nobserve_after_privilege_drop(guard, created, || {\n    unsafe { GetLastError() }\n});",
        );
        let error = audit_privilege_last_error(&source)
            .expect_err("a renamed thread_last_error import must be rejected");
        assert!(
            error.contains("thread_last_error") && error.contains("alias"),
            "{error}"
        );
    }
}
