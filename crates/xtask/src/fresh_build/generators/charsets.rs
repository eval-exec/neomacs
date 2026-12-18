//! Early charset translation Lisp generation (`cp51932.el`, `eucjp-ms.el`).

use crate::Result;
use crate::fresh_build::generators::ensure_generation_inputs;
use crate::fresh_build::generators::generated_lisp;
use crate::fresh_build::generators::unidata::run_unidata_awk_generation;
use crate::fresh_build::options::{FreshBuildOptions, PipelinePaths};
use crate::process::print_synthetic_step;

pub(crate) fn run_early_international_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    run_charset_translation_generation(options, paths)?;
    run_unidata_awk_generation(options, paths)?;
    Ok(())
}

pub(crate) fn run_charset_translation_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let roots = charset_lisp_roots(paths);
    let mut announced = false;

    // The mtime gate this loop used to carry is gone for the same reason the
    // unidata one is: `neovm-core/build.rs` now runs these recipes too, and a
    // gate that asks "is the output newer than the inputs" lets whichever
    // producer ran first win.  Running GNU's awk unconditionally and writing
    // only when the bytes differ is strictly stronger.
    for recipe in generated_lisp::AWK_GENERATED_CHARSET_LISP {
        ensure_generation_inputs(&recipe.dependencies(&roots))?;
        if !announced {
            print_synthetic_step("generate charset translation Lisp (GNU src/admin charsets)");
            announced = true;
        }
        println!("  + {}", recipe.command_line(&roots));
        if options.dry_run {
            continue;
        }
        recipe.regenerate(&roots)?;
    }
    Ok(())
}

pub(crate) fn charset_lisp_roots(paths: &PipelinePaths) -> generated_lisp::GeneratedLispRoots {
    generated_lisp::GeneratedLispRoots {
        unidata_dir: paths.admin_unidata_root.clone(),
        charsets_dir: paths.admin_charsets_root.clone(),
        etc_charsets_dir: paths.etc_root.join("charsets"),
        lisp_root: paths.lisp_root.clone(),
    }
}
