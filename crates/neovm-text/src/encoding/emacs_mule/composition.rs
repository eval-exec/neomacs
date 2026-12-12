//! GNU Mule's weighted charbuf, composition parser, and annotation producer.
//!
//! This module stores only scalar tokens between calls. Lisp objects are made
//! while producing a completed work buffer and then belong to its output runs.

use super::*;
use neovm_value::error::Flow;
use neovm_value::tagged::SymbolMode;

mod translate;
use neovm_edit::buffer::{CharLen, CharPos0, CharRange, TextPropertyTable};
pub(in crate::encoding) use translate::TranslationDestination;

/// A complete old MSEQ for control two collides with GNU's -2 sentinel but
/// leaves coding->result SUCCESS; actual source exhaustion does not.
enum ReadError {
    Invalid,
    Incomplete,
    OldComponentTwo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Relative,
    Rule,
    Alternate,
    RuleAlternate,
}

impl Method {
    fn number(self) -> i32 {
        match self {
            Self::Relative => 0,
            Self::Rule => 1,
            Self::Alternate => 2,
            Self::RuleAlternate => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Character,
    Rule,
    ComponentCharacter,
    ComponentRule,
}

impl Phase {
    fn component(self) -> bool {
        matches!(self, Self::ComponentCharacter | Self::ComponentRule)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Header {
    method: Method,
    chars: usize,
    bytes: usize,
    skip: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Padding {
    One,
    OldRule,
}

/// Each token owns a fixed number of GNU integer work-buffer units. Annotation
/// skip lengths can cover following tokens without changing their own weight.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    // GNU can leave modifier bits in recovered work-buffer character words.
    // Keep them until text encoding; F3's component reader sees the full word.
    Character(u32),
    Rule(u16),
    Composition(Header),
    Padding(Padding),
    Charset { chars: usize, identity: SymId },
}

impl Entry {
    fn weight(&self) -> usize {
        match self {
            Self::Character(_) | Self::Padding(Padding::One) => 1,
            Self::Rule(_) => 2,
            Self::Padding(Padding::OldRule) => 3,
            Self::Charset { .. } => CHARSET_PACKET_UNITS,
            Self::Composition(_) => MAX_ANNOTATION_HEADER_UNITS,
        }
    }

    fn skip(&self) -> usize {
        match self {
            Self::Composition(header) => header.skip,
            _ => self.weight(),
        }
    }

    fn append_units(&self, units: &mut Vec<i32>) {
        match self {
            Self::Character(code) => units.push(*code as i32),
            Self::Rule(rule) => units.extend([-2, i32::from(*rule)]),
            Self::Composition(header) => units.extend([
                -(header.skip as i32),
                1,
                header.chars as i32,
                header.bytes as i32,
                header.method.number(),
            ]),
            Self::Padding(Padding::One) => units.push(-1),
            Self::Padding(Padding::OldRule) => units.extend([-3, 0, 1]),
            Self::Charset { chars, identity } => units.extend([
                -4,
                3,
                *chars as i32,
                crate::emacs_core::charset::charset_physical_id(*identity)
                    .expect("decoded charset retains its physical table slot")
                    as i32,
            ]),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Parser {
    start: usize,
    phase: Phase,
    method: Method,
    old: bool,
    length: usize,
    chars: usize,
    components: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Pending {
    parser: Parser,
    entries: Vec<Entry>,
}

/// A conversion continuation contains only decoded character numbers, physical
/// charset symbol IDs, rules, and typed pending work-buffer tokens. It contains
/// no Lisp `Value`, property cons, borrowed source, or process-global registry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct State {
    pending: Option<Pending>,
}

impl State {
    pub(super) fn is_idle(&self) -> bool {
        self.pending.is_none()
    }
}

struct Reader<'a> {
    cursor: Cursor<'a>,
    chars: usize,
}

impl Reader<'_> {
    fn next(&mut self) -> Option<InputChar> {
        let next = self.cursor.next()?;
        self.chars += 1;
        Some(next)
    }

    fn signed(&mut self) -> Result<i32, ReadError> {
        match self.next() {
            Some(InputChar::Byte(byte)) => Ok(i32::from(byte)),
            Some(InputChar::Literal(code)) => Ok(-(code as i32)),
            None => Err(ReadError::Incomplete),
        }
    }

    fn byte(&mut self) -> Result<u8, ReadError> {
        match self.next() {
            Some(InputChar::Byte(byte)) => Ok(byte),
            Some(InputChar::Literal(_)) => Err(ReadError::Invalid),
            None => Err(ReadError::Incomplete),
        }
    }

    fn checkpoint(&self) -> (usize, usize) {
        (self.cursor.pos, self.chars)
    }

    fn restore(&mut self, (pos, chars): (usize, usize)) {
        self.cursor.pos = pos;
        self.chars = chars;
    }
}

/// Variant of emacs_mule_char that retains the old-form negative component
/// result, including its collisions with the -1/-2 failure sentinels.
fn character(
    source: &mut Reader<'_>,
    eight_bit: SymId,
    parser: Option<&Parser>,
) -> Result<(i32, Option<SymId>), ReadError> {
    let first = source.signed()?;
    if first < 0 {
        return Ok((
            -first,
            charset_by_emacs_mule_id(0).map(|(charset, _)| charset),
        ));
    }
    let mut byte = first as u8;
    let mut old_character = false;
    if byte >= 0xa0 {
        match parser.filter(|parser| parser.old) {
            Some(parser) if parser.phase == Phase::Character => {
                let code = if byte == 0xa0 {
                    source.signed()? - 0x80
                } else {
                    i32::from(byte) - 0x20
                };
                byte = u8::try_from(code).map_err(|_| ReadError::Invalid)?;
                old_character = true;
            }
            Some(_) => return Ok((-i32::from(byte), None)),
            None => return Err(ReadError::Invalid),
        }
    }
    let width = emacs_mule_leading_code_bytes(byte);
    let (code, charset) = if width == 1 {
        if byte < 0x80 {
            (u32::from(byte), None)
        } else {
            let code = charset_decode_char_physical(eight_bit, i64::from(byte))
                .and_then(|code| u32::try_from(code).ok())
                .ok_or(ReadError::Invalid)?;
            (code, Some(eight_bit))
        }
    } else {
        let (id, dimension) = match width {
            2 => (byte, 1),
            3 if matches!(byte, 0x9a | 0x9b) => {
                let id = source.byte()?;
                if id < 0xa0 {
                    return Err(ReadError::Invalid);
                }
                (id, 1)
            }
            3 => (byte, 2),
            4 => (source.byte()?, 2),
            _ => return Err(ReadError::Invalid),
        };
        let (charset, _) = charset_by_emacs_mule_id(i64::from(id)).ok_or(ReadError::Invalid)?;
        let mut code = 0i64;
        for _ in 0..dimension {
            let byte = source.byte()?;
            if byte < 0xa0 {
                return Err(ReadError::Invalid);
            }
            code = (code << 8) | i64::from(byte & 0x7f);
        }
        let code = charset_decode_char_physical(charset, code)
            .and_then(|code| u32::try_from(code).ok())
            .ok_or(ReadError::Invalid)?;
        (code, Some(charset))
    };
    let code = if old_character {
        -(code as i32)
    } else {
        code as i32
    };
    match code {
        -1 => Err(ReadError::Invalid),
        -2 => Err(ReadError::OldComponentTwo),
        _ => Ok((code, charset)),
    }
}

/// Direct output is retained until the first valid composition. Staging then
/// lasts for the rest of this charbuf: method F3 can read future ordinary tokens
/// when building its components, so projecting each completed packet early
/// would lose a source-observable part of GNU's producer.
struct Work {
    out: Output,
    entries: Option<Vec<Entry>>,
    properties: Option<TextPropertyTable>,
    logical_offset: usize,
    /// Set by this decoder invocation, not by old translation carryover.
    annotated: bool,
}

impl Work {
    fn new(capacity: usize) -> Self {
        Self::from_output(Output::new(capacity))
    }

    fn from_output(out: Output) -> Self {
        // Before its first composition, the scalar loop has produced exactly
        // the characters counted by GNU's logical char_offset, even if it has
        // already crossed refills. Preserve active charset and used units.
        let logical_offset = out.chars;
        Self {
            out,
            entries: None,
            properties: None,
            logical_offset,
            annotated: false,
        }
    }

    fn push(&mut self, entry: Entry) {
        self.out.used += entry.weight();
        self.entries.get_or_insert_with(Vec::new).push(entry);
    }

    fn push_annotation(&mut self, entry: Entry) {
        self.annotated = true;
        self.push(entry);
    }

    fn ordinary(&mut self, code: u32, charset: Option<SymId>) {
        if self.entries.is_none() && self.properties.is_none() {
            self.out.normal(code, charset);
            self.logical_offset = self.out.chars;
            return;
        }
        let charset = charset.filter(|&charset| charset != self.out.ascii);
        if self.out.active.map(|(identity, _)| identity) != charset {
            let direct_packet = self.entries.is_none() && self.out.active.is_some();
            self.close_charset();
            if direct_packet {
                self.out.used += CHARSET_PACKET_UNITS;
            }
            self.out.active = charset.map(|identity| (identity, self.logical_offset));
        }
        if self.entries.is_some() {
            self.push(Entry::Character(code));
        } else {
            self.out.append(code);
        }
        self.logical_offset += 1;
    }

    fn unannotated(&mut self, code: u32) {
        if self.entries.is_some() {
            self.push(Entry::Character(code));
        } else {
            self.out.append(code);
        }
        self.logical_offset += 1;
    }

    fn close_charset(&mut self) {
        if self.entries.is_none() && self.properties.is_none() {
            self.out.close_charset();
        } else if let Some((identity, start)) = self.out.active.take() {
            if self.entries.is_some() {
                self.push_annotation(Entry::Charset {
                    chars: self.logical_offset - start,
                    identity,
                });
            } else {
                self.charset(start, self.out.chars, identity);
            }
        }
    }

    fn charset(&mut self, from: usize, to: usize, identity: SymId) {
        if from >= to {
            return;
        }
        let canonical = charset_canonical_name(identity);
        if let Some(table) = &mut self.properties {
            table.put_property_in_char_range(
                range(from, to),
                Value::symbol("charset"),
                Value::from_sym_id(canonical),
            );
        } else if let Some(last) = self.out.runs.last_mut()
            && last.end == from
            && self.out.last_published == Some(canonical)
        {
            last.end = to;
        } else {
            self.out.runs.push(StringTextPropertyRun {
                start: from,
                end: to,
                plist: Value::list(vec![
                    Value::symbol("charset"),
                    Value::from_sym_id(canonical),
                ]),
            });
            self.out.last_published = Some(canonical);
        }
    }

    fn composition(&mut self, from: usize, header: &Header, components: Value) {
        let to = from + header.chars;
        debug_assert!(to <= self.out.chars);
        if from >= to {
            return;
        }
        let property = crate::emacs_core::composite::composition_property(
            from as i64,
            to as i64,
            components,
            Value::NIL,
        );
        let table = self.properties.get_or_insert_with(|| {
            let mut table = TextPropertyTable::new();
            for run in self.out.runs.drain(..) {
                table.put_property_in_char_range(
                    range(run.start, run.end),
                    Value::symbol("charset"),
                    run.plist.cons_cdr().cons_car(),
                );
            }
            table
        });
        table.put_property_in_char_range(range(from, to), Value::symbol("composition"), property);
    }

    fn project(&mut self) {
        let Some(entries) = self.entries.take() else {
            return;
        };
        let base = self.out.chars;
        let mut index = 0;
        while index < entries.len() {
            if let Entry::Character(code) = entries[index] {
                append_code(&mut self.out.bytes, &mut self.out.encoded, code);
                self.out.chars += 1;
                index += 1;
            } else {
                index = skip(&entries, index, entries[index].skip());
            }
        }

        // The typed buffer also has a transient integer projection for GNU's
        // component reader. In particular F3 is allowed to inspect initialized
        // entries following its own alternate payload.
        let mut units = Vec::with_capacity(entries.iter().map(Entry::weight).sum());
        for entry in &entries {
            entry.append_units(&mut units);
        }
        let mut pos = base;
        let mut unit = 0;
        index = 0;
        while index < entries.len() {
            let entry = &entries[index];
            match entry {
                Entry::Character(_) => {
                    pos += 1;
                    unit += 1;
                    index += 1;
                }
                Entry::Composition(header) => {
                    let components = components(header, &units[unit + 5..]);
                    self.composition(pos, header, components);
                    let next = skip(&entries, index, header.skip);
                    unit += entries[index..next]
                        .iter()
                        .map(Entry::weight)
                        .sum::<usize>();
                    index = next;
                }
                Entry::Charset { chars, identity } => {
                    self.charset(pos.saturating_sub(*chars), pos, *identity);
                    unit += entry.weight();
                    index += 1;
                }
                _ => {
                    unit += entry.weight();
                    index += 1;
                }
            }
        }
    }

    fn finish(mut self, consumed: usize) -> DecodedSource {
        if let Some(table) = self.properties.take() {
            self.out.runs = table
                .object_interval_plist_runs_for_char_len(CharLen::new(self.out.chars))
                .into_iter()
                .filter(|run| !run.plist().is_nil())
                .map(|run| StringTextPropertyRun {
                    start: run.start().get(),
                    end: run.end().get(),
                    plist: run.plist().expose_to_lisp(),
                })
                .collect();
        }
        DecodedSource {
            bytes: self.out.bytes,
            runs: self.out.runs,
            consumed: SourceConsumed(consumed),
        }
    }
}

fn range(from: usize, to: usize) -> CharRange {
    CharRange::new(CharPos0::new(from), CharPos0::new(to))
}

fn skip(entries: &[Entry], mut index: usize, mut units: usize) -> usize {
    while units > 0 && index < entries.len() {
        units = units.saturating_sub(entries[index].weight());
        index += 1;
    }
    index
}

fn components(header: &Header, units: &[i32]) -> Value {
    if header.method == Method::Relative {
        return Value::NIL;
    }
    let count = if header.method == Method::Rule {
        header.chars.saturating_mul(3).saturating_sub(2)
    } else {
        header.skip - MAX_ANNOTATION_HEADER_UNITS
    };
    let mut values = Vec::new();
    let mut codes = Vec::new();
    let mut has_rule = false;
    let mut index = 0;
    // GNU assumes its requested component span remains inside initialized
    // charbuf storage. Retain the bounded Rust slice when malformed F3 data
    // violates that precondition; source-defined scans still read future data.
    while index < count && index < units.len() && units[index] != -1 {
        let code = units[index];
        if code >= 0 {
            codes.push(code as u32);
            values.push(Value::fixnum(i64::from(code)));
        } else {
            index += 1;
            let Some(rule) = units.get(index) else { break };
            values.push(Value::fixnum(i64::from(rule % 0x100)));
            has_rule = true;
        }
        index += 1;
    }
    if has_rule {
        Value::vector(values)
    } else {
        let mut bytes = Vec::new();
        let mut encoded = [0; MAX_MULTIBYTE_LENGTH];
        for code in codes {
            append_code(&mut bytes, &mut encoded, code);
        }
        let string = if bytes.is_ascii() {
            // GNU Fstring (character.c:843) selects unibyte storage when
            // every component has a one-byte character representation.
            neovm_value::heap_types::LispString::from_unibyte(bytes)
        } else {
            neovm_value::heap_types::LispString::from_emacs_bytes(bytes)
        };
        Value::heap_string(string)
    }
}

fn start_composition(source: &mut Reader<'_>, work: &mut Work) -> Result<Parser, ReadError> {
    let after_starter = source.checkpoint();
    let method_byte = source.byte()?;
    let (method, old, chars, bytes, phase) = match method_byte {
        0xf2..=0xf5 => {
            let method = match method_byte {
                0xf2 => Method::Relative,
                0xf3 => Method::Rule,
                0xf4 => Method::Alternate,
                _ => Method::RuleAlternate,
            };
            let bytes = i32::from(source.byte()?) - 0xa0;
            if bytes < 3 || (method == Method::Relative && bytes != 4) {
                return Err(ReadError::Invalid);
            }
            let chars = i32::from(source.byte()?) - 0xa0;
            if !(1..16).contains(&chars) {
                return Err(ReadError::Invalid);
            }
            let phase = if method == Method::Relative {
                Phase::Character
            } else {
                Phase::ComponentCharacter
            };
            (method, false, chars as usize, bytes as usize, phase)
        }
        0xa0..=0xbf => {
            source.restore(after_starter);
            (Method::Relative, true, 0, 0, Phase::Character)
        }
        0xff => (Method::Rule, true, 0, 0, Phase::Character),
        _ => return Err(ReadError::Invalid),
    };
    let index = work.entries.as_ref().map_or(0, Vec::len);
    work.push_annotation(Entry::Composition(Header {
        method,
        chars,
        bytes,
        skip: MAX_ANNOTATION_HEADER_UNITS,
    }));
    Ok(Parser {
        start: index,
        phase,
        method,
        old,
        length: MAX_ANNOTATION_HEADER_UNITS,
        chars,
        components: bytes as i32 - 4,
    })
}

fn end(parser: &Parser, work: &mut Work) {
    if let Some(Entry::Composition(header)) = work
        .entries
        .as_mut()
        .and_then(|entries| entries.get_mut(parser.start))
    {
        if parser.old {
            header.chars = parser.chars;
        } else if parser.method != Method::Relative {
            header.skip = parser.length - header.chars;
        }
    }
}

fn finish(parser: Parser, work: &mut Work) {
    if parser.old && parser.chars > 0 {
        end(&parser, work);
        if parser.method == Method::Rule && parser.phase == Phase::Character {
            if let Some(entries) = &mut work.entries
                && let Some(Entry::Rule(rule)) = entries.last()
            {
                // BYTE8_TO_CHAR accepts an int in GNU (coding.c:2261), and
                // this packed rule can exceed 0xff after adding 0xa0. Text
                // encoding resolves modifier bits, but F3 reads this raw word.
                let code = 0x3f_ff00 + u32::from(*rule) + 0xa0;
                entries.pop();
                entries.push(Entry::Character(code));
                entries.push(Entry::Padding(Padding::One));
                work.logical_offset += 1;
            }
        }
        return;
    }
    let entries = work
        .entries
        .as_mut()
        .expect("active composition has a work buffer");
    let Entry::Composition(header) = &entries[parser.start] else {
        unreachable!("active composition starts with its header")
    };
    let replacement = if parser.method == Method::Rule {
        work.logical_offset += 1;
        vec![
            Entry::Character(unibyte_to_char(0x80)),
            Entry::Character(unibyte_to_char(0xff)),
            Entry::Padding(Padding::OldRule),
        ]
    } else {
        work.logical_offset += 4;
        vec![
            Entry::Character(unibyte_to_char(0x80)),
            Entry::Character(unibyte_to_char((0xf2 + header.method.number()) as u8)),
            Entry::Character(unibyte_to_char((header.bytes + 0xa0) as u8)),
            Entry::Character(unibyte_to_char((header.chars + 0xa0) as u8)),
            Entry::Padding(Padding::One),
        ]
    };
    entries.splice(parser.start..parser.start + 1, replacement);
}

fn maybe_finish(parser: &mut Option<Parser>, work: &mut Work) {
    if let Some(parser) = parser.take() {
        finish(parser, work);
    }
}

fn rule20(code: i32) -> Result<u16, ReadError> {
    let code = code - 0xa0;
    if !(0..81).contains(&code) {
        return Err(ReadError::Invalid);
    }
    let (mut global, mut new) = (code / 9, code % 9);
    if global == 4 {
        global = 10;
    }
    if new == 4 {
        new = 10;
    }
    Ok((global * 12 + new) as u16)
}

fn rule21(first: i32, source: &mut Reader<'_>) -> Result<u16, ReadError> {
    let global = first - 0x20;
    if !(0..81).contains(&global) {
        return Err(ReadError::Invalid);
    }
    let new = source.signed()? - 0x20;
    if !(0..81).contains(&new) {
        return Err(ReadError::Invalid);
    }
    Ok((global * 12 + new) as u16)
}

fn accept(
    code: i32,
    charset: Option<SymId>,
    source: &mut Reader<'_>,
    parser: &mut Option<Parser>,
    work: &mut Work,
) -> Result<(), ReadError> {
    let Some(active) = parser.as_mut() else {
        work.ordinary(code as u32, charset);
        return Ok(());
    };
    match active.phase {
        Phase::Character if active.old && code >= 0 => {
            maybe_finish(parser, work);
            work.unannotated(code as u32);
        }
        Phase::Character => {
            work.push(Entry::Character(code.unsigned_abs()));
            active.length += 1;
            if active.old {
                active.chars += 1;
                if active.chars == 16 {
                    end(active, work);
                    *parser = None;
                } else if active.method == Method::Rule {
                    active.phase = Phase::Rule;
                }
            } else {
                active.chars -= 1;
                if active.chars == 0 {
                    end(active, work);
                    *parser = None;
                }
            }
        }
        Phase::Rule if code >= 0 => {
            end(active, work);
            *parser = None;
            work.unannotated(code as u32);
        }
        Phase::Rule => {
            let rule = rule20(-code)?;
            work.push(Entry::Rule(rule));
            active.length += 2;
            active.phase = Phase::Character;
        }
        Phase::ComponentCharacter => {
            work.push(Entry::Character(code as u32));
            active.length += 1;
            if active.components == 0 {
                active.phase = Phase::Character;
            } else if active.components > 0 {
                if active.method == Method::RuleAlternate {
                    active.phase = Phase::ComponentRule;
                }
            } else {
                maybe_finish(parser, work);
            }
        }
        Phase::ComponentRule => {
            let rule = rule21(code, source)?;
            work.push(Entry::Rule(rule));
            active.length += 2;
            active.components -= 1;
            if active.components > 0 {
                active.phase = Phase::ComponentCharacter;
            } else {
                maybe_finish(parser, work);
            }
        }
    }
    Ok(())
}

fn detach_pending(
    last_block: bool,
    parser: &mut Option<Parser>,
    work: &mut Work,
) -> Option<Pending> {
    if last_block {
        maybe_finish(parser, work);
        None
    } else {
        parser.take().map(|mut parser| {
            let entries = work
                .entries
                .as_mut()
                .expect("active composition has a work buffer")
                .split_off(parser.start);
            work.out.used -= entries.iter().map(Entry::weight).sum::<usize>();
            parser.start = 0;
            Pending { parser, entries }
        })
    }
}

fn flush(last_block: bool, parser: &mut Option<Parser>, work: &mut Work) -> Option<Pending> {
    let pending = detach_pending(last_block, parser, work);
    // GNU detaches composition carryover before adding this final packet.
    work.close_charset();
    work.project();
    work.out.used = 0;
    work.annotated = false;
    work.logical_offset = work.out.chars;
    pending
}

fn install(pending: Pending, work: &mut Work) -> Parser {
    work.out.used += pending.entries.iter().map(Entry::weight).sum::<usize>();
    work.annotated = true;
    work.entries = Some(pending.entries);
    pending.parser
}

/// The shared parser has static refill policies; the ordinary decoder does
/// not gain an optional destination or a per-character translation branch.
trait Production {
    type Error;
    fn flush(
        &mut self,
        last_block: bool,
        parser: &mut Option<Parser>,
        work: &mut Work,
    ) -> Result<Option<Pending>, Self::Error>;
    fn finish(&mut self, work: &mut Work) -> Result<(), Self::Error>;
    fn blocked_refill(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
    fn take_pending_on_error(&mut self) -> Option<Pending> {
        None
    }
}

fn produce_refill<P: Production>(
    production: &mut P,
    last_block: bool,
    parser: &mut Option<Parser>,
    work: &mut Work,
    state: &mut State,
) -> Result<Option<Pending>, P::Error> {
    match production.flush(last_block, parser, work) {
        Ok(pending) => Ok(pending),
        Err(error) => {
            state.pending = production.take_pending_on_error();
            Err(error)
        }
    }
}

struct Untranslated;

impl Production for Untranslated {
    type Error = std::convert::Infallible;

    fn flush(
        &mut self,
        last_block: bool,
        parser: &mut Option<Parser>,
        work: &mut Work,
    ) -> Result<Option<Pending>, Self::Error> {
        Ok(flush(last_block, parser, work))
    }

    fn finish(&mut self, _work: &mut Work) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// Active translation stages ordinary and composition input through the same
/// parser. Qt carryover belongs to this call's producer, never `State`.
#[allow(
    clippy::too_many_arguments,
    reason = "source, persistent parser and per-conversion destination policy are separate"
)]
pub(in crate::encoding) fn decode_translated<'a>(
    source: Source<'a>,
    eol: DosEolLookahead,
    last_block: bool,
    state: &mut State,
    table: &crate::emacs_core::coding::ResolvedTranslationTables,
    mode: SymbolMode,
    origin: i64,
    destination: Option<&mut dyn TranslationDestination>,
) -> Result<(DecodedSource, Tail<'a>), Flow> {
    let reader = Reader {
        cursor: Cursor { source, pos: 0 },
        chars: 0,
    };
    let mut work = Work::new(source.physical_bytes().len());
    work.entries = Some(Vec::new());
    let production = translate::Producer::new(table, mode, origin, destination);
    decode_with_producer(reader, work, None, eol, last_block, state, production)
}

pub(super) fn decode<'a>(
    source: Source<'a>,
    eol: DosEolLookahead,
    last_block: bool,
    state: &mut State,
) -> (DecodedSource, Tail<'a>) {
    let reader = Reader {
        cursor: Cursor { source, pos: 0 },
        chars: 0,
    };
    let work = Work::new(source.physical_bytes().len());
    decode_with_work(reader, work, None, eol, last_block, state)
}

/// Resume at the first actual starter found by an idle scalar decode. The
/// prefix and cursor are moved intact: no bytes, map reads, or charset packets
/// are replayed. Only per-character differences use Reader.chars, so its new
/// origin may be zero independently of the physical source offset.
pub(super) fn decode_after_prefix<'a>(
    prefix: MarkerPrefix<'a>,
    eol: DosEolLookahead,
    last_block: bool,
    state: &mut State,
) -> (DecodedSource, Tail<'a>) {
    debug_assert!(state.is_idle());
    let reader = Reader {
        cursor: prefix.cursor,
        chars: 0,
    };
    let work = Work::from_output(prefix.output);
    decode_with_work(
        reader,
        work,
        Some((prefix.iteration_start, 0)),
        eol,
        last_block,
        state,
    )
}

fn decode_with_work<'a>(
    reader: Reader<'a>,
    work: Work,
    starter: Option<(usize, usize)>,
    eol: DosEolLookahead,
    last_block: bool,
    state: &mut State,
) -> (DecodedSource, Tail<'a>) {
    match decode_with_producer(reader, work, starter, eol, last_block, state, Untranslated) {
        Ok(decoded) => decoded,
        Err(never) => match never {},
    }
}

fn decode_with_producer<'a, P: Production>(
    mut reader: Reader<'a>,
    mut work: Work,
    mut starter: Option<(usize, usize)>,
    eol: DosEolLookahead,
    last_block: bool,
    state: &mut State,
    mut production: P,
) -> Result<(DecodedSource, Tail<'a>), P::Error> {
    let source = reader.cursor.source;
    let original_budget = source
        .physical_bytes()
        .len()
        .min(MAX_WORKSPACE_UNITS - WORKSPACE_RESERVE_UNITS);
    debug_assert!(starter.is_none() || work.out.used < original_budget);
    let mut parser = state
        .pending
        .take()
        .map(|pending| install(pending, &mut work));
    let budget = original_budget;
    let eight_bit = intern("eight-bit");
    let mut peek: Option<(u8, (usize, usize))> = None;
    let mut deferred = None;

    while starter.is_some() || reader.cursor.pos < source.physical_bytes().len() || peek.is_some() {
        if work.out.used >= budget {
            if let Some((_, checkpoint)) = peek.take() {
                reader.restore(checkpoint);
            }
            let pending =
                produce_refill(&mut production, last_block, &mut parser, &mut work, state)?;
            if work.out.used
                + pending.as_ref().map_or(0, |pending| {
                    pending.entries.iter().map(Entry::weight).sum::<usize>()
                })
                >= budget
            {
                // A translated refill cannot silently fall back to raw
                // source when its unchanged carry blocks the next decode.
                if let Err(error) = production.blocked_refill() {
                    state.pending = pending;
                    return Err(error);
                }
                // GNU aborts or stalls if carryover fills the whole new work
                // area. Preserve owned state and the unconsumed input instead
                // of looping without progress or extending the GNU budget.
                deferred = pending;
                break;
            }
            parser = pending.map(|pending| install(pending, &mut work));
            continue;
        }
        let (start, next) = if let Some(checkpoint) = starter.take() {
            // Its physical byte was already consumed by the scalar loop.
            // In particular, a DOS peek's checkpoint is AFTER that byte.
            (checkpoint, Some(InputChar::Byte(0x80)))
        } else {
            let checkpoint = reader.checkpoint();
            let next = if let Some((byte, _)) = peek.take() {
                Some(InputChar::Byte(byte))
            } else {
                reader.next()
            };
            (checkpoint, next)
        };
        let Some(next) = next else { break };
        let parsed = match next {
            InputChar::Literal(code) => {
                maybe_finish(&mut parser, &mut work);
                work.unannotated(code);
                continue;
            }
            InputChar::Byte(0x80) => {
                maybe_finish(&mut parser, &mut work);
                match start_composition(&mut reader, &mut work) {
                    Ok(active) => {
                        parser = Some(active);
                        continue;
                    }
                    Err(error) => Err(error),
                }
            }
            InputChar::Byte(byte) if byte < 0x80 => {
                if byte == b'\r' && eol == DosEolLookahead::Required {
                    let checkpoint = reader.checkpoint();
                    match reader.next() {
                        Some(InputChar::Byte(byte)) => peek = Some((byte, checkpoint)),
                        Some(InputChar::Literal(_)) => {}
                        None => {
                            reader.restore(start);
                            break;
                        }
                    }
                }
                if parser.as_ref().is_some_and(|active| active.old) {
                    maybe_finish(&mut parser, &mut work);
                } else if let Some(active) = &mut parser
                    && active.phase.component()
                {
                    active.components -= 1;
                }
                Ok((i32::from(byte), None))
            }
            InputChar::Byte(_) => {
                reader.restore(start);
                let result = character(&mut reader, eight_bit, parser.as_ref());
                if result.is_ok()
                    && let Some(active) = &mut parser
                    && active.phase.component()
                {
                    active.components -= (reader.chars - start.1) as i32;
                }
                result
            }
        };
        let result = parsed
            .and_then(|(code, charset)| accept(code, charset, &mut reader, &mut parser, &mut work));
        match result {
            Ok(()) => {}
            Err(ReadError::OldComponentTwo) if last_block => {
                // GNU's outer SUCCESS loop invokes the decoder again after
                // LAST finalizes this composition (coding.c:7400-7418). The
                // complete MSEQ is reconsidered with no active composition.
                reader.restore(start);
                produce_refill(&mut production, true, &mut parser, &mut work, state)?;
            }
            Err(ReadError::Incomplete | ReadError::OldComponentTwo) => {
                // With non-LAST pending state, the complete -2 collision
                // cannot progress in GNU's outer loop. Yield owned state and
                // the tail instead of reproducing that unbounded retry.
                reader.restore(start);
                break;
            }
            Err(ReadError::Invalid) => {
                maybe_finish(&mut parser, &mut work);
                reader.restore(start);
                match reader.next() {
                    Some(InputChar::Byte(byte)) => work.unannotated(unibyte_to_char(byte)),
                    Some(InputChar::Literal(code)) => work.unannotated(code),
                    None => break,
                }
            }
        }
    }
    state.pending = match deferred {
        Some(pending) => Some(pending),
        None => produce_refill(&mut production, last_block, &mut parser, &mut work, state)?,
    };
    production.finish(&mut work)?;
    let remaining = match source {
        Source::ExternalBytes(bytes) => Source::ExternalBytes(&bytes[reader.cursor.pos..]),
        Source::InternalMultibyte(bytes) => Source::InternalMultibyte(&bytes[reader.cursor.pos..]),
    };
    Ok((work.finish(reader.cursor.pos), Tail { remaining }))
}
