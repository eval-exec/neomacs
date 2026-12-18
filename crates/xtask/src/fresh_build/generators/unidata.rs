//! Unicode property Lisp generation (`uni-*.el`, `charprop.el`, emoji/scripts/
//! confusable/idna tables, and `admin/unidata/unidata.txt`).

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::Result;
use crate::fresh_build::bootstrap_inputs;
use crate::fresh_build::compile::compile_main_jobs;
use crate::fresh_build::compile::makefile_parse::bytecode_needs_rebuild;
use crate::fresh_build::generators::{
    GeneratedLispJob, ensure_generation_input, ensure_generation_inputs, ensure_output_parent,
    generated_file_needs_rebuild, generated_lisp, generated_lisp_failure_summary,
    make_output_writable, run_generated_lisp_jobs,
};
use crate::fresh_build::options::{FreshBuildOptions, PipelinePaths};
use crate::fresh_build::plan::BytecodePlan;
use crate::process::{
    print_redirected_command, print_synthetic_step, redirected_command_failure, run_captured_step,
    tool_program,
};

/// Run GNU's awk-generated Lisp recipes, from the one table
/// `neovm-core/build.rs` also runs.
///
/// This used to spell both rules out by hand -- output path, script path, the
/// two data files, an mtime gate, `run_awk_files_to_output` -- once per file,
/// while `neovm-core/build.rs` spelled the SAME two files out again in Rust
/// and got different bytes.  Ledger 206 made the recipe the single source of
/// truth; both callers now iterate [`generated_lisp::AWK_GENERATED_UNICODE_LISP`].
///
/// The mtime gate went with it, and deliberately.  It is what let the other
/// producer win: `neovm-core/build.rs` runs first inside `fresh-build` (the
/// `cargo build` step), so by the time this ran, the output was newer than
/// every input and the gate said "nothing to do" -- leaving that build
/// script's bytes in the tree.  Running awk unconditionally costs about 50 ms
/// for both files and writing only on a real change is strictly stronger than
/// an mtime comparison: an identical rewrite would move the `.el` past the
/// `.elc` compiled from it, which is the staleness this whole family is about.

pub(crate) fn run_unidata_awk_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let roots = generated_lisp::GeneratedLispRoots {
        unidata_dir: paths.admin_unidata_root.clone(),
        charsets_dir: paths.admin_charsets_root.clone(),
        etc_charsets_dir: paths.etc_root.join("charsets"),
        lisp_root: paths.lisp_root.clone(),
    };
    let mut announced = false;

    for recipe in generated_lisp::AWK_GENERATED_UNICODE_LISP {
        ensure_generation_inputs(&recipe.dependencies(&roots))?;
        if !announced {
            print_synthetic_step("generate Unicode AWK Lisp helpers (GNU src/admin unidata)");
            announced = true;
        }
        println!("  + {}", recipe.command_line(&roots));
        if options.dry_run {
            continue;
        }
        make_output_writable(options, &recipe.output_path(&roots))?;
        match recipe.regenerate(&roots)? {
            generated_lisp::Regenerated::Unchanged => {
                println!("  INFO  {} already current", recipe.output);
            }
            generated_lisp::Regenerated::Written => {
                println!("  INFO  wrote lisp/{}", recipe.output);
            }
        }
    }

    Ok(())
}

