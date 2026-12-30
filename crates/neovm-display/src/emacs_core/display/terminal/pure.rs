//! Terminal/TTY builtins extracted from display.rs and builtins.rs.
//!
//! Provides the terminal runtime owner, terminal parameter storage,
//! and all terminal/tty query builtins.

use neomacs_display_protocol::GraphicalBackend;
use neomacs_display_protocol::tty_capabilities::TtyAttributeCapabilities;
#[cfg(test)]
pub(crate) use neovm_eval::emacs_core::eval::data::terminal_state::collect_terminal_registry_gc_roots;
pub(crate) use neovm_eval::emacs_core::eval::data::terminal_state::{
    TerminalLispRegistry, TerminalRegistryHandle,
};
use neovm_eval::emacs_core::eval::frame_host::FrameHostRequest;
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_args, expect_args_range, expect_max_args};
use neovm_value::heap_registry::HeapRegistrySlot;
use neovm_value::value::*;
use neovm_value::value::{ValueKind, VecLikeType};
use std::cell::{OnceCell, RefCell};

// ---------------------------------------------------------------------------
// Thread-local terminal state
// ---------------------------------------------------------------------------

thread_local! {
    static TERMINAL_MANAGER: OnceCell<RefCell<TerminalManager>> = const { OnceCell::new() };
    static TERMINAL_LISP_STATE: HeapRegistrySlot<TerminalLispRegistry> =
        HeapRegistrySlot::new(TerminalLispRegistry::default());
}

#[path = "lisp_state_detach.rs"]
mod lisp_state_detach;
#[doc(hidden)]
pub use lisp_state_detach::detach_terminal_registry;

fn ensure_current_terminal_registry() {
    let heap_identity =
        neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or_else(|| {
            // SAFETY: reads the installed heap's identity word only; never
            // collects, re-enters `with_tagged_heap`, mints capability tokens,
            // or mutates any Lisp payload.
            unsafe { neovm_value::tagged::gc::with_tagged_heap(|heap| heap.tagged_heap_identity()) }
        });
    TERMINAL_LISP_STATE.with(|slot| {
        if slot.current().heap_identity() != heap_identity {
            slot.reset(TerminalLispRegistry::default());
        }
    });
}

#[doc(hidden)]
pub fn current_terminal_registry_handle() -> TerminalRegistryHandle {
    ensure_current_terminal_registry();
    // Context construction captures the initial terminal along with its registry.
    terminal_handle_for_id(TERMINAL_ID);
    TERMINAL_LISP_STATE.with(HeapRegistrySlot::current)
}

#[doc(hidden)]
pub fn install_terminal_registry_handle(handle: &TerminalRegistryHandle) {
    TERMINAL_LISP_STATE.with(|slot| slot.install(handle));
    let ids = handle.borrow().creation_order.clone();
    // A destination thread may not have seen these terminal ids before. Create
    // inactive native records without moving a host or duplicating Lisp Values.
    TERMINAL_MANAGER.with(|state| {
        let slot = state.get_or_init(|| RefCell::new(TerminalManager::new()));
        let mut manager = slot.borrow_mut();
        // A reset or another Context can leave native records absent from this
        // registry, including the default initial terminal after its deletion.
        // Keep their tombstones so allocate_terminal_id does not reuse their ids.
        for terminal in &mut manager.terminals {
            if !ids.contains(&terminal.id) {
                terminal.mark_deleted();
            }
        }
        for id in &ids {
            manager.ensure_lisp_terminal_record(*id);
        }
        manager.terminals.sort_by_key(|terminal| {
            ids.iter()
                .position(|id| *id == terminal.id)
                .unwrap_or(ids.len())
        });
    });
}

/// Admitted-owner activation needs the same native record reconciliation,
/// with no allocation for a snapshot of the registry's creation order.
/// Native record construction does not run Lisp. Current terminal host
/// destructors release only native resources; they must not reborrow this
/// registry while record reconciliation holds its shared borrow.
#[inline(always)]
#[doc(hidden)]
pub fn install_owner_terminal_registry_handle(handle: &TerminalRegistryHandle) {
    TERMINAL_LISP_STATE.with(|slot| slot.install(handle));
    let registry = handle.borrow();
    let ids = &registry.creation_order;
    TERMINAL_MANAGER.with(|state| {
        let slot = state.get_or_init(|| RefCell::new(TerminalManager::new()));
        let mut manager = slot.borrow_mut();
        for terminal in &mut manager.terminals {
            if !ids.contains(&terminal.id) {
                terminal.mark_deleted();
            }
        }
        for id in ids {
            manager.ensure_lisp_terminal_record(*id);
        }
        manager.terminals.sort_by_key(|terminal| {
            ids.iter()
                .position(|id| *id == terminal.id)
                .unwrap_or(ids.len())
        });
    });
}

/// The physical terminal records contain no Lisp Values. Only the installed
/// Context-owned registry supplies handles and parameters to terminal APIs.
fn with_terminal_manager<R>(f: impl FnOnce(&RefCell<TerminalManager>) -> R) -> R {
    ensure_current_terminal_registry();
    TERMINAL_MANAGER.with(|state| {
        let slot = state.get_or_init(|| RefCell::new(TerminalManager::new()));
        f(slot)
    })
}

pub(crate) const TERMINAL_NAME: &str = "initial_terminal";
pub use neovm_eval::emacs_core::eval::protocol::tty_host::TERMINAL_ID;

#[derive(Debug, Clone, PartialEq, Eq)]
struct TerminalRuntime {
    active: bool,
    tty_type: Option<String>,
    color_cells: i64,
    controlling_tty: bool,
    suspended: bool,
    output_buffer_size: usize,
    /// What this terminal can render, from its terminfo entry -- GNU's `TS_*`
    /// capability strings on `struct tty_display_info`. Answers
    /// `display-supports-face-attributes-p` (GNU `tty_capable_p`) with the same
    /// record the renderer emits from, so the predicate and the output cannot
    /// disagree about, say, whether this terminal has `sitm`.
    attribute_capabilities: TtyAttributeCapabilities,
}

impl TerminalRuntime {
    fn inactive() -> Self {
        Self {
            active: false,
            tty_type: None,
            color_cells: 0,
            controlling_tty: false,
            suspended: false,
            output_buffer_size: 0,
            // GNU's initial terminal has no capability strings until a real
            // terminal is initialized from terminfo, which is why
            // `display-supports-face-attributes-p' answers nil for everything in
            // `--batch'.
            attribute_capabilities: TtyAttributeCapabilities::none(),
        }
    }

    fn supports_color(&self) -> bool {
        self.color_cells > 0
    }
}

pub use super::config::{TerminalRuntimeConfig, TtyTerminalConfig};

pub use neovm_eval::emacs_core::eval::protocol::tty_host::{
    CONTROLLING_DEV_TTY_NAME, EmergencyEscapeOps, OpenedTtyFrameHost, SuspendRequest, TerminalHost,
    TtyFrameHostFactory, TtyFrameOpenRequest, TtyFrameSize,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeleteTerminalMode {
    Public { force_non_nil: bool },
    Noelisp,
}

impl DeleteTerminalMode {
    fn runs_hooks_immediately(self) -> bool {
        matches!(self, Self::Public { .. })
    }

    fn bypasses_active_terminal_check(self) -> bool {
        !matches!(
            self,
            Self::Public {
                force_non_nil: false
            }
        )
    }

    fn ignore_host_delete_errors(self) -> bool {
        matches!(self, Self::Noelisp)
    }
}

/// GNU's `enum output_method` (src/termhooks.h), as far as neomacs models it:
/// what KIND of display a terminal drives.
///
/// GNU tells these apart by allocating one `struct terminal` per display --
/// `init_initial_terminal` makes the `output_initial` one, `init_tty`
/// (src/term.c) an `output_termcap` one, `x_term_init` an `output_x_window`
/// one -- and deletes the initial terminal once a real one exists.  We keep ONE
/// record and re-describe it in place, so the kind has to be STATED rather than
/// inferred from what happens to be true of the record:
///
/// * not from the id -- GNU's tty terminal is `#<terminal 1 on /dev/tty>` and
///   ours is `#<terminal 0 on /dev/tty>`, because ours is the same record the
///   bootstrap started with;
/// * not from the name -- terminal names are connection labels, not a
///   discriminator for the terminal's output method;
/// * not from liveness or activity -- `terminal-live-p` deliberately reports
///   `output_initial` and `output_termcap` alike as `t` (src/terminal.c:456-459),
///   which is exactly why `turn-on-xterm-mouse-tracking-on-terminal`
///   (lisp/xt-mouse.el:510-512) needs a SECOND question to separate them.
///
/// That second question is `frame-initial-p`, and its terminal branch is one
/// comparison against this type: `t->type == output_initial`
/// (src/terminal.c:499).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalOutputMethod {
    /// GNU `output_initial`: the bootstrap terminal used during daemon mode,
    /// batch mode and the early stages of startup, and which holds the initial
    /// frame.
    Initial,
    /// GNU `output_termcap`: a text terminal on a tty device.
    Termcap,
    /// GNU `output_x_window` / `output_pgtk` / `output_ns` / …: a window-system
    /// display connection.
    WindowSystem,
}

impl TerminalOutputMethod {
    /// GNU `Fframe_initial_p`'s terminal branch: `t->type == output_initial`.
    fn is_initial(self) -> bool {
        matches!(self, Self::Initial)
    }
}

struct TerminalRecord {
    id: u64,
    name: String,
    runtime: TerminalRuntime,
    /// GNU `struct terminal.type`.  See [`TerminalOutputMethod`].
    output_method: TerminalOutputMethod,
    /// GNU's window-system type symbol for a graphical terminal (`x`, `ns`,
    /// `w32`, `android`, `neo`); nil for initial/termcap terminals.
    /// `Fterminal_live_p` (src/terminal.c:443-480) answers it even when the
    /// terminal currently has no frame, which a frame-only derivation cannot.
    window_system: Option<neovm_value::display_vocab::WindowSystemKind>,
    /// Validated graphical connection identity (e.g. X11 display name) owned
    /// by this terminal independently of whether any frame is currently attached.
    display_identity: Option<neomacs_display_protocol::GraphicalDisplayIdentity>,
    deleted: bool,
    host: Option<Box<dyn TerminalHost>>,
    /// This terminal's own winsize, installed once. `(0, 0)` is a failed
    /// ioctl or a successful 0×0, which GNU `get_tty_size` stores either way
    /// (`src/sysdep.c:1403-1408`). A different function is refused.
    winsize_query: Option<fn() -> (u32, u32)>,
    /// Cells reported when this terminal was opened. Used only when it has
    /// no live query and its host has no input fd.
    opened_cells: Option<(u32, u32)>,
    /// Draft frame that initiated opening this TTY terminal (S3b.3 R1/S1),
    /// used to identify the exact terminal to roll back if `make-terminal-frame`
    /// fails after main installed it (without colliding with sibling workers).
    opening_frame_id: Option<neovm_value::display_vocab::FrameId>,
}

