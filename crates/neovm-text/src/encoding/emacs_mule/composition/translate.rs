//! GNU produce_chars over the original signed charbuf, before annotations.
//!
//! Carryover is local to one decode conversion, measured in integer units.
//! It never contains Lisp values or joins the persistent composition state.

use super::*;
use crate::emacs_core::coding::{
    DecodeTranslationMatch as TranslationMatch, DecodeTranslationStall, ResolvedTranslationTables,
    decode_translation_stalled,
};
use neovm_value::error::{LispCondition, signal};

/// The active-buffer route inserts each produced prefix before its annotations.
/// The caller owns destination geometry, validation and mutation policy.
pub(in crate::encoding) trait TranslationDestination {
    fn produce(&mut self, bytes: &[u8]) -> Result<(), Flow>;
    fn put_property(
        &mut self,
        from: i64,
        to: i64,
        property: Value,
        value: Value,
    ) -> Result<(), Flow>;
}

pub(super) struct Producer<'table, 'destination> {
    table: &'table ResolvedTranslationTables,
    mode: SymbolMode,
    origin: i64,
    destination: Option<&'destination mut dyn TranslationDestination>,
    carry: Vec<i32>,
    pending_on_error: Option<Pending>,
}

impl<'table, 'destination> Producer<'table, 'destination> {
    pub(super) fn new(
        table: &'table ResolvedTranslationTables,
        mode: SymbolMode,
        origin: i64,
        destination: Option<&'destination mut dyn TranslationDestination>,
    ) -> Self {
        Self {
            table,
            mode,
            origin,
            destination,
            carry: Vec::new(),
            pending_on_error: None,
        }
    }

    fn append(work: &mut Work, code: u32) {
        append_code(&mut work.out.bytes, &mut work.out.encoded, code);
        work.out.chars += 1;
    }

    /// Return the first unconsumed INTEGER UNIT. Matching sees original words,
    /// including negative packet headers; text traversal alone skips packets.
    fn produce(&self, units: &[i32], last: bool, work: &mut Work) -> Result<usize, Flow> {
        let mut at = 0;
        while at < units.len() {
            if units[at] < 0 {
                at = at
                    .saturating_add(units[at].unsigned_abs() as usize)
                    .min(units.len());
                continue;
            }
            let (fallback, translation) =
                self.table.translate_decode_units(&units[at..], self.mode);
            translation.ensure_progress()?;
            match translation {
                TranslationMatch::Single(code, consumed) => {
                    debug_assert!(consumed > 0);
                    Self::append(work, code);
                    at += consumed;
                }
                TranslationMatch::Multiple(codes, consumed) => {
                    debug_assert!(consumed > 0);
                    for code in codes {
                        Self::append(work, code);
                    }
                    at += consumed;
                }
                TranslationMatch::Deferred { .. } if !last => break,
                TranslationMatch::Fallback { from_units }
                | TranslationMatch::Deferred { from_units } => {
                    Self::append(work, fallback);
                    at += from_units;
                }
                TranslationMatch::NoMatch => {
                    Self::append(work, fallback);
                    at += 1;
                }
            }
        }
        Ok(at)
    }

    fn notify_produced(&mut self, work: &Work, from_byte: usize) -> Result<(), Flow> {
        if from_byte < work.out.bytes.len()
            && let Some(destination) = self.destination.as_deref_mut()
        {
            destination.produce(&work.out.bytes[from_byte..])?;
        }
        Ok(())
    }