/// Whether `run_unidata_lisp_generation` would perform any work for this run.
pub(crate) fn unidata_lisp_needs_work(
    paths: &PipelinePaths,
    bytecode_plan: &BytecodePlan,
) -> Result<bool> {
    let force_regenerate = bytecode_plan.invalidates(bootstrap_inputs::InvalidationDomain::Unidata);
    if force_regenerate {
        return Ok(true);
    }
    let unidata_gen = paths.admin_unidata_root.join("unidata-gen.el");
    if !unidata_gen.is_file() {
        return Ok(true);
    }
    let unifiles = unidata_generated_lisp_files(paths)?;
    let unidata_txt = paths.admin_unidata_root.join("unidata.txt");
    let unifile_deps = vec![
        unidata_gen.clone(),
        paths.admin_unidata_root.join("UnicodeData.txt"),
        paths.admin_unidata_root.join("BidiMirroring.txt"),
        paths.admin_unidata_root.join("BidiBrackets.txt"),
        unidata_txt,
    ];
    if unifiles
        .iter()
        .any(|output| generated_file_needs_rebuild(output, &unifile_deps))
    {
        return Ok(true);
    }
    let charprop_output = paths.lisp_root.join("international/charprop.el");
    let mut charprop_deps = Vec::with_capacity(unifiles.len() + 1);
    charprop_deps.push(unidata_gen.clone());
    charprop_deps.extend(unifiles);
    if generated_file_needs_rebuild(&charprop_output, &charprop_deps) {
        return Ok(true);
    }
    let extra_jobs = unidata_extra_lisp_jobs(paths, &unidata_gen)?;
    Ok(extra_jobs
        .iter()
        .any(|job| generated_file_needs_rebuild(&job.output, &job.dependencies)))
}

pub(crate) fn run_unidata_lisp_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    bytecode_plan: &BytecodePlan,
) -> Result<()> {
    let force_regenerate = bytecode_plan.invalidates(bootstrap_inputs::InvalidationDomain::Unidata);
    let unidata_gen = paths.admin_unidata_root.join("unidata-gen.el");
    ensure_generation_input(&unidata_gen)?;

    let unifiles = unidata_generated_lisp_files(paths)?;
    let unidata_txt = paths.admin_unidata_root.join("unidata.txt");
    let unifile_deps = vec![
        unidata_gen.clone(),
        paths.admin_unidata_root.join("UnicodeData.txt"),
        paths.admin_unidata_root.join("BidiMirroring.txt"),
        paths.admin_unidata_root.join("BidiBrackets.txt"),
        unidata_txt.clone(),
    ];
    ensure_generation_inputs(&unifile_deps[..unifile_deps.len() - 1])?;

    let unifiles_need_rebuild = force_regenerate
        || unifiles
            .iter()
            .any(|output| generated_file_needs_rebuild(output, &unifile_deps));
    let charprop_output = paths.lisp_root.join("international/charprop.el");
    let mut charprop_deps = Vec::with_capacity(unifiles.len() + 1);
    charprop_deps.push(unidata_gen.clone());
    charprop_deps.extend(unifiles.iter().cloned());
    let charprop_needs_rebuild = force_regenerate
        || unifiles_need_rebuild
        || generated_file_needs_rebuild(&charprop_output, &charprop_deps);

    let extra_jobs = unidata_extra_lisp_jobs(paths, &unidata_gen)?;
    let extra_needs_rebuild = force_regenerate
        || extra_jobs
            .iter()
            .any(|job| generated_file_needs_rebuild(&job.output, &job.dependencies));

    if !unifiles_need_rebuild && !charprop_needs_rebuild && !extra_needs_rebuild {
        return Ok(());
    }

    print_synthetic_step("generate Unicode Lisp data (GNU src/admin unidata)");
    run_unidata_txt_generation(options, paths, force_regenerate)?;
    if force_regenerate || bytecode_needs_rebuild(&unidata_gen) {
        let args = vec![
            OsString::from("--batch"),
            OsString::from("--no-site-file"),
            OsString::from("--no-site-lisp"),
            OsString::from("-f"),
            OsString::from("batch-byte-compile"),
            unidata_gen.as_os_str().to_os_string(),
        ];
        run_captured_step(options, &options.repo_root, &paths.bootstrap, &args, envs)?;
    }

    if unifiles_need_rebuild {
        let unifile_jobs = unidata_gen_file_jobs(
            options,
            paths,
            &unifiles,
            &unifile_deps,
            &unidata_txt,
            force_regenerate,
        )?;
        if !unifile_jobs.is_empty() {
            let jobs = compile_main_jobs();
            println!(
                "  INFO  generating {} Unicode property .el files with {jobs} parallel jobs",
                unifile_jobs.len(),
            );
            let errors = run_generated_lisp_jobs(options, paths, envs, unifile_jobs)?;
            if !errors.is_empty() {
                eprintln!(
                    "  ERROR  {} Unicode property job{} failed:",
                    errors.len(),
                    if errors.len() == 1 { "" } else { "s" }
                );
                for error in &errors {
                    eprintln!("    - {error}");
                }
                return Err(generated_lisp_failure_summary(&errors).into());
            }
        }
    }

    if charprop_needs_rebuild {
        run_unidata_generator_function(
            options,
            paths,
            envs,
            "unidata-gen-charprop",
            &charprop_output,
            &[],
        )?;
    }

    let extra_jobs = unidata_extra_jobs_to_run(options, extra_jobs, force_regenerate)?;
    if !extra_jobs.is_empty() {
        let jobs = compile_main_jobs();
        println!(
            "  INFO  generating {} extra Unicode .el files with {jobs} parallel jobs",
            extra_jobs.len(),
        );
        let errors = run_generated_lisp_jobs(options, paths, envs, extra_jobs)?;
        if !errors.is_empty() {
            eprintln!(
                "  ERROR  {} extra Unicode job{} failed:",
                errors.len(),
                if errors.len() == 1 { "" } else { "s" }
            );
            for error in &errors {
                eprintln!("    - {error}");
            }
            return Err(generated_lisp_failure_summary(&errors).into());
        }
    }

    Ok(())
}

