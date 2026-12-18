//! Standalone `cargo xtask <subcommand>` entry points and typed top-level CLI
//! dispatch.

pub(crate) mod canonical_subr_plan;
pub(crate) mod dependency_coherence;
pub(crate) mod gc_stress;
pub(crate) mod gnu_defsyms;
pub(crate) mod oracle_preflight;
pub(crate) mod pentry_inventory;
pub(crate) mod upper_snapshots;
pub(crate) mod upper_subrs;
pub(crate) mod window_icon;

use std::ffi::OsString;
use std::path::Path;
use std::str::FromStr;

use strum::{AsRefStr, EnumString};

use crate::process::run_workspace_cli;
use crate::{Result, info_manuals};

/// Every standalone subcommand dispatched directly by `cargo xtask <name>`.
///
/// Anything not matching a variant here (including `fresh-build`, `--help`,
/// or bare `fresh-build` flags) falls through to [`crate::FreshBuildOptions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString, AsRefStr)]
#[strum(serialize_all = "kebab-case")]
pub(crate) enum Subcommand {
    BuildInfo,
    PentryInventory,
    GnuDefsyms,
    UpperSnapshots,
    UpperSubrs,
    CanonicalSubrPlan,
    OraclePreflight,
    CheckDependencyCoherence,
    Perf,
    GcStress,
    PinReference,
    RenderWindowIcon,
    Infra,
    FontFixtures,
    ImageFixtures,
    FontXwaylandParity,
    TreesitGrammars,
}

impl Subcommand {
    pub(crate) fn parse_arg(arg: &OsString) -> Option<Self> {
        arg.to_str().and_then(|s| Self::from_str(s).ok())
    }

    pub(crate) fn run(
        self,
        repo_root: &Path,
        mut args: impl Iterator<Item = OsString>,
    ) -> Result<()> {
        match self {
            Self::BuildInfo => info_manuals::run(repo_root, args),
            Self::PentryInventory => pentry_inventory::run(repo_root, args),
            Self::GnuDefsyms => gnu_defsyms::run(repo_root, args),
            Self::UpperSnapshots => upper_snapshots::run(repo_root, args),
            Self::UpperSubrs => upper_subrs::run(repo_root, args),
            Self::CanonicalSubrPlan => canonical_subr_plan::run(repo_root, args),
            Self::OraclePreflight => oracle_preflight::run(repo_root, args),
            Self::CheckDependencyCoherence => {
                reject_extra_args(self, &mut args)?;
                dependency_coherence::run(repo_root)
            }
            // `--no-default-features` keeps the harness buildable on a host
            // without GStreamer development files, which is what the workspace
            // dependency's `default-features = false` used to provide. Add
            // `--features native-video` to get GStreamer-backed fixture
            // discovery back.
            Self::Perf => run_workspace_cli("neomacs-perf", &["--no-default-features"], args),
            // The standing detector for the missing-GC-root class
            // (DIVERGENCES.md 161/162): run the SHIPPED binary under
            // NEOVM_GC_STRESS=1, which collects at every allocation-bearing
            // safe point. See `gc_stress` for why a green test suite is not
            // evidence here.
            Self::GcStress => gc_stress::run(repo_root, args),
            // Ledger 214: the deliberate re-baselining of the pinned GNU
            // reference. Every attestation refusal names this command, because
            // a pin that can only be changed by hand-editing is a pin whose
            // changes go unrecorded.
            Self::PinReference => run_workspace_cli("neomacs-parity-reference", &[], args),
            // The macOS app/DMG icon pipeline. macOS has no SVG icon format,
            // and `sips` cannot read SVG, so the packaging script renders the
            // canonical runtime window icon with this command and assembles
            // the `.icns` with `iconutil`.
            Self::RenderWindowIcon => window_icon::run(repo_root, args),
            // Shared editor-config fixtures (Doom today, Spacemacs and friends
            // later). Materialization is an explicit step so a test run never
            // surprises itself with a multi-minute bootstrap; tests skip where
            // the fixture is absent.
            Self::Infra => run_workspace_cli("neomacs-infra", &[], args),
            // Fill the shared sha-verified font cache once. Tests still
            // download on a miss, and a miss panics with FIXTURE-FETCH rather
            // than an assertion.
            Self::FontFixtures => {
                reject_extra_args(self, &mut args)?;
                run_workspace_cli(
                    "neomacs-test-fonts",
                    &["--bin", "prefetch-font-fixtures"],
                    std::iter::empty::<OsString>(),
                )
            }
            // Image tests consume the sha-verified cache without downloading
            // on a miss.
            Self::ImageFixtures => {
                reject_extra_args(self, &mut args)?;
                run_workspace_cli(
                    "neomacs-infra",
                    &["--bin", "prefetch-image-fixtures"],
                    std::iter::empty::<OsString>(),
                )
            }
            // #359 backend-boundary diagnostic: attested GNU GTK3/XWayland
            // versus native Neo Wayland font rasterization. Not a pass/fail
            // test row because it requires real gsd-xsettings, complete GNOME
            // schemas, and a product reference decision on divergence.
            Self::FontXwaylandParity => {
                reject_extra_args(self, &mut args)?;
                run_workspace_cli(
                    "neomacs-gui-tests",
                    &["--bin", "neomacs-font-xwayland-parity"],
                    std::iter::empty::<OsString>(),
                )
            }
            // Tree-sitter grammar tests consume the sha-verified grammar
            // cache. With no arguments, prefetch all 35 pins (used by CI);
            // with language names, prefetch only those pins.
            Self::TreesitGrammars => run_workspace_cli(
                "neomacs-melpa-test-support",
                &["--bin", "prefetch-tree-sitter-grammars"],
                args,
            ),
        }
    }
}

fn reject_extra_args(command: Subcommand, args: &mut impl Iterator<Item = OsString>) -> Result<()> {
    if let Some(unexpected) = args.next() {
        return Err(format!(
            "{} does not accept arguments; found `{}`",
            command.as_ref(),
            unexpected.to_string_lossy()
        )
        .into());
    }
    Ok(())
}
