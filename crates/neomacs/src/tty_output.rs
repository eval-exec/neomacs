//! Terminal output selected before screen operations become ANSI bytes.
use super::terminal_capabilities::{StringCapability, TerminalCapabilityDatabase};
use neomacs_display_protocol::bell::BellStyle;
use neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities;
use neomacs_display_runtime::backend::tty::rif::painter::{
    CellOutput, TtyPainter, encode_cells_with,
};
use neomacs_display_runtime::backend::tty::rif::{
    CellAttrs, PendingPhysicalClear, TerminalCursorShape, TtyCell, TtyRif,
};
use std::io::{self, Write};

#[cfg(windows)]
#[path = "tty_output_windows.rs"]
pub(crate) mod windows;

pub(crate) const CONTROL_NAMES: &[&str] = &[
    "cm", "ho", "up", "do", "nl", "le", "bc", "nd", "cr", "cl", "ce", "vi", "ve", "ti", "te", "ks",
    "ke", "ic", "IC", "im", "ei", "ip", "se",
];

/// Bytes plus ranges belonging to padded controls. Text, including literal
/// `$<...>`, is never passed to tputs. Unpadded output remains one write.
#[derive(Default, Debug)]
pub(crate) struct Output {
    bytes: Vec<u8>,
    padded: Vec<(std::ops::Range<usize>, usize)>,
}
impl Output {
    fn extend_from_slice(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }
    fn control(&mut self, bytes: &[u8], affected_lines: usize) {
        let start = self.bytes.len();
        self.bytes.extend_from_slice(bytes);
        if bytes.windows(2).any(|pair| pair == b"$<") {
            self.padded.push((start..self.bytes.len(), affected_lines));
        }
    }
    pub(crate) fn write_to(&self, output: &mut impl Write, caps: &Capabilities) -> io::Result<()> {
        let mut start = 0;
        for (range, lines) in &self.padded {
            output.write_all(&self.bytes[start..range.start])?;
            let padding = caps
                .padding
                .as_ref()
                .ok_or_else(|| io::Error::other("padding requires an attached terminal"))?;
            padding.write(output, &self.bytes[range.clone()], *lines)?;
            start = range.end;
        }
        output.write_all(&self.bytes[start..])?;
        output.flush()
    }
}
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn menu_cells(text: &str, attrs: CellAttrs) -> Vec<TtyCell> {
    text.chars()
        .map(|ch| {
            let mut cell = TtyCell::default();
            cell.set_ch(ch);
            cell.set_attrs(attrs);
            cell
        })
        .collect()
}

fn encode_cells(output: &mut Output, cells: &[TtyCell], caps: &TtyAttributeCapabilities) {
    encode_cells_with(cells, caps, |part| match part {
        CellOutput::Control(bytes) => output.control(bytes, 1),
        CellOutput::Text(bytes) => output.extend_from_slice(bytes),
    });
}

// Programs are built with the terminal entry. Retaining validation failure
// preserves raw capability presence and the original use-site error behavior.
#[derive(Clone, Debug)]
enum Control {
    Literal(Vec<u8>),
    Numeric {
        bytes: Vec<u8>,
        program: Result<neomacs_terminfo::NumericProgram, neomacs_terminfo::Error>,
    },
}

impl Control {
    fn new(name: &str, bytes: Vec<u8>) -> Self {
        match name {
            "cm" | "IC" => {
                let program = neomacs_terminfo::NumericProgram::new(&bytes);
                Self::Numeric { bytes, program }
            }
            _ => Self::Literal(bytes),
        }
    }

    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Literal(bytes) | Self::Numeric { bytes, .. } => bytes,
        }
    }

    fn expand(&self, parameters: [i32; 9]) -> Result<Vec<u8>, neomacs_terminfo::Error> {
        match self {
            Self::Numeric {
                program: Ok(program),
                ..
            } => program.expand(parameters),
            Self::Numeric {
                program: Err(error),
                ..
            } => Err(*error),
            Self::Literal(bytes) => neomacs_terminfo::expand_numeric(bytes, parameters),
        }
    }
}

/// GNU `TS_bell` and `TS_visible_bell` (`src/term.c:4525,4571,4818`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct BellStrings {
    /// `bl`, or BEL for a terminal without it.
    audible: Vec<u8>,
    /// `vb`.
    visible: Option<Vec<u8>>,
}

