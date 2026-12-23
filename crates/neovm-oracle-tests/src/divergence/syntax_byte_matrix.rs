//! Per-char *char-syntax* matrix (chars 0-255).
//!
//! One focused #[test] per char 0-255: query char-syntax.

use crate::common::assert_oracle_parity;

#[test]
fn div_syntax_byte_0() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 0)", expect);
}

#[test]
fn div_syntax_byte_1() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 1)", expect);
}

#[test]
fn div_syntax_byte_2() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 2)", expect);
}

#[test]
fn div_syntax_byte_3() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 3)", expect);
}

#[test]
fn div_syntax_byte_4() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 4)", expect);
}

#[test]
fn div_syntax_byte_5() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 5)", expect);
}

#[test]
fn div_syntax_byte_6() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 6)", expect);
}

#[test]
fn div_syntax_byte_7() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 7)", expect);
}

#[test]
fn div_syntax_byte_8() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 8)", expect);
}

#[test]
fn div_syntax_byte_9() {
    let expect = expect_test::expect![[r#""OK 32""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 9)", expect);
}

#[test]
fn div_syntax_byte_10() {
    let expect = expect_test::expect![[r#""OK 62""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 10)", expect);
}

#[test]
fn div_syntax_byte_11() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 11)", expect);
}

#[test]
fn div_syntax_byte_12() {
    let expect = expect_test::expect![[r#""OK 32""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 12)", expect);
}

#[test]
fn div_syntax_byte_13() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 13)", expect);
}

#[test]
fn div_syntax_byte_14() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 14)", expect);
}

#[test]
fn div_syntax_byte_15() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 15)", expect);
}

#[test]
fn div_syntax_byte_16() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 16)", expect);
}

#[test]
fn div_syntax_byte_17() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 17)", expect);
}

#[test]
fn div_syntax_byte_18() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 18)", expect);
}

#[test]
fn div_syntax_byte_19() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 19)", expect);
}

#[test]
fn div_syntax_byte_20() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 20)", expect);
}

#[test]
fn div_syntax_byte_21() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 21)", expect);
}

#[test]
fn div_syntax_byte_22() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 22)", expect);
}

#[test]
fn div_syntax_byte_23() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 23)", expect);
}

#[test]
fn div_syntax_byte_24() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 24)", expect);
}

#[test]
fn div_syntax_byte_25() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 25)", expect);
}

#[test]
fn div_syntax_byte_26() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 26)", expect);
}

#[test]
fn div_syntax_byte_27() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 27)", expect);
}

#[test]
fn div_syntax_byte_28() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 28)", expect);
}

#[test]
fn div_syntax_byte_29() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 29)", expect);
}

#[test]
fn div_syntax_byte_30() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 30)", expect);
}

#[test]
fn div_syntax_byte_31() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 31)", expect);
}

#[test]
fn div_syntax_byte_32() {
    let expect = expect_test::expect![[r#""OK 32""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 32)", expect);
}

#[test]
fn div_syntax_byte_33() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 33)", expect);
}

#[test]
fn div_syntax_byte_34() {
    let expect = expect_test::expect![[r#""OK 34""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 34)", expect);
}

#[test]
fn div_syntax_byte_35() {
    let expect = expect_test::expect![[r#""OK 39""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 35)", expect);
}

#[test]
fn div_syntax_byte_36() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 36)", expect);
}

#[test]
fn div_syntax_byte_37() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 37)", expect);
}

#[test]
fn div_syntax_byte_38() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 38)", expect);
}

#[test]
fn div_syntax_byte_39() {
    let expect = expect_test::expect![[r#""OK 39""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 39)", expect);
}

#[test]
fn div_syntax_byte_40() {
    let expect = expect_test::expect![[r#""OK 40""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 40)", expect);
}

#[test]
fn div_syntax_byte_41() {
    let expect = expect_test::expect![[r#""OK 41""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 41)", expect);
}

#[test]
fn div_syntax_byte_42() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 42)", expect);
}

#[test]
fn div_syntax_byte_43() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 43)", expect);
}

#[test]
fn div_syntax_byte_44() {
    let expect = expect_test::expect![[r#""OK 39""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 44)", expect);
}

#[test]
fn div_syntax_byte_45() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 45)", expect);
}

#[test]
fn div_syntax_byte_46() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 46)", expect);
}