pub(crate) fn unidata_gen_file_jobs(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    unifiles: &[PathBuf],
    dependencies: &[PathBuf],
    unidata_txt: &Path,
    force_regenerate: bool,
) -> Result<Vec<GeneratedLispJob>> {
    let mut jobs = Vec::new();
    for output in unifiles {
        if !force_regenerate && !generated_file_needs_rebuild(output, dependencies) {
            continue;
        }
        ensure_output_parent(options, output)?;
        make_output_writable(options, output)?;
        jobs.push(GeneratedLispJob {
            name: format!("{} (GNU unidata-gen-file)", output.display()),
            args: unidata_gen_file_args(paths, output, unidata_txt),
            output: Some(output.clone()),
        });
    }
    Ok(jobs)
}

pub(crate) fn unidata_extra_jobs_to_run(
    options: &FreshBuildOptions,
    jobs: Vec<UnidataExtraJob>,
    force_regenerate: bool,
) -> Result<Vec<GeneratedLispJob>> {
    let mut jobs_to_run = Vec::new();
    for job in jobs {
        if !force_regenerate && !generated_file_needs_rebuild(&job.output, &job.dependencies) {
            continue;
        }
        ensure_output_parent(options, &job.output)?;
        make_output_writable(options, &job.output)?;
        jobs_to_run.push(GeneratedLispJob {
            name: format!("{} (GNU unidata)", job.output.display()),
            args: job.args,
            output: Some(job.output),
        });
    }
    Ok(jobs_to_run)
}

#[derive(Debug)]
pub(crate) struct UnidataExtraJob {
    pub(crate) output: PathBuf,
    pub(crate) dependencies: Vec<PathBuf>,
    pub(crate) args: Vec<OsString>,
}