impl BellStrings {
    fn from_database(database: &mut dyn TerminalCapabilityDatabase) -> Self {
        let mut string = |name| {
            database
                .get_string(StringCapability::Termcap(name))
                .filter(|bytes| !bytes.is_empty())
        };
        Self {
            audible: string("bl").unwrap_or_else(|| vec![0x07]),
            visible: string("vb"),
        }
    }

    fn get(&self, style: BellStyle) -> &[u8] {
        match (style, &self.visible) {
            (BellStyle::Visible, Some(visible)) => visible,
            (BellStyle::Visible, None) | (BellStyle::Audible, _) => &self.audible,
        }
    }

    fn requires_padding(&self) -> bool {
        [Some(&self.audible), self.visible.as_ref()]
            .into_iter()
            .flatten()
            .any(|bytes| bytes.windows(2).any(|pair| pair == b"$<"))
    }
}

#[derive(Clone)]
pub(crate) struct Capabilities {
    bell: BellStrings,
    strings: std::collections::BTreeMap<&'static str, Control>,
    pub(crate) attributes: TtyAttributeCapabilities,
    pub(crate) ansi: bool,
    auto_wrap: bool,
    /// Whether painting needs padding. The bell does not count: many entries
    /// pad only `vb`, and those terminals keep the faster painter.
    needs_padding: bool,
    term: String,
    padding: Option<neomacs_terminfo::Padding>,
}

impl Capabilities {
    pub(crate) fn load(term: &str) -> Result<Self, String> {
        if term.is_empty() {
            return Err("Please set the environment variable TERM".to_owned());
        }
        let mut database = super::terminal_capabilities::open_terminal_capability_database(term)
            .ok_or_else(|| format!("Terminal type \"{term}\" is not defined, or its terminfo database cannot be read"))?;
        let mut caps = Self::from_database(
            database.as_mut(),
            &std::env::var("COLORTERM").unwrap_or_default(),
        )?;
        caps.term = term.to_owned();
        Ok(caps)
    }

    fn from_database(
        database: &mut dyn TerminalCapabilityDatabase,
        colorterm: &str,
    ) -> Result<Self, String> {
        let ansi = super::terminal_capabilities::termcap_cap_is(database, "cm", b"\x1b[%i%d;%dH");
        let mut strings: std::collections::BTreeMap<_, _> = CONTROL_NAMES
            .iter()
            .filter_map(|name| {
                database
                    .get_string(StringCapability::Termcap(name))
                    .filter(|bytes| !bytes.is_empty())
                    .map(|bytes| (*name, Control::new(name, bytes)))
            })
            .collect();
        use super::terminal_capabilities::FlagCapability::Termcap;
        if !strings.contains_key("do")
            && let Some(value) = strings.get("nl").cloned()
        {
            strings.insert("do", value);
        }
        if database.get_flag(Termcap("bs")) {
            strings.insert("le", Control::Literal(vec![8]));
        } else if !strings.contains_key("le")
            && let Some(value) = strings.get("bc").cloned()
        {
            strings.insert("le", value);
        }
        let backward_wrap = database.get_flag(Termcap("bw"));
        let attributes =
            super::terminal_capabilities::resolve_tty_attribute_capabilities(database, colorterm);
        let needs_padding = attributes.requires_padding()
            || strings
                .values()
                .any(|control| control.as_bytes().windows(2).any(|pair| pair == b"$<"));
        let result = Self {
            bell: BellStrings::from_database(database),
            strings,
            ansi,
            auto_wrap: database.get_flag(Termcap("am")),
            attributes,
            needs_padding,
            term: String::new(),
            padding: None,
        };
        if result.control("cm").is_empty()
            && ["up", "do", "le", "nd"]
                .iter()
                .any(|name| result.control(name).is_empty())
        {
            return Err(
                "Terminal lacks absolute cursor addressing or sufficient relative cursor movement"
                    .to_owned(),
            );
        }
        if result.control("cm").is_empty()
            && backward_wrap
            && result.control("ho").is_empty()
            && result.control("cr").is_empty()
        {
            return Err("Relative cursor addressing needs home or carriage return on a terminal with backward wrapping".to_owned());
        }
        // Validate the program before raw mode or alternate-screen entry.
        let mut probe = Output::default();
        result
            .goto(&mut probe, 0, 0, 80, 24)
            .map_err(|error| error.to_string())?;
        Ok(result)
    }