#[test]
fn div_syntax_byte_47() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 47)", expect);
}

#[test]
fn div_syntax_byte_48() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 48)", expect);
}

#[test]
fn div_syntax_byte_49() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 49)", expect);
}

#[test]
fn div_syntax_byte_50() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 50)", expect);
}

#[test]
fn div_syntax_byte_51() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 51)", expect);
}

#[test]
fn div_syntax_byte_52() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 52)", expect);
}

#[test]
fn div_syntax_byte_53() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 53)", expect);
}

#[test]
fn div_syntax_byte_54() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 54)", expect);
}

#[test]
fn div_syntax_byte_55() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 55)", expect);
}

#[test]
fn div_syntax_byte_56() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 56)", expect);
}

#[test]
fn div_syntax_byte_57() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 57)", expect);
}

#[test]
fn div_syntax_byte_58() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 58)", expect);
}

#[test]
fn div_syntax_byte_59() {
    let expect = expect_test::expect![[r#""OK 60""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 59)", expect);
}

#[test]
fn div_syntax_byte_60() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 60)", expect);
}

#[test]
fn div_syntax_byte_61() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 61)", expect);
}

#[test]
fn div_syntax_byte_62() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 62)", expect);
}

#[test]
fn div_syntax_byte_63() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 63)", expect);
}

#[test]
fn div_syntax_byte_64() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 64)", expect);
}

#[test]
fn div_syntax_byte_65() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 65)", expect);
}

#[test]
fn div_syntax_byte_66() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 66)", expect);
}

#[test]
fn div_syntax_byte_67() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 67)", expect);
}

#[test]
fn div_syntax_byte_68() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 68)", expect);
}

#[test]
fn div_syntax_byte_69() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 69)", expect);
}

#[test]
fn div_syntax_byte_70() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 70)", expect);
}

#[test]
fn div_syntax_byte_71() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 71)", expect);
}

#[test]
fn div_syntax_byte_72() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 72)", expect);
}

#[test]
fn div_syntax_byte_73() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 73)", expect);
}

#[test]
fn div_syntax_byte_74() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 74)", expect);
}

#[test]
fn div_syntax_byte_75() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 75)", expect);
}

#[test]
fn div_syntax_byte_76() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 76)", expect);
}

#[test]
fn div_syntax_byte_77() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 77)", expect);
}

#[test]
fn div_syntax_byte_78() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 78)", expect);
}

#[test]
fn div_syntax_byte_79() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 79)", expect);
}

#[test]
fn div_syntax_byte_80() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 80)", expect);
}

#[test]
fn div_syntax_byte_81() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 81)", expect);
}

#[test]
fn div_syntax_byte_82() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 82)", expect);
}

#[test]
fn div_syntax_byte_83() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 83)", expect);
}

#[test]
fn div_syntax_byte_84() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 84)", expect);
}

#[test]
fn div_syntax_byte_85() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 85)", expect);
}

#[test]
fn div_syntax_byte_86() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 86)", expect);
}

#[test]
fn div_syntax_byte_87() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 87)", expect);
}

#[test]
fn div_syntax_byte_88() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 88)", expect);
}

#[test]
fn div_syntax_byte_89() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 89)", expect);
}

#[test]
fn div_syntax_byte_90() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 90)", expect);
}

#[test]
fn div_syntax_byte_91() {
    let expect = expect_test::expect![[r#""OK 40""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 91)", expect);
}

#[test]
fn div_syntax_byte_92() {
    let expect = expect_test::expect![[r#""OK 92""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 92)", expect);
}

#[test]
fn div_syntax_byte_93() {
    let expect = expect_test::expect![[r#""OK 41""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 93)", expect);
}

#[test]
fn div_syntax_byte_94() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 94)", expect);
}

#[test]
fn div_syntax_byte_95() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 95)", expect);
}

#[test]
fn div_syntax_byte_96() {
    let expect = expect_test::expect![[r#""OK 39""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 96)", expect);
}

#[test]
fn div_syntax_byte_97() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 97)", expect);
}

#[test]
fn div_syntax_byte_98() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 98)", expect);
}

