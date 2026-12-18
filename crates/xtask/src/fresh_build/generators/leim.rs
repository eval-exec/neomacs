//! LEIM input-method table and `leim-list.el` generation and clean sweep.

use std::ffi::OsString;
use std::fs;
use std::io::Write as IoWrite;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;

use crate::Result;
use crate::fresh_build::compile::makefile_parse::compile_main_needs_rebuild;
use crate::fresh_build::compile::{compile_main_jobs, run_bootstrap_byte_compile_source};
use crate::fresh_build::generators::{
    elisp_string_literal, ensure_generation_input, ensure_output_parent,
    generated_file_needs_rebuild, generated_outputs_need_rebuild, remove_file_if_exists,
};
use crate::fresh_build::options::{FreshBuildOptions, PipelinePaths};
use crate::fresh_build::plan::{DomainCleanPermit, LeimClean};
use crate::process::{print_synthetic_step, run_captured_step, run_captured_wave_job, run_command};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeimGenerationKind {
    TitDic,
    MiscDic,
    Pinyin,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LeimGenerationRule {
    pub(crate) kind: LeimGenerationKind,
    pub(crate) source_rel: &'static str,
    pub(crate) output_rels: &'static [&'static str],
}

#[derive(Debug)]
pub(crate) struct LeimGenerationJob {
    pub(crate) source: PathBuf,
    /// Every file this rule rewrites.  A FAILED job's outputs are deleted so a
    /// partial write cannot mtime-pass as fresh in an incremental run.
    pub(crate) outputs: Vec<PathBuf>,
    pub(crate) args: Vec<OsString>,
}