    #[cfg(unix)]
    pub(crate) fn attach(&mut self, output: &impl std::os::fd::AsFd) -> io::Result<()> {
        if self.needs_padding {
            self.padding = Some(neomacs_terminfo::Padding::new(&self.term, output)?);
        } else if self.bell.requires_padding() {
            // A terminal that can be painted is not refused for its bell.
            self.padding = neomacs_terminfo::Padding::new(&self.term, output).ok();
        }
        Ok(())
    }

    /// What rings the bell of this terminal.
    pub(crate) fn bell(&self, style: BellStyle) -> Output {
        let mut output = Output::default();
        output.control(self.bell.get(style), 1);
        output
    }

    fn control(&self, name: &str) -> &[u8] {
        self.strings.get(name).map_or(&[], Control::as_bytes)
    }

    fn expand_control(&self, name: &str, parameters: [i32; 9]) -> io::Result<Vec<u8>> {
        self.strings
            .get(name)
            .ok_or_else(|| io::Error::other("missing numeric terminal control"))?
            .expand(parameters)
            .map_err(io::Error::other)
    }

    fn append(&self, output: &mut Output, name: &str) {
        output.control(self.control(name), 1);
    }

    fn goto(
        &self,
        output: &mut Output,
        row: usize,
        col: usize,
        width: usize,
        height: usize,
    ) -> io::Result<()> {
        if !self.control("cm").is_empty() {
            let mut parameters = [0; 9];
            parameters[0] = i32::try_from(row).map_err(io::Error::other)?;
            parameters[1] = i32::try_from(col).map_err(io::Error::other)?;
            let sequence = self.expand_control("cm", parameters)?;
            output.control(&sequence, 1);
        } else {
            // Re-anchor each run, including after a failed/partial previous
            // write. Home is preferred; relative movement clamps at margins.
            if !self.control("ho").is_empty() {
                self.append(output, "ho");
            } else {
                for _ in 0..height {
                    self.append(output, "up");
                }
                if !self.control("cr").is_empty() {
                    self.append(output, "cr");
                } else {
                    for _ in 0..width {
                        self.append(output, "le");
                    }
                }
            }
            for _ in 0..row {
                self.append(output, "do");
            }
            for _ in 0..col {
                self.append(output, "nd");
            }
        }
        Ok(())
    }

    fn reset_modes(&self, output: &mut Output) {
        self.append(output, "ei");
        if let Some(sequence) = &self.attributes.exit_attribute_mode {
            output.control(sequence, 1);
        } else {
            if let Some(sequence) = &self.attributes.exit_underline_mode {
                output.control(sequence, 1);
            }
            if let Some(sequence) = &self.attributes.exit_standout_mode {
                output.control(sequence, 1);
            }
        }
        if let Some(colors) = self.attributes.colors.entry() {
            output.control(colors.orig_pair(), 1);
        }
    }

    /// What draws a menu on a terminal of `width` by `height` cells.
    #[cfg(not(windows))]
    fn menu(
        &self,
        col: usize,
        rows: &[MenuRow],
        cursor: MenuCursor,
        width: usize,
        height: usize,
    ) -> io::Result<Output> {
        let mut output = Output::default();
        self.append(&mut output, "vi");
        for MenuRow { row, text, attrs } in rows {
            self.goto(&mut output, *row, col, width, height)?;
            encode_cells(&mut output, &menu_cells(text, *attrs), &self.attributes);
            self.reset_modes(&mut output);
        }
        if let MenuCursor::HiddenAt { row, col } = cursor {
            self.goto(&mut output, row, col, width, height)?;
        }
        Ok(output)
    }

    pub(crate) fn enter(&self, height: usize) -> Output {
        self.enter_with(height, &[])
    }

    /// Enter terminal modes and send `tty-mode-set-strings` last as raw bytes,
    /// matching GNU `tty_set_terminal_modes` (`src/term.c:201-225`).
    pub(crate) fn enter_with(&self, height: usize, set_strings: &[u8]) -> Output {
        let mut output = Output::default();
        for name in ["ti", "ks", "vi", "cl"] {
            output.control(self.control(name), if name == "cl" { height } else { 1 });
        }
        output.extend_from_slice(set_strings);
        output
    }

    #[cfg(test)]
    pub(crate) fn leave(&self) -> Output {
        self.leave_with(&[])
    }

