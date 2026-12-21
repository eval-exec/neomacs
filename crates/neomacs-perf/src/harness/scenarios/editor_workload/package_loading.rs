//! Package file selection for MELPA-backed scenarios.

use neomacs_melpa_test_support::LoadSuffixes;

use crate::catalog::PackageLoadMode;

/// Resolve a scenario's typed [`PackageLoadMode`] into MELPA [`LoadSuffixes`].
///
/// The board's legacy source rows forced `load-suffixes '(".el")`, inherited
/// from the MELPA parity tests, while honoring `NEOMACS_PERF_LOAD_COMPILED=1`
/// as an escape hatch for comparing both ways without adding a scenario.
/// Byte-compiled rows select `LoadSuffixes::EmacsDefault` unconditionally.
pub(crate) fn load_suffixes_for(mode: PackageLoadMode) -> LoadSuffixes {
    match mode {
        PackageLoadMode::ByteCompiled => LoadSuffixes::EmacsDefault,
        PackageLoadMode::SourceOrEnvOverride => {
            match std::env::var("NEOMACS_PERF_LOAD_COMPILED").as_deref() {
                Ok("1") => LoadSuffixes::EmacsDefault,
                _ => LoadSuffixes::Source,
            }
        }
    }
}
