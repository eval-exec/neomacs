//! CEDET Semantic grammar (`*-by.el`, `*-wy.el`) generation and clean sweep.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::Result;
use crate::fresh_build::generators::{
    ensure_generation_input, ensure_output_parent, generated_file_needs_rebuild,
    make_output_writable, remove_file_if_exists,
};
use crate::fresh_build::options::{FreshBuildOptions, PipelinePaths};
use crate::fresh_build::plan::{DomainCleanPermit, SemanticGrammarsClean};
use crate::process::{print_synthetic_step, run_captured_step};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SemanticGrammarKind {
    Bovine,
    Wisent,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SemanticGrammarTarget {
    pub(crate) kind: SemanticGrammarKind,
    pub(crate) source_rel: &'static str,
    pub(crate) output_rel: &'static str,
    pub(crate) grammar_rel: &'static str,
}

pub(crate) const SEMANTIC_GRAMMAR_TARGETS: &[SemanticGrammarTarget] = &[
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Bovine,
        source_rel: "c.by",
        output_rel: "cedet/semantic/bovine/c-by.el",
        grammar_rel: "cedet/semantic/bovine/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Bovine,
        source_rel: "make.by",
        output_rel: "cedet/semantic/bovine/make-by.el",
        grammar_rel: "cedet/semantic/bovine/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Bovine,
        source_rel: "scheme.by",
        output_rel: "cedet/semantic/bovine/scm-by.el",
        grammar_rel: "cedet/semantic/bovine/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Wisent,
        source_rel: "grammar.wy",
        output_rel: "cedet/semantic/grammar-wy.el",
        grammar_rel: "cedet/semantic/wisent/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Wisent,
        source_rel: "java-tags.wy",
        output_rel: "cedet/semantic/wisent/javat-wy.el",
        grammar_rel: "cedet/semantic/wisent/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Wisent,
        source_rel: "js.wy",
        output_rel: "cedet/semantic/wisent/js-wy.el",
        grammar_rel: "cedet/semantic/wisent/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Wisent,
        source_rel: "python.wy",
        output_rel: "cedet/semantic/wisent/python-wy.el",
        grammar_rel: "cedet/semantic/wisent/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Wisent,
        source_rel: "srecode-template.wy",
        output_rel: "cedet/srecode/srt-wy.el",
        grammar_rel: "cedet/semantic/wisent/grammar.el",
    },
];

pub(crate) fn run_semantic_grammar_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    let mut generated = 0usize;
    for target in semantic_grammar_targets(paths) {
        ensure_generation_input(&target.source)?;
        ensure_generation_input(&target.grammar)?;
        if !generated_file_needs_rebuild(&target.output, &[target.source.clone(), target.grammar]) {
            continue;
        }

        if generated == 0 {
            print_synthetic_step("generate semantic grammars (GNU gen-lisp semantic)");
        }
        ensure_output_parent(options, &target.output)?;
        make_output_writable(options, &target.output)?;
        let args = semantic_grammar_args(target.kind, &target.output, &target.source);
        if let Err(err) =
            run_captured_step(options, &options.repo_root, &paths.bootstrap, &args, envs)
        {
            // The generator writes the output before its post-processing step;
            // a failure there must not leave a fresh-mtime output that an
            // incremental run skips.
            let _ = remove_file_if_exists(&target.output);
            return Err(err);
        }
        generated += 1;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub(crate) struct SemanticGrammarJob {
    pub(crate) kind: SemanticGrammarKind,
    pub(crate) source: PathBuf,
    pub(crate) output: PathBuf,
    pub(crate) grammar: PathBuf,
}

pub(crate) fn semantic_grammar_targets(paths: &PipelinePaths) -> Vec<SemanticGrammarJob> {
    SEMANTIC_GRAMMAR_TARGETS
        .iter()
        .map(|target| SemanticGrammarJob {
            kind: target.kind,
            source: paths.admin_grammars_root.join(target.source_rel),
            output: paths.lisp_root.join(target.output_rel),
            grammar: paths.lisp_root.join(target.grammar_rel),
        })
        .collect()
}

pub(crate) fn semantic_grammar_args(
    kind: SemanticGrammarKind,
    output: &Path,
    source: &Path,
) -> Vec<OsString> {
    let (library, function) = match kind {
        SemanticGrammarKind::Bovine => ("semantic/bovine/grammar", "bovine-batch-make-parser"),
        SemanticGrammarKind::Wisent => ("semantic/wisent/grammar", "wisent-batch-make-parser"),
    };

    vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("--eval"),
        OsString::from("(setq load-prefer-newer t)"),
        // Force-load cl-extra so `cl-find-class` is defined. The grammar generator
        // runs on the BOOTSTRAP neomacs, which predates the loaddefs regen that
        // provides cl-find-class's autoload — so it would otherwise error
        // `void-function: cl-find-class`. (GNU's admin/grammars/Makefile sidesteps
        // this by running the generator with the FULLY-BUILT emacs, whose complete
        // loaddefs autoload it; the bootstrap lacks those, so we load it directly.)
        OsString::from("-l"),
        OsString::from("cl-extra"),
        OsString::from("-l"),
        OsString::from(library),
        OsString::from("-f"),
        OsString::from(function),
        OsString::from("-o"),
        output.as_os_str().to_os_string(),
        source.as_os_str().to_os_string(),
    ]
}

pub(crate) fn remove_stale_semantic_grammar_outputs(
    _permit: DomainCleanPermit<SemanticGrammarsClean>,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let files: Vec<PathBuf> = semantic_grammar_targets(paths)
        .into_iter()
        .map(|target| target.output)
        .filter(|path| options.dry_run || path.exists())
        .collect();
    if files.is_empty() {
        return Ok(());
    }

    print_synthetic_step("remove stale semantic grammar outputs");
    if options.dry_run {
        for file in &files {
            println!("  would remove: {}", file.display());
        }
        return Ok(());
    }

    let mut removed = 0usize;
    for file in &files {
        if remove_file_if_exists(file)? {
            removed += 1;
        }
    }
    println!("  INFO  removed {removed} stale semantic grammar outputs");
    Ok(())
}
