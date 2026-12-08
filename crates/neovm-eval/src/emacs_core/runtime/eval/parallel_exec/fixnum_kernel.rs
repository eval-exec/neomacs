//! The owner VM's fixnum arms for the catalog primitives with the numeric
//! arithmetic split (PARALLEL-DEFAULT phase 4 slice 2 item 2b).
//!
//! [`PrimitiveArm`] is how an admitted subr runs owner-locally, decided once
//! per callee by `OwnerCode` from the catalog row and carried in
//! `CallClass::Primitive`; [`IntKernel`] is GNU's fixnum case per subr
//! (data.c `arith_driver`, `Fquo`, `Frem`, `Fmod`, `arithcompare_driver`,
//! `Flogand`/`Flogior`/`Flogxor`/`Flognot`, `Fash`) and nothing else. The
//! kernels allocate nothing (every result is an immediate), signal nothing
//! and read no World: `None` is "not the fixnum case" and the serial builtin
//! runs under a ticket.

use neovm_value::tagged::value::TaggedValue;
use neovm_value::value::Value;

/// Atomic `Acquire` cons-field reader kernels for parallel owners (`#20299`
/// Item 1). Main is the sole cons writer and keeps plain `ConsCellView` loads
/// in `cons_list.rs`; parallel owners dispatch `ConsFieldRead` primitives
/// (`car`, `cdr`, `car-safe`, `cdr-safe`, `error-type`) through this arm.
/// `None` means a non-list argument for `car`/`cdr` (escaping to the serial
/// builtin under a ticket for GNU's exact `wrong-type-argument listp` signal).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConsFieldKernel {
    Car,
    Cdr,
    CarSafe,
    CdrSafe,
}

impl ConsFieldKernel {
    pub(crate) fn for_name(name: &str) -> Option<Self> {
        Some(match name {
            "car" | "error-type" => Self::Car,
            "cdr" => Self::Cdr,
            "car-safe" => Self::CarSafe,
            "cdr-safe" => Self::CdrSafe,
            _ => return None,
        })
    }

    #[inline(always)]
    pub(crate) fn run(self, args: &[Value]) -> Option<Value> {
        let &arg = args.first()?;
        match self {
            Self::Car => {
                if arg.is_cons() {
                    Some(arg.cons_car_atomic())
                } else if arg.is_nil() {
                    Some(Value::NIL)
                } else {
                    None
                }
            }
            Self::Cdr => {
                if arg.is_cons() {
                    Some(arg.cons_cdr_atomic())
                } else if arg.is_nil() {
                    Some(Value::NIL)
                } else {
                    None
                }
            }
            Self::CarSafe => Some(if arg.is_cons() {
                arg.cons_car_atomic()
            } else {
                Value::NIL
            }),
            Self::CdrSafe => Some(if arg.is_cons() {
                arg.cons_cdr_atomic()
            } else {
                Value::NIL
            }),
        }
    }
}

/// Turn-free uncontended mutex fast-path kernels (`PVM-ARCHITECTURE.md` r7
/// §3.1 item 2, B22). Operates atomically on `MutexPayload`'s ownership word
/// and recursive depth; returns `None` on non-mutex argument, contention,
/// `WAITERS_BIT`, not-owner, recursive depth overflow, or pending signal/quit
/// on final unlock so the serial builtin runs under a ticket with exact GNU
/// semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MutexKernel {
    Lock,
    Unlock,
}

impl MutexKernel {
    pub(crate) fn for_name(name: &str) -> Option<Self> {
        Some(match name {
            "mutex-lock" => Self::Lock,
            "mutex-unlock" => Self::Unlock,
            _ => return None,
        })
    }

    #[inline(always)]
    pub(crate) fn run(
        self,
        args: &[Value],
        world_heap: neovm_value::tagged::gc::HeapIdentity,
        owner_thread_id: u64,
        signal_pending: impl FnOnce() -> bool,
    ) -> Option<Value> {
        use neovm_value::tagged::header::{MutexObj, VecLikeType};
        let &arg = args.first()?;
        if arg.veclike_type() != Some(VecLikeType::Mutex) {
            return None;
        }
        let ptr = arg.as_veclike_ptr()?.cast::<MutexObj>();
        // SAFETY: `veclike_type() == Some(VecLikeType::Mutex)` proves `ptr`
        // points to a live, rooted `MutexObj` on the operand stack; the kernel
        // only reads its immutable `id` and touches its atomic
        // `owner_state`/`depth` words via `&MutexPayload`.
        let payload = unsafe { (*ptr).payload() };
        // Fail closed if a foreign-World mutex ever reached this kernel so it
        // escapes to the serial path's `expect_mutex_id` rejection.
        if payload.id().heap_identity() != world_heap {
            return None;
        }
        let ok = match self {
            Self::Lock => payload.try_lock_uncontended(owner_thread_id),
            Self::Unlock => payload.try_unlock_uncontended(owner_thread_id, signal_pending),
        };
        ok.then_some(Value::NIL)
    }
}

