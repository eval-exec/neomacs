use super::*;
use crate::emacs_core::coding::read_detection::FileUtf8Eol;
use crate::emacs_core::coding::{DecodeEolResolution, EolConversion, EolType, ResolvedEol};

#[test]
fn file_gap_carried_eol_requires_unchanged_bytes_and_preserves_unseen_identity() {
    assert!(matches!(
        file_gap_unchanged_eol(
            FileUtf8Eol::None,
            EolType::Undecided,
            EolConversion::Enabled
        ),
        Some(DecodeEolResolution::NotSeen)
    ));
    assert!(matches!(
        file_gap_unchanged_eol(FileUtf8Eol::Lf, EolType::Undecided, EolConversion::Enabled),
        Some(DecodeEolResolution::Adjusted(ResolvedEol::Unix))
    ));
    for evidence in [FileUtf8Eol::None, FileUtf8Eol::Lf] {
        assert!(matches!(
            file_gap_unchanged_eol(evidence, EolType::Unix, EolConversion::Enabled),
            Some(DecodeEolResolution::Specified(ResolvedEol::Unix))
        ));
    }
    for configured in [
        EolType::Undecided,
        EolType::Unix,
        EolType::Dos,
        EolType::Mac,
    ] {
        assert!(
            file_gap_unchanged_eol(
                FileUtf8Eol::CarriageReturn,
                configured,
                EolConversion::Enabled
            )
            .is_none()
        );
        for evidence in [
            FileUtf8Eol::None,
            FileUtf8Eol::Lf,
            FileUtf8Eol::CarriageReturn,
        ] {
            assert!(
                file_gap_unchanged_eol(evidence, configured, EolConversion::Inhibited).is_none()
            );
        }
    }
    for configured in [EolType::Dos, EolType::Mac] {
        for evidence in [FileUtf8Eol::None, FileUtf8Eol::Lf] {
            assert!(file_gap_unchanged_eol(evidence, configured, EolConversion::Enabled).is_none());
        }
    }
}
