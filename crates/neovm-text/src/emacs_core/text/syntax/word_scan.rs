//! GNU `scan_words` (src/syntax.c:1459): the one word scanner, for
//! `forward-word` and for the word-casing commands.
//!
//! GNU's loop runs Lisp in three places: a boundary function from
//! `find-word-boundary-function-table`, `internal--syntax-propertize`, and a
//! quit. [`WordScanner`] never runs Lisp. It holds the position and the state
//! of the loop, and stops with a [`Pause`] where GNU would call out. The driver
//! makes the call and resumes the scan with fresh borrows of the buffer.

use super::forwarded_var::GnuForwardedVariable;
use super::*;

/// The result of [`scan_words`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordScan {
    /// The position after COUNT words.
    Reached(CharPos0),
    /// The accessible portion ends before that many words. GNU returns 0.
    HitLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Forward,
    Backward,
}

/// Whether escape and character-quote characters belong to words, GNU
/// `words_include_escapes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EscapesInWords {
    Included,
    Excluded,
}

impl EscapesInWords {
    fn is_constituent(self, class: SyntaxClass) -> bool {
        match class {
            SyntaxClass::Word => true,
            SyntaxClass::Escape | SyntaxClass::CharQuote => self == Self::Included,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    /// Looking for the next word.
    Seeking,
    /// Inside a word, after the character held here.
    InWord(EmacsChar),
}

/// Why [`WordScanner::run`] stopped.
#[derive(Clone, Copy, Debug)]
enum Pause {
    Finished,
    HitLimit,
    /// The next character may have `syntax-table` properties that are not
    /// applied yet.
    Propertize,
    /// GNU `rarely_quit`.
    PollQuit,
    /// The word's first scanned character, at this position, has an entry in
    /// the boundary table.
    BoundaryFunction {
        function: Value,
        character: EmacsChar,
        at: usize,
    },
}

/// What one segment of the scan reads. Nothing here outlives the next call
/// into Lisp.
struct Segment<'a> {
    buf: &'a Buffer,
    table: SyntaxTable,
    props: SyntaxProperties<'a>,
    boundaries: super::super::regex_emacs::WordBoundaryLookup,
    /// `find-word-boundary-function-table`, when it is a char-table.
    functions: Option<Value>,
    escapes: EscapesInWords,
    /// Characters from here on are not propertized yet.
    propertized_end: usize,
}

/// The state of GNU's loop. Positions are 0-based character positions between
/// characters.
#[derive(Debug)]
struct WordScanner {
    direction: Direction,
    begin: usize,
    end: usize,
    from: usize,
    remaining: u64,
    phase: Phase,
}

impl WordScanner {
    fn new(from: CharPos0, count: i64, begin: usize, end: usize) -> Self {
        Self {
            direction: if count < 0 {
                Direction::Backward
            } else {
                Direction::Forward
            },
            begin,
            end,
            from: from.get(),
            remaining: count.unsigned_abs(),
            phase: Phase::Seeking,
        }
    }

    /// The character that the scan reads next, or `None` at the limit.
    fn next_index(&self) -> Option<usize> {
        match self.direction {
            Direction::Forward => (self.from < self.end).then_some(self.from),
            Direction::Backward => (self.from > self.begin).then(|| self.from - 1),
        }
    }

    fn step_over(&mut self, index: usize) {
        self.from = match self.direction {
            Direction::Forward => index + 1,
            Direction::Backward => index,
        };
    }

    fn end_word(&mut self) {
        self.remaining -= 1;
        self.phase = Phase::Seeking;
    }

    /// The boundary function gave no usable position: the word is the one
    /// character that the scan has already stepped over.
    ///
    /// ANSWER is a 1-based position. GNU takes it only when it is further on.
    fn finish_with_function(&mut self, answer: Option<i64>, live_end: usize) {
        if let Some(position) = answer
            .and_then(|position| position.checked_sub(1))
            .and_then(|position| usize::try_from(position).ok())
        {
            let usable = match self.direction {
                Direction::Forward => self.from < position && position <= live_end,
                Direction::Backward => self.begin <= position && position < self.from,
            };
            if usable {
                self.from = position;
            }
        }
        self.end_word();
    }

