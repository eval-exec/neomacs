//! Session/system/private bus table — GNU `xd_registered_buses`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use dbus::channel::{BusType, Channel};

use neovm_eval::emacs_core::eval::Context;
use neovm_value::error::{Flow, LispCondition, expect_args, expect_args_range, signal};
use neovm_value::tagged::value::SymbolMode;
use neovm_value::value::Value;

use super::watch;

/// Set once any D-Bus bus is opened so `dbusbind::drain_events` can return in
/// one atomic load on sessions that never touch D-Bus.
static DBUS_MAY_BE_ACTIVE: AtomicBool = AtomicBool::new(false);

thread_local! {
    static BUSES: RefCell<HashMap<BusKey, BusConnection>> = RefCell::new(HashMap::new());
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) enum BusKey {
    Session,
    System,
    SessionPrivate,
    SystemPrivate,
    Address(String),
}

struct BusConnection {
    channel: Channel,
}

impl BusKey {
    pub(super) fn to_lisp(&self) -> Value {
        match self {
            Self::Session => Value::keyword_by_name(":session"),
            Self::System => Value::keyword_by_name(":system"),
            Self::SessionPrivate => Value::keyword_by_name(":session-private"),
            Self::SystemPrivate => Value::keyword_by_name(":system-private"),
            Self::Address(address) => Value::string(address.clone()),
        }
    }

    pub(super) fn from_lisp(bus: Value, private: bool, mode: SymbolMode) -> Result<Self, Flow> {
        if bus.is_string() {
            let address = string_arg(bus)?;
            if std::env::var("DBUS_SESSION_BUS_ADDRESS")
                .ok()
                .is_some_and(|session| session == address)
            {
                return Ok(if private {
                    Self::SessionPrivate
                } else {
                    Self::Session
                });
            }
            return Ok(Self::Address(address));
        }
        // GNU `XD_DBUS_VALIDATE_BUS_ADDRESS` (`src/dbusbind.c:307-316`):
        // `CHECK_SYMBOL (bus)` accepts `nil` and `t`, then any symbol other
        // than the four well-known bus keywords signals
        // `(dbus-error "Wrong bus name" bus)`.
        if !bus.is_symbol(mode) {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), bus],
            ));
        }
        let bus_sym = mode.unwrap(bus);
        let key = if bus_sym == Value::keyword_by_name(":session") {
            Self::Session
        } else if bus_sym == Value::keyword_by_name(":system") {
            Self::System
        } else if bus_sym == Value::keyword_by_name(":session-private") {
            Self::SessionPrivate
        } else if bus_sym == Value::keyword_by_name(":system-private") {
            Self::SystemPrivate
        } else {
            return Err(dbus_error_with_arg("Wrong bus name", bus));
        };
        if matches!(key, Self::Session | Self::SessionPrivate)
            && std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
        {
            return Err(dbus_error_with_arg("No connection to bus", bus));
        }
        Ok(match (key, private) {
            (Self::Session, true) => Self::SessionPrivate,
            (Self::System, true) => Self::SystemPrivate,
            (other, _) => other,
        })
    }
}

pub(super) fn init_bus(ctx: &mut Context, args: &[Value]) -> Result<Value, Flow> {
    expect_args_range("dbus--init-bus", &args, 1, 2)?;
    let private = args.get(1).copied().is_some_and(Value::is_truthy);
    let key = BusKey::from_lisp(args[0], private, ctx.symbol_mode())?;
    let channel = open_channel(&key)?;
    let refs = BUSES.with(|slot| {
        let mut buses = slot.borrow_mut();
        buses.insert(key, BusConnection { channel });
        DBUS_MAY_BE_ACTIVE.store(true, Ordering::Release);
        1
    });
    Ok(Value::fixnum(refs))
}

pub(super) fn get_unique_name(args: &[Value], mode: SymbolMode) -> Result<Value, Flow> {
    expect_args("dbus-get-unique-name", &args, 1)?;
    let bus = args[0];
    let key = BusKey::from_lisp(bus, false, mode)?;
    BUSES.with(|slot| {
        let buses = slot.borrow();
        let Some(conn) = buses.get(&key) else {
            return Err(dbus_error_with_arg("No connection to bus", bus));
        };
        let Some(name) = conn.channel.unique_name() else {
            return Err(dbus_error("No unique name available"));
        };
        Ok(Value::string(name.to_owned()))
    })
}

pub(super) fn with_channel<T>(
    key: &BusKey,
    bus: Value,
    f: impl FnOnce(&Channel) -> Result<T, Flow>,
) -> Result<T, Flow> {
    BUSES.with(|slot| {
        let buses = slot.borrow();
        let Some(conn) = buses.get(key) else {
            return Err(dbus_error_with_arg("No connection to bus", bus));
        };
        f(&conn.channel)
    })
}

pub(super) fn has_buses() -> bool {
    DBUS_MAY_BE_ACTIVE.load(Ordering::Acquire) && BUSES.with(|slot| !slot.borrow().is_empty())
}

pub(super) fn pump_messages() -> Result<Vec<(BusKey, dbus::Message)>, Flow> {
    if !DBUS_MAY_BE_ACTIVE.load(Ordering::Acquire) {
        return Ok(Vec::new());
    }
    BUSES.with(|slot| {
        let buses = slot.borrow();
        let mut out = Vec::new();
        for (key, conn) in buses.iter() {
            watch::pump(&conn.channel)?;
            while let Some(message) = conn.channel.pop_message() {
                out.push((key.clone(), message));
            }
        }
        Ok(out)
    })
}

pub(super) fn reset() {
    BUSES.with(|slot| slot.borrow_mut().clear());
}

fn open_channel(key: &BusKey) -> Result<Channel, Flow> {
    let result = match key {
        BusKey::Session | BusKey::SessionPrivate => Channel::get_private(BusType::Session),
        BusKey::System | BusKey::SystemPrivate => Channel::get_private(BusType::System),
        BusKey::Address(address) => Channel::open_private(address).and_then(|mut channel| {
            channel.register()?;
            Ok(channel)
        }),
    };
    result.map_err(|err| dbus_error(&err.to_string()))
}

pub(super) fn dbus_error(message: &str) -> Flow {
    signal("dbus-error", vec![Value::string(message.to_owned())])
}

pub(super) fn dbus_error_with_arg(message: &str, arg: Value) -> Flow {
    signal("dbus-error", vec![Value::string(message.to_owned()), arg])
}

fn string_arg(value: Value) -> Result<String, Flow> {
    value.as_utf8_str().map(str::to_owned).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), value],
        )
    })
}

/// Round 3w (plan-3w.md section 7, C1): this World state lives in a
/// thread-local while its World's Baton holder runs, and in the World while
/// it is parked; the Green runtime moves it at each park and resume, so
/// every Lisp thread sees one value, as in GNU. (N-mutator mode needs shared
/// storage instead: a recorded obligation.)
#[cold]
#[doc(hidden)]
pub fn world_state_placeholder() -> Box<dyn std::any::Any> {
    Box::new(HashMap::<BusKey, BusConnection>::new())
}

#[cold]
#[doc(hidden)]
pub fn swap_world_state(slot: &mut dyn std::any::Any) {
    let slot = slot
        .downcast_mut::<HashMap<BusKey, BusConnection>>()
        .expect("carried World state");
    BUSES.with(|buses| std::mem::swap(&mut *buses.borrow_mut(), slot));
}