impl TerminalRecord {
    fn new(id: u64, name: String) -> Self {
        Self {
            id,
            name,
            runtime: TerminalRuntime::inactive(),
            // GNU's first terminal is `init_initial_terminal`'s, and every
            // record starts as that one until a display init re-describes it.
            output_method: TerminalOutputMethod::Initial,
            window_system: None,
            display_identity: None,
            deleted: false,
            host: None,
            winsize_query: None,
            opened_cells: None,
            opening_frame_id: None,
        }
    }

    fn is_live(&self) -> bool {
        !self.deleted
    }

    fn mark_deleted(&mut self) {
        self.deleted = true;
        self.runtime = TerminalRuntime::inactive();
        self.display_identity = None;
        self.host = None;
        self.opening_frame_id = None;
    }

    fn is_active(&self) -> bool {
        if !self.is_live() {
            return false;
        }
        if self.runtime.controlling_tty || self.runtime.tty_type.is_some() {
            self.runtime.active && !self.runtime.suspended
        } else {
            true
        }
    }
}

/// Whether the process has registered a window-system terminal.
///
/// GNU opens a GUI-started process's display before Lisp runs, so its
/// connection exists before Neomacs registers the terminal that drives it.
/// Until then `initial-window-system` stands for that connection; once a
/// window-system terminal has been registered, the registry alone says which
/// connections are open, and deleting the last one closes them all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WindowSystemTerminals {
    /// No window-system terminal yet.
    #[default]
    NeverRegistered,
    /// At least one was registered, whether or not it is still live.
    Registered,
}

struct TerminalManager {
    terminals: Vec<TerminalRecord>,
    window_system_terminals: WindowSystemTerminals,
    /// Strictly monotonic next terminal ID (GNU `next_terminal_id` in
    /// `src/terminal.c:create_terminal`, S3b.3 R1 / N-a). Never decreases
    /// across deletions or rollbacks.
    next_terminal_id: u64,
}

impl TerminalManager {
    fn new() -> Self {
        let mut this = Self {
            terminals: Vec::new(),
            window_system_terminals: WindowSystemTerminals::NeverRegistered,
            next_terminal_id: TERMINAL_ID.checked_add(1).expect("terminal id exhausted"),
        };
        this.ensure_initial_terminal();
        this
    }

    fn note_output_method(&mut self, output_method: TerminalOutputMethod) {
        match output_method {
            TerminalOutputMethod::WindowSystem => {
                self.window_system_terminals = WindowSystemTerminals::Registered;
            }
            TerminalOutputMethod::Initial | TerminalOutputMethod::Termcap => {}
        }
    }

    fn note_observed_id(&mut self, id: u64) {
        let next = id.checked_add(1).expect("terminal id exhausted");
        if next > self.next_terminal_id {
            self.next_terminal_id = next;
        }
    }

    fn allocate_terminal_id(&mut self) -> u64 {
        let min_next = self
            .terminals
            .iter()
            .map(|terminal| terminal.id)
            .max()
            .unwrap_or(TERMINAL_ID)
            .checked_add(1)
            .expect("terminal id exhausted");
        let id = self.next_terminal_id.max(min_next);
        self.next_terminal_id = id.checked_add(1).expect("terminal id exhausted");
        id
    }

    fn ensure_lisp_terminal_record(&mut self, id: u64) {
        self.note_observed_id(id);
        if self.get(id).is_some_and(TerminalRecord::is_live) {
            return;
        }
        let record = TerminalRecord::new(
            id,
            if id == TERMINAL_ID {
                TERMINAL_NAME.to_owned()
            } else {
                format!("terminal-{id}")
            },
        );
        if let Some(terminal) = self.get_mut(id) {
            *terminal = record;
        } else {
            self.terminals.push(record);
        }
    }

    fn ensure_initial_terminal(&mut self) -> &mut TerminalRecord {
        if let Some(idx) = self
            .terminals
            .iter()
            .position(|terminal| terminal.id == TERMINAL_ID)
        {
            if self.terminals[idx].deleted {
                self.terminals[idx].deleted = false;
                self.terminals[idx].runtime = TerminalRuntime::inactive();
                // Re-created from nothing is re-created as GNU's
                // `init_initial_terminal` terminal, whatever it drove before.
                self.terminals[idx].output_method = TerminalOutputMethod::Initial;
                self.terminals[idx].window_system = None;
                self.terminals[idx].display_identity = None;
                self.terminals[idx].host = None;
            }
            return &mut self.terminals[idx];
        }
        self.terminals
            .push(TerminalRecord::new(TERMINAL_ID, TERMINAL_NAME.to_string()));
        self.terminals.last_mut().expect("initial terminal present")
    }

    fn get(&self, id: u64) -> Option<&TerminalRecord> {
        self.terminals.iter().find(|terminal| terminal.id == id)
    }

    fn get_mut(&mut self, id: u64) -> Option<&mut TerminalRecord> {
        self.terminals.iter_mut().find(|terminal| terminal.id == id)
    }

    fn live_terminals(&self) -> impl Iterator<Item = &TerminalRecord> {
        self.terminals.iter().filter(|terminal| terminal.is_live())
    }

    fn has_other_active_terminal(&self, terminal_id: u64) -> bool {
        self.live_terminals()
            .any(|terminal| terminal.id != terminal_id && terminal.is_active())
    }

    fn live_terminal_ids_in_keyboard_poll_order(&self) -> Vec<u64> {
        self.terminals
            .iter()
            .rev()
            .filter(|terminal| terminal.is_live())
            .map(|terminal| terminal.id)
            .collect()
    }

    fn ensure_terminal(
        &mut self,
        id: u64,
        name: String,
        runtime: TerminalRuntime,
        output_method: TerminalOutputMethod,
        window_system: Option<neovm_value::display_vocab::WindowSystemKind>,
        display_identity: Option<neomacs_display_protocol::GraphicalDisplayIdentity>,
    ) -> &mut TerminalRecord {
        self.note_observed_id(id);
        self.note_output_method(output_method);
        if let Some(idx) = self.terminals.iter().position(|terminal| terminal.id == id) {
            let terminal = &mut self.terminals[idx];
            terminal.name = name;
            terminal.deleted = false;
            terminal.runtime = runtime;
            terminal.output_method = output_method;
            terminal.window_system = window_system;
            terminal.display_identity = display_identity;
            return terminal;
        }
        self.terminals.push(TerminalRecord {
            id,
            name,
            runtime,
            output_method,
            window_system,
            display_identity,
            deleted: false,
            host: None,
            winsize_query: None,
            opened_cells: None,
            opening_frame_id: None,
        });
        self.terminals.last_mut().expect("terminal present")
    }
}

/// Install all primary-terminal facts together; graphical configuration always
/// replaces the bootstrap name along with the output method.
pub fn configure_terminal_runtime(config: impl Into<TerminalRuntimeConfig>) {
    let (name, output_method, runtime, window_system, display_identity) =
        terminal_configuration_parts(config.into());
    with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        manager.note_output_method(output_method);
        let terminal = manager.ensure_initial_terminal();
        terminal.name = name;
        terminal.output_method = output_method;
        terminal.runtime = runtime;
        terminal.window_system = window_system;
        terminal.display_identity = display_identity;
    });
    // A daemon can reopen this reserved slot after retiring its bootstrap
    // record. Publish it to the Context registry before a display callback
    // reactivates the owner and reconciles native records against that registry.
    terminal_handle_for_id(TERMINAL_ID);
}

/// Outcome of installing one terminal's winsize query.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinsizeQueryInstall {
    Installed,
    AlreadyInstalled,
}

/// A terminal already has a different winsize query.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinsizeQueryError {
    DifferentQuery,
}

/// Install the initial terminal's winsize query on that terminal's record.
///
/// The same function is idempotent. A different function is refused and the
/// resident query stays. This is not a process-global hook.
#[doc(hidden)]
pub fn set_initial_terminal_winsize_query(
    query: fn() -> (u32, u32),
) -> Result<WinsizeQueryInstall, WinsizeQueryError> {
    with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        let terminal = manager.ensure_initial_terminal();
        match terminal.winsize_query {
            None => {
                terminal.winsize_query = Some(query);
                Ok(WinsizeQueryInstall::Installed)
            }
            Some(installed) if std::ptr::fn_addr_eq(installed, query) => {
                Ok(WinsizeQueryInstall::AlreadyInstalled)
            }
            Some(_) => Err(WinsizeQueryError::DifferentQuery),
        }
    })
}

/// Winsize of `terminal_id`'s own input.
///
/// Order: the query installed on this record, then the host's fd, then the
/// size stored when the terminal was opened. `None` means this terminal has
/// none of those. `(0, 0)` is a real answer and is not turned into `None`.
pub(crate) fn terminal_winsize_cells(terminal_id: u64) -> Option<(u32, u32)> {
    let stored = with_terminal_manager(|slot| {
        let manager = slot.borrow();
        let terminal = manager.get(terminal_id)?;
        if !terminal.is_live() {
            return None;
        }
        Some((
            terminal.winsize_query,
            terminal.opened_cells,
            terminal.host.is_some(),
        ))
    })?;
    if let Some(query) = stored.0 {
        return Some(query());
    }
    if stored.2
        && let Some(cells) = terminal_host_winsize_cells(terminal_id)
    {
        return Some(cells);
    }
    stored.1
}

fn terminal_host_winsize_cells(terminal_id: u64) -> Option<(u32, u32)> {
    with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        manager
            .get_mut(terminal_id)
            .and_then(|terminal| terminal.host.as_deref_mut())
            .and_then(|host| host.tty_winsize_cells())
    })
}

/// GNU `struct terminal.type` for a graphical backend. The backend symbols
/// Neo shares with GNU map to GNU's own type symbols; Neo's winit-only
/// identities (Wayland and Web) answer the runtime's `neo` symbol, which
/// `display-graphic-p`'s Lisp list treats as graphical.
fn window_system_kind_for_backend(
    backend: GraphicalBackend,
) -> neovm_value::display_vocab::WindowSystemKind {
    neovm_value::display_vocab::WindowSystemKind::from_symbol_name(
        crate::emacs_core::display::window_system_symbol_for_backend(backend),
    )
    .expect("backend window-system symbol is a known WindowSystemKind")
}

fn terminal_configuration_parts(
    config: TerminalRuntimeConfig,
) -> (
    String,
    TerminalOutputMethod,
    TerminalRuntime,
    Option<neovm_value::display_vocab::WindowSystemKind>,
    Option<neomacs_display_protocol::GraphicalDisplayIdentity>,
) {
    match config {
        TerminalRuntimeConfig::Bootstrap => (
            TERMINAL_NAME.into(),
            TerminalOutputMethod::Initial,
            TerminalRuntime::inactive(),
            None,
            None,
        ),
        TerminalRuntimeConfig::Graphical(identity) => {
            let name = identity.terminal_name().into();
            let window_system = window_system_kind_for_backend(identity.backend());
            (
                name,
                TerminalOutputMethod::WindowSystem,
                TerminalRuntime::inactive(),
                Some(window_system),
                Some(identity),
            )
        }
        TerminalRuntimeConfig::Tty(config) => {
            let runtime = TerminalRuntime {
                active: true,
                tty_type: config.tty_type,
                color_cells: config.attribute_capabilities.color_cells().max(0),
                controlling_tty: true,
                suspended: false,
                output_buffer_size: 0,
                attribute_capabilities: config.attribute_capabilities,
            };
            (
                config
                    .name
                    .unwrap_or_else(|| CONTROLLING_DEV_TTY_NAME.into()),
                TerminalOutputMethod::Termcap,
                runtime,
                None,
                None,
            )
        }
    }
}

