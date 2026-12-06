#![no_main]

use libfuzzer_sys::{Corpus, fuzz_target};
use neovm_core_fuzz::{ArbitraryRegexCase, check};
use neovm_text::fuzz_support::RegexDifferential;

fuzz_target!(|case: ArbitraryRegexCase<'_>| -> Corpus {
    check(case, RegexDifferential::SearchOptimizations)
});
