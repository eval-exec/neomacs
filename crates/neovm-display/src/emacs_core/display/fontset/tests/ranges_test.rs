use neovm_value::intern::intern;

use super::super::{FontSpecEntry, FontsetAddMode, StoredFontSpec};
use super::{FontsetRanges, StoredFontsetEntry};

fn spec(name: &str) -> FontSpecEntry {
    FontSpecEntry::Font(StoredFontSpec {
        size: None,
        family: None,
        registry: Some(intern(name)),
        lang: None,
        weight: None,
        slant: None,
        width: None,
        otf: None,
        definition: None,
        ascii_match: Default::default(),
    })
}

fn add(ranges: &mut FontsetRanges, targets: &[(u32, u32)], name: &str, mode: FontsetAddMode) {
    ranges.add(targets.to_vec(), StoredFontsetEntry::from(spec(name)), mode);
}

type Runs = Vec<(u32, u32, Vec<FontSpecEntry>)>;

fn runs(ranges: &FontsetRanges) -> Runs {
    ranges
        .as_slice()
        .iter()
        .map(|range| (range.from, range.to, range.entries.to_original_entries()))
        .collect()
}

/// GNU's fontset char-table, one value per character: `fontset_add` runs
/// once per target and rewrites each covered character.
struct CharModel(Vec<Vec<FontSpecEntry>>);

impl CharModel {
    fn add(&mut self, targets: &[(u32, u32)], name: &str, mode: FontsetAddMode) {
        let entry = spec(name);
        for &(from, to) in targets {
            for code in from..=to {
                let chain = &mut self.0[code as usize];
                match mode {
                    FontsetAddMode::Overwrite => *chain = vec![entry.clone()],
                    FontsetAddMode::Append => chain.push(entry.clone()),
                    FontsetAddMode::Prepend => chain.insert(0, entry.clone()),
                }
            }
        }
    }

    /// The maximal runs of equal, non-empty values.
    fn runs(&self) -> Runs {
        let mut runs: Runs = Vec::new();
        for (code, chain) in self.0.iter().enumerate() {
            let code = code as u32;
            if chain.is_empty() {
                continue;
            }
            match runs.last_mut() {
                Some((_, to, last)) if *to + 1 == code && last == chain => *to = code,
                Some(_) | None => runs.push((code, code, chain.clone())),
            }
        }
        runs
    }
}

/// A fixed xorshift stream, so every run tests the same sequences.
struct Stream(u64);

impl Stream {
    fn below(&mut self, bound: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % u64::from(bound)) as u32
    }
}

/// Every update sequence leaves the maximal runs of the per-character model:
/// the same chain for every character and the same observable range bounds.
/// The targets overlap, touch, nest and arrive unsorted.
#[test]
fn updates_leave_the_maximal_runs_of_per_character_updates() {
    crate::test_utils::init_test_tracing();
    const LAST: u32 = 0x5f;
    let modes = [
        FontsetAddMode::Overwrite,
        FontsetAddMode::Append,
        FontsetAddMode::Prepend,
    ];
    let names = ["a", "b", "c"];
    for seed in 1..=40_u64 {
        let mut stream = Stream(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut ranges = FontsetRanges::default();
        let mut model = CharModel(vec![Vec::new(); LAST as usize + 1]);
        for step in 0..30 {
            let targets: Vec<(u32, u32)> = (0..1 + stream.below(4))
                .map(|_| {
                    let from = stream.below(LAST + 1);
                    (from, (from + stream.below(24)).min(LAST))
                })
                .collect();
            // Mostly overwrite, so chains stay short and runs keep merging.
            let mode = modes[[0, 0, 0, 1, 2][stream.below(5) as usize]];
            let name = names[stream.below(3) as usize];
            add(&mut ranges, &targets, name, mode);
            model.add(&targets, name, mode);
            assert_eq!(
                runs(&ranges),
                model.runs(),
                "seed {seed}, step {step}: {mode:?} {name} at {targets:x?}"
            );
        }
    }
}

#[test]
fn updates_reach_the_last_code_point() {
    crate::test_utils::init_test_tracing();
    let last = u32::MAX;
    let mut ranges = FontsetRanges::default();
    add(
        &mut ranges,
        &[(last - 1, last)],
        "a",
        FontsetAddMode::Overwrite,
    );
    add(&mut ranges, &[(last, last)], "b", FontsetAddMode::Append);
    assert_eq!(
        runs(&ranges),
        vec![
            (last - 1, last - 1, vec![spec("a")]),
            (last, last, vec![spec("a"), spec("b")]),
        ]
    );

    add(
        &mut ranges,
        &[(last - 4, last)],
        "c",
        FontsetAddMode::Overwrite,
    );
    assert_eq!(runs(&ranges), vec![(last - 4, last, vec![spec("c")])]);
}

/// One update rewrites each distinct old chain once, so separated pieces of
/// one chain still share a chain afterwards.
#[test]
fn pieces_of_one_chain_share_its_rewrite() {
    crate::test_utils::init_test_tracing();
    let mut ranges = FontsetRanges::default();
    add(&mut ranges, &[(0, 0x40)], "base", FontsetAddMode::Overwrite);
    add(
        &mut ranges,
        &[(0x10, 0x10), (0x20, 0x20)],
        "hole",
        FontsetAddMode::Overwrite,
    );
    add(&mut ranges, &[(0, 0x40)], "extra", FontsetAddMode::Append);

    let pieces = ranges.as_slice();
    assert_eq!(pieces.len(), 5);
    let base = &pieces[0].entries;
    assert_eq!(
        base.to_original_entries(),
        vec![spec("base"), spec("extra")]
    );
    for piece in [&pieces[2], &pieces[4]] {
        assert_eq!(piece.entries.identity(), base.identity());
    }
    assert_eq!(pieces[1].entries.identity(), pieces[3].entries.identity());
    assert_ne!(pieces[1].entries.identity(), base.identity());
}