pub fn ensure_terminal_runtime_owner(
    id: u64,
    name: impl Into<String>,
    config: impl Into<TerminalRuntimeConfig>,
) -> Value {
    let (configured_name, output_method, runtime, window_system, display_identity) =
        terminal_configuration_parts(config.into());
    // Explicit owner names describe bootstrap/TTY records. A graphical owner
    // takes its validated connection identity, never an independent override.
    let name = match output_method {
        TerminalOutputMethod::WindowSystem => configured_name,
        TerminalOutputMethod::Initial | TerminalOutputMethod::Termcap => name.into(),
    };
    with_terminal_manager(|slot| {
        slot.borrow_mut().ensure_terminal(
            id,
            name,
            runtime,
            output_method,
            window_system,
            display_identity,
        );
    });
    terminal_handle_for_id(id)
}

/// X11 display name owned by a live graphical terminal, independent of whether
/// any frame is currently attached to it.
pub(crate) fn terminal_x_display(id: u64) -> Option<String> {
    with_terminal_manager(|slot| {
        slot.borrow()
            .get(id)
            .filter(|terminal| terminal.is_live())
            .and_then(|terminal| terminal.display_identity.as_ref())
            .and_then(|identity| identity.x_display())
            .map(str::to_owned)
    })
}

/// GNU's window-system type symbol for a live graphical terminal, independent
/// of whether any frame is currently attached to it.
fn terminal_window_system_kind(id: u64) -> Option<neovm_value::display_vocab::WindowSystemKind> {
    with_terminal_manager(|slot| {
        slot.borrow()
            .get(id)
            .filter(|terminal| terminal.is_live())
            .and_then(|terminal| terminal.window_system)
    })
}

/// True if any live graphical terminal exists in the terminal manager, even
/// before a frame has been created on it (e.g. right after `(x-open-connection)`
/// on a daemon).
#[cfg(windows)]
pub(crate) fn has_live_graphical_terminal() -> bool {
    with_terminal_manager(|slot| {
        slot.borrow()
            .terminals
            .iter()
            .any(|terminal| terminal.is_live() && terminal.window_system.is_some())
    })
}

/// Look up an already-open live graphical terminal matching `display_name`
/// (GNU `x_display_info_for_name` / `w32_display_info_for_name` existing-display
/// scan, `src/xfns.c:7614-7616`, `src/w32fns.c:7137-7139`).
pub(crate) fn live_graphical_terminal_id_by_name(display_name: &str) -> Option<u64> {
    with_terminal_manager(|slot| {
        slot.borrow()
            .terminals
            .iter()
            .find(|terminal| {
                terminal.is_live()
                    && terminal.window_system.is_some()
                    && (terminal.name == display_name
                        || terminal
                            .display_identity
                            .as_ref()
                            .is_some_and(|identity| identity.terminal_name() == display_name))
            })
            .map(|terminal| terminal.id)
    })
}

/// Allocate the next strictly monotonic terminal ID on main inside the TTY
/// open path (GNU `create_terminal` in `src/terminal.c`, S3b.3 R1 / N-a).
pub(crate) fn allocate_terminal_id() -> u64 {
    with_terminal_manager(|slot| slot.borrow_mut().allocate_terminal_id())
}

/// GNU `get_named_terminal`: find an active termcap terminal already owning
/// DEVICE so a second frame shares its renderer, input source, and kboard
/// instead of opening the same tty twice.
pub(crate) fn active_tty_terminal_id_by_name(device: &str) -> Option<u64> {
    with_terminal_manager(|slot| {
        slot.borrow()
            .terminals
            .iter()
            .find(|terminal| {
                terminal.output_method == TerminalOutputMethod::Termcap
                    && terminal.name == device
                    && terminal.is_active()
            })
            .map(|terminal| terminal.id)
    })
}

/// Install a freshly opened TTY host under `request.terminal_id`.
///
/// Refuses any `terminal_id` already present in `TerminalManager` (live or
/// tombstone, S3b.3 R1) so an existing terminal's host can never be overwritten
/// or dropped without `delete_terminal`. On refusal, closes the newly opened
/// host outside the manager borrow before returning `Err`.
pub(crate) fn install_opened_tty(
    request: &TtyFrameOpenRequest,
    opened: OpenedTtyFrameHost,
) -> Result<TtyFrameSize, String> {
    let size = opened.size;
    let installed = with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        if manager.get(request.terminal_id).is_some() {
            return Err(opened);
        }
        let runtime = TerminalRuntime {
            active: true,
            tty_type: Some(request.terminal_type.clone()),
            color_cells: opened.attribute_capabilities.color_cells().max(0),
            controlling_tty: true,
            suspended: false,
            output_buffer_size: 0,
            attribute_capabilities: opened.attribute_capabilities,
        };
        let terminal = manager.ensure_terminal(
            request.terminal_id,
            request.device.clone(),
            runtime,
            TerminalOutputMethod::Termcap,
            None,
            None,
        );
        terminal.host = Some(opened.host);
        terminal.opened_cells = Some((size.columns(), size.rows()));
        terminal.opening_frame_id = Some(request.frame_id);
        Ok(())
    });
    if let Err(mut rejected) = installed {
        if let Err(message) = rejected.host.delete_terminal(&[]) {
            tracing::warn!(
                terminal_id = request.terminal_id,
                "refusing duplicate terminal id: host delete_terminal failed: {message}"
            );
        }
        return Err(format!(
            "Terminal id {} is already registered",
            request.terminal_id
        ));
    }
    if crate::face::realization::enabled() {
        // Color callbacks can reactivate the Context. Publish the opened
        // terminal before registry reconciliation can treat it as absent.
        terminal_handle_for_id(request.terminal_id);
    }
    Ok(size)
}

pub fn reset_terminal_runtime() {
    with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        let terminal = manager.ensure_initial_terminal();
        terminal.name = TERMINAL_NAME.to_string();
        terminal.output_method = TerminalOutputMethod::Initial;
        terminal.runtime = TerminalRuntime::inactive();
        terminal.window_system = None;
        terminal.display_identity = None;
    });
}

pub fn set_terminal_host(host: Box<dyn TerminalHost>) {
    with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        manager.ensure_initial_terminal().host = Some(host);
    });
}

pub fn reset_terminal_host() {
    with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        manager.ensure_initial_terminal().host = None;
    });
}

fn terminal_runtime() -> TerminalRuntime {
    with_terminal_manager(|slot| {
        slot.borrow()
            .get(TERMINAL_ID)
            .map(|terminal| terminal.runtime.clone())
            .unwrap_or_else(TerminalRuntime::inactive)
    })
}

pub(crate) fn terminal_runtime_color_cells() -> i64 {
    terminal_runtime().color_cells
}

pub(crate) fn terminal_runtime_supports_color() -> bool {
    terminal_runtime().supports_color()
}

/// What the current terminal can render -- GNU's `struct tty_display_info`
/// capability strings, the input to `tty_capable_p`.
pub(crate) fn terminal_runtime_attribute_capabilities() -> TtyAttributeCapabilities {
    terminal_runtime().attribute_capabilities
}

/// Clear cached terminal thread-locals (the eval lifecycle's heap-reset hook).
#[doc(hidden)]
pub fn reset_terminal_thread_locals() {
    ensure_current_terminal_registry();
    TERMINAL_LISP_STATE.with(|slot| slot.reset(TerminalLispRegistry::default()));
    TERMINAL_MANAGER.with(|state| {
        let manager = TerminalManager::new();
        if let Some(slot) = state.get() {
            *slot.borrow_mut() = manager;
        } else {
            let _ = state.set(RefCell::new(manager));
        }
    });
    terminal_handle_for_id(TERMINAL_ID);
}

/// Reset only the terminal handle (stale reference safety on heap reset).
/// Retain runtime configuration and hosts; parameters survive only when the
/// handle is reset within the same heap.
#[doc(hidden)]
pub fn reset_terminal_handle() {
    ensure_current_terminal_registry();
    let ids = TERMINAL_MANAGER.with(|state| {
        let slot = state.get_or_init(|| RefCell::new(TerminalManager::new()));
        slot.borrow()
            .live_terminals()
            .map(|terminal| terminal.id)
            .collect::<Vec<_>>()
    });
    TERMINAL_LISP_STATE.with(|slot| {
        let mut registry = slot.borrow_mut();
        for id in ids {
            if let Some(terminal) = registry.terminals.get_mut(&id) {
                terminal.handle = Value::make_terminal(id);
            } else {
                registry.ensure_terminal(id);
            }
        }
    });
}

/// Collect GC roots from terminal thread-locals.
#[cfg(test)]
pub(crate) fn collect_terminal_gc_roots(roots: &mut Vec<Value>, heap_identity: usize) {
    // Root enumeration never allocates or walks another thread's native records.
    TERMINAL_LISP_STATE.with(|slot| {
        let handle = slot.current();
        if handle.heap_identity() == heap_identity {
            collect_terminal_registry_gc_roots(&handle, roots);
        }
    });
}

// ---------------------------------------------------------------------------
// Terminal handle helpers
// ---------------------------------------------------------------------------

fn terminal_handle_for_id(id: u64) -> Value {
    ensure_current_terminal_registry();
    TERMINAL_LISP_STATE.with(|slot| slot.borrow_mut().ensure_terminal(id).handle)
}

#[doc(hidden)]
pub fn terminal_handle_value() -> Value {
    terminal_handle_value_for_id(TERMINAL_ID).unwrap_or(Value::NIL)
}

pub(crate) fn terminal_handle_value_for_id(id: u64) -> Option<Value> {
    with_terminal_manager(|slot| {
        slot.borrow()
            .get(id)
            .filter(|terminal| terminal.is_live())
            .map(|terminal| terminal_handle_for_id(terminal.id))
    })
}

pub(crate) fn is_terminal_handle(value: &Value) -> bool {
    terminal_handle_id(value).is_some()
}

pub(crate) fn terminal_handle_id(value: &Value) -> Option<u64> {
    if !value.is_terminal() {
        return None;
    }
    ensure_current_terminal_registry();
    TERMINAL_LISP_STATE.with(|slot| {
        slot.borrow()
            .terminals
            .iter()
            .find_map(|(id, terminal)| eq_value(&terminal.handle, value).then_some(*id))
    })
}

#[doc(hidden)]
pub fn print_terminal_handle(value: &Value) -> Option<String> {
    let id = terminal_handle_id(value)?;
    with_terminal_manager(|slot| {
        slot.borrow()
            .get(id)
            .map(|terminal| format!("#<terminal {} on {}>", terminal.id, terminal.name))
    })
}

// ---------------------------------------------------------------------------
// Terminal designator predicates
// ---------------------------------------------------------------------------

pub(crate) fn terminal_designator_p(value: &Value) -> bool {
    value.is_nil() || is_terminal_handle(value)
}

fn live_terminal_id_by_handle(value: &Value) -> Option<u64> {
    let id = terminal_handle_id(value)?;
    with_terminal_manager(|slot| {
        slot.borrow()
            .get(id)
            .filter(|terminal| terminal.is_live())
            .map(|terminal| terminal.id)
    })
}