    fn run(&mut self, segment: &Segment<'_>) -> Pause {
        let buf = segment.buf;
        let symbol_mode = segment.boundaries.symbol_mode();
        let prop_cache = SyntaxPropRange::new(segment.props);
        let boundary_syntax = super::super::regex_emacs::BufferSyntaxLookup {
            syntax_table: segment.table,
            category_table: super::super::category::active_category_table_for_buffer(Some(buf))
                .ok(),
            word_boundary: segment.boundaries,
            case_table: super::super::casetab::CaseTableOverride::for_buffer_readonly_with_symbols(
                buf,
                symbol_mode,
            ),
        };
        let mut chars = WordChars::new(buf, CharPos0::new(0));

        while self.remaining > 0 {
            let Some(index) = self.next_index() else {
                match self.phase {
                    Phase::Seeking => return Pause::HitLimit,
                    Phase::InWord(_) => {
                        self.end_word();
                        continue;
                    }
                }
            };
            if self.direction == Direction::Forward && index >= segment.propertized_end {
                return Pause::Propertize;
            }
            let character = chars.at(index);
            let class =
                word_syntax_entry_for_abs_char(buf, &segment.table, character, index, &prop_cache)
                    .class;
            let constituent = segment.escapes.is_constituent(class);
            match self.phase {
                Phase::Seeking => {
                    self.step_over(index);
                    if constituent {
                        self.phase = Phase::InWord(character);
                        let function = segment.functions.map_or(Value::NIL, |functions| {
                            super::super::chartable::ct_ref_with_symbols(
                                &functions,
                                i64::from(character.code()),
                                symbol_mode,
                            )
                        });
                        if !function.is_nil() {
                            return Pause::BoundaryFunction {
                                function,
                                character,
                                at: index,
                            };
                        }
                        continue;
                    }
                }
                Phase::InWord(adjacent) => {
                    let (first, second) = match self.direction {
                        Direction::Forward => (adjacent, character),
                        Direction::Backward => (character, adjacent),
                    };
                    if !constituent
                        || segment.boundaries.boundary_between_emacs_characters(
                            first,
                            second,
                            &boundary_syntax,
                        )
                    {
                        self.end_word();
                        continue;
                    }
                    self.step_over(index);
                    self.phase = Phase::InWord(character);
                }
            }
            if (self.from + 1) & 0xffff == 0 {
                return Pause::PollQuit;
            }
        }
        Pause::Finished
    }
}

/// Scan over COUNT words from FROM in the current buffer; backward when COUNT
/// is negative.
#[doc(hidden)]
pub fn scan_words<H: TextHost>(host: &mut H, from: CharPos0, count: i64) -> Result<WordScan, Flow> {
    fn current<H: TextHost>(host: &H) -> Result<&Buffer, Flow> {
        host.buffers()
            .current_buffer()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))
    }

    let region = current(host)?.accessible_char_region();
    let mut scanner = WordScanner::new(from, count, region.start().get(), region.end().get());

    // GNU `SETUP_SYNTAX_TABLE`: forward, up to the character after FROM;
    // backward, up to the character before it, and no further call after that.
    if count > 0 {
        maybe_syntax_propertize_for_scan(host, from.get().saturating_add(2))?;
    } else if from > region.start() {
        maybe_syntax_propertize_for_scan(host, from.get().saturating_add(1))?;
    }

    // A boundary function may delete the text around the position that the last
    // word ended at. GNU returns that position, and its caller signals.
    while scanner.remaining > 0 {
        let honor = parse_sexp_lookup_properties_enabled(host);
        let propertized_end = if honor && scanner.direction == Direction::Forward {
            syntax_propertize_frontier_for_scan(host, scanner.from, scanner.end)
        } else {
            scanner.end
        };
        let functions = GnuForwardedVariable::FindWordBoundaryFunctionTable
            .forwarded()
            .visible_value(host)
            .filter(super::super::chartable::is_char_table);
        let escapes = match GnuForwardedVariable::WordsIncludeEscapes
            .forwarded()
            .visible_value(host)
        {
            Some(value) if value.is_truthy() => EscapesInWords::Included,
            _ => EscapesInWords::Excluded,
        };
        let symbol_mode = host.symbol_mode();
        let pause = {
            let buf = current(host)?;
            // Lisp may have deleted text that the scan had ahead of it.
            let size = buf.total_char_len().get();
            scanner.end = scanner.end.min(size);
            scanner.from = scanner.from.min(size);
            scanner.run(&Segment {
                buf,
                table: SyntaxTable::for_buffer(buf),
                props: SyntaxProperties::for_scan_with_symbols(
                    honor,
                    host.variables(),
                    host.buffers(),
                    symbol_mode,
                ),
                boundaries: super::super::regex_emacs::current_word_boundary_lookup(host),
                functions,
                escapes,
                propertized_end,
            })
        };
        match pause {
            Pause::Finished => break,
            Pause::HitLimit => return Ok(WordScan::HitLimit),
            Pause::Propertize => {
                maybe_syntax_propertize_for_scan(host, scanner.from.saturating_add(2))?;
            }
            Pause::PollQuit => host.maybe_quit()?,
            Pause::BoundaryFunction {
                function,
                character,
                at,
            } => {
                // GNU `Ffboundp`, which accepts only a symbol.
                let Some(symbol) = function.as_symbol_id(symbol_mode) else {
                    return Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::symbol("symbolp"), function],
                    ));
                };
                if !host.variables().obarray().fboundp_id(symbol) {
                    scanner.phase = Phase::InWord(character);
                    continue;
                }
                let limit = match scanner.direction {
                    Direction::Forward => scanner.end,
                    Direction::Backward => scanner.begin,
                };
                let lisp_position =
                    |position: usize| Value::fixnum(CharPos0::new(position).to_lisp().as_i64());
                let answer = host
                    .funcall_general(function, &[lisp_position(at), lisp_position(limit)])?
                    .as_fixnum();
                let live_end = current(host)?.accessible_char_region().end().get();
                scanner.finish_with_function(answer, live_end);
            }
        }
    }
    Ok(WordScan::Reached(CharPos0::new(scanner.from)))
}

/// The scan with no Lisp state: standard word boundaries, no properties.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn forward_word(buf: &Buffer, table: &SyntaxTable, count: i64) -> EmacsBytePos {
    let region = buf.accessible_char_region();
    let from = buf.emacs_byte_pos_to_char_pos_clamped(buf.point_emacs_byte_pos());
    let mut scanner = WordScanner::new(from, count, region.start().get(), region.end().get());
    let segment = Segment {
        buf,
        table: *table,
        props: SyntaxProperties::Ignore,
        boundaries: Default::default(),
        functions: None,
        escapes: EscapesInWords::Excluded,
        propertized_end: usize::MAX,
    };
    let reached = loop {
        match scanner.run(&segment) {
            Pause::Finished => break scanner.from,
            Pause::HitLimit => {
                break match scanner.direction {
                    Direction::Forward => scanner.end,
                    Direction::Backward => scanner.begin,
                };
            }
            Pause::PollQuit | Pause::Propertize | Pause::BoundaryFunction { .. } => {}
        }
    };
    buffer_char_to_emacs_byte_pos(buf, CharPos0::new(reached))
}