pub(crate) fn unidata_extra_lisp_jobs(
    paths: &PipelinePaths,
    unidata_gen: &Path,
) -> Result<Vec<UnidataExtraJob>> {
    let output = |name: &str| paths.lisp_root.join("international").join(name);
    let admin = |name: &str| paths.admin_unidata_root.join(name);
    let unidata_gen_os = unidata_gen.as_os_str().to_os_string();
    let admin_dir_os = paths.admin_unidata_root.as_os_str().to_os_string();

    let specs = [
        (
            "emoji-labels.el",
            vec![
                paths.lisp_root.join("international/emoji.el"),
                admin("emoji-test.txt"),
            ],
            vec![
                OsString::from("--batch"),
                OsString::from("--no-site-file"),
                OsString::from("--no-site-lisp"),
                OsString::from("-l"),
                OsString::from("emoji.el"),
                OsString::from("-f"),
                OsString::from("emoji--generate-file"),
            ],
        ),
        (
            "uni-scripts.el",
            vec![
                unidata_gen.to_path_buf(),
                admin("Scripts.txt"),
                admin("ScriptExtensions.txt"),
                admin("PropertyValueAliases.txt"),
            ],
            unidata_generator_args(&admin_dir_os, &unidata_gen_os, "unidata-gen-scripts"),
        ),
        (
            "uni-confusable.el",
            vec![unidata_gen.to_path_buf(), admin("confusables.txt")],
            unidata_generator_args(&admin_dir_os, &unidata_gen_os, "unidata-gen-confusable"),
        ),
        (
            "idna-mapping.el",
            vec![unidata_gen.to_path_buf(), admin("IdnaMappingTable.txt")],
            unidata_generator_args(&admin_dir_os, &unidata_gen_os, "unidata-gen-idna-mapping"),
        ),
    ];

    specs
        .into_iter()
        .map(|(name, dependencies, mut args)| {
            ensure_generation_inputs(&dependencies)?;
            let output = output(name);
            args.push(output.as_os_str().to_os_string());
            Ok(UnidataExtraJob {
                output,
                dependencies,
                args,
            })
        })
        .collect()
}

pub(crate) fn unidata_generator_args(
    admin_dir: &OsString,
    unidata_gen: &OsString,
    function: &str,
) -> Vec<OsString> {
    vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("-L"),
        admin_dir.clone(),
        OsString::from("-l"),
        unidata_gen.clone(),
        OsString::from("-f"),
        OsString::from(function),
    ]
}

pub(crate) fn unidata_gen_file_args(
    paths: &PipelinePaths,
    output: &Path,
    unidata_txt: &Path,
) -> Vec<OsString> {
    let mut args = unidata_generator_args(
        &paths.admin_unidata_root.as_os_str().to_os_string(),
        &paths
            .admin_unidata_root
            .join("unidata-gen.el")
            .as_os_str()
            .to_os_string(),
        "unidata-gen-file",
    );
    args.push(output.as_os_str().to_os_string());
    args.push(paths.admin_unidata_root.as_os_str().to_os_string());
    args.push(unidata_txt.as_os_str().to_os_string());
    args
}

pub(crate) fn run_unidata_generator_function(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    function: &str,
    output: &Path,
    extra_args: &[OsString],
) -> Result<()> {
    ensure_output_parent(options, output)?;
    make_output_writable(options, output)?;
    let mut args = unidata_generator_args(
        &paths.admin_unidata_root.as_os_str().to_os_string(),
        &paths
            .admin_unidata_root
            .join("unidata-gen.el")
            .as_os_str()
            .to_os_string(),
        function,
    );
    args.push(output.as_os_str().to_os_string());
    args.extend(extra_args.iter().cloned());
    let result = run_captured_step(options, &options.repo_root, &paths.bootstrap, &args, envs);
    if result.is_err() && !options.dry_run {
        // Same partial-output rule as `run_generated_lisp_jobs`.
        let _ = fs::remove_file(output);
    }
    result
}

pub(crate) fn run_unidata_txt_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    force_regenerate: bool,
) -> Result<()> {
    let unicode_data = paths.admin_unidata_root.join("UnicodeData.txt");
    let output = paths.admin_unidata_root.join("unidata.txt");
    ensure_generation_input(&unicode_data)?;
    let deps = vec![unicode_data.clone()];
    if !force_regenerate && !generated_file_needs_rebuild(&output, &deps) {
        return Ok(());
    }
    ensure_output_parent(options, &output)?;
    make_output_writable(options, &output)?;
    run_sed_unicode_data_to_output(options, &unicode_data, &output)
}

