use super::*;

#[test]
fn hash_table_test_rejects_unknown_code_with_typed_error() {
    let mut cursor = Cursor::new(&[u8::MAX]);
    let error = cursor.read_hash_table_test().unwrap_err();
    assert!(matches!(error, DumpError::InvalidHashTableTest(source) if source.number == u8::MAX));
}

#[test]
fn hash_table_weakness_rejects_unknown_code_with_typed_error() {
    let mut cursor = Cursor::new(&[1, u8::MAX]);
    let error = cursor.read_opt_hash_table_weakness().unwrap_err();
    assert!(
        matches!(error, DumpError::InvalidHashTableWeakness(source) if source.number == u8::MAX)
    );
}

#[test]
fn obsolete_and_invalid_opcodes_round_trip() {
    use neovm_value::tagged::bytecode::opcode::ObsoleteOp;
    use strum::VariantArray as _;
    let mut ops: Vec<Op> = ObsoleteOp::VARIANTS
        .iter()
        .map(|&op| Op::Obsolete(op))
        .collect();
    ops.push(Op::InvalidOpcode {
        opcode: 128,
        byte_offset: u32::MAX,
    });
    let mut bytes = Vec::new();
    write_ops(&mut bytes, &ops);
    assert_eq!(Cursor::new(&bytes).read_ops().unwrap(), ops);
}

#[test]
fn obsolete_opcode_rejects_unknown_code() {
    let mut bytes = Vec::new();
    write_u64(&mut bytes, 1);
    bytes.push(OP_OBSOLETE);
    bytes.extend_from_slice(&u32::from(u8::MAX).to_le_bytes());
    bytes.push(0);
    assert!(matches!(
        Cursor::new(&bytes).read_ops(),
        Err(DumpError::ImageFormatError(_))
    ));
}