fn selected_terminal_id(eval: &neovm_eval::emacs_core::eval::Context) -> Option<u64> {
    eval.frame_manager()
        .selected_frame()
        .map(|frame| frame.terminal_id())
        .or_else(|| {
            with_terminal_manager(|slot| {
                slot.borrow()
                    .get(TERMINAL_ID)
                    .filter(|terminal| terminal.is_live())
                    .map(|terminal| terminal.id)
            })
        })
}

pub(crate) fn decode_terminal_id_eval(
    eval: &neovm_eval::emacs_core::eval::Context,
    value: &Value,
) -> Option<u64> {
    if value.is_nil() {
        return selected_terminal_id(eval);
    }
    if let Some(id) = live_terminal_id_by_handle(value) {
        return Some(id);
    }
    match value.kind() {
        ValueKind::Veclike(VecLikeType::Frame) => eval
            .frame_manager()
            .get(crate::window::FrameId(value.as_frame_id().unwrap()))
            .and_then(|frame| {
                with_terminal_manager(|slot| {
                    slot.borrow()
                        .get(frame.terminal_id())
                        .filter(|terminal| terminal.is_live())
                        .map(|terminal| terminal.id)
                })
            }),
        _ => None,
    }
}

pub(crate) fn terminal_designator_eval_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    value: &Value,
) -> bool {
    decode_terminal_id_eval(eval, value).is_some()
}

/// What a `frame-initial-p` argument turned out to be.
///
/// GNU's `Fframe_initial_p` (src/terminal.c:482-500) resolves its argument
/// twice: `FRAMEP` first, `decode_terminal` otherwise.  The two branches ask
/// different questions of different objects -- `FRAME_INITIAL_P (f)` of a frame,
/// `t->type == output_initial` of a terminal -- and `decode_terminal`
/// (src/terminal.c:223-233) answers NULL, never a signal, for everything else.
///
/// Naming the three outcomes is what keeps the frame-only reading from creeping
/// back: a port that transcribes only the `if (FRAMEP …)` body loses the branch
/// silently, because the `if` is the only trace of the `else`.  Here the subr
/// matches on this enum, so the terminal case cannot be dropped without the
/// compiler saying so, and there is nowhere left to put a raise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameOrTerminal {
    /// GNU `FRAMEP` + `FRAME_LIVE_P`: a live frame.
    Frame(crate::window::FrameId),
    /// GNU `decode_terminal`: a live terminal.  A deleted one does not qualify
    /// -- `delete_terminal` frees `t->name` and `decode_terminal`'s last line is
    /// `return t && t->name ? t : NULL`.
    Terminal(u64),
    /// GNU's NULL, and GNU's dead frame: the caller answers nil.
    Neither,
}

/// GNU `Fframe_initial_p`'s argument resolution, performed once.
///
/// nil resolves to the selected frame BEFORE the `FRAMEP` test, so nil always
/// takes the frame branch -- in batch we materialize that frame the same way
/// every other frame subr does.
pub(crate) fn decode_frame_or_terminal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    arg: Option<&Value>,
) -> FrameOrTerminal {
    let Some(value) = arg.filter(|value| !value.is_nil()) else {
        let (frames, mut buffers) = eval.frame_manager_and_buffer_view_mut();
        return FrameOrTerminal::Frame(
            crate::emacs_core::window_cmds::ensure_selected_frame_id_in_state(frames, &mut buffers),
        );
    };
    if let ValueKind::Veclike(VecLikeType::Frame) = value.kind() {
        let frame_id = crate::window::FrameId(value.as_frame_id().expect("frame value"));
        return if eval.frame_manager().get(frame_id).is_some() {
            FrameOrTerminal::Frame(frame_id)
        } else {
            // GNU reaches `FRAME_LIVE_P (f)` here and answers nil.
            FrameOrTerminal::Neither
        };
    }
    match live_terminal_id_by_handle(value) {
        Some(id) => FrameOrTerminal::Terminal(id),
        None => FrameOrTerminal::Neither,
    }
}

pub(crate) fn expect_terminal_designator_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    value: &Value,
) -> Result<(), Flow> {
    if terminal_designator_eval_p(eval, value) {
        Ok(())
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), *value],
        ))
    }
}

// ---------------------------------------------------------------------------
// Terminal parameter helpers
// ---------------------------------------------------------------------------

/// Fallback values for terminal parameters that GNU's own startup Lisp always
/// stores before anything reads them, so a bare `Context` (no `command-line`
/// pass) still answers like a booted GNU session.
///
/// GNU itself has NO terminal-parameter defaults: `terminal-parameter` is a
/// plain assq over the terminal's alist (src/terminal.c, store_terminal_param)
/// and every entry starts absent. In particular `normal-erase-is-backspace`
/// must NOT appear here: `normal-erase-is-backspace-setup-frame`
/// (lisp/simple.el:11097) is guarded by `(unless (terminal-parameter nil
/// 'normal-erase-is-backspace) ...)`, so a fabricated 0 permanently vetoes the
/// real decision `command-line` (lisp/startup.el:1638) makes AFTER
/// `init_sys_modes` publishes the tty's ERASE character -- the mode's
/// `:variable` setter stores the genuine 0/1 (DIVERGENCES.md entry 67).
fn terminal_parameter_default_value(key: &Value) -> Option<Value> {
    match key.as_bare_symbol_name() {
        Some("keyboard-coding-saved-meta-mode") => Some(Value::list(vec![Value::T])),
        _ => None,
    }
}

fn terminal_parameter_default_entries() -> Vec<(Value, Value)> {
    vec![(
        Value::symbol("keyboard-coding-saved-meta-mode"),
        Value::list(vec![Value::T]),
    )]
}

fn lookup_terminal_parameter_value(params: &[(Value, Value)], key: &Value) -> Value {
    params
        .iter()
        .find_map(|(stored_key, stored_value)| {
            if eq_value(stored_key, key) {
                Some(*stored_value)
            } else {
                None
            }
        })
        .or_else(|| terminal_parameter_default_value(key))
        .unwrap_or(Value::NIL)
}

fn terminal_parameters_with_defaults(params: &[(Value, Value)]) -> Vec<(Value, Value)> {
    // GNU `store_terminal_param` (`src/terminal.c`) conses new entries onto the
    // front of `t->param_alist`, so parameters set later appear before earlier
    // startup defaults such as `keyboard-coding-saved-meta-mode`.
    let mut merged = params.to_vec();
    for (default_key, default_value) in terminal_parameter_default_entries() {
        if !merged
            .iter()
            .any(|(existing_key, _)| eq_value(existing_key, &default_key))
        {
            merged.push((default_key, default_value));
        }
    }
    merged
}

fn expect_symbol_key(value: &Value) -> Result<Value, Flow> {
    match value.kind() {
        ValueKind::Nil | ValueKind::T | ValueKind::Symbol(_) => Ok(*value),
        _other => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), *value],
        )),
    }
}

fn terminal_name_for_id(id: u64) -> Option<String> {
    with_terminal_manager(|slot| slot.borrow().get(id).map(|terminal| terminal.name.clone()))
}

/// Names of the live display connections, in registry order.
///
/// GNU's `Fx_display_list` (xfns.c:7692) walks its open-connection chain
/// (`x_display_list`), and the terminal registry is Neo's counterpart: only
/// window-system terminals hold display connections, so bootstrap, GUI
/// startup, and TTY terminals are all excluded. The chain — not frames and
/// not the DISPLAY variable — is the source, because a display connection
/// outlives its last frame.
/// Whether any live terminal is a window-system display connection: GNU's
/// `x_display_list != NULL`.
pub(crate) fn has_graphical_display() -> bool {
    with_terminal_manager(|slot| {
        slot.borrow()
            .live_terminals()
            .any(|terminal| matches!(terminal.output_method, TerminalOutputMethod::WindowSystem))
    })
}

pub(crate) fn window_system_terminals() -> WindowSystemTerminals {
    with_terminal_manager(|slot| slot.borrow().window_system_terminals)
}

pub(crate) fn graphical_display_names() -> Vec<String> {
    with_terminal_manager(|slot| {
        slot.borrow()
            .live_terminals()
            .filter(|terminal| matches!(terminal.output_method, TerminalOutputMethod::WindowSystem))
            .map(|terminal| terminal.name.clone())
            .collect()
    })
}

/// Read one terminal runtime synchronously under its existing manager borrow.
/// The result cannot borrow the runtime. Callers project native fields and
/// release the borrow before callbacks or Lisp allocation; each thread reads
/// its own installed manager without cloning capability strings.
fn with_terminal_runtime<R>(id: u64, read: impl FnOnce(&TerminalRuntime) -> R) -> R {
    with_terminal_manager(|slot| {
        let manager = slot.borrow();
        match manager.get(id) {
            Some(terminal) => read(&terminal.runtime),
            None => read(&TerminalRuntime::inactive()),
        }
    })
}

/// GNU `t->type` for a terminal that still exists.
fn terminal_output_method_for_id(id: u64) -> Option<TerminalOutputMethod> {
    with_terminal_manager(|slot| slot.borrow().get(id).map(|terminal| terminal.output_method))
}

/// The output kind of an existing live terminal. Face realization must use
/// this discriminator, not activity: bootstrap terminals may be considered
/// active and suspended termcap terminals keep their display class.
pub(crate) fn live_terminal_output_method_for_id(id: u64) -> Option<TerminalOutputMethod> {
    with_terminal_manager(|slot| {
        slot.borrow()
            .get(id)
            .filter(|terminal| terminal.is_live())
            .map(|terminal| terminal.output_method)
    })
}

/// GNU `Fsend_string_to_terminal`'s terminal dispatch
/// (src/dispnew.c:6819-6843): route STRING's bytes to the terminal's output
/// stream, unaltered.  The Lisp-visible argument decoding lives with the
/// builtin; everything that reads the terminal record lives here.
pub(crate) fn write_bytes_to_terminal(terminal_id: u64, bytes: &[u8]) -> Result<(), Flow> {
    match terminal_output_method_for_id(terminal_id) {
        // GNU: `out = stdout' for `output_initial' -- what batch, daemon and
        // pre-tty sessions run on (src/dispnew.c:6823-6824).
        Some(TerminalOutputMethod::Initial) => {
            use std::io::Write as _;
            // GNU ignores the fwrite result here; the tty has nowhere better
            // to report a failed diagnostic write.
            let _ = std::io::stdout().write_all(bytes);
            let _ = std::io::stdout().flush();
            Ok(())
        }
        // GNU: `error("Device %d is not a termcap terminal device", t->id)'
        // (src/dispnew.c:6826-6827).  `None' cannot survive the caller's
        // live-terminal decode; treat it with the same answer for totality.
        Some(TerminalOutputMethod::WindowSystem) | None => Err(signal(
            "error",
            vec![Value::string(format!(
                "Device {terminal_id} is not a termcap terminal device"
            ))],
        )),
        Some(TerminalOutputMethod::Termcap) => {
            // GNU: `!tty->output' means the terminal is suspended
            // (src/dispnew.c:6833-6835).
            if with_terminal_runtime(terminal_id, |runtime| runtime.suspended) {
                return Err(signal(
                    "error",
                    vec![Value::string("Terminal is currently suspended")],
                ));
            }
            with_terminal_host_for_id(terminal_id, |host| host.write_bytes(bytes))
        }
    }
}