#[test]
fn div_syntax_byte_99() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 99)", expect);
}

#[test]
fn div_syntax_byte_100() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 100)", expect);
}

#[test]
fn div_syntax_byte_101() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 101)", expect);
}

#[test]
fn div_syntax_byte_102() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 102)", expect);
}

#[test]
fn div_syntax_byte_103() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 103)", expect);
}

#[test]
fn div_syntax_byte_104() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 104)", expect);
}

#[test]
fn div_syntax_byte_105() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 105)", expect);
}

#[test]
fn div_syntax_byte_106() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 106)", expect);
}

#[test]
fn div_syntax_byte_107() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 107)", expect);
}

#[test]
fn div_syntax_byte_108() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 108)", expect);
}

#[test]
fn div_syntax_byte_109() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 109)", expect);
}

#[test]
fn div_syntax_byte_110() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 110)", expect);
}

#[test]
fn div_syntax_byte_111() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 111)", expect);
}

#[test]
fn div_syntax_byte_112() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 112)", expect);
}

#[test]
fn div_syntax_byte_113() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 113)", expect);
}

#[test]
fn div_syntax_byte_114() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 114)", expect);
}

#[test]
fn div_syntax_byte_115() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 115)", expect);
}

#[test]
fn div_syntax_byte_116() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 116)", expect);
}

#[test]
fn div_syntax_byte_117() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 117)", expect);
}

#[test]
fn div_syntax_byte_118() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 118)", expect);
}

#[test]
fn div_syntax_byte_119() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 119)", expect);
}

#[test]
fn div_syntax_byte_120() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 120)", expect);
}

#[test]
fn div_syntax_byte_121() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 121)", expect);
}

#[test]
fn div_syntax_byte_122() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 122)", expect);
}

#[test]
fn div_syntax_byte_123() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 123)", expect);
}

#[test]
fn div_syntax_byte_124() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 124)", expect);
}

#[test]
fn div_syntax_byte_125() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 125)", expect);
}

#[test]
fn div_syntax_byte_126() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 126)", expect);
}

#[test]
fn div_syntax_byte_127() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 127)", expect);
}

#[test]
fn div_syntax_byte_128() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 128)", expect);
}

#[test]
fn div_syntax_byte_129() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 129)", expect);
}

#[test]
fn div_syntax_byte_130() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 130)", expect);
}

#[test]
fn div_syntax_byte_131() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 131)", expect);
}

#[test]
fn div_syntax_byte_132() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 132)", expect);
}

#[test]
fn div_syntax_byte_133() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 133)", expect);
}

#[test]
fn div_syntax_byte_134() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 134)", expect);
}

#[test]
fn div_syntax_byte_135() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 135)", expect);
}

#[test]
fn div_syntax_byte_136() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 136)", expect);
}

#[test]
fn div_syntax_byte_137() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 137)", expect);
}

#[test]
fn div_syntax_byte_138() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 138)", expect);
}

#[test]
fn div_syntax_byte_139() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 139)", expect);
}

#[test]
fn div_syntax_byte_140() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 140)", expect);
}

#[test]
fn div_syntax_byte_141() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 141)", expect);
}

#[test]
fn div_syntax_byte_142() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 142)", expect);
}

#[test]
fn div_syntax_byte_143() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 143)", expect);
}

#[test]
fn div_syntax_byte_144() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 144)", expect);
}

#[test]
fn div_syntax_byte_145() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 145)", expect);
}

#[test]
fn div_syntax_byte_146() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 146)", expect);
}

#[test]
fn div_syntax_byte_147() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 147)", expect);
}

#[test]
fn div_syntax_byte_148() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 148)", expect);
}

#[test]
fn div_syntax_byte_149() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 149)", expect);
}

#[test]
fn div_syntax_byte_150() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 150)", expect);
}

#[test]
fn div_syntax_byte_151() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 151)", expect);
}

