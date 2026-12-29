//! File-name completion (GNU `file_name_completion`, src/dired.c).
//!
//! GNU reads the directory once. Each entry goes through every test, the
//! predicate included, before the next entry is read. Lisp can see the order
//! of the calls and can change the variables in between, so the loop here
//! keeps that shape and reads each variable where GNU reads it.

use super::{
    ensure_trailing_slash_lisp, expect_args_range, expect_lisp_string, file_name_value, intern,
};
use crate::emacs_core::builtins::{self, search::FastStringMatchSyntax};
use crate::emacs_core::error::{EvalResult, Flow};
use crate::emacs_core::eval::{Context, SpecpdlRootSlot};
use crate::emacs_core::value::{Value, equal_value};
use crate::emacs_core::{fileio, fns, minibuffer};
use crate::heap_types::LispString;

/// `(file-name-completion FILE DIRECTORY &optional PREDICATE)`
pub(crate) fn builtin_file_name_completion(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args_range("file-name-completion", &args, 2, 3)?;
    let predicate = args.get(2).copied().unwrap_or(Value::NIL);
    complete_file_name(eval, args[0], args[1], Wanted::CommonPrefix { predicate })
}

/// `(file-name-all-completions FILE DIRECTORY)`
pub(crate) fn builtin_file_name_all_completions(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args_range("file-name-all-completions", &args, 2, 2)?;
    complete_file_name(eval, args[0], args[1], Wanted::AllMatches)
}

/// Which of the two functions was called (GNU's `all_flag`).
#[derive(Clone, Copy)]
enum Wanted {
    CommonPrefix { predicate: Value },
    AllMatches,
}

impl Wanted {
    fn operation(self) -> Value {
        Value::symbol(match self {
            Self::CommonPrefix { .. } => "file-name-completion",
            Self::AllMatches => "file-name-all-completions",
        })
    }

    fn handler_arguments(self, file: Value, directory: Value) -> Vec<Value> {
        let mut arguments = vec![self.operation(), file, directory];
        match self {
            Self::CommonPrefix { predicate } => arguments.push(predicate),
            Self::AllMatches => {}
        }
        arguments
    }
}

fn complete_file_name(
    eval: &mut Context,
    file: Value,
    directory: Value,
    wanted: Wanted,
) -> EvalResult {
    let count = eval.specpdl().len();
    eval.push_specpdl_root(file);
    let result = (|| {
        let directory = fileio::builtin_expand_file_name(eval, &[directory, Value::NIL])?;
        eval.push_specpdl_root(directory);
        // GNU asks for a handler of DIRECTORY first, then of FILE.
        for name in [directory, file] {
            let name = expect_lisp_string("find-file-name-handler", &name)?;
            let handler =
                fileio::find_file_name_handler_lisp_for_eval(eval, &name, wanted.operation());
            if !handler.is_nil() {
                return eval.funcall_general(handler, wanted.handler_arguments(file, directory));
            }
        }
        eval.try_specbind_or_unwind_to(
            eval.specpdl().len(),
            intern("default-directory"),
            directory,
        )?;
        complete_in_directory(eval, file, directory, wanted)
    })();
    eval.unbind_to_with_result(count, result)
}

/// What entries are compared with (dired.c:548-573).
struct Prefix {
    /// The text the user typed. Recomposed when the coding system decomposes
    /// characters, so that it compares equal to decoded entries.
    text: SpecpdlRootSlot,
    /// The same text as the directory would store it.
    encoded: LispString,
    check: DecodedCheck,
}

/// GNU `check_decoded`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DecodedCheck {
    NotNeeded,
    /// The coding system decomposes characters: "a" is then an encoded prefix
    /// of "a-ring" but not a real one, so decoded names are compared too.
    Needed,
}