/// GNU `FRAME_TERMINAL (selected_frame)->ring_bell_hook`
/// (`src/terminal.c:76-78`).
///
/// The initial terminal has no such hook. Like GNU's `OUTPUT`, a failed write
/// is not an error for Lisp, and a suspended terminal stays silent.
#[doc(hidden)]
pub fn ring_selected_terminal_bell(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    style: neomacs_display_protocol::bell::BellStyle,
) {
    let Some(terminal_id) = decode_terminal_id_eval(eval, &Value::NIL) else {
        return;
    };
    match terminal_output_method_for_id(terminal_id) {
        Some(TerminalOutputMethod::Termcap) => {
            if with_terminal_runtime(terminal_id, |runtime| runtime.suspended) {
                return;
            }
            if with_terminal_host_for_id(terminal_id, |host| host.ring_bell(style)).is_err() {
                tracing::debug!(terminal_id, ?style, "terminal bell could not be written");
            }
        }
        Some(TerminalOutputMethod::WindowSystem) => {
            // The window of a child frame is its root frame's.
            let frames = eval.frame_manager();
            let Some(root) = frames
                .selected_frame()
                .and_then(|frame| frames.root_frame_id(frame.id))
            else {
                return;
            };
            if let Err(error) = eval.frame_host(FrameHostRequest::RingBell {
                frame: root.0,
                style,
            }) {
                tracing::debug!(frame = root.0, ?error, ?style, "the bell did not ring");
            }
        }
        Some(TerminalOutputMethod::Initial) | None => {}
    }
}

/// Mark the selected terminal as having a controlling tty, so it can host a
/// text-terminal frame. Used by tests that exercise `make-frame` /
/// `make-terminal-frame`, which in a real session run on an interactive
/// terminal (the production batch path deliberately has neither a controlling
/// tty nor a type, so frame creation errors like GNU).
#[cfg(any(test, feature = "test-support"))]
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub fn mark_selected_terminal_usable_for_test(eval: &neovm_eval::emacs_core::eval::Context) {
    if let Some(id) = decode_terminal_id_eval(eval, &Value::NIL) {
        with_terminal_manager(|slot| {
            if let Some(record) = slot.borrow_mut().get_mut(id) {
                record.runtime.controlling_tty = true;
            }
        });
    }
}

/// Whether the selected terminal can host a text-terminal frame: it has a
/// controlling tty or a known terminal type. GNU's `init_tty` signals
/// "Unknown terminal type" when neither holds (batch / no real terminal), which
/// is why `make-frame` / `make-terminal-frame` error in `--batch`.
pub(crate) fn selected_terminal_is_usable_tty(
    eval: &neovm_eval::emacs_core::eval::Context,
) -> bool {
    decode_terminal_id_eval(eval, &Value::NIL)
        .map(|id| {
            with_terminal_runtime(id, |runtime| {
                runtime.controlling_tty || runtime.tty_type.is_some()
            })
        })
        .unwrap_or(false)
}

fn terminal_params_for_id(id: u64) -> Vec<(Value, Value)> {
    ensure_current_terminal_registry();
    TERMINAL_LISP_STATE.with(|slot| {
        slot.borrow()
            .terminals
            .get(&id)
            .map(|terminal| terminal.params.clone())
            .unwrap_or_default()
    })
}

/// Collect raw bytes from a terminal parameter list (`tty-mode-reset-strings`
/// or `tty-mode-set-strings`), matching GNU `tty_send_additional_strings`
/// (`src/term.c:169-199`).
///
/// Walks the parameter value as a cons list in car-to-cdr order, appending raw
/// string bytes verbatim and ignoring non-string elements or improper tails.
/// Never signals or quits. Deliberate safety divergence from GNU: terminates on
/// circular lists via Floyd's cycle detector (GNU's loop does not guard against
/// cycles and would hang indefinitely).
pub fn terminal_mode_strings_bytes(terminal_id: u64, param_name: &'static str) -> Vec<u8> {
    let key = Value::symbol(param_name);
    let value = lookup_terminal_parameter_value(&terminal_params_for_id(terminal_id), &key);
    collect_mode_strings_bytes(value)
}

fn collect_mode_strings_bytes(mut list: Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut slow = list;
    let mut advance_slow = false;
    while list.is_cons() {
        let car = list.cons_car();
        if let Some(lisp_str) = car.as_lisp_string() {
            bytes.extend_from_slice(lisp_str.as_bytes());
        }
        list = list.cons_cdr();
        if advance_slow {
            slow = slow.cons_cdr();
            if list == slow {
                break;
            }
        }
        advance_slow = !advance_slow;
    }
    bytes
}

fn update_terminal_param(id: u64, key: Value, value: Value) -> Value {
    terminal_handle_for_id(id);
    TERMINAL_LISP_STATE.with(|slot| {
        let mut registry = slot.borrow_mut();
        let terminal = registry
            .terminals
            .get_mut(&id)
            .expect("terminal Lisp state");
        if let Some((_, stored_value)) = terminal
            .params
            .iter_mut()
            .find(|(stored_key, _)| eq_value(stored_key, &key))
        {
            let previous = *stored_value;
            *stored_value = value;
            return previous;
        }
        let previous = terminal_parameter_default_value(&key).unwrap_or(Value::NIL);
        // Mirror GNU `store_terminal_param` (`src/terminal.c`): prepend new
        // parameter pairs to the front of `param_alist`.
        terminal.params.insert(0, (key, value));
        previous
    })
}

fn with_terminal_host_for_id<R>(
    id: u64,
    f: impl FnOnce(&mut dyn TerminalHost) -> Result<R, String>,
) -> Result<R, Flow> {
    with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        let Some(host) = manager
            .get_mut(id)
            .and_then(|terminal| terminal.host.as_deref_mut())
        else {
            return Err(signal(
                "error",
                vec![Value::string("TTY terminal host unavailable")],
            ));
        };
        f(host).map_err(|message| signal("error", vec![Value::string(message)]))
    })
}

/// GNU `get_named_terminal (dev_tty)` (`src/terminal.c:263-277`): matches only
/// a live, non-suspended (`TERMINAL_ACTIVE_P`) termcap terminal whose name is
/// `dev_tty` (`CONTROLLING_DEV_TTY_NAME`), never secondary TTYs opened via
/// `make-terminal-frame` or `emacsclient -t`.
fn is_active_controlling_tty_for_emergency_escape(terminal: &TerminalRecord) -> bool {
    terminal.output_method == TerminalOutputMethod::Termcap
        && terminal.name == CONTROLLING_DEV_TTY_NAME
        && terminal.is_active()
        && terminal
            .host
            .as_deref()
            .is_some_and(TerminalHost::supports_emergency_escape)
}

/// GNU `handle_interrupt` controlling-TTY emergency escape
/// (`src/keyboard.c:12622-12711`, `src/terminal.c:263-277`).
///
/// Looks up an active, live, non-suspended controlling termcap terminal named
/// `"/dev/tty"`, temporarily takes its host so `TERMINAL_MANAGER` is not
/// borrowed across Lisp `auto-save-hook`, runs
/// [`TerminalHost::run_emergency_escape`], restores the host via RAII drop
/// guard, and invalidates redisplay when handled.
/// Pure read-only probe matching [`try_run_controlling_tty_emergency_escape`]:
/// true iff an active controlling TTY terminal with a live host that supports
/// emergency escape is present so `decide_pending_quit` (`maybe_quit_slow` and
/// `quit_pending`) take the exact same controlling-TTY emergency-escape branch
/// (#18052 r7 R2 / r10).
pub fn has_active_controlling_tty_emergency_escape() -> bool {
    with_terminal_manager(|slot| {
        slot.try_borrow().is_ok_and(|manager| {
            manager
                .terminals
                .iter()
                .any(|terminal| is_active_controlling_tty_for_emergency_escape(terminal))
        })
    })
}

pub fn try_run_controlling_tty_emergency_escape(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
) -> bool {
    let taken = with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        let terminal = manager
            .terminals
            .iter_mut()
            .find(|terminal| is_active_controlling_tty_for_emergency_escape(terminal))?;
        let id = terminal.id;
        let host = terminal.host.take()?;
        Some((id, host))
    });
    let Some((id, host)) = taken else {
        return false;
    };

    struct RestoreHost {
        id: u64,
        host: Option<Box<dyn TerminalHost>>,
    }
    impl Drop for RestoreHost {
        fn drop(&mut self) {
            if let Some(host) = self.host.take() {
                with_terminal_manager(|slot| {
                    let mut manager = slot.borrow_mut();
                    if let Some(terminal) = manager.get_mut(self.id)
                        && terminal.host.is_none()
                    {
                        terminal.host = Some(host);
                    }
                });
            }
        }
    }

    struct ContextEmergencyEscapeOps<'a> {
        ctx: &'a mut neovm_eval::emacs_core::eval::Context,
        terminal_id: u64,
    }

    impl EmergencyEscapeOps for ContextEmergencyEscapeOps<'_> {
        fn auto_save(&mut self) {
            self.ctx.run_emergency_auto_save();
        }

        fn abort_orderly(&mut self) -> ! {
            self.ctx.run_emergency_abort()
        }

        fn tty_mode_set_strings(&self) -> Vec<u8> {
            terminal_mode_strings_bytes(self.terminal_id, "tty-mode-set-strings")
        }
    }

    let reset_strings = terminal_mode_strings_bytes(id, "tty-mode-reset-strings");
    let mut guard = RestoreHost {
        id,
        host: Some(host),
    };
    let handled = {
        let mut ops = ContextEmergencyEscapeOps {
            ctx,
            terminal_id: id,
        };
        guard
            .host
            .as_deref_mut()
            .is_some_and(|host| host.run_emergency_escape(&reset_strings, &mut ops))
    };
    drop(guard);
    if handled {
        ctx.invalidate_redisplay();
    }
    handled
}

fn delete_terminal_record(id: u64) {
    // Deletion is Context-owned too: otherwise reinstall would recreate this
    // terminal and retain its parameters as roots on every destination thread.
    TERMINAL_LISP_STATE.with(|slot| {
        let mut registry = slot.borrow_mut();
        registry.terminals.remove(&id);
        registry
            .creation_order
            .retain(|terminal_id| *terminal_id != id);
    });
    with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        if let Some(terminal) = manager.get_mut(id) {
            terminal.mark_deleted();
        }
    });
}

/// Retire the unused primary slot after startup moved the daemon's initial
/// frame to its own terminal. A later graphical connection owns this slot;
/// before that connection exists, Lisp must see only the initial terminal.
pub fn retire_unattached_initial_terminal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
) -> Result<(), String> {
    if eval.frame_manager().frame_list().into_iter().any(|id| {
        eval.frame_manager()
            .get(id)
            .is_some_and(|frame| frame.terminal_id() == TERMINAL_ID)
    }) {
        return Err("reserved graphical terminal still owns a frame".to_owned());
    }
    if live_terminal_output_method_for_id(TERMINAL_ID) != Some(TerminalOutputMethod::Initial) {
        return Err("reserved graphical terminal is not an unused initial terminal".to_owned());
    }
    delete_terminal_record(TERMINAL_ID);
    eval.delete_kboard(eval.terminal_kboard(TERMINAL_ID));
    eval.sync_keyboard_terminal_owner();
    Ok(())
}