/// How an admitted subr runs owner-locally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrimitiveArm {
    /// The production `SubrFn` on the arguments (Scalar, HeaderWord reads).
    Direct,
    /// Atomic `Acquire` cons-field reader (`car`, `cdr`, `car-safe`,
    /// `cdr-safe`, `error-type`) so Main's builtins stay plain loads.
    ConsField(ConsFieldKernel),
    /// The owner's fixnum kernel (the numeric split: `+`, `logand`, ...);
    /// anything outside the fixnum case is the builtin under a ticket.
    Fixnum(IntKernel),
    /// Turn-free uncontended `mutex-lock` / `mutex-unlock` fast path (B22).
    Mutex(MutexKernel),
}

/// The owner's fixnum kernels for the primitives with the numeric
/// arithmetic split (phase 4 slice 2 item 2b): each is the builtin's fixnum
/// fast path and nothing else. `None` is "not the fixnum case" (a float, a
/// bignum, a non-number, a zero divisor, a result outside the fixnum range,
/// a shift out of range): the serial builtin decides under a ticket, so the
/// value, the allocation and the error data are GNU's (`arith_driver`,
/// `Fquo`, `Frem`, `Fmod`, `Flogand`, `Fash`, data.c). The kernels allocate
/// nothing: every result is an immediate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IntKernel {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Mod,
    Add1,
    Sub1,
    Lt,
    Gt,
    Le,
    Ge,
    NumEq,
    NumNe,
    Max,
    Min,
    Abs,
    Logand,
    Logior,
    Logxor,
    Lognot,
    Ash,
}

impl IntKernel {
    /// The kernel for a catalog primitive name, if one exists. A primitive
    /// with the numeric split and no kernel keeps the ticket path.
    pub(crate) fn for_name(name: &str) -> Option<Self> {
        Some(match name {
            "+" => Self::Add,
            "-" => Self::Sub,
            "*" => Self::Mul,
            "/" => Self::Div,
            "%" => Self::Rem,
            "mod" => Self::Mod,
            "1+" => Self::Add1,
            "1-" => Self::Sub1,
            "<" => Self::Lt,
            ">" => Self::Gt,
            "<=" => Self::Le,
            ">=" => Self::Ge,
            "=" => Self::NumEq,
            "/=" => Self::NumNe,
            "max" => Self::Max,
            "min" => Self::Min,
            "abs" => Self::Abs,
            "logand" => Self::Logand,
            "logior" => Self::Logior,
            "logxor" => Self::Logxor,
            "lognot" => Self::Lognot,
            "ash" => Self::Ash,
            _ => return None,
        })
    }

    fn fixnum(value: i64) -> Option<Value> {
        (TaggedValue::MOST_NEGATIVE_FIXNUM..=TaggedValue::MOST_POSITIVE_FIXNUM)
            .contains(&value)
            .then(|| Value::fixnum(value))
    }

    fn truth(value: bool) -> Value {
        if value { Value::T } else { Value::NIL }
    }

    /// Every argument as a fixnum, or `None`. Up to eight operands stay on
    /// the stack, so an owner's kernel call does not allocate (INTERPRETER
    /// step (2) S2d); a longer call spills to the heap with the same result.
    fn fixnums(args: &[Value]) -> Option<smallvec::SmallVec<[i64; 8]>> {
        args.iter().map(|arg| arg.as_fixnum()).collect()
    }

    /// GNU `arith_driver`'s fixnum loop for `+ - *`: the accumulator seeded
    /// from the first operand, each step checked; an overflow is the bignum
    /// case (escape). `(-)` is 0 and `(- x)` negates (data.c `Fminus`).
    fn fold(args: &[i64], op: impl Fn(i64, i64) -> Option<i64>) -> Option<i64> {
        let (first, rest) = args.split_first()?;
        rest.iter().try_fold(*first, |acc, x| op(acc, *x))
    }