#[test]
fn div_syntax_byte_152() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 152)", expect);
}

#[test]
fn div_syntax_byte_153() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 153)", expect);
}

#[test]
fn div_syntax_byte_154() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 154)", expect);
}

#[test]
fn div_syntax_byte_155() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 155)", expect);
}

#[test]
fn div_syntax_byte_156() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 156)", expect);
}

#[test]
fn div_syntax_byte_157() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 157)", expect);
}

#[test]
fn div_syntax_byte_158() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 158)", expect);
}

#[test]
fn div_syntax_byte_159() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 159)", expect);
}

#[test]
fn div_syntax_byte_160() {
    let expect = expect_test::expect![[r#""OK 32""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 160)", expect);
}

#[test]
fn div_syntax_byte_161() {
    let expect = expect_test::expect![[r#""OK 46""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 161)", expect);
}

#[test]
fn div_syntax_byte_162() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 162)", expect);
}

#[test]
fn div_syntax_byte_163() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 163)", expect);
}

#[test]
fn div_syntax_byte_164() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 164)", expect);
}

#[test]
fn div_syntax_byte_165() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 165)", expect);
}

#[test]
fn div_syntax_byte_166() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 166)", expect);
}

#[test]
fn div_syntax_byte_167() {
    let expect = expect_test::expect![[r#""OK 46""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 167)", expect);
}

#[test]
fn div_syntax_byte_168() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 168)", expect);
}

#[test]
fn div_syntax_byte_169() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 169)", expect);
}

#[test]
fn div_syntax_byte_170() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 170)", expect);
}

#[test]
fn div_syntax_byte_171() {
    let expect = expect_test::expect![[r#""OK 46""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 171)", expect);
}

#[test]
fn div_syntax_byte_172() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 172)", expect);
}

#[test]
fn div_syntax_byte_173() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 173)", expect);
}

#[test]
fn div_syntax_byte_174() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 174)", expect);
}

#[test]
fn div_syntax_byte_175() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 175)", expect);
}

#[test]
fn div_syntax_byte_176() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 176)", expect);
}

#[test]
fn div_syntax_byte_177() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 177)", expect);
}

#[test]
fn div_syntax_byte_178() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 178)", expect);
}

#[test]
fn div_syntax_byte_179() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 179)", expect);
}

#[test]
fn div_syntax_byte_180() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 180)", expect);
}

#[test]
fn div_syntax_byte_181() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 181)", expect);
}

#[test]
fn div_syntax_byte_182() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 182)", expect);
}

#[test]
fn div_syntax_byte_183() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 183)", expect);
}

#[test]
fn div_syntax_byte_184() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 184)", expect);
}

#[test]
fn div_syntax_byte_185() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 185)", expect);
}

#[test]
fn div_syntax_byte_186() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 186)", expect);
}

#[test]
fn div_syntax_byte_187() {
    let expect = expect_test::expect![[r#""OK 46""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 187)", expect);
}

#[test]
fn div_syntax_byte_188() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 188)", expect);
}

#[test]
fn div_syntax_byte_189() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 189)", expect);
}

#[test]
fn div_syntax_byte_190() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 190)", expect);
}

#[test]
fn div_syntax_byte_191() {
    let expect = expect_test::expect![[r#""OK 46""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 191)", expect);
}

#[test]
fn div_syntax_byte_192() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 192)", expect);
}

#[test]
fn div_syntax_byte_193() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 193)", expect);
}

#[test]
fn div_syntax_byte_194() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 194)", expect);
}

#[test]
fn div_syntax_byte_195() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 195)", expect);
}

#[test]
fn div_syntax_byte_196() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 196)", expect);
}

#[test]
fn div_syntax_byte_197() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 197)", expect);
}

#[test]
fn div_syntax_byte_198() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 198)", expect);
}

#[test]
fn div_syntax_byte_199() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 199)", expect);
}

#[test]
fn div_syntax_byte_200() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 200)", expect);
}

#[test]
fn div_syntax_byte_201() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 201)", expect);
}

#[test]
fn div_syntax_byte_202() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 202)", expect);
}