pub(crate) fn unidata_generated_lisp_files(paths: &PipelinePaths) -> Result<Vec<PathBuf>> {
    let contents = fs::read_to_string(paths.admin_unidata_root.join("unidata-gen.el"))?;
    Ok(unidata_generated_lisp_file_names_from_str(&contents)
        .into_iter()
        .map(|name| paths.lisp_root.join("international").join(name))
        .collect())
}

pub(crate) fn unidata_generated_lisp_file_names_from_str(contents: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for line in contents.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("(\"uni-") else {
            continue;
        };
        let Some((name_rest, _)) = rest.split_once('"') else {
            continue;
        };
        let name = format!("uni-{name_rest}");
        if name.ends_with(".el") && seen.insert(name.clone()) {
            out.push(name);
        }
    }
    out.sort();
    out
}

pub(crate) fn run_sed_unicode_data_to_output(
    options: &FreshBuildOptions,
    input: &Path,
    output: &Path,
) -> Result<()> {
    let sed = tool_program("sed");
    let args = vec![
        OsString::from("-e"),
        OsString::from(r#"s/\([^;]*\);\(.*\)/(#x\1 "\2")/"#),
        OsString::from("-e"),
        OsString::from(r#"s/;/" "/g"#),
    ];
    print_redirected_command(sed.as_os_str(), &args, Some(input), output);
    if options.dry_run {
        return Ok(());
    }

    let input_file = fs::File::open(input)?;
    let cmd_output = Command::new(&sed)
        .args(args.iter().map(OsString::as_os_str))
        .stdin(input_file)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?
        .wait_with_output()?;
    if !cmd_output.status.success() {
        return Err(redirected_command_failure(
            &sed,
            &args,
            Some(input),
            output,
            cmd_output.status,
        )
        .into());
    }
    // Preserve `output`'s mtime when the generated bytes are identical so a
    // forced unidata bootstrap does not push `admin/unidata/unidata.txt` past
    // unchanged `lisp/international/uni-*.el` files.
    if fs::read(output).is_ok_and(|existing| existing == cmd_output.stdout) {
        return Ok(());
    }
    neomacs_atomic_publish::rewrite_atomically(output, &cmd_output.stdout)?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn generated_unidata_source_files(paths: &PipelinePaths) -> Result<Vec<PathBuf>> {
    let mut files = vec![
        paths.lisp_root.join("international/charprop.el"),
        paths.lisp_root.join("international/emoji-labels.el"),
        paths.lisp_root.join("international/idna-mapping.el"),
        paths.lisp_root.join("international/uni-confusable.el"),
        paths.lisp_root.join("international/uni-scripts.el"),
    ];
    files.extend(
        generated_lisp::AWK_GENERATED_UNICODE_LISP
            .iter()
            .map(|recipe| paths.lisp_root.join(recipe.output)),
    );
    files.extend(unidata_generated_lisp_files(paths)?);
    files.sort();
    files.dedup();
    Ok(files)
}

#[cfg(test)]
pub(crate) fn generated_unidata_admin_files(paths: &PipelinePaths) -> Vec<PathBuf> {
    vec![
        paths.admin_unidata_root.join("unidata.txt"),
        paths.admin_unidata_root.join("unidata-gen.elc"),
        paths.admin_unidata_root.join("uvs.elc"),
    ]
}

// The bootstrap-clean unidata removal is deliberately GONE: deleting
// charprop.el/uni-*.el hours before the step that can regenerate them
// turned every interrupted fresh-build into a tree-wide unicode-property
// outage. Generation overwrites in place and failed jobs delete their
// own output (see `GeneratedLispJob::output`); the file-set helpers
// below survive as test-only pins of the GNU gen-clean shape.
