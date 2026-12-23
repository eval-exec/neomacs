use super::{ParseEnd, XSetting, XSettingColor, XSettingValue, parse};

/// Encodes properties the way a settings manager writes them.
#[derive(Clone, Copy)]
enum Order {
    Little,
    Big,
}

struct Encoder {
    order: Order,
    bytes: Vec<u8>,
}

impl Encoder {
    fn new(order: Order, serial: u32, count: u32) -> Self {
        let mut encoder = Self {
            order,
            bytes: vec![
                match order {
                    Order::Little => 0,
                    Order::Big => 1,
                },
                0,
                0,
                0,
            ],
        };
        encoder.u32(serial);
        encoder.u32(count);
        encoder
    }

    fn u16(&mut self, value: u16) {
        self.bytes.extend(match self.order {
            Order::Little => value.to_le_bytes(),
            Order::Big => value.to_be_bytes(),
        });
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend(match self.order {
            Order::Little => value.to_le_bytes(),
            Order::Big => value.to_be_bytes(),
        });
    }

    fn padded(&mut self, bytes: &[u8]) {
        self.bytes.extend(bytes);
        self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
    }

    fn head(&mut self, kind: u8, name: &str, serial: u32) {
        self.bytes.extend([kind, 0]);
        self.u16(u16::try_from(name.len()).unwrap());
        self.padded(name.as_bytes());
        self.u32(serial);
    }

    fn integer(mut self, name: &str, serial: u32, value: i32) -> Self {
        self.head(0, name, serial);
        self.u32(value.cast_unsigned());
        self
    }

    fn string(mut self, name: &str, serial: u32, value: &str) -> Self {
        self.head(1, name, serial);
        self.u32(u32::try_from(value.len()).unwrap());
        self.padded(value.as_bytes());
        self
    }

    fn color(mut self, name: &str, serial: u32, [red, green, blue, alpha]: [u16; 4]) -> Self {
        self.head(2, name, serial);
        for channel in [red, blue, green, alpha] {
            self.u16(channel);
        }
        self
    }
}

fn setting(name: &str, last_change_serial: u32, value: XSettingValue) -> XSetting {
    XSetting {
        name: name.to_owned(),
        last_change_serial,
        value,
    }
}

#[test]
fn every_value_type_reads_in_both_byte_orders() {
    for order in [Order::Little, Order::Big] {
        let bytes = Encoder::new(order, 9, 3)
            .integer("Fontconfig/Timestamp", 4, -2)
            .string("Gtk/FontName", 5, "Cantarell 11")
            .color("Gtk/Color", 6, [1, 2, 3, 0xffff])
            .bytes;
        let settings = parse(&bytes);
        assert_eq!(settings.end, ParseEnd::Complete);
        assert_eq!(settings.serial, 9);
        assert_eq!(
            settings.settings,
            [
                setting("Fontconfig/Timestamp", 4, XSettingValue::Integer(-2)),
                setting(
                    "Gtk/FontName",
                    5,
                    XSettingValue::String("Cantarell 11".to_owned())
                ),
                setting(
                    "Gtk/Color",
                    6,
                    XSettingValue::Color(XSettingColor {
                        red: 1,
                        green: 2,
                        blue: 3,
                        alpha: 0xffff,
                    })
                ),
            ]
        );
        assert_eq!(settings.integer("Fontconfig/Timestamp"), Some(-2));
        assert_eq!(
            settings.integer("Gtk/FontName"),
            None,
            "a string is no integer"
        );
        assert_eq!(settings.integer("Xft/DPI"), None);
    }
}

#[test]
fn names_and_strings_skip_their_padding() {
    // Lengths 1..=4 cover every padding amount.
    let bytes = Encoder::new(Order::Little, 1, 4)
        .string("a", 1, "b")
        .string("ab", 2, "bc")
        .string("abc", 3, "bcd")
        .integer("abcd", 4, 7)
        .bytes;
    let settings = parse(&bytes);
    assert_eq!(settings.end, ParseEnd::Complete);
    let names: Vec<_> = settings.settings.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["a", "ab", "abc", "abcd"]);
    assert_eq!(settings.integer("abcd"), Some(7));
}

#[test]
fn a_malformed_tail_keeps_the_settings_read_before_it() {
    let complete = Encoder::new(Order::Little, 1, 2)
        .integer("Xft/Antialias", 1, 1)
        .integer("Fontconfig/Timestamp", 1, 5)
        .bytes;
    let cut = complete.len() - 2;
    let truncated = parse(&complete[..cut]);
    assert_eq!(truncated.settings.len(), 1);
    assert_eq!(truncated.integer("Xft/Antialias"), Some(1));
    assert!(matches!(truncated.end, ParseEnd::Truncated { .. }));

    let mut unknown = Encoder::new(Order::Little, 1, 2)
        .integer("Xft/Antialias", 1, 1)
        .bytes;
    let at = unknown.len();
    // A complete record header (no name, serial 0) with an undefined type.
    unknown.extend([7, 0, 0, 0, 0, 0, 0, 0]);
    let unknown = parse(&unknown);
    assert_eq!(unknown.settings.len(), 1);
    assert_eq!(
        unknown.end,
        ParseEnd::UnknownType {
            offset: at,
            kind: 7
        }
    );
}

#[test]
fn a_bad_header_reads_no_settings() {
    assert_eq!(parse(&[]).end, ParseEnd::Truncated { offset: 0 });
    assert_eq!(
        parse(&[0, 0, 0, 0, 1, 0]).end,
        ParseEnd::Truncated { offset: 6 }
    );
    let mut bytes = Encoder::new(Order::Little, 1, 1).integer("x", 1, 1).bytes;
    bytes[0] = 2;
    let settings = parse(&bytes);
    assert_eq!(settings.end, ParseEnd::UnknownByteOrder(2));
    assert!(settings.settings.is_empty());
}

#[test]
fn a_count_beyond_the_data_is_a_truncation_not_a_panic() {
    let bytes = Encoder::new(Order::Big, 1, u32::MAX)
        .integer("x", 1, 1)
        .bytes;
    let settings = parse(&bytes);
    assert_eq!(settings.settings.len(), 1);
    assert_eq!(
        settings.end,
        ParseEnd::Truncated {
            offset: bytes.len()
        }
    );
}