    /// Send `tty-mode-reset-strings` first as raw bytes, then reset terminal
    /// modes, matching GNU `tty_reset_terminal_modes` (`src/term.c:230-247`).
    pub(crate) fn leave_with(&self, reset_strings: &[u8]) -> Output {
        let mut output = Output::default();
        output.extend_from_slice(reset_strings);
        self.reset_modes(&mut output);
        for name in ["ke", "ve", "te"] {
            self.append(&mut output, name);
        }
        output
    }
}

#[cfg(not(windows))]
pub(crate) fn primary() -> Result<&'static Capabilities, String> {
    static CAPS: std::sync::OnceLock<Result<Capabilities, String>> = std::sync::OnceLock::new();
    CAPS.get_or_init(|| {
        let mut caps = Capabilities::load(&std::env::var("TERM").unwrap_or_default())?;
        caps.attach(&io::stdout())
            .map_err(|error| error.to_string())?;
        Ok(caps)
    })
    .as_ref()
    .map_err(Clone::clone)
}

pub(crate) fn render_to(
    rif: &mut TtyRif,
    output: &mut impl Write,
    caps: &Capabilities,
) -> io::Result<()> {
    if caps.ansi && !caps.needs_padding {
        let clear_requirement = rif.physical_clear_requirement();
        rif.diff_and_render();
        let body = rif.take_output();
        if body.is_empty() {
            // A silent frame (NEOMACS_TTY_SILENT): nothing changed, so
            // nothing is written -- not even the mode resets, as GNU writes
            // 0 bytes on an idle redisplay.
            return Ok(());
        }
        let mut bytes = Output::default();
        caps.reset_modes(&mut bytes);
        bytes.extend_from_slice(&body);
        if let Err(error) = bytes.write_to(output, caps) {
            match clear_requirement {
                PendingPhysicalClear::None => {}
                PendingPhysicalClear::AfterResize => rif.retry_physical_clear(),
            }
            rif.force_redraw();
            return Err(error);
        }
        Ok(())
    } else {
        paint_to(rif, output, caps)
    }
}

// Secondary terminals always use their own complete capability snapshot,
// including attributes; the primary ANSI encoder has a global attribute record.
pub(crate) fn paint_to(
    rif: &mut TtyRif,
    output: &mut impl Write,
    caps: &Capabilities,
) -> io::Result<()> {
    rif.paint(&mut TerminfoPainter {
        output,
        caps,
        bytes: Output::default(),
        width: 0,
        height: 0,
    })
}

struct TerminfoPainter<'a, W> {
    output: &'a mut W,
    caps: &'a Capabilities,
    bytes: Output,
    width: usize,
    height: usize,
}
impl<W: Write> TerminfoPainter<'_, W> {
    fn bottom_row(&mut self, row: usize, cells: &[TtyCell]) -> io::Result<()> {
        // GNU tty_write_glyphs writes the suffix first, then inserts the first
        // glyph so no ordinary write touches the physical bottom-right cell.
        let first_width = 1 + cells
            .iter()
            .skip(1)
            .take_while(|cell| cell.padding())
            .count();
        let insert = !self.caps.control("ic").is_empty() || !self.caps.control("IC").is_empty();
        let insert_mode =
            !self.caps.control("im").is_empty() && !self.caps.control("ei").is_empty();
        if first_width < cells.len() && (insert || insert_mode) {
            encode_cells(
                &mut self.bytes,
                &cells[first_width..],
                &self.caps.attributes,
            );
            self.caps
                .goto(&mut self.bytes, row, 0, self.width, self.height)?;
            let multi_insert = !self.caps.control("IC").is_empty();
            if multi_insert {
                let mut parameters = [0; 9];
                parameters[0] = first_width as i32;
                let sequence = self.caps.expand_control("IC", parameters)?;
                self.bytes.control(&sequence, 1);
            } else {
                // Some terminals require insert mode even for their single-
                // character insertion command; GNU uses im together with ic.
                if insert_mode {
                    self.caps.append(&mut self.bytes, "im");
                }
                for _ in 0..first_width {
                    self.caps.append(&mut self.bytes, "ic");
                }
            }
            encode_cells(
                &mut self.bytes,
                &cells[..first_width],
                &self.caps.attributes,
            );
            if !multi_insert {
                self.caps.append(&mut self.bytes, "ip");
                if insert_mode {
                    self.caps.append(&mut self.bytes, "ei");
                }
            }
            return Ok(());
        }
        // A trailing default blank can instead be erased without advancing.
        if let Some(last) = cells.last()
            && last.ch() == ' '
            && !last.padding()
            && last.extenders().is_none()
            && last.attrs() == Default::default()
            && !self.caps.control("ce").is_empty()
        {
            encode_cells(
                &mut self.bytes,
                &cells[..cells.len() - 1],
                &self.caps.attributes,
            );
            self.caps.goto(
                &mut self.bytes,
                row,
                cells.len() - 1,
                self.width,
                self.height,
            )?;
            self.caps.append(&mut self.bytes, "ce");
            return Ok(());
        }
        Err(io::Error::other(
            "terminal cannot safely paint the bottom-right cell without insertion or erase support",
        ))
    }
}