#[doc(hidden)]
pub fn live_terminal_ids_in_keyboard_poll_order() -> Vec<u64> {
    with_terminal_manager(|slot| slot.borrow().live_terminal_ids_in_keyboard_poll_order())
}

// ---------------------------------------------------------------------------
// Alist helper
// ---------------------------------------------------------------------------

pub(crate) fn make_alist(pairs: Vec<(Value, Value)>) -> Value {
    let entries: Vec<Value> = pairs.into_iter().map(|(k, v)| Value::cons(k, v)).collect();
    Value::list(entries)
}

// ---------------------------------------------------------------------------
// Argument helpers (local copies — identical to display.rs)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Terminal builtins
// ---------------------------------------------------------------------------

/// (terminal-name &optional TERMINAL) -> "initial_terminal"
///
/// Accepts live frame designators in addition to terminal designators.
#[doc(hidden)]
pub fn builtin_terminal_name(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("terminal-name", &args, 1)?;
    let designator = args.first().copied().unwrap_or(Value::NIL);
    let Some(terminal_id) = decode_terminal_id_eval(eval, &designator) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), designator],
        ));
    };
    Ok(Value::string(
        terminal_name_for_id(terminal_id).unwrap_or_else(|| TERMINAL_NAME.to_string()),
    ))
}

/// `(frame-initial-p &optional FRAME)` -- GNU `Fframe_initial_p`,
/// src/terminal.c:482-500.
///
/// FRAME is a frame OR a terminal, and GNU's doc string says both: "If FRAME is
/// a terminal object, return non-nil if it holds the initial frame."  The
/// terminal branch has a caller that depends on it --
/// `turn-on-xterm-mouse-tracking-on-terminal` (lisp/xt-mouse.el:508-512) hands
/// it a TERMINAL to skip "the initial terminal which is not a termcap device" --
/// and that caller runs during startup on every TERM matching
/// `xterm--auto-xt-mouse-allowed-types` (lisp/term/xterm.el:134-140).  It runs
/// inside `tty-run-terminal-initialization`, i.e. before `command-line-1`, so a
/// raise here does not merely print: it costs the whole command line, `-l` and
/// `--eval` included.
///
/// Nothing handed to this subr can raise.  GNU's `decode_terminal` answers NULL
/// for a non-designator and for a deleted terminal, and `FRAME_LIVE_P` covers a
/// dead frame, so every unusable argument answers nil.
#[doc(hidden)]
pub fn builtin_frame_initial_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-initial-p", &args, 1)?;
    let initial = match decode_frame_or_terminal(eval, args.first()) {
        // GNU: `FRAME_LIVE_P (f) && FRAME_INITIAL_P (f)`; the resolution above
        // has already established the frame is live.
        FrameOrTerminal::Frame(frame_id) => eval
            .frame_manager()
            .get(frame_id)
            .is_some_and(|frame| frame.initial),
        // GNU: `t->type == output_initial`.
        FrameOrTerminal::Terminal(terminal_id) => {
            terminal_output_method_for_id(terminal_id).is_some_and(TerminalOutputMethod::is_initial)
        }
        FrameOrTerminal::Neither => false,
    };
    Ok(Value::bool_val(initial))
}

/// (terminal-list) -> list of live terminal handles.
#[doc(hidden)]
pub fn builtin_terminal_list(args: &[Value]) -> EvalResult {
    expect_max_args("terminal-list", &args, 0)?;
    let terminals = with_terminal_manager(|slot| {
        slot.borrow()
            .live_terminals()
            .map(|terminal| terminal_handle_for_id(terminal.id))
            .collect::<Vec<_>>()
    });
    Ok(Value::list(terminals))
}

/// (selected-terminal) -> currently selected terminal handle.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn builtin_selected_terminal(args: &[Value]) -> EvalResult {
    expect_args("selected-terminal", &args, 0)?;
    Ok(terminal_handle_value())
}

/// (frame-terminal &optional FRAME) -> opaque terminal handle.
///
/// Accepts live frame designators in addition to nil.
#[doc(hidden)]
pub fn builtin_frame_terminal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("frame-terminal", &args, 1)?;
    let terminal_id = if let Some(frame) = args.first() {
        if frame.is_nil() {
            selected_terminal_id(eval)
        } else {
            match frame.kind() {
                ValueKind::Veclike(VecLikeType::Frame) => eval
                    .frame_manager()
                    .get(crate::window::FrameId(frame.as_frame_id().unwrap()))
                    .map(|frame| frame.terminal_id()),
                _ => None,
            }
        }
    } else {
        selected_terminal_id(eval)
    };
    let Some(terminal_id) = terminal_id else {
        let bad = args.first().copied().unwrap_or(Value::NIL);
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), bad],
        ));
    };
    Ok(terminal_handle_value_for_id(terminal_id).unwrap_or_else(terminal_handle_value))
}

/// (terminal-live-p TERMINAL) -> t
///
/// In GNU Emacs, terminal-live-p returns the terminal type symbol
/// (e.g. 'x, 'w32) for GUI terminals, or t for TTY.  This is used
/// by framep-on-display to determine the window system type.
#[doc(hidden)]
pub fn builtin_terminal_live_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("terminal-live-p", &args, 1, 1)?;
    let Some(terminal_id) = decode_terminal_id_eval(eval, &args[0]) else {
        return Ok(Value::NIL);
    };
    let usable_tty = with_terminal_runtime(terminal_id, |runtime| {
        runtime.controlling_tty || runtime.tty_type.is_some()
    });
    let mut terminal_has_frame = false;
    let window_system = eval
        .frame_manager()
        .frame_list()
        .into_iter()
        .filter_map(|frame_id| eval.frame_manager().get(frame_id))
        .filter(|frame| frame.terminal_id() == terminal_id)
        .find_map(|frame| {
            terminal_has_frame = true;
            frame.effective_window_system()
        });
    // Return the window system type so framep-on-display works correctly.
    if let Some(window_system) = window_system {
        Ok(window_system)
    } else if let Some(kind) = terminal_window_system_kind(terminal_id) {
        // GNU src/terminal.c:443-480: the terminal's own type does not depend
        // on its frames. A live graphical terminal with no frame answers its
        // window-system symbol, not t.
        Ok(Value::symbol(kind.name()))
    } else if terminal_has_frame || usable_tty {
        Ok(Value::T)
    } else if crate::emacs_core::display::startup_display_awaits_its_terminal(eval) {
        // GNU answers from `t->type` alone (`src/terminal.c:458-480`).  A
        // frameless terminal with no registered kind reaches this arm only
        // as the startup terminal of a GUI-started process before Neomacs
        // registers the window-system terminal; a daemon starts without a
        // window system and answers `t`.
        Ok(Value::symbol(
            crate::emacs_core::display::gui_window_system_symbol(),
        ))
    } else {
        Ok(Value::T)
    }
}

/// (terminal-parameter TERMINAL PARAMETER) -> value
///
/// Accepts live frame designators in addition to terminal designators.
#[doc(hidden)]
pub fn builtin_terminal_parameter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("terminal-parameter", &args, 2)?;
    let Some(terminal_id) = decode_terminal_id_eval(eval, &args[0]) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), args[0]],
        ));
    };
    let key = expect_symbol_key(&args[1])?;
    Ok(lookup_terminal_parameter_value(
        &terminal_params_for_id(terminal_id),
        &key,
    ))
}

/// (terminal-parameters &optional TERMINAL) -> alist of terminal parameters
///
/// Accepts live frame designators in addition to terminal designators.
#[doc(hidden)]
pub fn builtin_terminal_parameters(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("terminal-parameters", &args, 1)?;
    let designator = args.first().copied().unwrap_or(Value::NIL);
    let Some(terminal_id) = decode_terminal_id_eval(eval, &designator) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), designator],
        ));
    };
    let merged = terminal_parameters_with_defaults(&terminal_params_for_id(terminal_id));
    Ok(make_alist(merged))
}

/// (set-terminal-parameter TERMINAL PARAMETER VALUE) -> previous value
///
/// Accepts live frame designators in addition to terminal designators.
#[doc(hidden)]
pub fn builtin_set_terminal_parameter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("set-terminal-parameter", &args, 3)?;
    let Some(terminal_id) = decode_terminal_id_eval(eval, &args[0]) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), args[0]],
        ));
    };
    if args[1].is_string() {
        return Ok(Value::NIL);
    }
    let key = args[1];
    Ok(update_terminal_param(terminal_id, key, args[2]))
}

// ---------------------------------------------------------------------------
// TTY builtins (we are not a TTY, so these return nil)
// ---------------------------------------------------------------------------

/// (tty-type &optional TERMINAL) -> nil
#[doc(hidden)]
pub fn builtin_tty_type(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("tty-type", &args, 1)?;
    let designator = args.first().copied().unwrap_or(Value::NIL);
    let Some(terminal_id) = decode_terminal_id_eval(eval, &designator) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), designator],
        ));
    };
    Ok(
        with_terminal_runtime(terminal_id, |runtime| runtime.tty_type.clone())
            .map(Value::string)
            .unwrap_or(Value::NIL),
    )
}

/// (tty-top-frame &optional TERMINAL) -> nil
#[doc(hidden)]
pub fn builtin_tty_top_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("tty-top-frame", &args, 1)?;
    let designator = args.first().copied().unwrap_or(Value::NIL);
    let Some(terminal_id) = decode_terminal_id_eval(eval, &designator) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), designator],
        ));
    };
    let active = with_terminal_runtime(terminal_id, |runtime| runtime.active);
    if !active {
        return Ok(Value::NIL);
    }
    let top = eval
        .frame_manager()
        .top_frame_on_terminal(terminal_id)
        .map(|frame_id| Value::make_frame(frame_id.0))
        .unwrap_or(Value::NIL);
    Ok(top)
}

/// (tty-display-color-p &optional TERMINAL) -> nil
#[doc(hidden)]
pub fn builtin_tty_display_color_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("tty-display-color-p", &args, 1)?;
    let designator = args.first().copied().unwrap_or(Value::NIL);
    let Some(terminal_id) = decode_terminal_id_eval(eval, &designator) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), designator],
        ));
    };
    Ok(Value::bool_val(with_terminal_runtime(
        terminal_id,
        TerminalRuntime::supports_color,
    )))
}

/// (tty-display-color-cells &optional TERMINAL) -> 0
#[doc(hidden)]
pub fn builtin_tty_display_color_cells(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("tty-display-color-cells", &args, 1)?;
    let designator = args.first().copied().unwrap_or(Value::NIL);
    let Some(terminal_id) = decode_terminal_id_eval(eval, &designator) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), designator],
        ));
    };
    Ok(Value::fixnum(with_terminal_runtime(
        terminal_id,
        |runtime| runtime.color_cells,
    )))
}

