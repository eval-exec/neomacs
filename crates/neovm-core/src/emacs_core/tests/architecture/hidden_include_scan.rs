//! One cursor walk for a macro token stream that hides `include!`.
//!
//! `Cursor` skips comments and string literals. Both architecture guards call
//! this so a new shape is classified once.

use syn::ext::IdentExt;

/// How a macro token stream hides `include`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HiddenIncludeHit {
    /// `include!`.
    Bang,
    /// `use ... include`.
    UseAlias,
    /// A bare `include` ident that can be forwarded into `include!`.
    BareIdent,
}

pub(super) fn hidden_include_hit(mut cursor: syn::buffer::Cursor<'_>) -> Option<HiddenIncludeHit> {
    let mut prev_was_dot = false;
    let mut in_use_stmt = false;
    while !cursor.eof() {
        if let Some((ident, next)) = cursor.ident() {
            let unraw = ident.unraw();
            if unraw == "use" {
                in_use_stmt = true;
            } else if unraw == "include" {
                if next
                    .punct()
                    .is_some_and(|(punct, _)| punct.as_char() == '!')
                {
                    return Some(HiddenIncludeHit::Bang);
                }
                if in_use_stmt {
                    return Some(HiddenIncludeHit::UseAlias);
                }
                let followed_by_parens = next.group(proc_macro2::Delimiter::Parenthesis).is_some();
                let followed_by_eq = next
                    .punct()
                    .is_some_and(|(punct, _)| punct.as_char() == '=');
                let followed_by_single_colon = next.punct().is_some_and(|(punct, after)| {
                    punct.as_char() == ':'
                        && punct.spacing() == proc_macro2::Spacing::Alone
                        && !after
                            .punct()
                            .is_some_and(|(next_punct, _)| next_punct.as_char() == ':')
                });
                if !prev_was_dot
                    && !followed_by_parens
                    && !followed_by_eq
                    && !followed_by_single_colon
                {
                    return Some(HiddenIncludeHit::BareIdent);
                }
            }
            prev_was_dot = false;
            cursor = next;
        } else if let Some((group, _, _, next)) = cursor.any_group() {
            if let Some(hit) = hidden_include_hit(group) {
                return Some(hit);
            }
            prev_was_dot = false;
            cursor = next;
        } else if let Some((punct, next)) = cursor.punct() {
            if punct.as_char() == ';' {
                in_use_stmt = false;
            }
            prev_was_dot = punct.as_char() == '.';
            cursor = next;
        } else {
            prev_was_dot = false;
            cursor = cursor.token_tree().expect("nonempty token cursor").1;
        }
    }
    None
}
