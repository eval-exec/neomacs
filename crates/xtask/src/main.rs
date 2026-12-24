mod commands;
mod fresh_build;
mod info_manuals;
mod pgo;
mod process;

#[cfg(test)]
pub(crate) use fresh_build::compile::makefile_parse::compile_main_rule;
#[cfg(test)]
pub(crate) use fresh_build::compile::makefile_parse::*;
#[cfg(test)]
pub(crate) use fresh_build::compile::wave as compile_wave;
#[cfg(test)]
pub(crate) use fresh_build::compile::*;
#[cfg(test)]
pub(crate) use fresh_build::generators::custom_finder::*;
#[cfg(test)]
pub(crate) use fresh_build::generators::leim::*;
#[cfg(test)]
pub(crate) use fresh_build::generators::semantic_grammars::*;
#[cfg(test)]
pub(crate) use fresh_build::generators::unidata::*;
#[cfg(test)]
pub(crate) use fresh_build::generators::*;
#[cfg(test)]
pub(crate) use fresh_build::production_capabilities::ProductionCapabilities;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use fresh_build::production_capabilities::ProductionVideoBackend;
#[cfg(test)]
pub(crate) use fresh_build::{
    bootstrap_inputs, fingerprint::*, options::*, pdump_plan::*, plan::*, rebuild_check, *,
};
#[cfg(test)]
pub(crate) use info_manuals::InfoSelection;
#[cfg(test)]
pub(crate) use process::*;

use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::path::PathBuf;

pub(crate) type DynError = Box<dyn Error>;
pub(crate) type Result<T> = std::result::Result<T, DynError>;

fn main() {
    if let Err(err) = try_main() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn try_main() -> Result<()> {
    let repo_root = fresh_build::options::repository_root();
    run_xtask(repo_root, env::args_os().skip(1))
}

fn run_xtask(repo_root: PathBuf, args: impl IntoIterator<Item = OsString>) -> Result<()> {
    let mut args = args.into_iter().peekable();
    if let Some(command) = args.peek().and_then(commands::Subcommand::parse_arg) {
        args.next();
        return command.run(&repo_root, args);
    }
    let options = fresh_build::options::FreshBuildOptions::parse(repo_root, args)?;
    if options.check {
        let report = fresh_build::rebuild_check::check(&options)?;
        report.print(&options.repo_root);
        if report.has_work() {
            // GNU make -q: 0 when up to date, 1 when work is needed.
            std::process::exit(1);
        }
        return Ok(());
    }
    fresh_build::run_fresh_build(&options)
}

#[cfg(test)]
mod tests;
