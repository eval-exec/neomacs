//! Transient native bootstrap definitions; no runtime registry or Lisp lists.
use super::*;

pub(super) struct BootstrapDefinitions {
    pub systems: Vec<CodingSystemInfo>,
    pub aliases: Vec<(SymId, SymId)>,
    pub priority: Vec<SymId>,
}
impl BootstrapDefinitions {
    pub fn new() -> Self {
        let mut mgr = Self {
            systems: Vec::new(),
            aliases: Vec::new(),
            priority: Vec::new(),
        };
        // Register standard coding systems
        mgr.register(CodingSystemInfo::new(
            "utf-8",
            "utf-8",
            'U',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-unix",
            "utf-8",
            'U',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-dos",
            "utf-8",
            'U',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-mac",
            "utf-8",
            'U',
            EolType::Mac,
        ));
        for (name, eol) in [
            ("utf-8-with-signature", EolType::Undecided),
            ("utf-8-with-signature-unix", EolType::Unix),
            ("utf-8-with-signature-dos", EolType::Dos),
            ("utf-8-with-signature-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "utf-8", 'U', eol);
            info.charset_list = vec![intern("unicode")];
            info.properties.insert(intern(":bom"), Value::T);
            mgr.register(info);
        }
        mgr.register(CodingSystemInfo::new(
            "iso-latin-1",
            "charset",
            'l',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-1-unix",
            "charset",
            'l',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-1-dos",
            "charset",
            'l',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-1-mac",
            "charset",
            'l',
            EolType::Mac,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-5",
            "charset",
            '9',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-5-unix",
            "charset",
            '9',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-5-dos",
            "charset",
            '9',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-5-mac",
            "charset",
            '9',
            EolType::Mac,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-9",
            "charset",
            '0',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-9-unix",
            "charset",
            '0',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-9-dos",
            "charset",
            '0',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "iso-latin-9-mac",
            "charset",
            '0',
            EolType::Mac,
        ));
        mgr.register(CodingSystemInfo::new(
            "us-ascii",
            "charset",
            'A',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "us-ascii-unix",
            "charset",
            'A',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "us-ascii-dos",
            "charset",
            'A',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "us-ascii-mac",
            "charset",
            'A',
            EolType::Mac,
        ));
        for (name, eol) in [
            ("raw-text", EolType::Undecided),
            ("raw-text-unix", EolType::Unix),
            ("raw-text-dos", EolType::Dos),
            ("raw-text-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "raw-text", '=', eol);
            info.for_unibyte = true;
            mgr.register(info);
        }
        mgr.register(CodingSystemInfo::new(
            "undecided",
            "undecided",
            '-',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "undecided-unix",
            "undecided",
            '-',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "undecided-dos",
            "undecided",
            '-',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "undecided-mac",
            "undecided",
            '-',
            EolType::Mac,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-emacs",
            "utf-8",
            'U',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-emacs-unix",
            "utf-8",
            'U',
            EolType::Unix,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-emacs-dos",
            "utf-8",
            'U',
            EolType::Dos,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-8-emacs-mac",
            "utf-8",
            'U',
            EolType::Mac,
        ));
        {
            let mut info = CodingSystemInfo::new("no-conversion", "raw-text", '=', EolType::Unix);
            info.for_unibyte = true;
            mgr.register(info);
        }
        for (name, eol) in [
            ("utf-8-auto", EolType::Undecided),
            ("utf-8-auto-unix", EolType::Unix),
            ("utf-8-auto-dos", EolType::Dos),
            ("utf-8-auto-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "utf-8", 'U', eol);
            info.int_properties
                .insert(UTF_BOM_KEY_FIRST, Value::symbol("utf-8-with-signature"));
            info.int_properties
                .insert(UTF_BOM_KEY_SECOND, Value::symbol("utf-8"));
            mgr.register(info);
        }
        let mut utf16 = CodingSystemInfo::new("utf-16", "utf-16", 'U', EolType::Undecided);
        utf16
            .int_properties
            .insert(UTF_BOM_KEY_FIRST, Value::symbol("utf-16le-with-signature"));
        utf16
            .int_properties
            .insert(UTF_BOM_KEY_SECOND, Value::symbol("utf-16be-with-signature"));
        mgr.register(utf16);
        mgr.register(CodingSystemInfo::new(
            "utf-16be",
            "utf-16",
            'U',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-16le",
            "utf-16",
            'U',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-16be-with-signature",
            "utf-16",
            'U',
            EolType::Undecided,
        ));
        mgr.register(CodingSystemInfo::new(
            "utf-16le-with-signature",
            "utf-16",
            'U',
            EolType::Undecided,
        ));
        for (name, eol) in [
            ("prefer-utf-8", EolType::Undecided),
            ("prefer-utf-8-unix", EolType::Unix),
            ("prefer-utf-8-dos", EolType::Dos),
            ("prefer-utf-8-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "undecided", '-', eol);
            info.int_properties
                .insert(UNDECIDED_KEY_PREFER_UTF8, Value::T);
            mgr.register(info);
        }
        for (name, eol) in [
            ("chinese-iso-8bit", EolType::Undecided),
            ("chinese-iso-8bit-unix", EolType::Unix),
            ("chinese-iso-8bit-dos", EolType::Dos),
            ("chinese-iso-8bit-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "iso-2022", 'c', eol);
            info.ascii_compatible_p = true;
            info.charset_list = vec![intern("ascii"), intern("chinese-gb2312")];
            mgr.register(info);
        }
        for (name, eol) in [
            ("chinese-big5", EolType::Undecided),
            ("chinese-big5-unix", EolType::Unix),
            ("chinese-big5-dos", EolType::Dos),
            ("chinese-big5-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "big5", 'B', eol);
            info.ascii_compatible_p = true;
            info.charset_list = vec![intern("ascii"), intern("big5")];
            mgr.register(info);
        }
        for (name, eol) in [
            ("chinese-big5-hkscs", EolType::Undecided),
            ("chinese-big5-hkscs-unix", EolType::Unix),
            ("chinese-big5-hkscs-dos", EolType::Dos),
            ("chinese-big5-hkscs-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "charset", 'B', eol);
            info.ascii_compatible_p = true;
            info.charset_list = vec![intern("ascii"), intern("big5-hkscs")];
            mgr.register(info);
        }
        for (name, eol) in [
            ("chinese-gbk", EolType::Undecided),
            ("chinese-gbk-unix", EolType::Unix),
            ("chinese-gbk-dos", EolType::Dos),
            ("chinese-gbk-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "charset", 'c', eol);
            info.ascii_compatible_p = true;
            info.charset_list = vec![intern("ascii"), intern("chinese-gbk")];
            mgr.register(info);
        }
        for (name, eol) in [
            ("chinese-gb18030", EolType::Undecided),
            ("chinese-gb18030-unix", EolType::Unix),
            ("chinese-gb18030-dos", EolType::Dos),
            ("chinese-gb18030-mac", EolType::Mac),
        ] {
            let mut info = CodingSystemInfo::new(name, "charset", 'c', eol);
            info.ascii_compatible_p = true;
            info.charset_list = vec![
                intern("ascii"),
                intern("gb18030-2-byte"),
                intern("gb18030-4-byte-bmp"),
                intern("gb18030-4-byte-smp"),
                intern("gb18030-4-byte-ext-1"),
                intern("gb18030-4-byte-ext-2"),
            ];
            mgr.register(info);
        }

        // Common aliases
        mgr.add_alias("mule-utf-8", "utf-8");
        mgr.add_alias("cp65001", "utf-8");
        mgr.add_alias("iso-8859-1", "iso-latin-1");
        mgr.add_alias("latin-1", "iso-latin-1");
        mgr.add_alias("iso-8859-9", "iso-latin-5");
        mgr.add_alias("latin-5", "iso-latin-5");
        mgr.add_alias("iso-8859-15", "iso-latin-9");
        mgr.add_alias("latin-9", "iso-latin-9");
        mgr.add_alias("latin-0", "iso-latin-9");
        mgr.add_alias("iso-safe", "us-ascii");
        mgr.add_alias("ascii", "us-ascii");
        mgr.add_alias("cn-gb-2312", "chinese-iso-8bit");
        mgr.add_alias("euc-china", "chinese-iso-8bit");
        mgr.add_alias("euc-cn", "chinese-iso-8bit");
        mgr.add_alias("cn-gb", "chinese-iso-8bit");
        mgr.add_alias("gb2312", "chinese-iso-8bit");
        mgr.add_alias("big5", "chinese-big5");
        mgr.add_alias("cn-big5", "chinese-big5");
        mgr.add_alias("cp950", "chinese-big5");
        mgr.add_alias("big5-hkscs", "chinese-big5-hkscs");
        mgr.add_alias("cn-big5-hkscs", "chinese-big5-hkscs");
        mgr.add_alias("gbk", "chinese-gbk");
        mgr.add_alias("cp936", "chinese-gbk");
        mgr.add_alias("windows-936", "chinese-gbk");
        mgr.add_alias("gb18030", "chinese-gb18030");
        mgr.add_alias("binary", "no-conversion");
        mgr.add_alias("emacs-internal", "utf-8-emacs-unix");
        mgr.add_alias("utf-16-le", "utf-16le-with-signature");
        mgr.add_alias("utf-16-be", "utf-16be-with-signature");

        // Default detection priority list.  GNU keeps one entry per coding
        // *category* (coding.c `coding_priorities`/`coding_categories`).  We
        // seed it with the post-startup order GNU reaches after
        // `reset-language-environment` runs `set-coding-system-priority`
        // (utf-8, iso-2022-7bit, iso-latin-1, ... first), so this matches the
        // booted runtime's `coding-system-priority-list`.  `coding-category-ccl`
        // has no bound coding system and is omitted (GNU skips id<0 entries),
        // giving 20 entries like GNU.  `set-coding-system-priority` reorders
        // these by category and is idempotent on this order.
        mgr.priority = vec![
            intern("utf-8"),                   // coding-category-utf-8
            intern("iso-2022-7bit"),           // coding-category-iso-7
            intern("iso-latin-1"),             // coding-category-charset
            intern("iso-2022-7bit-lock"),      // coding-category-iso-7-else
            intern("iso-2022-8bit-ss2"),       // coding-category-iso-8-else
            intern("emacs-mule"),              // coding-category-emacs-mule
            intern("raw-text"),                // coding-category-raw-text
            intern("iso-2022-jp"),             // coding-category-iso-7-tight
            intern("in-is13194-devanagari"),   // coding-category-iso-8-1
            intern("chinese-iso-8bit"),        // coding-category-iso-8-2
            intern("utf-8-auto"),              // coding-category-utf-8-auto
            intern("utf-8-with-signature"),    // coding-category-utf-8-sig
            intern("utf-16"),                  // coding-category-utf-16-auto
            intern("utf-16be-with-signature"), // coding-category-utf-16-be
            intern("utf-16le-with-signature"), // coding-category-utf-16-le
            intern("utf-16be"),                // coding-category-utf-16-be-nosig
            intern("utf-16le"),                // coding-category-utf-16-le-nosig
            intern("japanese-shift-jis"),      // coding-category-sjis
            intern("chinese-big5"),            // coding-category-big5
            intern("undecided"),               // coding-category-undecided
        ];

        mgr
    }
    fn register(&mut self, info: CodingSystemInfo) {
        self.systems.push(info);
    }
    fn add_alias(&mut self, alias: &str, target: &str) {
        self.aliases.push((intern(alias), intern(target)));
    }
}

pub(super) fn recipe(name: &str) -> Option<BootstrapCodecRecipe> {
    use BootstrapCodecRecipe as R;
    use CodecBom as B;
    use CodecEndian as E;
    let base = strip_eol_suffix(name);
    Some(match base {
        "utf-8" | "utf-8-emacs" => R::Utf8 { bom: B::Without },
        "utf-8-with-signature" => R::Utf8 { bom: B::Declared },
        "utf-8-auto" => R::Utf8 { bom: B::Auto },
        "utf-16" => R::Utf16 {
            endian: E::Big,
            bom: B::Auto,
        },
        "utf-16be" => R::Utf16 {
            endian: E::Big,
            bom: B::Without,
        },
        "utf-16le" => R::Utf16 {
            endian: E::Little,
            bom: B::Without,
        },
        "utf-16be-with-signature" => R::Utf16 {
            endian: E::Big,
            bom: B::Declared,
        },
        "utf-16le-with-signature" => R::Utf16 {
            endian: E::Little,
            bom: B::Declared,
        },
        "iso-latin-1" => R::SingleByte(SingleByteCodec::Iso8859_1),
        "iso-latin-5" => R::SingleByte(SingleByteCodec::Iso8859_9),
        "iso-latin-9" => R::SingleByte(SingleByteCodec::Iso8859_15),
        "us-ascii" => R::Ascii,
        "raw-text" | "no-conversion" | "undecided" | "prefer-utf-8" => R::RawText,
        "chinese-iso-8bit" => R::EncodingRs {
            encoding: encoding_rs::GBK,
            source_charset: Some(intern("chinese-gb2312")),
        },
        "chinese-big5" => R::EncodingRs {
            encoding: encoding_rs::BIG5,
            source_charset: Some(intern("big5")),
        },
        "chinese-big5-hkscs" => R::EncodingRs {
            encoding: encoding_rs::BIG5,
            source_charset: Some(intern("big5-hkscs")),
        },
        "chinese-gbk" => R::EncodingRs {
            encoding: encoding_rs::GBK,
            source_charset: Some(intern("chinese-gbk")),
        },
        "chinese-gb18030" => R::EncodingRs {
            encoding: encoding_rs::GB18030,
            source_charset: None,
        },
        _ => return None,
    })
}