#[test]
fn div_syntax_byte_203() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 203)", expect);
}

#[test]
fn div_syntax_byte_204() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 204)", expect);
}

#[test]
fn div_syntax_byte_205() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 205)", expect);
}

#[test]
fn div_syntax_byte_206() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 206)", expect);
}

#[test]
fn div_syntax_byte_207() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 207)", expect);
}

#[test]
fn div_syntax_byte_208() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 208)", expect);
}

#[test]
fn div_syntax_byte_209() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 209)", expect);
}

#[test]
fn div_syntax_byte_210() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 210)", expect);
}

#[test]
fn div_syntax_byte_211() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 211)", expect);
}

#[test]
fn div_syntax_byte_212() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 212)", expect);
}

#[test]
fn div_syntax_byte_213() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 213)", expect);
}

#[test]
fn div_syntax_byte_214() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 214)", expect);
}

#[test]
fn div_syntax_byte_215() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 215)", expect);
}

#[test]
fn div_syntax_byte_216() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 216)", expect);
}

#[test]
fn div_syntax_byte_217() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 217)", expect);
}

#[test]
fn div_syntax_byte_218() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 218)", expect);
}

#[test]
fn div_syntax_byte_219() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 219)", expect);
}

#[test]
fn div_syntax_byte_220() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 220)", expect);
}

#[test]
fn div_syntax_byte_221() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 221)", expect);
}

#[test]
fn div_syntax_byte_222() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 222)", expect);
}

#[test]
fn div_syntax_byte_223() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 223)", expect);
}

#[test]
fn div_syntax_byte_224() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 224)", expect);
}

#[test]
fn div_syntax_byte_225() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 225)", expect);
}

#[test]
fn div_syntax_byte_226() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 226)", expect);
}

#[test]
fn div_syntax_byte_227() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 227)", expect);
}

#[test]
fn div_syntax_byte_228() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 228)", expect);
}

#[test]
fn div_syntax_byte_229() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 229)", expect);
}

#[test]
fn div_syntax_byte_230() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 230)", expect);
}

#[test]
fn div_syntax_byte_231() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 231)", expect);
}

#[test]
fn div_syntax_byte_232() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 232)", expect);
}

#[test]
fn div_syntax_byte_233() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 233)", expect);
}

#[test]
fn div_syntax_byte_234() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 234)", expect);
}

#[test]
fn div_syntax_byte_235() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 235)", expect);
}

#[test]
fn div_syntax_byte_236() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 236)", expect);
}

#[test]
fn div_syntax_byte_237() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 237)", expect);
}

#[test]
fn div_syntax_byte_238() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 238)", expect);
}

#[test]
fn div_syntax_byte_239() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 239)", expect);
}

#[test]
fn div_syntax_byte_240() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 240)", expect);
}

#[test]
fn div_syntax_byte_241() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 241)", expect);
}

#[test]
fn div_syntax_byte_242() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 242)", expect);
}

#[test]
fn div_syntax_byte_243() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 243)", expect);
}

#[test]
fn div_syntax_byte_244() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 244)", expect);
}

#[test]
fn div_syntax_byte_245() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 245)", expect);
}

#[test]
fn div_syntax_byte_246() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 246)", expect);
}

#[test]
fn div_syntax_byte_247() {
    let expect = expect_test::expect![[r#""OK 95""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 247)", expect);
}

#[test]
fn div_syntax_byte_248() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 248)", expect);
}

#[test]
fn div_syntax_byte_249() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 249)", expect);
}

#[test]
fn div_syntax_byte_250() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 250)", expect);
}

#[test]
fn div_syntax_byte_251() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 251)", expect);
}

#[test]
fn div_syntax_byte_252() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 252)", expect);
}

#[test]
fn div_syntax_byte_253() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 253)", expect);
}

#[test]
fn div_syntax_byte_254() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 254)", expect);
}

#[test]
fn div_syntax_byte_255() {
    let expect = expect_test::expect![[r#""OK 119""#]];
    crate::common::assert_oracle_parity_expect("(char-syntax 255)", expect);
}