/// (tty-no-underline &optional TERMINAL) -> nil
#[doc(hidden)]
pub fn builtin_tty_no_underline(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("tty-no-underline", &args, 1)?;
    if let Some(terminal) = args.first()
        && decode_terminal_id_eval(eval, terminal).is_none()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), *terminal],
        ));
    }
    Ok(Value::NIL)
}

/// (controlling-tty-p &optional TERMINAL) -> nil
#[doc(hidden)]
pub fn builtin_controlling_tty_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("controlling-tty-p", &args, 1)?;
    let designator = args.first().copied().unwrap_or(Value::NIL);
    let Some(terminal_id) = decode_terminal_id_eval(eval, &designator) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), designator],
        ));
    };
    Ok(Value::bool_val(with_terminal_runtime(
        terminal_id,
        |runtime| runtime.controlling_tty,
    )))
}

/// True iff a live, active controlling termcap tty (`dev_tty`) exists in the
/// process (GNU `get_named_terminal (dev_tty) != NULL`, `src/keyboard.c:12923`,
/// `src/terminal.c:263-277`), excluding secondary TTYs opened on other devices.
pub fn has_controlling_tty() -> bool {
    with_terminal_manager(|slot| {
        slot.borrow().terminals.iter().any(|terminal| {
            terminal.output_method == TerminalOutputMethod::Termcap
                && terminal.name == CONTROLLING_DEV_TTY_NAME
                && terminal.is_active()
        })
    })
}

/// Validate a live terminal designator (GNU `decode_live_terminal`, `src/terminal.c:238-243`).
pub fn validate_live_terminal_eval(
    eval: &neovm_eval::emacs_core::eval::Context,
    designator: Value,
) -> Result<(), Flow> {
    if decode_terminal_id_eval(eval, &designator).is_some() {
        Ok(())
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), designator],
        ))
    }
}

/// GNU `Ftty__output_buffer_size` (`src/term.c:2624-2638`).
pub fn builtin_tty_output_buffer_size_eval(
    eval: &neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("tty--output-buffer-size", args, 0, 1)?;
    let designator = args.first().copied().unwrap_or(Value::NIL);
    let Some(terminal_id) = decode_terminal_id_eval(eval, &designator) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), designator],
        ));
    };
    let (active, size) = with_terminal_runtime(terminal_id, |runtime| {
        (runtime.active, runtime.output_buffer_size)
    });
    if !active {
        return Err(signal("error", vec![Value::string("Not a tty terminal")]));
    }
    Ok(Value::fixnum(size as i64))
}

/// GNU `Ftty__set_output_buffer_size` (`src/term.c:2614-2622`).
pub fn builtin_tty_set_output_buffer_size_eval(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("tty--set-output-buffer-size", args, 1, 2)?;
    let Some(size_i64) = args[0].as_fixnum() else {
        return Err(signal(
            "error",
            vec![Value::string("Invalid output buffer size")],
        ));
    };
    let Ok(size) = usize::try_from(size_i64) else {
        return Err(signal(
            "error",
            vec![Value::string("Invalid output buffer size")],
        ));
    };
    let tty_arg = args.get(1).copied().unwrap_or(Value::NIL);
    // Resolve the target terminal identity before calling `suspend-tty` so a
    // `suspend-tty-functions` hook that switches frames cannot redirect the
    // buffer-size update or `resume-tty` to a different terminal.
    let Some(terminal_id) = decode_terminal_id_eval(eval, &tty_arg) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), tty_arg],
        ));
    };
    let pinned_tty = terminal_handle_value_for_id(terminal_id).unwrap_or(tty_arg);
    builtin_suspend_tty(eval, &[pinned_tty])?;
    with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        if let Some(terminal) = manager.get_mut(terminal_id) {
            terminal.runtime.output_buffer_size = size;
            if let Some(host) = terminal.host.as_deref_mut() {
                host.set_output_buffer_size(size);
            }
        }
    });
    builtin_resume_tty(eval, &[pinned_tty])
}

/// (suspend-tty &optional TTY) -> error in GUI/non-text terminal context.
#[doc(hidden)]
pub fn builtin_suspend_tty(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("suspend-tty", &args, 1)?;
    let designator = args.first().copied().unwrap_or(Value::NIL);
    let Some(terminal_id) = decode_terminal_id_eval(eval, &designator) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), designator],
        ));
    };
    let (active, suspended) =
        with_terminal_runtime(terminal_id, |runtime| (runtime.active, runtime.suspended));
    if !active {
        return Err(signal(
            "error",
            vec![Value::string(
                "Attempt to suspend a non-text terminal device",
            )],
        ));
    }

    if suspended {
        return Ok(Value::NIL);
    }

    let terminal = terminal_handle_value_for_id(terminal_id).unwrap_or_else(terminal_handle_value);
    let hook_sym =
        neovm_eval::emacs_core::hook_runtime::hook_symbol_by_name(eval, "suspend-tty-functions");
    let _ = neovm_eval::emacs_core::hook_runtime::run_named_hook(eval, hook_sym, &[terminal])?;
    let reset_strings = terminal_mode_strings_bytes(terminal_id, "tty-mode-reset-strings");
    with_terminal_host_for_id(terminal_id, |host| host.suspend_tty(&reset_strings))?;
    with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        if let Some(terminal) = manager.get_mut(terminal_id) {
            terminal.runtime.suspended = true;
        }
    });
    Ok(Value::NIL)
}

/// (resume-tty &optional TTY) -> error in GUI/non-text terminal context.
#[doc(hidden)]
pub fn builtin_resume_tty(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("resume-tty", &args, 1)?;
    let designator = args.first().copied().unwrap_or(Value::NIL);
    let Some(terminal_id) = decode_terminal_id_eval(eval, &designator) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("terminal-live-p"), designator],
        ));
    };
    let (active, suspended) =
        with_terminal_runtime(terminal_id, |runtime| (runtime.active, runtime.suspended));
    if !active {
        return Err(signal(
            "error",
            vec![Value::string(
                "Attempt to resume a non-text terminal device",
            )],
        ));
    }

    if !suspended {
        return Ok(Value::NIL);
    }

    let set_strings = terminal_mode_strings_bytes(terminal_id, "tty-mode-set-strings");
    with_terminal_host_for_id(terminal_id, |host| host.resume_tty(&set_strings))?;
    with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        if let Some(terminal) = manager.get_mut(terminal_id) {
            terminal.runtime.suspended = false;
        }
    });
    // GNU `resume-tty` reinitializes the terminal modes and marks its frames
    // garbaged. The host's pending full repaint must reach the redisplay
    // closure even when suspension changed no Lisp-visible display state.
    eval.invalidate_redisplay();
    let terminal = terminal_handle_value_for_id(terminal_id).unwrap_or_else(terminal_handle_value);
    let hook_sym =
        neovm_eval::emacs_core::hook_runtime::hook_symbol_by_name(eval, "resume-tty-functions");
    let _ = neovm_eval::emacs_core::hook_runtime::run_named_hook(eval, hook_sym, &[terminal])?;
    Ok(Value::NIL)
}

/// `(suspend-emacs &optional STUFFSTRING)` -> nil.
///
/// Mirrors GNU `Fsuspend_emacs` (`src/keyboard.c:12427-12476`): rejects when
/// more than one live TTY terminal exists (including suspended TTYs, matching
/// GNU `tty_list && tty_list->next`), validates `stuffstring`, runs
/// `suspend-hook`, resets active TTY modes (including
/// `tty-mode-reset-strings`), suspends or spawns a subshell (`cannot-suspend`)
/// with optional `stuffstring`, re-initializes active TTY modes (including
/// `tty-mode-set-strings`), invalidates redisplay, and runs
/// `suspend-resume-hook`.
///
/// When no live hosted Termcap terminal exists (batch, GUI, daemon, or unit
/// tests), hooks still run and OS suspend/subshell is skipped rather than
/// aborting on a null `CURTTY()` as GNU does in `--batch`.
#[doc(hidden)]
pub fn builtin_suspend_emacs(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("suspend-emacs", &args, 0, 1)?;
    // GNU `keyboard.c:12446`: `if (tty_list && tty_list->next)` counts every
    // live TTY terminal, including suspended ones.
    let live_tty_count = with_terminal_manager(|slot| {
        slot.borrow()
            .live_terminals()
            .filter(|t| t.output_method == TerminalOutputMethod::Termcap)
            .count()
    });
    if live_tty_count > 1 {
        return Err(signal(
            "error",
            vec![Value::string(
                "There are other tty frames open; close them before suspending Emacs",
            )],
        ));
    }
    let stuffstring = match args.first().copied() {
        None => None,
        Some(v) if v.is_nil() => None,
        Some(v) => match v.as_lisp_string() {
            Some(s) => Some(s.as_bytes().to_vec()),
            None => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("stringp"), v],
                ));
            }
        },
    };

    let suspend_hook =
        neovm_eval::emacs_core::hook_runtime::hook_symbol_by_name(eval, "suspend-hook");
    let _ = neovm_eval::emacs_core::hook_runtime::run_named_hook(eval, suspend_hook, &[])?;

    let cannot_suspend = eval
        .eval_symbol_by_id(neovm_value::intern::intern("cannot-suspend"))
        .is_ok_and(|value| !value.is_nil());
    let cwd = eval
        .eval_symbol_by_id(neovm_value::intern::intern("default-directory"))
        .ok()
        .and_then(|value| value.as_lisp_string().map(|s| s.as_bytes().to_vec()))
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(std::path::PathBuf::from);

    let active_hosted_tty = with_terminal_manager(|slot| {
        slot.borrow()
            .live_terminals()
            .find(|t| {
                t.output_method == TerminalOutputMethod::Termcap
                    && t.is_active()
                    && t.host.is_some()
            })
            .map(|t| t.id)
    });
    if let Some(terminal_id) = active_hosted_tty {
        let old_size = terminal_winsize_cells(terminal_id);
        let reset_strings = terminal_mode_strings_bytes(terminal_id, "tty-mode-reset-strings");
        with_terminal_host_for_id(terminal_id, |host| host.suspend_tty(&reset_strings))?;
        let request = SuspendRequest {
            stuffstring: stuffstring.as_deref(),
            cannot_suspend,
            cwd: cwd.as_deref(),
        };
        let suspend_result =
            with_terminal_host_for_id(terminal_id, |host| host.sys_suspend(request));
        // Mirror GNU's `record_unwind_protect_void (init_all_sys_modes)`:
        // always restore TTY modes after `sys_suspend` / `sys_subshell` returns.
        let set_strings = terminal_mode_strings_bytes(terminal_id, "tty-mode-set-strings");
        let resume_result =
            with_terminal_host_for_id(terminal_id, |host| host.resume_tty(&set_strings));
        suspend_result?;
        resume_result?;
        // Mirror GNU `Fsuspend_emacs` (`src/keyboard.c:12455,12470-12472`):
        // re-query TTY size after resuming and resize the selected frame
        // synchronously before `suspend-resume-hook` runs.
        let new_size = terminal_winsize_cells(terminal_id);
        if let (Some((old_w, old_h)), Some((new_w, new_h))) = (old_size, new_size)
            && (new_w != old_w || new_h != old_h)
            && new_w > 0
            && new_h > 0
        {
            eval.apply_resize_input_event(new_w, new_h, 1.0, 0, false)?;
        }
        eval.invalidate_redisplay();
    }

    let resume_hook =
        neovm_eval::emacs_core::hook_runtime::hook_symbol_by_name(eval, "suspend-resume-hook");
    let _ = neovm_eval::emacs_core::hook_runtime::run_named_hook(eval, resume_hook, &[])?;
    Ok(Value::NIL)
}