impl<W: Write> TtyPainter for TerminfoPainter<'_, W> {
    fn begin(&mut self, width: usize, height: usize) -> io::Result<()> {
        self.width = width;
        self.height = height;
        // A preceding partial write may have left insertion or rendition on.
        // Reset before repainting, even when the first desired face is default.
        self.caps.reset_modes(&mut self.bytes);
        self.caps.append(&mut self.bytes, "vi");
        Ok(())
    }
    fn clear_screen(&mut self) -> io::Result<()> {
        self.bytes.control(self.caps.control("cl"), self.height);
        Ok(())
    }
    fn row(&mut self, row: usize, cells: &[TtyCell]) -> io::Result<()> {
        if cells.is_empty() {
            return Ok(());
        }
        self.caps
            .goto(&mut self.bytes, row, 0, self.width, self.height)?;
        if self.caps.auto_wrap && row + 1 == self.height && cells.len() == self.width {
            self.bottom_row(row, cells)?;
        } else {
            encode_cells(&mut self.bytes, cells, &self.caps.attributes);
        }
        Ok(())
    }
    fn finish(&mut self, cursor: Option<(u16, u16, TerminalCursorShape)>) -> io::Result<()> {
        if let Some((row, col, shape)) = cursor {
            self.caps.goto(
                &mut self.bytes,
                usize::from(row),
                usize::from(col),
                self.width,
                self.height,
            )?;
            // GNU writes no cursor shape on a terminal (term.c has no
            // DECSCUSR), so the default `box' cursor leaves the terminal's
            // own cursor alone; bar and underline are a neomacs addition.
            // This painter is stateless per frame, so it does not restore
            // the default when a shape goes back to `box'.
            if self.caps.ansi {
                let style = match shape {
                    TerminalCursorShape::Block => None,
                    TerminalCursorShape::Underline => Some(4),
                    TerminalCursorShape::Bar => Some(6),
                };
                if let Some(style) = style {
                    write!(self.bytes, "\x1b[{style} q")?;
                }
            }
            self.caps.append(&mut self.bytes, "ve");
        }
        self.bytes.write_to(self.output, self.caps)
    }
}

/// Ring the bell of the primary terminal.
pub(crate) fn ring_bell(style: BellStyle) -> io::Result<()> {
    #[cfg(windows)]
    {
        // GNU's console terminal has no visible bell (src/w32console.c:977).
        let (BellStyle::Audible | BellStyle::Visible) = style;
        windows::ring_bell()
    }
    #[cfg(not(windows))]
    {
        let caps = primary().map_err(io::Error::other)?;
        caps.bell(style).write_to(&mut io::stdout(), caps)
    }
}

/// One row of a menu.
#[derive(Debug)]
pub(crate) struct MenuRow {
    pub(crate) row: usize,
    pub(crate) text: String,
    pub(crate) attrs: CellAttrs,
}

/// Where the cursor is while a menu is up. GNU `tty_menu_activate` hides it,
/// but `update_frame_with_menu` (src/dispnew.c) still puts it on the active
/// item, for screen readers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuCursor {
    Hidden,
    HiddenAt { row: usize, col: usize },
}

/// Draw a menu whose left column is `col`. The next redisplay after the menu
/// repaints the screen and shows the cursor again.
pub(crate) fn draw_menu(col: usize, rows: &[MenuRow], cursor: MenuCursor) -> io::Result<()> {
    #[cfg(windows)]
    {
        windows::draw_menu(col, rows, cursor)
    }
    #[cfg(not(windows))]
    {
        let caps = primary().map_err(io::Error::other)?;
        let (width, height) = super::tty_init::query_terminal_size_cells().unwrap_or((80, 24));
        caps.menu(col, rows, cursor, width as usize, height as usize)?
            .write_to(&mut io::stdout(), caps)
    }
}

#[cfg(all(test, not(windows)))]
#[path = "tests/tty_output_test.rs"]
mod tests;