    fn validate_temp_range(work: &Work, from: i64, to: i64) -> Result<(), Flow> {
        let end = 1 + work.out.chars as i64;
        if from < 1 || to < from || to > end {
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![Value::fixnum(from), Value::fixnum(to)],
            ));
        }
        Ok(())
    }

    /// GNU walks the ENTIRE original refill even when Qt stopped text output.
    /// Its positions count original positive words from the pre-production pos.
    fn annotate(&mut self, units: &[i32], base: usize, work: &mut Work) -> Result<(), Flow> {
        let mut at = 0;
        let mut pos = self.origin + base as i64;
        while at < units.len() {
            if units[at] >= 0 {
                pos += 1;
                at += 1;
                continue;
            }
            let length = units[at].unsigned_abs() as usize;
            let remaining = &units[at..];
            if length > 2 && remaining.len() >= 3 {
                match remaining[1] {
                    1 if length >= MAX_ANNOTATION_HEADER_UNITS
                        && remaining.len() >= MAX_ANNOTATION_HEADER_UNITS =>
                    {
                        let method = match remaining[4] {
                            0 => Some(Method::Relative),
                            1 => Some(Method::Rule),
                            2 => Some(Method::Alternate),
                            3 => Some(Method::RuleAlternate),
                            _ => None,
                        };
                        if let (Some(method), Ok(chars), Ok(bytes)) = (
                            method,
                            usize::try_from(remaining[2]),
                            usize::try_from(remaining[3]),
                        ) {
                            let header = Header {
                                method,
                                chars,
                                bytes,
                                skip: length,
                            };
                            let components =
                                components(&header, &remaining[MAX_ANNOTATION_HEADER_UNITS..]);
                            let to = pos + chars as i64;
                            if let Some(destination) = self.destination.as_deref_mut() {
                                let value = crate::emacs_core::composite::composition_property(
                                    pos,
                                    to,
                                    components,
                                    Value::NIL,
                                );
                                destination.put_property(
                                    pos,
                                    to,
                                    Value::symbol("composition"),
                                    value,
                                )?;
                            } else {
                                Self::validate_temp_range(work, pos, to)?;
                                work.composition((pos - 1) as usize, &header, components);
                            }
                        }
                    }
                    3 if remaining.len() >= CHARSET_PACKET_UNITS => {
                        if let Some(identity) =
                            crate::emacs_core::charset::charset_sym_by_id(i64::from(remaining[3]))
                        {
                            let from = pos - i64::from(remaining[2]);
                            if let Some(destination) = self.destination.as_deref_mut() {
                                destination.put_property(
                                    from,
                                    pos,
                                    Value::symbol("charset"),
                                    Value::from_sym_id(charset_canonical_name(identity)),
                                )?;
                            } else {
                                Self::validate_temp_range(work, from, pos)?;
                                work.charset((from - 1) as usize, (pos - 1) as usize, identity);
                            }
                        }
                    }
                    _ => {}
                }
            }
            at = at.saturating_add(length).min(units.len());
        }
        Ok(())
    }
}

impl Production for Producer<'_, '_> {
    type Error = Flow;

    fn flush(
        &mut self,
        last_block: bool,
        parser: &mut Option<Parser>,
        work: &mut Work,
    ) -> Result<Option<Pending>, Flow> {
        // Composition status detaches BEFORE the final charset packet. Qt
        // suffix then precedes that pending composition on the next refill.
        self.pending_on_error = detach_pending(last_block, parser, work);
        work.close_charset();
        let entries = work.entries.take().unwrap_or_default();
        let mut units = std::mem::take(&mut self.carry);
        units.reserve(entries.iter().map(Entry::weight).sum());
        for entry in &entries {
            entry.append_units(&mut units);
        }
        let base = work.out.chars;
        let from_byte = work.out.bytes.len();
        let consumed = self.produce(&units, false, work);
        self.notify_produced(work, from_byte)?;
        let consumed = consumed?;
        if work.annotated {
            self.annotate(&units, base, work)?;
        }
        self.carry.extend_from_slice(&units[consumed..]);
        work.out.used = self.carry.len();
        work.entries = Some(Vec::new());
        work.logical_offset = work.out.chars;
        work.annotated = false;
        Ok(self.pending_on_error.take())
    }

    fn blocked_refill(&mut self) -> Result<(), Flow> {
        Err(decode_translation_stalled(
            DecodeTranslationStall::WorkspaceCarryover,
        ))
    }

    fn take_pending_on_error(&mut self) -> Option<Pending> {
        self.pending_on_error.take()
    }

    fn finish(&mut self, work: &mut Work) -> Result<(), Flow> {
        // This LAST=true production is per CONVERSION, even for a non-LAST
        // process read. GNU does not run annotations again for this suffix.
        let units = std::mem::take(&mut self.carry);
        let from_byte = work.out.bytes.len();
        let consumed = self.produce(&units, true, work);
        self.notify_produced(work, from_byte)?;
        let consumed = consumed?;
        debug_assert_eq!(consumed, units.len());
        Ok(())
    }
}
