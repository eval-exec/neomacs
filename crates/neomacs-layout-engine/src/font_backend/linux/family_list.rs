//! The X server's core-font families for GNU's `x` font driver on a Linux
//! frame.  `xfont_list_family` (`src/xfont.c:593-649`) keeps the family
//! field of each `XListFonts` name.  The frame-level composition is
//! `font_backend::family_list`.

/// The bytes GNU interns for one X core family: Emacs bytes that become a
/// string by `make_string`'s rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XCoreFamilyBytes(pub Vec<u8>);

/// `xfont_list_family`'s family of each XLFD name, in server order.
///
/// A name with no family field, or whose family field is the same bytes as
/// the previous name's, is skipped.  GNU's further `assq_no_quit` test looks
/// for a cons in a list of symbols and never matches, so later repeats stay.
///
/// GNU decodes the field from ISO 8859-1 into a scratch buffer, but interns
/// `font_intern_prop (p0, decoded_len, 1)` (`src/xfont.c:638-639`): the
/// *undecoded* name bytes, for the decoded length.  An ASCII family is
/// unchanged; each non-ASCII byte lengthens the read by one byte past the
/// field, and the raw bytes become a unibyte string.
pub fn x_core_families_from_names<'a>(
    names: impl IntoIterator<Item = &'a [u8]>,
) -> Vec<XCoreFamilyBytes> {
    let mut families = Vec::new();
    let mut last: Option<&[u8]> = None;
    for name in names {
        let Some((start, family)) = xlfd_family_field(name) else {
            continue;
        };
        if last == Some(family) {
            continue;
        }
        last = Some(family);
        let decoded_len: usize = family
            .iter()
            .map(|&byte| if byte.is_ascii() { 1 } else { 2 })
            .sum();
        let end = (start + decoded_len).min(name.len());
        families.push(XCoreFamilyBytes(name[start..end].to_vec()));
    }
    families
}

/// The family field of an XLFD name and its offset: the bytes between the
/// second and third `-`, which must both exist and enclose at least one byte
/// (`src/xfont.c:624-631`).
fn xlfd_family_field(name: &[u8]) -> Option<(usize, &[u8])> {
    let rest = name.get(1..)?;
    let start = 1 + rest.iter().position(|&byte| byte == b'-')? + 1;
    let family_and_rest = &name[start..];
    let end = family_and_rest.iter().position(|&byte| byte == b'-')?;
    (end > 0).then(|| (start, &family_and_rest[..end]))
}

#[cfg(test)]
#[path = "tests/family_list_test.rs"]
mod tests;
