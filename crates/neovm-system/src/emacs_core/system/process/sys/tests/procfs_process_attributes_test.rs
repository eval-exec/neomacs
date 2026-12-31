use super::*;

const FIELDS: &str = " S 1 42 42 0 -1 4194560 1 0 2 0 3 4 0 0 20 0 1 0 100 4096 7 0";

#[test]
fn stat_line_keeps_a_program_name_that_is_not_text() {
    let line = [b"42 (caf\xe9 (x) y)", FIELDS.as_bytes()].concat();
    let stat = parse_process_stat(&line).expect("the line is complete");
    assert_eq!(stat.comm, ForeignBytes::from(b"caf\xe9 (x) y".to_vec()));
    assert_eq!(stat.state, "S");
    assert_eq!((stat.ppid, stat.pgrp), (1, 42));
}

#[test]
fn stat_line_without_a_name_or_fields_is_refused() {
    assert!(parse_process_stat(b"42 S 1").is_none());
    assert!(parse_process_stat(b"42 )(").is_none());
    assert!(parse_process_stat(b"42 (sh) S 1").is_none());
}

#[test]
fn command_line_quotes_white_space_and_keeps_every_byte() {
    let comm = ForeignBytes::from("sh");
    assert_eq!(
        quote_cmdline(b"sh\0a b\0c\\d\x0be\0\xe9\0\0", &comm),
        ForeignBytes::from(b"sh a\\ b c\\\\d\\\x0be \xe9".to_vec())
    );
    assert_eq!(quote_cmdline(b"\0\0", &comm), "[sh]");
}