    /// GNU `arithcompare_driver`: every adjacent pair must satisfy the
    /// comparison (data.c:2520-2534).
    fn chain(args: &[i64], cmp: impl Fn(i64, i64) -> bool) -> Value {
        Self::truth(args.windows(2).all(|pair| cmp(pair[0], pair[1])))
    }

    /// The fixnum case of this kernel on `args`, or `None`. The caller has
    /// already checked the arity against the subr's `[min, max]`.
    pub(crate) fn run(self, args: &[Value]) -> Option<Value> {
        let ints = Self::fixnums(args)?;
        let v = match self {
            Self::Add => match ints.as_slice() {
                [] => 0,
                _ => Self::fold(&ints, i64::checked_add)?,
            },
            Self::Sub => match ints.as_slice() {
                [] => 0,
                [x] => x.checked_neg()?,
                _ => Self::fold(&ints, i64::checked_sub)?,
            },
            Self::Mul => match ints.as_slice() {
                [] => 1,
                _ => Self::fold(&ints, i64::checked_mul)?,
            },
            // GNU `Fquo` (data.c:3359-3367): one fixnum argument is
            // `1 / x`, zero signals `arith-error`; with divisors the first
            // operand is divided by each of them in turn. A zero divisor and
            // MIN / -1 are the builtin's (arith-error, bignum).
            Self::Div => match ints.as_slice() {
                [x] if *x != 0 => 1 / x,
                [_] => return None,
                _ => Self::fold(
                    &ints,
                    |acc, x| {
                        if x == 0 { None } else { acc.checked_div(x) }
                    },
                )?,
            },
            Self::Rem => match ints.as_slice() {
                [a, b] if *b != 0 => a.checked_rem(*b)?,
                _ => return None,
            },
            Self::Mod => match ints.as_slice() {
                [a, b] if *b != 0 => {
                    let r = a.checked_rem(*b)?;
                    if r != 0 && (r < 0) != (*b < 0) {
                        r + b
                    } else {
                        r
                    }
                }
                _ => return None,
            },
            Self::Add1 => ints.first()?.checked_add(1)?,
            Self::Sub1 => ints.first()?.checked_sub(1)?,
            Self::Lt => return Some(Self::chain(&ints, |a, b| a < b)),
            Self::Gt => return Some(Self::chain(&ints, |a, b| a > b)),
            Self::Le => return Some(Self::chain(&ints, |a, b| a <= b)),
            Self::Ge => return Some(Self::chain(&ints, |a, b| a >= b)),
            Self::NumEq => return Some(Self::chain(&ints, |a, b| a == b)),
            // `/=` takes exactly two arguments (the arity check admitted it).
            Self::NumNe => return Some(Self::truth(ints.first()? != ints.get(1)?)),
            // GNU `Fmax`/`Fmin` return the chosen argument itself; for
            // fixnums that is the fixnum.
            Self::Max => *ints.iter().max()?,
            Self::Min => *ints.iter().min()?,
            Self::Abs => ints.first()?.checked_abs()?,
            // Bitwise ops on fixnum payloads stay in the fixnum range: the
            // bits above the payload are sign copies and and/or/xor/not
            // preserve that. `(logand)` is -1, `(logior)` and `(logxor)` 0.
            Self::Logand => ints.iter().fold(-1i64, |acc, x| acc & x),
            Self::Logior => ints.iter().fold(0i64, |acc, x| acc | x),
            Self::Logxor => ints.iter().fold(0i64, |acc, x| acc ^ x),
            Self::Lognot => !*ints.first()?,
            // GNU `Fash`: a left shift that leaves the fixnum range is a
            // bignum (escape); a right shift by 64 or more is 0 or -1.
            Self::Ash => match ints.as_slice() {
                [value, count] if *count >= 0 => {
                    let count = u32::try_from(*count).ok()?;
                    if count >= 62 && *value != 0 {
                        return None;
                    }
                    value
                        .checked_shl(count)
                        .filter(|shifted| shifted >> count == *value)?
                }
                [value, count] => {
                    let count = count.unsigned_abs();
                    if count >= 64 {
                        if *value < 0 { -1 } else { 0 }
                    } else {
                        value >> count
                    }
                }
                _ => return None,
            },
        };
        Self::fixnum(v)
    }
}