// ---------------------------------------------------------------------------
// Builtins moved from builtins.rs
// ---------------------------------------------------------------------------

pub(crate) fn delete_terminal_owned(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    terminal_id: u64,
    mode: DeleteTerminalMode,
) -> EvalResult {
    // GNU `Fdelete_terminal` (`src/terminal.c:395-403`) refuses only when no
    // OTHER active display terminal remains, so deleting a suspended terminal
    // while another active terminal exists is permitted without `force`.
    let has_other_active =
        with_terminal_manager(|slot| slot.borrow().has_other_active_terminal(terminal_id));
    if !mode.bypasses_active_terminal_check() && !has_other_active {
        return Err(signal(
            "error",
            vec![Value::string(
                "Attempt to delete the sole active display terminal",
            )],
        ));
    }
    let terminal = terminal_handle_value_for_id(terminal_id).unwrap_or_else(terminal_handle_value);
    if mode.runs_hooks_immediately() {
        let hook_sym = neovm_eval::emacs_core::hook_runtime::hook_symbol_by_name(
            eval,
            "delete-terminal-functions",
        );
        let _ =
            neovm_eval::emacs_core::hook_runtime::safe_run_named_hook(eval, hook_sym, &[terminal])?;
    } else {
        eval.queue_pending_safe_hook("delete-terminal-functions", &[terminal]);
    }
    let reset_strings = terminal_mode_strings_bytes(terminal_id, "tty-mode-reset-strings");
    let host_delete = with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        let Some(host) = manager
            .get_mut(terminal_id)
            .and_then(|terminal| terminal.host.as_deref_mut())
        else {
            return Ok(());
        };
        host.delete_terminal(&reset_strings)
    });
    if let Err(message) = host_delete {
        if mode.ignore_host_delete_errors() {
            tracing::warn!(
                "terminal owner: ignoring host delete failure during noelisp teardown: {}",
                message
            );
        } else {
            return Err(signal("error", vec![Value::string(message)]));
        }
    }

    let frames_to_delete = eval
        .frame_manager()
        .frame_list()
        .into_iter()
        .filter(|frame_id| {
            eval.frame_manager()
                .get(*frame_id)
                .is_some_and(|frame| frame.terminal_id() == terminal_id)
        })
        .collect::<Vec<_>>();
    let mut first_frame_error = None;
    for frame_id in frames_to_delete {
        if let Err(err) = crate::emacs_core::window_cmds::delete_frame_owned(
            eval,
            frame_id,
            crate::emacs_core::window_cmds::DeleteFrameMode::Noelisp,
        ) {
            if mode == DeleteTerminalMode::Noelisp {
                if first_frame_error.is_none() {
                    first_frame_error = Some(err);
                }
            } else {
                return Err(err);
            }
        }
    }
    delete_terminal_record(terminal_id);
    if eval.frame_manager().selected_frame().is_none()
        && let Some(next_selected) = eval.frame_manager().frame_list().into_iter().next()
    {
        let _ = eval.frame_manager_mut().select_frame(next_selected);
    }
    // After the reselection: a deleted current keyboard hands over to the
    // selected frame's (`delete_kboard`, `src/keyboard.c:13174-13182`).
    eval.delete_kboard(eval.terminal_kboard(terminal_id));
    eval.sync_keyboard_terminal_owner();
    if let Some(err) = first_frame_error {
        return Err(err);
    }
    Ok(Value::NIL)
}

#[doc(hidden)]
pub fn delete_terminal_noelisp_owned(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    terminal_id: u64,
) -> EvalResult {
    delete_terminal_owned(eval, terminal_id, DeleteTerminalMode::Noelisp)
}

/// Asynchronous noelisp terminal teardown invoked from input/display disconnect
/// events (`TerminalHooks::delete_noelisp`).
#[doc(hidden)]
pub fn delete_terminal_noelisp_for_disconnect(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    disconnect: neovm_eval::emacs_core::eval::lifecycle::NoelispTerminalDisconnect,
) -> EvalResult {
    use neovm_eval::emacs_core::eval::ShutdownPhase;
    use neovm_eval::emacs_core::eval::lifecycle::NoelispTerminalDisconnect;

    match disconnect {
        NoelispTerminalDisconnect::Terminal {
            terminal_id,
            shutdown_if_last,
        } => {
            // GNU `src/keyboard.c:8113-8124`: when this is the last live
            // terminal, initiate fatal shutdown before deleting the terminal
            // so `kill-emacs-hook` sees a live frame and terminal.
            let last_live = with_terminal_manager(|slot| {
                slot.borrow()
                    .live_terminal_ids_in_keyboard_poll_order()
                    .len()
                    <= 1
            });
            if last_live {
                let _ = eval.shutdown_with_hooks(shutdown_if_last);
            }
            delete_terminal_owned(eval, terminal_id, DeleteTerminalMode::Noelisp)
        }
        NoelispTerminalDisconnect::GraphicalDisplay { shutdown_if_last } => {
            // GNU `x_connection_closed` (`src/xterm.c:26745-26982`): retire
            // only live graphical (`WindowSystem`) terminals and their frames.
            // Never touch `Initial` or `Termcap` terminals, and never re-enter
            // an already-active `kill-emacs-hook` (issues #1439, #1440).
            let (graphical_ids, has_other_live) = with_terminal_manager(|slot| {
                let manager = slot.borrow();
                let mut graphical = Vec::new();
                let mut other_live = false;
                for terminal in manager.live_terminals() {
                    if terminal.output_method == TerminalOutputMethod::WindowSystem {
                        graphical.push(terminal.id);
                    } else {
                        other_live = true;
                    }
                }
                (graphical, other_live)
            });
            if graphical_ids.is_empty() {
                return Ok(Value::NIL);
            }
            let mut first_delete_error = None;
            for terminal_id in graphical_ids {
                if let Err(err) =
                    delete_terminal_owned(eval, terminal_id, DeleteTerminalMode::Noelisp)
                    && first_delete_error.is_none()
                {
                    first_delete_error = Some(err);
                }
            }
            if !has_other_live && eval.shutdown_phase == ShutdownPhase::Running {
                return eval.shutdown_with_hooks(shutdown_if_last);
            }
            if let Some(err) = first_delete_error {
                return Err(err);
            }
            Ok(Value::NIL)
        }
    }
}

/// Roll back a freshly opened TTY terminal if `make-terminal-frame` fails
/// after `open_tty_main_job_on_main` already installed it for `frame_id`
/// (S3b.3 S1 / R1 / N-a).
///
/// Keyed by `frame_id` (`TerminalRecord::opening_frame_id`) rather than a
/// pre-allocated terminal ID so a worker whose `green_park_impl` discarded
/// `Ok(Opened)` can still find and roll back its own terminal, and can never
/// touch another worker's terminal. No-op if no active terminal was opened for
/// `frame_id`. Closes the opened host (restoring raw modes and fd), marks the
/// terminal deleted via `delete_terminal_record` (preserving its tombstone and
/// GNU's strictly monotonic terminal numbering), and cleans up keyboard state
/// (no `delete-terminal-functions` hook is queued because the terminal never
/// became live in Lisp).
pub(crate) fn rollback_opened_tty_for_frame(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: neovm_value::display_vocab::FrameId,
) {
    let Some(terminal_id) = with_terminal_manager(|slot| {
        slot.borrow()
            .terminals
            .iter()
            .find(|terminal| terminal.is_active() && terminal.opening_frame_id == Some(frame_id))
            .map(|terminal| terminal.id)
    }) else {
        return;
    };
    let reset_strings = terminal_mode_strings_bytes(terminal_id, "tty-mode-reset-strings");
    let host_delete = with_terminal_manager(|slot| {
        let mut manager = slot.borrow_mut();
        let Some(host) = manager
            .get_mut(terminal_id)
            .and_then(|terminal| terminal.host.as_deref_mut())
        else {
            return Ok(());
        };
        host.delete_terminal(&reset_strings)
    });
    if let Err(message) = host_delete {
        tracing::warn!(
            terminal_id,
            "terminal rollback: ignoring host delete failure after failed make-terminal-frame: {message}"
        );
    }
    delete_terminal_record(terminal_id);
    eval.delete_kboard(eval.terminal_kboard(terminal_id));
    eval.sync_keyboard_terminal_owner();
}

/// (delete-terminal &optional TERMINAL FORCE) -> nil or error
#[doc(hidden)]
pub fn builtin_delete_terminal(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("delete-terminal", &args, 0, 2)?;
    let designator = args.first().copied().unwrap_or(Value::NIL);
    let Some(terminal_id) = decode_terminal_id_eval(eval, &designator) else {
        return Ok(Value::NIL);
    };
    let force_non_nil = args.get(1).copied().unwrap_or(Value::NIL).is_truthy();
    delete_terminal_owned(
        eval,
        terminal_id,
        DeleteTerminalMode::Public { force_non_nil },
    )
}

#[cfg(test)]
#[path = "tests/gc_context_migration_test.rs"]
mod gc_context_migration_tests;

/// Round 3w (plan-3w.md section 7, C1): this World state lives in a
/// thread-local while its World's Baton holder runs, and in the World while
/// it is parked; the Green runtime moves it at each park and resume, so
/// every Lisp thread sees one value, as in GNU. (N-mutator mode needs shared
/// storage instead: a recorded obligation.)
#[cold]
#[doc(hidden)]
pub fn world_state_placeholder() -> Box<dyn std::any::Any> {
    Box::new(None::<TerminalManager>)
}

#[cold]
#[doc(hidden)]
pub fn swap_world_state(slot: &mut dyn std::any::Any) {
    let slot = slot
        .downcast_mut::<Option<TerminalManager>>()
        .expect("carried World state");
    TERMINAL_MANAGER.with(|manager| match manager.get() {
        Some(manager) => {
            let incoming = slot.take().unwrap_or(TerminalManager {
                terminals: Vec::new(),
                window_system_terminals: WindowSystemTerminals::NeverRegistered,
                next_terminal_id: TERMINAL_ID.checked_add(1).expect("terminal id exhausted"),
            });
            *slot = Some(std::mem::replace(&mut *manager.borrow_mut(), incoming));
        }
        None => {
            if let Some(state) = slot.take() {
                let _ = manager.set(RefCell::new(state));
            }
        }
    });
}

#[cfg(test)]
#[path = "tests/registry_reinstall_test.rs"]
mod registry_reinstall_tests;

/// Carrier park: forget the installed Lisp terminal registry handle (a plain
/// store). `TERMINAL_MANAGER` is a World-carried swap slot and must not be
/// touched.
#[doc(hidden)]
pub fn park_carrier_tls() {
    TERMINAL_LISP_STATE.with(HeapRegistrySlot::park);
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(any(test, debug_assertions, feature = "test-support"))]
#[doc(hidden)]
pub fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix(
        h,
        TERMINAL_LISP_STATE.with(|slot| slot.installed_heap_identity().unwrap_or(0) as u64),
    );
}