pub(crate) const LEIM_GENERATION_RULES: &[LeimGenerationRule] = &[
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/CCDOSPY.tit",
        output_rels: &["leim/quail/CCDOSPY.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/Punct.tit",
        output_rels: &["leim/quail/Punct.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/QJ.tit",
        output_rels: &["leim/quail/QJ.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/SW.tit",
        output_rels: &["leim/quail/SW.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/TONEPY.tit",
        output_rels: &["leim/quail/TONEPY.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/4Corner.tit",
        output_rels: &["leim/quail/4Corner.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/ARRAY30.tit",
        output_rels: &["leim/quail/ARRAY30.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/ECDICT.tit",
        output_rels: &["leim/quail/ECDICT.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/ETZY.tit",
        output_rels: &["leim/quail/ETZY.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/Punct-b5.tit",
        output_rels: &["leim/quail/Punct-b5.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/PY-b5.tit",
        output_rels: &["leim/quail/PY-b5.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/QJ-b5.tit",
        output_rels: &["leim/quail/QJ-b5.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/ZOZY.tit",
        output_rels: &["leim/quail/ZOZY.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/cangjie-table.b5",
        output_rels: &["leim/quail/tsang-b5.el", "leim/quail/quick-b5.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/cangjie-table.cns",
        output_rels: &["leim/quail/tsang-cns.el", "leim/quail/quick-cns.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/pinyin.map",
        output_rels: &["leim/quail/PY.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/ziranma.cin",
        output_rels: &["leim/quail/ZIRANMA.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/CTLau.html",
        output_rels: &["leim/quail/CTLau.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/CTLau-b5.html",
        output_rels: &["leim/quail/CTLau-b5.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::Pinyin,
        source_rel: "MISC-DIC/pinyin.map",
        output_rels: &["language/pinyin.el"],
    },
];

pub(crate) fn run_leim_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    let titdic_cnv = paths.lisp_root.join("international/titdic-cnv.el");
    if compile_main_needs_rebuild(&titdic_cnv) {
        print_synthetic_step("compile leim generator (GNU gen-lisp leim)");
        run_bootstrap_byte_compile_source(options, paths, envs, &titdic_cnv)?;
    }

    let quail_dir = paths.lisp_root.join("leim/quail");
    if !options.dry_run {
        fs::create_dir_all(&quail_dir)?;
    }

    let mut generation_jobs = Vec::new();
    for rule in LEIM_GENERATION_RULES {
        let source = paths.leim_root.join(rule.source_rel);
        ensure_generation_input(&source)?;
        let outputs = rule
            .output_rels
            .iter()
            .map(|rel| paths.lisp_root.join(rel))
            .collect::<Vec<_>>();
        // The converter is a real prerequisite even though GNU's leim rules
        // list only the dictionary: bootstrap-clean used to force these
        // outputs, and an incremental build must still regenerate them when
        // the conversion code changes.
        if !generated_outputs_need_rebuild(&outputs, &[source.clone(), titdic_cnv.clone()]) {
            continue;
        }

        for output in &outputs {
            ensure_output_parent(options, output)?;
        }
        let args = leim_generation_args(rule.kind, &quail_dir, &source, &outputs[0]);
        generation_jobs.push(LeimGenerationJob {
            source,
            outputs,
            args,
        });
    }

    if !generation_jobs.is_empty() {
        print_synthetic_step("generate leim sources (GNU gen-lisp leim)");
        let jobs = compile_main_jobs();
        println!(
            "  INFO  generating {} LEIM source rule{} with {jobs} parallel jobs",
            generation_jobs.len(),
            if generation_jobs.len() == 1 { "" } else { "s" }
        );
        let errors = run_leim_generation_jobs(options, paths, envs, generation_jobs, jobs)?;
        if !errors.is_empty() {
            eprintln!(
                "  ERROR  {} LEIM generation job{} failed:",
                errors.len(),
                if errors.len() == 1 { "" } else { "s" }
            );
            for error in &errors {
                eprintln!("    - {error}");
            }
            return Err(leim_generation_failure_summary(&errors).into());
        }
    }

    run_leim_list_generation(options, paths, envs)?;
    Ok(())
}

pub(crate) fn run_leim_generation_jobs(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    jobs_to_run: Vec<LeimGenerationJob>,
    jobs: usize,
) -> Result<Vec<String>> {
    if options.dry_run {
        return Ok(jobs_to_run
            .iter()
            .filter_map(|job| {
                run_command(
                    options,
                    &options.repo_root,
                    &paths.bootstrap,
                    &job.args,
                    envs,
                )
                .err()
                .map(|err| format!("{} ({err})", job.source.display()))
            })
            .collect());
    }

    let started = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(jobs).build()?;
    let errors: Vec<String> = pool.install(|| {
        jobs_to_run
            .par_iter()
            .filter_map(|job| {
                run_captured_wave_job(
                    options,
                    &options.repo_root,
                    &paths.bootstrap,
                    &job.args,
                    envs,
                )
                .err()
                .map(|err| {
                    // Never leave a failed conversion's partial output with a
                    // fresh mtime — an incremental retry would skip it.
                    for output in &job.outputs {
                        let _ = fs::remove_file(output);
                    }
                    format!("{} ({err})", job.source.display())
                })
            })
            .collect()
    });
    println!(
        "  INFO  finished {} LEIM generation job{} ({} failed) in {}ms",
        jobs_to_run.len(),
        if jobs_to_run.len() == 1 { "" } else { "s" },
        errors.len(),
        started.elapsed().as_millis(),
    );
    Ok(errors)
}

pub(crate) fn leim_generation_failure_summary(errors: &[String]) -> String {
    format!(
        "LEIM generation failed for {} source rule{}",
        errors.len(),
        if errors.len() == 1 { "" } else { "s" }
    )
}

pub(crate) fn run_leim_list_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    let leim_dir = paths.lisp_root.join("leim");
    let leim_ext = paths.leim_root.join("leim-ext.el");
    ensure_generation_input(&leim_ext)?;

    let output = leim_dir.join("leim-list.el");
    let mut dependencies = leim_generated_output_paths(paths);
    dependencies.push(leim_ext.clone());
    // The updater that writes the list; bootstrap-clean used to force the
    // regeneration, so an incremental build must track it explicitly.
    dependencies.push(paths.lisp_root.join("international/quail.el"));
    if !generated_file_needs_rebuild(&output, &dependencies) {
        return Ok(());
    }

    print_synthetic_step("generate lisp/leim/leim-list.el (GNU gen-lisp leim)");
    if !options.dry_run {
        ensure_output_parent(options, &output)?;
        let _ = remove_file_if_exists(&output)?;
    }

    let args = leim_list_generation_args(&leim_dir);
    if let Err(err) = run_captured_step(options, &options.repo_root, &paths.bootstrap, &args, envs)
    {
        // The updater saves the list before it returns, so a failure can
        // leave a complete-looking file that the next incremental run would
        // accept as current and skip the leim-ext.el append.
        if !options.dry_run {
            let _ = remove_file_if_exists(&output);
        }
        return Err(err);
    }
    if !options.dry_run {
        if let Err(err) = append_leim_ext(&output, &leim_ext) {
            // The list exists without its extension contents.  Delete it so an
            // incremental retry does not accept the partial file by mtime.
            let _ = remove_file_if_exists(&output);
            return Err(err);
        }
    }
    Ok(())
}

pub(crate) fn leim_generated_output_paths(paths: &PipelinePaths) -> Vec<PathBuf> {
    LEIM_GENERATION_RULES
        .iter()
        .flat_map(|rule| {
            rule.output_rels
                .iter()
                .map(|rel| paths.lisp_root.join(rel))
                .collect::<Vec<_>>()
        })
        .collect()
}

pub(crate) fn leim_generation_args(
    kind: LeimGenerationKind,
    quail_dir: &Path,
    source: &Path,
    output: &Path,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("-l"),
        OsString::from("titdic-cnv"),
        OsString::from("-f"),
    ];
    match kind {
        LeimGenerationKind::TitDic => {
            args.push(OsString::from("batch-tit-dic-convert"));
            args.push(OsString::from("-dir"));
            args.push(quail_dir.as_os_str().to_os_string());
            args.push(source.as_os_str().to_os_string());
        }
        LeimGenerationKind::MiscDic => {
            args.push(OsString::from("batch-tit-miscdic-convert"));
            args.push(OsString::from("-dir"));
            args.push(quail_dir.as_os_str().to_os_string());
            args.push(source.as_os_str().to_os_string());
        }
        LeimGenerationKind::Pinyin => {
            args.push(OsString::from("tit-pinyin-convert"));
            args.push(source.as_os_str().to_os_string());
            args.push(output.as_os_str().to_os_string());
        }
    }
    args
}

pub(crate) fn leim_list_generation_args(leim_dir: &Path) -> Vec<OsString> {
    vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        // The rule runs because quail.el or leim-ext.el changed; loading a
        // stale quail.elc would update the list with the old converter.
        OsString::from("--eval"),
        OsString::from("(setq load-prefer-newer t)"),
        OsString::from("-l"),
        OsString::from("international/quail"),
        OsString::from("--eval"),
        OsString::from(format!(
            "(update-leim-list-file (unmsys--file-name {}))",
            elisp_string_literal(leim_dir)
        )),
    ]
}

pub(crate) fn append_leim_ext(output: &Path, leim_ext: &Path) -> Result<()> {
    let contents = fs::read_to_string(leim_ext)?;
    let append = leim_ext_append_contents(&contents);
    #[expect(
        clippy::disallowed_methods,
        reason = "Build-tooling in-place step on a generated build input or output; shipped artifacts are published through the seam."
    )]
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(output)?;
    file.write_all(append.as_bytes())?;
    Ok(())
}

pub(crate) fn leim_ext_append_contents(contents: &str) -> String {
    let mut output = String::new();
    for line in contents.lines() {
        if !line.starts_with(';') {
            output.push_str(line);
            output.push('\n');
            continue;
        }

        let mut chars = line.chars();
        if chars.next() != Some(';') {
            continue;
        }
        let semicolons = chars.by_ref().take_while(|ch| *ch == ';').count();
        let rest = &line[1 + semicolons..];
        if let Some(payload) = rest.strip_prefix("inc ") {
            output.push(';');
            for _ in 0..semicolons {
                output.push(';');
            }
            output.push(' ');
            output.push_str(payload);
            output.push('\n');
        }
    }
    output
}

pub(crate) fn generated_leim_source_files(paths: &PipelinePaths) -> Vec<PathBuf> {
    let mut files = leim_generated_output_paths(paths);
    files.push(paths.lisp_root.join("leim/leim-list.el"));
    files.sort();
    files.dedup();
    files
}

pub(crate) fn remove_stale_generated_leim_sources(
    _permit: DomainCleanPermit<LeimClean>,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let files = generated_leim_source_files(paths);
    let existing = files
        .into_iter()
        .filter(|path| options.dry_run || path.exists())
        .collect::<Vec<_>>();
    if existing.is_empty() {
        return Ok(());
    }

    print_synthetic_step("remove stale generated LEIM sources");
    if options.dry_run {
        for file in &existing {
            println!("  would remove: {}", file.display());
        }
        return Ok(());
    }

    let mut removed = 0usize;
    for file in &existing {
        if remove_file_if_exists(file)? {
            removed += 1;
        }
    }
    println!("  INFO  removed {removed} stale generated LEIM source files");
    Ok(())
}
