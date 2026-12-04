use super::*;

#[test]
fn coding_registered_eol_rejects_unknown_policy_and_fixed_tags() {
    for bytes in [&[255][..], &[0, 255][..]] {
        assert!(matches!(
            read_registered_eol(&mut Cursor::new(bytes)),
            Err(DumpError::ImageFormatError(_))
        ));
    }
}

#[test]
fn coding_recipe_rejects_unknown_presence_recipe_endian_bom_and_single_byte_tags() {
    for bytes in [
        &[2][..],         // presence bool
        &[1, 255][..],    // recipe discriminant
        &[1, 1, 255][..], // UTF-16 endian
        &[1, 0, 255][..], // UTF-8 BOM
        &[1, 5, 255][..], // single-byte codec
    ] {
        assert!(matches!(
            read_recipe(&mut Cursor::new(bytes)),
            Err(DumpError::ImageFormatError(_))
        ));
    }
}