impl Prefix {
    fn new(ctx: &mut Context, file: Value) -> Result<Self, Flow> {
        let text = expect_lisp_string("file-name-completion", &file)?;
        let encoded = fileio::encode_file_name_lisp(ctx, &text)?;
        let coding = neovm_text::encoding::file_name_coding_system(ctx);
        let decomposes = !coding.is_nil() && {
            let plist = builtins::coding_system_plist(ctx, &[coding])?;
            builtins::builtin_plist_get(&[plist, Value::symbol("decomposed-characters")])?
                .is_truthy()
        };
        let (file, check) = if !decomposes {
            (file, DecodedCheck::NotNeeded)
        } else if text.is_multibyte() {
            let recomposed = fileio::decode_file_name_lisp(ctx, encoded.as_bytes())?;
            (file_name_value(recomposed), DecodedCheck::Needed)
        } else {
            (file, DecodedCheck::Needed)
        };
        Ok(Self {
            text: ctx.push_specpdl_root_slot(file),
            encoded,
            check,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Directory,
    Other,
}

/// GNU `includeall`: whether a name that could be left out is still kept.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Excludable {
    /// Only such names were seen so far.
    Kept,
    /// A better name was seen.
    Skipped,
}

/// GNU `matchcount`, which only tells one match from several.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Matches {
    None,
    One,
    Several,
}

impl Matches {
    fn add(&mut self) {
        *self = match self {
            Self::None => Self::One,
            Self::One | Self::Several => Self::Several,
        };
    }
}

/// The best match so far; `size` of its characters are common to all matches.
struct Best {
    name: SpecpdlRootSlot,
    size: usize,
    matches: Matches,
}

impl Best {
    fn forget(&mut self, ctx: &mut Context) {
        ctx.set_specpdl_root_slot(&self.name, Value::NIL);
        self.size = 0;
        self.matches = Matches::None;
    }
}

fn complete_in_directory(
    ctx: &mut Context,
    file: Value,
    directory: Value,
    wanted: Wanted,
) -> EvalResult {
    let prefix = Prefix::new(ctx, file)?;
    let directory = expect_lisp_string("file-name-completion", &directory)?;
    let mut entries = fileio::DirectoryNameSource::open(ctx, &directory)?;
    let current = ctx.push_specpdl_root_slot(Value::NIL);
    let all = ctx.push_specpdl_root_slot(Value::NIL);
    let mut best = Best {
        name: ctx.push_specpdl_root_slot(Value::NIL),
        size: 0,
        matches: Matches::None,
    };
    let mut excludable = Excludable::Kept;

    while let Some(raw_name) = entries.next_name(ctx)? {
        ctx.maybe_quit()?;
        let raw = raw_name.as_bytes();
        let encoded = prefix.encoded.as_bytes();
        // Encoded names can only be compared byte by byte. When letter-case
        // is ignored, only their length counts here.
        if raw.len() < encoded.len() || (!ignore_case(ctx) && !raw.starts_with(encoded)) {
            continue;
        }
        let name = file_name_value(fileio::decode_file_name_lisp(ctx, raw)?);
        ctx.set_specpdl_root_slot(&current, name);
        let file = ctx.specpdl_root_value(&prefix.text);
        let file_len = char_count(file);
        if ignore_case(ctx)
            && !same_text(ctx, name, (0, Some(file_len)), file, Some(file_len), true)?
        {
            continue;
        }
        let kind = if entries.entry_path(&raw_name).is_dir() {
            EntryKind::Directory
        } else {
            EntryKind::Other
        };

        if let Wanted::CommonPrefix { .. } = wanted {
            let trivial = kind == EntryKind::Directory && matches!(raw, b"." | b"..");
            let can_exclude = trivial
                || (raw.len() > encoded.len()
                    && has_ignored_extension(ctx, name, raw.len(), kind)?);
            match (excludable, can_exclude) {
                (Excludable::Skipped, true) => continue,
                (Excludable::Kept, false) => {
                    excludable = Excludable::Skipped;
                    best.forget(ctx);
                }
                (Excludable::Kept, true) | (Excludable::Skipped, false) => {}
            }
        }

        if !matches_completion_regexps(ctx, name)? {
            continue;
        }
        let name = match kind {
            EntryKind::Directory => {
                let name = expect_lisp_string("file-name-as-directory", &name)?;
                file_name_value(ensure_trailing_slash_lisp(&name))
            }
            EntryKind::Other => name,
        };
        ctx.set_specpdl_root_slot(&current, name);

        if let Wanted::CommonPrefix { predicate } = wanted
            && !predicate.is_nil()
            && ctx.funcall_general(predicate, vec![name])?.is_nil()
        {
            continue;
        }
        let name = ctx.specpdl_root_value(&current);
        let file = ctx.specpdl_root_value(&prefix.text);
        let file_len = char_count(file);
        if prefix.check == DecodedCheck::Needed && file_len <= char_count(name) {
            let ignore = ignore_case(ctx);
            if !same_text(ctx, name, (0, Some(file_len)), file, Some(file_len), ignore)? {
                continue;
            }
        }

        match wanted {
            Wanted::AllMatches => {
                let rest = ctx.specpdl_root_value(&all);
                ctx.set_specpdl_root_slot(&all, Value::cons(name, rest));
            }
            Wanted::CommonPrefix { .. } => {
                best.matches.add();
                if ctx.specpdl_root_value(&best.name).is_nil() {
                    ctx.set_specpdl_root_slot(&best.name, name);
                    best.size = char_count(name);
                    continue;
                }
                narrow(ctx, &mut best, name, file, kind)?;
                // Once only the typed text is common, no later entry can
                // change the answer, except in letter-case.
                if best.size <= file_len
                    && excludable == Excludable::Skipped
                    && (!ignore_case(ctx) || best.size == 0)
                    && best.matches == Matches::Several
                {
                    break;
                }
            }
        }
    }

    match wanted {
        Wanted::AllMatches => Ok(ctx.specpdl_root_value(&all)),
        Wanted::CommonPrefix { .. } => {
            let name = ctx.specpdl_root_value(&best.name);
            let file = ctx.specpdl_root_value(&prefix.text);
            if name.is_nil() {
                Ok(Value::NIL)
            } else if best.matches == Matches::One && equal_value(&name, &file, 0) {
                Ok(Value::T)
            } else {
                let size = char_index(best.size);
                builtins::builtin_substring(&[name, Value::fixnum(0), size])
            }
        }
    }
}

/// Shorten BEST to what it has in common with NAME, another match, and
/// choose the one whose letter-case is shown.
fn narrow(
    ctx: &mut Context,
    best: &mut Best,
    name: Value,
    file: Value,
    kind: EntryKind,
) -> Result<(), Flow> {
    let previous = ctx.specpdl_root_value(&best.name);
    let compare = best.size.min(char_count(name));
    let ignore = ignore_case(ctx);
    let end = Some(compare);
    let order = compare_text(ctx, previous, (0, end), name, end, ignore)?;
    let common = match order.as_int() {
        Some(position) => usize::try_from(position.unsigned_abs()).unwrap_or(usize::MAX) - 1,
        None => compare,
    };
    if ignore {
        let slash = usize::from(kind == EntryKind::Directory);
        let previous_len = char_count(previous);
        let name_is_exact = common == char_count(name);
        // An exact match wins over a longer name. Otherwise a name that
        // keeps the letter-case of the input wins.
        let shorter = name_is_exact && common + slash < previous_len;
        let keeps_case = !shorter
            && name_is_exact == (common + slash == previous_len)
            && keeps_input_case(ctx, name, file)?
            && !keeps_input_case(ctx, previous, file)?;
        if shorter || keeps_case {
            ctx.set_specpdl_root_slot(&best.name, name);
        }
    }
    best.size = common;
    Ok(())
}

fn keeps_input_case(ctx: &mut Context, name: Value, file: Value) -> Result<bool, Flow> {
    same_text(ctx, name, (0, Some(char_count(file))), file, None, false)
}

/// Whether NAME, longer than the typed text, ends with an element of
/// `completion-ignored-extensions`. An element that ends in a slash is for
/// directories.
fn has_ignored_extension(
    ctx: &mut Context,
    name: Value,
    raw_len: usize,
    kind: EntryKind,
) -> Result<bool, Flow> {
    let mut tail = ctx.visible_variable_value_or_nil("completion-ignored-extensions");
    while tail.is_cons() {
        let element = tail.cons_car();
        tail = tail.cons_cdr();
        let (Some(extension), Some(text)) = (element.as_lisp_string(), name.as_lisp_string())
        else {
            continue;
        };
        let (suffix, suffix_chars, name_len) = match kind {
            EntryKind::Directory => match extension.as_bytes().strip_suffix(b"/") {
                Some(suffix) if !suffix.is_empty() => {
                    (suffix, extension.schars() - 1, text.as_bytes().len())
                }
                _ => continue,
            },
            // GNU takes the length of the encoded name here.
            EntryKind::Other => (extension.as_bytes(), extension.schars(), raw_len),
        };
        let Some(start) = name_len.checked_sub(suffix.len()) else {
            continue;
        };
        let matched = if ignore_case(ctx) {
            match text.schars().checked_sub(suffix_chars) {
                Some(start) => {
                    same_text(ctx, name, (start, None), element, Some(suffix_chars), true)?
                }
                None => false,
            }
        } else {
            // The encoded name can be the longer one. An empty suffix still
            // matches then, because GNU compares no byte.
            suffix.is_empty() || text.as_bytes().get(start..start + suffix.len()) == Some(suffix)
        };
        if matched {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether NAME matches every element of `completion-regexp-list`.
fn matches_completion_regexps(ctx: &mut Context, name: Value) -> Result<bool, Flow> {
    let name = expect_lisp_string("file-name-completion", &name)?;
    let mut tail = ctx.visible_variable_value_or_nil("completion-regexp-list");
    while tail.is_cons() {
        let regexp = expect_lisp_string("file-name-completion", &tail.cons_car())?;
        let syntax = FastStringMatchSyntax::for_current_buffer(ctx);
        if !minibuffer::lisp_string_matches_completion_regexps(
            syntax,
            ctx.variables(),
            &ctx.edit.buffers,
            &name,
            &[regexp],
            ignore_case(ctx),
        )? {
            return Ok(false);
        }
        tail = tail.cons_cdr();
    }
    Ok(true)
}

fn ignore_case(ctx: &Context) -> bool {
    minibuffer::completion_ignore_case(ctx.variables(), &ctx.edit.buffers)
}

fn char_count(string: Value) -> usize {
    string.as_lisp_string().map_or(0, LispString::schars)
}

fn char_index(index: usize) -> Value {
    Value::fixnum(i64::try_from(index).unwrap_or(i64::MAX))
}

/// `compare-strings` of LEFT, from and to the given characters, with the
/// start of RIGHT. `None` is the end of the string.
fn compare_text(
    ctx: &mut Context,
    left: Value,
    (left_start, left_end): (usize, Option<usize>),
    right: Value,
    right_end: Option<usize>,
    ignore_case: bool,
) -> EvalResult {
    let end = |end: Option<usize>| end.map_or(Value::NIL, char_index);
    fns::builtin_compare_strings_in_state(
        ctx,
        &[
            left,
            char_index(left_start),
            end(left_end),
            right,
            char_index(0),
            end(right_end),
            Value::bool_val(ignore_case),
        ],
    )
}

fn same_text(
    ctx: &mut Context,
    left: Value,
    left_range: (usize, Option<usize>),
    right: Value,
    right_end: Option<usize>,
    ignore_case: bool,
) -> Result<bool, Flow> {
    Ok(compare_text(ctx, left, left_range, right, right_end, ignore_case)?.is_t())
}
