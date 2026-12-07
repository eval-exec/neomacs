//! E5.2 and L6.7 over a real era (E5.2-PARK-RESUME §4). Owners run on
//! their own threads with standalone Contexts and drive `serial_park`
//! through the product port; the keeper service thread runs the product
//! driver (L6.7a), which commits each request in the ring, stops, grants
//! the head, lends, accepts the ticket back, and retires the entry (C3:
//! E5.2's rows run here, not against a test keeper). R7 (a collection at
//! the park) waits on L6.5's session.

use super::super::keeper_custody::{ReturnedSerialTicket, StoppedKeeper};
use super::super::owned_source::era_fixture::{
    KeeperEra, KeeperPanicGuard, activate, close, finish_fixture, keeper_serve, ready, retire,
    retry_native,
};
use super::super::serial_ticket::{LocalSerialOwner, ReceiveReason, StoppedSerialTicket};
use super::super::serial_turn::OwnerSerialState;
use super::{
    Grant, KeeperPort, PortRefusal, RootlessTurnWitness, SerialHome, begin_turn,
    drop_shared_owner_state_without_ticket_for_test, retire_dormant_state_under_ticket_for_test,
};
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;
use neovm_value::intern::intern;
use neovm_value::tagged::gc::heap_transfer::{PublishedOwner, with_stop_scope};
use neovm_value::tagged::gc::{
    AllStopped, AllStoppedFailure, Mutator, MutatorPermit, RendezvousError, StopPending,
};
use neovm_value::value::Value;
use std::convert::Infallible;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Every wait in these rows is bounded, so a lost ticket is a red row and
/// not a hang.
const BOUND: Duration = Duration::from_secs(30);

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    }
}

type State = OwnerSerialState<Context, LocalSerialOwner>;

/// The standalone owners need no heap loan.
fn standalone(_: &mut LocalSerialOwner) -> Result<(), Infallible> {
    Ok(())
}

/// What a parked turn of these rows waits on.
#[derive(Debug, PartialEq, Eq)]
struct Wake(&'static str);

/// Run BODY as the keeper of a fresh era on its own service thread, then
/// return the era and tear the fixture down.
fn with_live_era(
    label: &'static str,
    body: impl for<'k, 'service, 'heap> FnOnce(&'k KeeperEra<'service, 'heap>) + Send + 'static,
) {
    let mut source = ready();
    let private = Value::string(label);
    source.lexenv = private;
    let (shell, start) = close(source).prepare_era().unwrap();
    let service = std::thread::spawn(move || {
        keeper_serve(start, |keeper| body(keeper))
            .map(|(end, ())| end)
            .map_err(|failure| failure.notice())
    });
    let outcome = match service.join() {
        Ok(outcome) => outcome,
        Err(payload) => std::panic::resume_unwind(payload),
    };
    let end = outcome.unwrap_or_else(|notice| panic!("{label}: era refused: {notice:?}"));
    assert!(!neovm_value::tagged::gc::tagged_heap_is_installed());
    let returned = shell.accept_return(end).unwrap();
    finish_fixture(returned, private);
}

/// Run BODY as the keeper of a fresh era that BODY leaves poisoned, and
/// return what it reports. The era's refused finish is the expected end.
fn with_poisoned_era<R: Send + 'static>(
    label: &'static str,
    body: impl for<'k, 'service, 'heap> FnOnce(&'k KeeperEra<'service, 'heap>) -> R + Send + 'static,
) -> R {
    let mut source = ready();
    source.lexenv = Value::string(label);
    let (_shell, start) = close(source).prepare_era().unwrap();
    let (tx, rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        let outcome = keeper_serve(start, |era| {
            tx.send(body(era)).expect("send the outcome");
        });
        drop(outcome);
    });
    // Bounded, so a driver that never ends fails here instead of hanging.
    let report = match rx.recv_timeout(BOUND) {
        Ok(report) => report,
        Err(mpsc::RecvTimeoutError::Disconnected) => match service.join() {
            Err(payload) => std::panic::resume_unwind(payload),
            Ok(()) => panic!("{label}: keeper service exited without sending outcome"),
        },
        Err(mpsc::RecvTimeoutError::Timeout) => {
            panic!("{label}: keeper outcome timed out after {BOUND:?}");
        }
    };
    if let Err(payload) = service.join() {
        std::panic::resume_unwind(payload);
    }
    report
}

/// A running owner that counts its own progress and acks every stop.
fn run_peer(owner: Mutator<'_>, progress: &AtomicU64, done: &AtomicBool) {
    run_peer_reporting(owner, progress, done, None);
}

/// [`run_peer`], and PARKED holds the epoch of the stop it acked from the
/// ack until it runs again (0 while it runs), so a row can see where it is
/// without sampling a time window.
fn run_peer_reporting(
    mut owner: Mutator<'_>,
    progress: &AtomicU64,
    done: &AtomicBool,
    parked: Option<&AtomicU64>,
) {
    while !done.load(Ordering::Acquire) {
        match owner.wait_request_for(Duration::from_millis(2)) {
            Ok(epoch) => {
                retry_native("ack the stop", || {
                    owner.publish_native_owner(&[]).map(|_| ())
                });
                if let Some(parked) = parked {
                    parked.store(epoch.get(), Ordering::Release);
                }
                retry_native("run after the stop", || owner.leave_native().map(|_| ()));
                if let Some(parked) = parked {
                    parked.store(0, Ordering::Release);
                }
            }
            Err(RendezvousError::Busy) => {
                progress.fetch_add(1, Ordering::AcqRel);
            }
            Err(reason) => panic!("the running peer: {reason:?}"),
        }
    }
    retire(owner);
}

const O: u64 = 7201;
const B: u64 = 7202;
const P: u64 = 7203;

// ---------------------------------------------------------------------------
// L6.7a: the same owners against the product keeper driver and port.
// ---------------------------------------------------------------------------

use super::super::driver_core::IntervalEnd;
use super::super::keeper_driver::{
    Breach, ChannelLend, ChannelPort, CollectRefusal, CollectReply, Driver, DriverEnd, GrantMsg,
    KeeperMsg, LendDrop,
};

/// What one owner thread takes for the driver rows.
struct DriverKit<'era> {
    permit: MutatorPermit<'era>,
    home: SerialHome,
    inbox: mpsc::Sender<KeeperMsg>,
    grants: mpsc::Receiver<GrantMsg>,
    publishing_owners: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// OWNER's standalone Context, kept dormant.
fn dormant_state(owner: u64) -> State {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(
        &mut ev,
        "(progn (defvar sp-live 0) (setq sp-live 1) (defvar sp-bound nil))",
    );
    OwnerSerialState::new(owner, Box::new(ev))
        .ok()
        .expect("a freshly built Context detaches")
}

impl<'era> DriverKit<'era> {
    /// The owner's standalone Context, kept dormant, and its product port.
    fn start(self) -> (State, SerialHome, ChannelPort<'era>) {
        let state = dormant_state(self.home.owner);
        let port = ChannelPort::new(
            self.home.owner,
            activate(self.permit, self.home.heap, self.home.owner),
            self.inbox,
            self.grants,
            self.publishing_owners,
        );
        (state, self.home, port)
    }

    /// Run SCRIPT, then exit and retire on a live era.
    fn run<R>(self, script: impl FnOnce(&mut State, SerialHome, &mut ChannelPort<'era>) -> R) -> R {
        let (mut state, home, mut port) = self.start();
        let out = script(&mut state, home, &mut port);
        retire(port.exit());
        out
    }
}

/// Enroll OWNER with the driver on the keeper thread; the permit crosses.
fn enroll_driver<'k>(
    era: &'k KeeperEra<'_, '_>,
    driver: &mut Driver<'k, '_, '_>,
    inbox: &mpsc::Sender<KeeperMsg>,
    owner: u64,
) -> DriverKit<'k> {
    let permit = era.register(owner, 0).expect("register the owner");
    let (grants_tx, grants) = mpsc::sync_channel(1);
    driver.enroll(owner, permit.key(), grants_tx);
    DriverKit {
        permit,
        home: SerialHome {
            owner,
            heap: era.heap_identity(),
        },
        inbox: inbox.clone(),
        grants,
        publishing_owners: driver.publishing_owners_counter(),
    }
}

/// Request a turn on the product port and run FORM in it.
fn driver_turn<'t>(
    state: &'t mut State,
    home: SerialHome,
    port: &mut ChannelPort<'_>,
    form: &str,
) -> super::LiveSerial<'t, Context, ChannelLend> {
    let granted = port
        .request_turn_rootless(&RootlessTurnWitness::for_test())
        .ok()
        .expect("the driver grants the request");
    let mut turn = begin_turn(state, home, granted, port, standalone)
        .ok()
        .expect("the grant begins");
    turn.with_world(|ev| eval(ev, form));
    turn
}

/// What an owner sent through its port, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PortCall {
    /// A request, granted in the stop of this epoch.
    Granted(NonZeroU64),
    GiveBack,
    /// The ticket went back asking for a collection (L6.7c (c)).
    GiveBackToCollect,
    Refuse,
}

/// The product port, recording every call and the stop each grant was cut
/// in, so a row can see where a resume ran and that a parked owner sends
/// nothing (C3, lead #14072).
struct EpochPort<'p, 'era> {
    port: &'p mut ChannelPort<'era>,
    calls: Vec<PortCall>,
}

impl<'p, 'era> EpochPort<'p, 'era> {
    fn new(port: &'p mut ChannelPort<'era>) -> Self {
        Self {
            port,
            calls: Vec::new(),
        }
    }

    /// The stop epoch of each grant, in order.
    fn grants(&self) -> Vec<NonZeroU64> {
        self.calls
            .iter()
            .filter_map(|call| match call {
                PortCall::Granted(epoch) => Some(*epoch),
                PortCall::GiveBack | PortCall::GiveBackToCollect | PortCall::Refuse => None,
            })
            .collect()
    }
}

impl KeeperPort for EpochPort<'_, '_> {
    type LendGuard = ChannelLend;
    type CollectReply = CollectReply;

    fn give_back(&mut self, returned: ReturnedSerialTicket) {
        self.calls.push(PortCall::GiveBack);
        self.port.give_back(returned);
    }

    fn give_back_to_collect(&mut self, returned: ReturnedSerialTicket, reply: CollectReply) {
        self.calls.push(PortCall::GiveBackToCollect);
        self.port.give_back_to_collect(returned, reply);
    }

    fn request_turn_rootless(
        &mut self,
        witness: &RootlessTurnWitness,
    ) -> Result<(Grant, ChannelLend), PortRefusal> {
        let granted = self.port.request_turn_rootless(witness)?;
        self.calls.push(PortCall::Granted(granted.0.epoch));
        Ok(granted)
    }

    fn refuse(&mut self, ticket: StoppedSerialTicket, reason: ReceiveReason) {
        self.calls.push(PortCall::Refuse);
        self.port.refuse(ticket, reason);
    }

    fn abandon_head_hold(&mut self) {
        self.port.abandon_head_hold();
    }

    fn collect_root_epoch(&self) -> Option<neovm_value::tagged::gc::FacadeEpochRetention> {
        self.port.collect_root_epoch()
    }
}

/// C3 + D-1. Two owners, one turn each: the driver lends both through its
/// own stops and drains when both have exited.
#[test]
fn l67a_driver_lends_each_owner_a_turn_and_drains() {
    with_live_era("l67a-drain", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        let b = enroll_driver(era, &mut driver, &inbox, B);
        drop(inbox);
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let first = scope.spawn(move || {
                o.run(|state, home, port| {
                    let mut turn = driver_turn(state, home, port, "(setq sp-live 31)");
                    let seen = turn.with_world(|ev| eval(ev, "sp-live"));
                    turn.end(port).ok().expect("the host detaches");
                    seen
                })
            });
            let second = scope.spawn(move || {
                b.run(|state, home, port| {
                    let mut turn = driver_turn(state, home, port, "(setq sp-live 32)");
                    let seen = turn.with_world(|ev| eval(ev, "sp-live"));
                    turn.end(port).ok().expect("the host detaches");
                    seen
                })
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            assert_eq!(first.join().expect("O"), "31");
            assert_eq!(second.join().expect("B"), "32");
        });
    });
}

/// C3 (R4 on the product port). O parks and its ticket goes back; it
/// re-requests at once and resumes in a later stop with its state intact.
#[test]
fn l67a_driver_resumes_a_parked_turn_in_a_later_stop() {
    with_live_era("l67a-park", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        drop(inbox);
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let owner = scope.spawn(move || {
                o.run(|state, home, port| {
                    let mut port = EpochPort::new(port);
                    let granted = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("O is granted");
                    let mut turn = begin_turn(state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("the grant begins");
                    turn.with_world(|ev| eval(ev, "(setq sp-live 33)"));
                    let parked = turn.park(Wake("fired"), &mut port).ok().expect("parks");
                    let mut turn = parked
                        .resume(&mut port, standalone)
                        .ok()
                        .expect("the next grant resumes");
                    let seen = turn.with_world(|ev| eval(ev, "sp-live"));
                    turn.end(&mut port).ok().expect("the host detaches");
                    (seen, port.grants())
                })
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let (seen, grants) = owner.join().expect("O");
            assert_eq!(seen, "33");
            assert_eq!(grants.len(), 2);
            assert!(
                grants[1] > grants[0],
                "O resumes in a later stop than the one it parked in: {grants:?}"
            );
        });
    });
}

/// C3 (E5.2 R1 + R2 + R3 on the product driver). O and B are committed in
/// that order while the stop waits on the lagging owner L, so both are in
/// stop S1. O parks inside S1 and its ticket comes back there; the keeper
/// lends B in the same stop. S1 completes while O is parked: the running
/// peer P, which advances only while no stop holds it, makes progress. O
/// then wakes, re-requests on the same port, and resumes (necessarily in a
/// later stop) with its turn state intact: the dynamic binding it made
/// before the park, its match data, and the global it set.
#[test]
fn l67a_c3_a_parked_turn_gives_its_stop_back_and_resumes_in_a_later_one() {
    with_live_era("l67a-c3-r1", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let (notices_tx, notices) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx).observe_pending(
            Duration::from_millis(5),
            move |_pending: &StopPending, queued| {
                let _ = notices_tx.send(queued);
            },
        );
        let publishing = driver.publishing_owners_counter();
        let o = enroll_driver(era, &mut driver, &inbox, O);
        let b = enroll_driver(era, &mut driver, &inbox, B);
        let slow = era.register(L, 0).expect("register L");
        let peer = era.register(P, 0).expect("register P");
        let heap = era.heap_identity();
        drop(inbox);
        let (l_running_tx, l_running) = mpsc::channel::<()>();
        let (l_go_tx, l_go) = mpsc::channel::<()>();
        let (b_running_tx, b_running) = mpsc::channel::<()>();
        let (b_go_tx, b_go) = mpsc::channel::<()>();
        let (parked_tx, parked) = mpsc::channel::<NonZeroU64>();
        let (b_done_tx, b_done) = mpsc::channel::<()>();
        let (wake_tx, wake) = mpsc::channel::<()>();
        let progress = AtomicU64::new(0);
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let lagging = scope.spawn(move || lagging_owner(slow, heap, L, l_running_tx, l_go));
            l_running.recv_timeout(BOUND).expect("L is running");
            let (progress, done) = (&progress, &done);
            let peer = scope.spawn(move || run_peer(activate(peer, heap, P), progress, done));
            let parked_owner = scope.spawn(move || {
                o.run(|state, home, port| {
                    let mut port = EpochPort::new(port);
                    // B and P are running members before O's request starts
                    // the stop: a mutator activated during a stop is not in
                    // its frozen set and waits for it to end.
                    b_running.recv_timeout(BOUND).expect("B is running");
                    let deadline = Instant::now() + BOUND;
                    while progress.load(Ordering::Acquire) == 0 {
                        assert!(Instant::now() < deadline, "P is running");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    let (grant, lend) = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("O is granted");
                    let s1 = grant.epoch;
                    let mut turn = begin_turn(state, home, (grant, lend), &mut port, standalone)
                        .ok()
                        .expect("O's grant begins");
                    turn.with_world(|ev| {
                        eval(
                            ev,
                            "(progn (setq sp-live 2) (string-match \"b+\" \"abbbc\"))",
                        )
                    });
                    let count = turn.with_world(|ev| {
                        let count = ev.specpdl.len();
                        ev.try_specbind(intern("sp-bound"), Value::T)
                            .expect("bind sp-bound");
                        count
                    });
                    let parked_turn = turn.park(Wake("mutex"), &mut port).ok().expect("O parks");
                    parked_tx.send(s1).expect("tell the conductor");
                    wake.recv_timeout(BOUND).expect("woken");
                    // Parked, O held nothing and asked for nothing: its port
                    // sent one request and the park's give-back, no more.
                    let while_parked = port.calls.clone();
                    let mut turn = parked_turn
                        .resume(&mut port, standalone)
                        .ok()
                        .expect("the later grant resumes");
                    let seen = turn.with_world(|ev| {
                        let seen = eval(ev, "(list sp-live sp-bound (match-end 0))");
                        ev.unbind_to(count);
                        (seen, eval(ev, "sp-bound"))
                    });
                    turn.end(&mut port).ok().expect("O's host detaches");
                    (s1, seen, while_parked, port.grants())
                })
            });
            let other = scope.spawn(move || {
                b.run(|state, home, port| {
                    b_running_tx.send(()).expect("B runs");
                    b_go.recv_timeout(BOUND).expect("B may request");
                    let (grant, lend) = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("B is granted");
                    let epoch = grant.epoch;
                    let mut turn = begin_turn(state, home, (grant, lend), port, standalone)
                        .ok()
                        .expect("B's grant begins");
                    let seen = turn.with_world(|ev| eval(ev, "(setq sp-live 20)"));
                    turn.end(port).ok().expect("B's host detaches");
                    b_done_tx.send(()).expect("tell the conductor");
                    (epoch, seen)
                })
            });
            let conductor = scope.spawn(move || {
                // O's request waits on L; B is committed behind it before L
                // is let stop.
                loop {
                    match notices
                        .recv_timeout(BOUND)
                        .expect("a pending stop is reported")
                    {
                        1 => {
                            let _ = b_go_tx.send(());
                        }
                        2 => break,
                        _ => {}
                    }
                }
                wait_until_publishing_settled(&publishing, "l67a-c3-r1 before releasing L");
                l_go_tx.send(()).expect("tell L");
                let s1 = parked.recv_timeout(BOUND).expect("O parked");
                b_done.recv_timeout(BOUND).expect("B's turn ran");
                let before = progress.load(Ordering::Acquire);
                let deadline = Instant::now() + BOUND;
                while progress.load(Ordering::Acquire) < before + 8 {
                    assert!(Instant::now() < deadline, "the peer ran while O was parked");
                    std::thread::sleep(Duration::from_millis(1));
                }
                wake_tx.send(()).expect("wake O");
                s1
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            done.store(true, Ordering::Release);
            let s1 = conductor.join().expect("the conductor");
            let l_epoch = lagging.join().expect("L");
            let (o_epoch, seen, while_parked, grants) = parked_owner.join().expect("O");
            let (b_epoch, b_seen) = other.join().expect("B");
            peer.join().expect("P");
            assert_eq!(o_epoch, s1);
            assert_eq!(
                while_parked,
                [PortCall::Granted(s1), PortCall::GiveBack],
                "the parked owner holds nothing and asks for nothing"
            );
            assert_eq!(grants.len(), 2);
            assert!(grants[1] > s1, "O resumed in a later stop: {grants:?}");
            assert_eq!(l_epoch, s1, "S1 is the stop L met");
            assert_eq!(b_epoch, s1, "B was lent in the stop O parked in");
            assert_eq!(b_seen, "20");
            assert_eq!(
                seen,
                ("(2 t 4)".to_string(), "nil".to_string()),
                "O's binding, global and match data survived the park; unbinding \
                 after the resume restores the value the binding hid"
            );
        });
    });
}

/// C3 (E5.2 R5 on the product driver). While O is parked and not queued, B
/// is lent in a stop of its own. O is NativeStopped for the whole wait, so
/// that stop completes without O's ack. O then resumes in the stop after
/// it. (R4, an immediate wake, is `l67a_driver_resumes_a_parked_turn_in_a_later_stop`.)
#[test]
fn l67a_c3_a_stop_while_parked_needs_no_ack_from_the_parked_owner() {
    with_live_era("l67a-c3-r5", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        let b = enroll_driver(era, &mut driver, &inbox, B);
        drop(inbox);
        let (parked_tx, parked) = mpsc::channel::<NonZeroU64>();
        let (b_done_tx, b_done) = mpsc::channel::<NonZeroU64>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let owner = scope.spawn(move || {
                o.run(|state, home, port| {
                    let mut port = EpochPort::new(port);
                    let (grant, lend) = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("O is granted");
                    let s1 = grant.epoch;
                    let mut turn = begin_turn(state, home, (grant, lend), &mut port, standalone)
                        .ok()
                        .expect("O's grant begins");
                    turn.with_world(|ev| eval(ev, "(setq sp-live 5)"));
                    let parked_turn = turn.park(Wake("condvar"), &mut port).ok().expect("O parks");
                    parked_tx.send(s1).expect("tell B");
                    let s2 = b_done.recv_timeout(BOUND).expect("B's stop completed");
                    let mut turn = parked_turn
                        .resume(&mut port, standalone)
                        .ok()
                        .expect("the next grant resumes");
                    let seen = turn.with_world(|ev| eval(ev, "sp-live"));
                    turn.end(&mut port).ok().expect("O's host detaches");
                    (s1, s2, seen, port.grants())
                })
            });
            let other = scope.spawn(move || {
                let s1 = parked.recv_timeout(BOUND).expect("O parked");
                b.run(|state, home, port| {
                    let (grant, lend) = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("B is granted while O is parked");
                    let s2 = grant.epoch;
                    let mut turn = begin_turn(state, home, (grant, lend), port, standalone)
                        .ok()
                        .expect("B's grant begins");
                    let seen = turn.with_world(|ev| eval(ev, "(setq sp-live 50)"));
                    turn.end(port).ok().expect("B's host detaches");
                    b_done_tx.send(s2).expect("tell O");
                    (s1, s2, seen)
                })
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let (o_s1, s2, seen, grants) = owner.join().expect("O");
            let (b_s1, b_s2, b_seen) = other.join().expect("B");
            assert_eq!(o_s1, b_s1);
            assert_eq!(s2, b_s2);
            assert!(
                s2 > o_s1,
                "B's stop came after the one O parked in, and completed without O"
            );
            assert_eq!(grants.len(), 2);
            assert!(grants[1] > s2, "O resumes after B's stop: {grants:?}");
            assert_eq!((seen.as_str(), b_seen.as_str()), ("5", "50"));
        });
    });
}

/// C3 (E5.2 R6 on the product driver). The product keeper sends each ticket
/// to the owner it was cut for, so a refusal can only come from a broken
/// owner: the driver poisons (K7) and the refused ticket drops with the
/// stop. The owner side of R6, another owner's ticket coming back unopened
/// while the parked turn stays, is `serial_park_test`'s.
#[test]
fn l67a_c3_a_refused_ticket_poisons() {
    let end = with_poisoned_era("l67a-c3-r6", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        drop(inbox);
        std::thread::scope(|scope| {
            let refusing = scope.spawn(move || {
                let (_state, _home, mut raw, grants) = o.start_raw();
                let receipt = raw.publish();
                raw.request(receipt);
                let Ok(GrantMsg::Grant { ticket, .. }) = grants.recv_timeout(BOUND) else {
                    panic!("O is granted");
                };
                raw.port().refuse(ticket, ReceiveReason::WrongOwner);
                let told = matches!(grants.recv_timeout(BOUND), Ok(GrantMsg::Poisoned));
                drop(raw);
                told
            });
            let end = driver.run();
            (end, refusing.join().expect("O"))
        })
    });
    let (end, told) = end;
    assert_eq!(
        end,
        DriverEnd::Poisoned(Breach::Refused {
            owner: O,
            reason: ReceiveReason::WrongOwner,
        })
    );
    assert!(told, "O learns the era is poisoned");
}

/// D-9 (lead #13898). A Lisp signal ends only that turn, as GNU's
/// run_thread records it and keeps the world running (thread.c:818,
/// :753-758). The turn ends normally, nothing is poisoned, and the owner
/// queued behind is granted and completes.
#[test]
fn l67a_a_lisp_signal_ends_only_that_turn() {
    with_live_era("l67a-signal", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        let b = enroll_driver(era, &mut driver, &inbox, B);
        drop(inbox);
        let (begun_tx, begun_rx) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let signalling = scope.spawn(move || {
                o.run(|state, home, port| {
                    let granted = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("granted");
                    let mut turn = begin_turn(state, home, granted, port, standalone)
                        .ok()
                        .expect("begins");
                    // B requests only now, so it is queued behind O's turn.
                    begun_tx.send(()).expect("tell B");
                    let error = turn.with_world(|ev| eval(ev, "(signal 'error '(\"boom\"))"));
                    turn.end(port).ok().expect("the turn ends normally");
                    error
                })
            });
            let after = scope.spawn(move || {
                begun_rx.recv_timeout(BOUND).expect("O's turn began");
                b.run(|state, home, port| {
                    let mut turn = driver_turn(state, home, port, "(setq sp-live 34)");
                    let seen = turn.with_world(|ev| eval(ev, "sp-live"));
                    turn.end(port).ok().expect("the host detaches");
                    seen
                })
            });
            assert_eq!(driver.run(), DriverEnd::Drained, "nothing was poisoned");
            assert!(
                signalling.join().expect("O").starts_with("ERR"),
                "the signal escaped the form"
            );
            assert_eq!(after.join().expect("B"), "34", "the next owner ran");
        });
    });
}

/// D-4 (K7). O unwinds from a Rust panic inside its turn while it holds the
/// ticket. Its lend guard reports the lost ticket; the driver poisons the
/// era, and the other owner's request is answered `Poisoned`.
#[test]
fn l67a_an_owner_unwinding_mid_turn_poisons_and_wakes_the_rest() {
    let mut source = ready();
    source.lexenv = Value::string("l67a-unwind");
    let (_shell, start) = close(source).prepare_era().unwrap();
    let (tx, rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        let outcome = keeper_serve(start, |era| {
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o = enroll_driver(era, &mut driver, &inbox, O);
            let b = enroll_driver(era, &mut driver, &inbox, B);
            drop(inbox);
            let (begun_tx, begun_rx) = mpsc::channel::<()>();
            let (idle_tx, idle_rx) = mpsc::channel::<()>();
            std::thread::scope(|scope| {
                let unwinding = scope.spawn(move || {
                    let (mut state, home, mut port) = o.start();
                    // O asks only once B is NativeStopped and cannot hold O's
                    // stop open.
                    idle_rx.recv_timeout(BOUND).expect("B is idle");
                    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let mut turn =
                            driver_turn(&mut state, home, &mut port, "(setq sp-live 35)");
                        // B requests only once O holds the ticket.
                        begun_tx.send(()).expect("tell B");
                        turn.with_world(|_ev| panic!("an invariant break inside the turn"));
                    }));
                    assert!(caught.is_err(), "the turn unwound");
                    // The era is poisoned; the mutator is dropped, not retired.
                    drop(port.exit());
                });
                let queued = scope.spawn(move || {
                    let (_state, _home, mut port) = b.start();
                    // NativeStopped while it waits, so O's stop does not wait
                    // on it.
                    port.publish_idle().expect("B publishes");
                    idle_tx.send(()).expect("tell O");
                    begun_rx.recv_timeout(BOUND).expect("O holds the ticket");
                    let answer = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .map(|_granted| ());
                    drop(port.exit());
                    answer
                });
                let end = driver.run();
                unwinding.join().expect("O's thread");
                let answer = queued.join().expect("B's thread");
                tx.send((end, answer)).expect("send the outcome");
            });
        });
        drop(outcome);
    });
    let (end, answer) = rx.recv().expect("the keeper outcome");
    service.join().expect("keeper service thread");
    assert_eq!(
        end,
        DriverEnd::Poisoned(Breach::Abandoned {
            owner: O,
            cause: LendDrop::Unwound,
        })
    );
    assert_eq!(
        answer,
        Err(PortRefusal::Poisoned),
        "B learns the era is poisoned"
    );
}

const L: u64 = 7204;

/// State-gated bounded wait until every requester has exited
/// `ChannelPort::with_published_receipt` and dropped its `PublishingGuard`
/// (`publishing_owners == 0`).
///
/// Without this barrier before releasing a pending stop, a requester that has
/// already enqueued `KeeperMsg::Request` can still hold `publishing_owners > 0`
/// under host CPU saturation when the first owner in the batch finishes its
/// turn; `Driver::serve_owner` (`has_publishing_owners()`) then legitimately
/// ends the stop early and splits the batch across two stops.
fn wait_until_publishing_settled(publishing: &std::sync::atomic::AtomicUsize, context: &str) {
    let deadline = Instant::now() + BOUND;
    while publishing.load(Ordering::SeqCst) != 0 {
        assert!(
            Instant::now() < deadline,
            "{context}: publishing_owners did not settle to 0 within {BOUND:?} (still {})",
            publishing.load(Ordering::SeqCst)
        );
        std::thread::yield_now();
    }
}

/// D-10 (K8 r2). Running owner L has not met the stop A's request started.
/// Each bounded attempt comes back pending and leaves the request standing:
/// the keeper serves its inbox, so D's later request joins the same stop,
/// and once L stops both turns are lent in that one epoch. Nothing is
/// poisoned and nobody is told to retry.
#[test]
fn l67a_a_slow_owner_delays_the_stop_and_poisons_nothing() {
    with_live_era("l67a-slow", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let (notices_tx, notices) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx).observe_pending(
            Duration::from_millis(5),
            move |pending: &StopPending, queued| {
                let _ = notices_tx.send((pending.clone(), queued));
            },
        );
        let publishing = driver.publishing_owners_counter();
        let a = enroll_driver(era, &mut driver, &inbox, O);
        let d = enroll_driver(era, &mut driver, &inbox, B);
        let slow = era.register(L, 0).expect("register the slow owner");
        let slow_key = slow.key();
        let heap = era.heap_identity();
        drop(inbox);
        let (d_go_tx, d_go) = mpsc::channel::<()>();
        let (l_go_tx, l_go) = mpsc::channel::<()>();
        let (l_running_tx, l_running) = mpsc::channel::<()>();
        let (d_running_tx, d_running) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let lagging = scope.spawn(move || {
                let mut owner = activate(slow, heap, L);
                l_running_tx.send(()).expect("L runs");
                // Running and not polling until D's request is committed.
                l_go.recv_timeout(BOUND).expect("L may poll");
                let epoch = retry_native("L sees the stop", || owner.wait_request());
                retry_native("L stops", || owner.publish_native_owner(&[]).map(|_| ()));
                retry_native("L runs again", || owner.leave_native().map(|_| ()));
                retire(owner);
                epoch
            });
            l_running.recv_timeout(BOUND).expect("L is running");
            let first = scope.spawn(move || {
                a.run(|state, home, port| {
                    // D runs before A's request starts the stop, so D is a
                    // running member of it.
                    d_running.recv_timeout(BOUND).expect("D is running");
                    let (grant, lend) = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("A is granted");
                    let epoch = grant.epoch;
                    let mut turn = begin_turn(state, home, (grant, lend), port, standalone)
                        .ok()
                        .expect("A's grant begins");
                    let seen = turn.with_world(|ev| eval(ev, "(setq sp-live 41)"));
                    turn.end(port).ok().expect("A's host detaches");
                    (epoch, seen)
                })
            });
            let second = scope.spawn(move || {
                d.run(|state, home, port| {
                    d_running_tx.send(()).expect("D runs");
                    d_go.recv_timeout(BOUND).expect("D may request");
                    let (grant, lend) = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("D is granted");
                    let epoch = grant.epoch;
                    let mut turn = begin_turn(state, home, (grant, lend), port, standalone)
                        .ok()
                        .expect("D's grant begins");
                    let seen = turn.with_world(|ev| eval(ev, "(setq sp-live 42)"));
                    turn.end(port).ok().expect("D's host detaches");
                    (epoch, seen)
                })
            });
            let conductor = scope.spawn(move || {
                let mut first_pending = None;
                loop {
                    let (pending, queued) = notices
                        .recv_timeout(BOUND)
                        .expect("a pending stop attempt is reported");
                    if queued == 1 && first_pending.is_none() {
                        first_pending = Some(pending);
                        d_go_tx.send(()).expect("tell D");
                    } else if queued == 2 {
                        wait_until_publishing_settled(&publishing, "l67a-slow before releasing L");
                        l_go_tx.send(()).expect("tell L");
                        return (first_pending, pending);
                    }
                }
            });
            let end = driver.run();
            let (first_pending, both_queued) = conductor.join().expect("the conductor");
            let slow_epoch = lagging.join().expect("L");
            let (a_epoch, a_seen) = first.join().expect("A");
            let (d_epoch, d_seen) = second.join().expect("D");
            assert_eq!(end, DriverEnd::Drained, "nothing is poisoned");
            let first_pending = first_pending.expect("A's request waits on a pending stop");
            assert_eq!(
                first_pending.epoch(),
                Some(slow_epoch),
                "the pending stop is the one L later meets"
            );
            assert!(
                first_pending.waiting_on().contains(&slow_key),
                "the keeper names L: {first_pending:?}"
            );
            assert_eq!(
                both_queued.waiting_on(),
                &[slow_key],
                "D's request is committed while the stop waits on L only"
            );
            assert_eq!(a_epoch, slow_epoch, "A is lent in the standing stop");
            assert_eq!(d_epoch, slow_epoch, "D joins that same stop");
            assert_eq!((a_seen.as_str(), d_seen.as_str()), ("41", "42"));
        });
    });
}

const C: u64 = 7205;

/// A grant record: which owner, in which stop.
type Order = std::sync::Mutex<Vec<(u64, NonZeroU64)>>;

impl<'era> DriverKit<'era> {
    /// The owner's dormant Context, its activated mutator and its two
    /// channels, for a row that speaks the driver's protocol by hand.
    fn start_raw(self) -> (State, SerialHome, RawOwner<'era>, mpsc::Receiver<GrantMsg>) {
        let state = dormant_state(self.home.owner);
        let raw = RawOwner {
            owner: self.home.owner,
            mutator: activate(self.permit, self.home.heap, self.home.owner),
            inbox: self.inbox,
        };
        (state, self.home, raw, self.grants)
    }
}

/// An owner driven by hand, for what a ChannelPort never sends: a stale
/// receipt, an exit while lent, a request from an owner whose grant
/// channel is closed.
struct RawOwner<'era> {
    owner: u64,
    mutator: Mutator<'era>,
    inbox: mpsc::Sender<KeeperMsg>,
}

impl RawOwner<'_> {
    fn publish(&mut self) -> PublishedOwner {
        retry_native("publish", || self.mutator.publish_native_owner(&[]))
    }

    fn leave(&mut self) {
        retry_native("leave native", || self.mutator.leave_native().map(|_| ()));
    }

    fn request(&self, receipt: PublishedOwner) {
        self.inbox
            .send(KeeperMsg::Request {
                owner: self.owner,
                receipt,
            })
            .expect("the keeper is serving");
    }

    fn port(&self) -> RawPort {
        RawPort {
            owner: self.owner,
            inbox: self.inbox.clone(),
        }
    }
}

/// The port a raw owner's granted turn ends through.
struct RawPort {
    owner: u64,
    inbox: mpsc::Sender<KeeperMsg>,
}

impl KeeperPort for RawPort {
    type LendGuard = ();
    type CollectReply = CollectReply;

    fn give_back(&mut self, returned: ReturnedSerialTicket) {
        self.inbox
            .send(KeeperMsg::GiveBack {
                owner: self.owner,
                returned,
                end: IntervalEnd::Done,
            })
            .expect("the keeper takes the ticket back");
    }

    fn give_back_to_collect(&mut self, returned: ReturnedSerialTicket, reply: CollectReply) {
        self.inbox
            .send(KeeperMsg::GiveBack {
                owner: self.owner,
                returned,
                end: IntervalEnd::Collect { reply },
            })
            .expect("the keeper takes the ticket back");
    }

    fn request_turn_rootless(
        &mut self,
        _witness: &RootlessTurnWitness,
    ) -> Result<(Grant, ()), PortRefusal> {
        panic!("a raw owner requests by hand")
    }

    fn refuse(&mut self, ticket: StoppedSerialTicket, reason: ReceiveReason) {
        let _ = self.inbox.send(KeeperMsg::Refuse {
            owner: self.owner,
            ticket,
            reason,
        });
    }
}

/// Run FORM in the turn GRANT lends and hand the ticket back.
fn raw_turn(state: &mut State, home: SerialHome, port: &mut RawPort, grant: Grant, form: &str) {
    let mut turn = begin_turn(state, home, (grant, ()), port, standalone)
        .ok()
        .expect("the raw grant begins");
    turn.with_world(|ev| eval(ev, form));
    turn.end(port).ok().expect("the host detaches");
}

/// A running owner that does not poll until GO, then stops for the standing
/// stop, runs again and retires. Returns the epoch it stopped in.
fn lagging_owner(
    permit: MutatorPermit<'_>,
    heap: neovm_value::tagged::gc::HeapIdentity,
    owner: u64,
    running: mpsc::Sender<()>,
    go: mpsc::Receiver<()>,
) -> NonZeroU64 {
    let mut mutator = activate(permit, heap, owner);
    running.send(()).expect("the slow owner runs");
    go.recv_timeout(BOUND).expect("the slow owner may poll");
    let epoch = retry_native("see the stop", || mutator.wait_request());
    retry_native("stop", || mutator.publish_native_owner(&[]).map(|_| ()));
    retry_native("run again", || mutator.leave_native().map(|_| ()));
    retire(mutator);
    epoch
}

/// Report running, wait for GO, request on the product port, record the
/// grant in ORDER, run FORM, end, and exit.
fn requester<'era>(
    kit: DriverKit<'era>,
    running: mpsc::Sender<()>,
    go: mpsc::Receiver<()>,
    order: &Order,
    form: &str,
) {
    kit.run(|state, home, port| {
        running.send(()).expect("the requester runs");
        go.recv_timeout(BOUND).expect("the requester may ask");
        let (grant, lend) = port
            .request_turn_rootless(&RootlessTurnWitness::for_test())
            .ok()
            .expect("the request is granted");
        order.lock().expect("order").push((home.owner, grant.epoch));
        let mut turn = begin_turn(state, home, (grant, lend), port, standalone)
            .ok()
            .expect("the grant begins");
        turn.with_world(|ev| eval(ev, form));
        turn.end(port).ok().expect("the host detaches");
    });
}

/// D-1 + K4 (lead #13966 C2). O, B and C are committed in that order while
/// the stop waits on L, and are lent in that order in one stop. L's own
/// request reaches the keeper's inbox only after that stop is taken: it is
/// outside the stop's snapshot and is lent in the next stop.
#[test]
fn l67a_driver_serves_its_snapshot_in_order_and_a_later_request_next_stop() {
    with_live_era("l67a-fifo", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let (relay_tx, relay_rx) = mpsc::channel::<KeeperMsg>();
        let (notices_tx, notices) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let mut held = false;
        let mut driver = Driver::new(era, inbox_rx).observe_pending(
            Duration::from_millis(5),
            move |_pending: &StopPending, queued| {
                let _ = notices_tx.send(queued);
                // Once the three are committed, hold the keeper here until
                // L's request is in its inbox.
                if queued == 3 && !held {
                    held = true;
                    release_rx
                        .recv_timeout(BOUND)
                        .expect("L's request is through");
                }
            },
        );
        let publishing = driver.publishing_owners_counter();
        let kits = [O, B, C, L].map(|owner| enroll_driver(era, &mut driver, &relay_tx, owner));
        drop(relay_tx);
        let order = Order::default();
        let (running_tx, running) = mpsc::channel::<()>();
        let (go, gates): (Vec<_>, Vec<_>) = (0..4).map(|_| mpsc::channel::<()>()).unzip();
        let (relayed_tx, relayed) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            // Forward every message in order; say when L's request is through.
            scope.spawn(move || {
                for message in relay_rx {
                    let from_l = matches!(message, KeeperMsg::Request { owner: L, .. });
                    if inbox.send(message).is_err() {
                        break;
                    }
                    if from_l {
                        let _ = relayed_tx.send(());
                    }
                }
            });
            let order = &order;
            for ((kit, gate), form) in kits.into_iter().zip(gates).zip([
                "(setq sp-live 51)",
                "(setq sp-live 52)",
                "(setq sp-live 53)",
                "(setq sp-live 54)",
            ]) {
                let running = running_tx.clone();
                scope.spawn(move || requester(kit, running, gate, order, form));
            }
            drop(running_tx);
            scope.spawn(move || {
                for _ in 0..4 {
                    running.recv_timeout(BOUND).expect("every owner runs");
                }
                go[0].send(()).expect("O asks");
                let mut next = 1;
                while next < 4 {
                    let queued = notices.recv_timeout(BOUND).expect("a pending attempt");
                    if queued == next {
                        go[next].send(()).expect("the next owner asks");
                        next += 1;
                    }
                }
                relayed.recv_timeout(BOUND).expect("L's request is relayed");
                wait_until_publishing_settled(&publishing, "l67a-fifo before releasing stop 1");
                release_tx.send(()).expect("release the keeper");
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
        });
        let order = order.into_inner().expect("order");
        let owners: Vec<u64> = order.iter().map(|(owner, _)| *owner).collect();
        assert_eq!(owners, [O, B, C, L], "ring order is grant order");
        let first = order[0].1;
        assert!(
            order[..3].iter().all(|(_, epoch)| *epoch == first),
            "O, B and C share one stop: {order:?}"
        );
        assert!(order[3].1 > first, "L waits for the next stop: {order:?}");
    });
}

/// D-3. A's queued receipt is stale when its stop comes: the keeper sends A
/// back to publish, retires its entry and lends nothing more in that stop,
/// so B, queued behind it, is not skipped ahead. B is lent in the next
/// stop, and A's fresh request after it.
#[test]
fn l67a_an_unready_head_is_sent_back_without_skipping_the_ring() {
    with_live_era("l67a-unready", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let (notices_tx, notices) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx).observe_pending(
            Duration::from_millis(5),
            move |_pending: &StopPending, queued| {
                let _ = notices_tx.send(queued);
            },
        );
        let a = enroll_driver(era, &mut driver, &inbox, O);
        let b = enroll_driver(era, &mut driver, &inbox, B);
        let slow = era.register(L, 0).expect("register the slow owner");
        let heap = era.heap_identity();
        drop(inbox);
        let order = Order::default();
        let (running_tx, running) = mpsc::channel::<()>();
        let (b_go_tx, b_go) = mpsc::channel::<()>();
        let (l_go_tx, l_go) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let l_running = running_tx.clone();
            let lagging = scope.spawn(move || lagging_owner(slow, heap, L, l_running, l_go));
            let b_running = running_tx.clone();
            let order = &order;
            scope.spawn(move || requester(b, b_running, b_go, order, "(setq sp-live 62)"));
            drop(running_tx);
            let first = scope.spawn(move || {
                for _ in 0..2 {
                    running.recv_timeout(BOUND).expect("B and L run");
                }
                let (mut state, home, mut raw, grants) = a.start_raw();
                // A requests under a receipt it then replaces.
                let stale = raw.publish();
                raw.leave();
                let fresh = raw.publish();
                raw.request(stale);
                let sent_back = matches!(grants.recv_timeout(BOUND), Ok(GrantMsg::Republish));
                let (_, generation, _) = fresh.serial_facts();
                raw.request(fresh);
                let Ok(GrantMsg::Grant { ticket, epoch }) = grants.recv_timeout(BOUND) else {
                    panic!("A's fresh request is granted");
                };
                order.lock().expect("order").push((O, epoch));
                let mut port = raw.port();
                raw_turn(
                    &mut state,
                    home,
                    &mut port,
                    Grant {
                        ticket,
                        generation,
                        epoch,
                    },
                    "(setq sp-live 61)",
                );
                raw.inbox
                    .send(KeeperMsg::Exit { owner: O })
                    .expect("A exits");
                retire(raw.mutator);
                sent_back
            });
            scope.spawn(move || {
                let mut b_asked = false;
                loop {
                    let queued = notices.recv_timeout(BOUND).expect("a pending attempt");
                    if queued == 1 && !b_asked {
                        b_asked = true;
                        b_go_tx.send(()).expect("B asks");
                    } else if queued == 2 {
                        l_go_tx.send(()).expect("L polls");
                        return;
                    }
                }
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let stop_one = lagging.join().expect("L");
            assert!(first.join().expect("A"), "A is told to publish again");
            let order = order.lock().expect("order").clone();
            let owners: Vec<u64> = order.iter().map(|(owner, _)| *owner).collect();
            assert_eq!(owners, [B, O], "B keeps its place ahead of A's new request");
            assert!(
                order[0].1 > stop_one,
                "B is not lent in the stop that sent A back: {order:?}, {stop_one}"
            );
            assert!(order[1].1 >= order[0].1, "{order:?}");
        });
    });
}

/// D-6 (queued). A requests and exits before its stop is taken: the keeper
/// cancels the request once, the stop lends nothing, and A's grant channel
/// closes with nothing sent.
#[test]
fn l67a_an_exit_while_queued_cancels_the_request() {
    with_live_era("l67a-exit-queued", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let (notices_tx, notices) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx).observe_pending(
            Duration::from_millis(5),
            move |_pending: &StopPending, queued| {
                let _ = notices_tx.send(queued);
            },
        );
        let a = enroll_driver(era, &mut driver, &inbox, O);
        let slow = era.register(L, 0).expect("register the slow owner");
        let heap = era.heap_identity();
        drop(inbox);
        let (running_tx, running) = mpsc::channel::<()>();
        let (exit_tx, exit_rx) = mpsc::channel::<()>();
        let (l_go_tx, l_go) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            scope.spawn(move || lagging_owner(slow, heap, L, running_tx, l_go));
            let queued_owner = scope.spawn(move || {
                running.recv_timeout(BOUND).expect("L runs");
                let (_state, _home, mut raw, grants) = a.start_raw();
                let receipt = raw.publish();
                raw.request(receipt);
                exit_rx.recv_timeout(BOUND).expect("A may exit");
                raw.inbox
                    .send(KeeperMsg::Exit { owner: O })
                    .expect("A exits");
                let RawOwner { mutator, inbox, .. } = raw;
                drop(inbox);
                retire(mutator);
                matches!(
                    grants.recv_timeout(BOUND),
                    Err(mpsc::RecvTimeoutError::Disconnected)
                )
            });
            scope.spawn(move || {
                let mut exited = false;
                loop {
                    let queued = notices.recv_timeout(BOUND).expect("a pending attempt");
                    if queued == 1 && !exited {
                        exited = true;
                        exit_tx.send(()).expect("tell A");
                    } else if queued == 0 && exited {
                        l_go_tx.send(()).expect("L polls");
                        return;
                    }
                }
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            assert!(
                queued_owner.join().expect("A"),
                "A's channel closed with nothing sent"
            );
        });
    });
}

/// D-6 (lent). An exit while the owner holds the ticket is a protocol
/// break: the ticket is lost, so the keeper poisons.
#[test]
fn l67a_an_exit_while_lent_poisons() {
    let (end, told) = with_poisoned_era("l67a-exit-lent", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let a = enroll_driver(era, &mut driver, &inbox, O);
        drop(inbox);
        std::thread::scope(|scope| {
            let lent = scope.spawn(move || {
                let (_state, _home, mut raw, grants) = a.start_raw();
                let receipt = raw.publish();
                raw.request(receipt);
                let Ok(GrantMsg::Grant { ticket, .. }) = grants.recv_timeout(BOUND) else {
                    panic!("A is granted");
                };
                raw.inbox
                    .send(KeeperMsg::Exit { owner: O })
                    .expect("A exits holding the ticket");
                let told = matches!(grants.recv_timeout(BOUND), Ok(GrantMsg::Poisoned));
                drop(ticket);
                drop(raw);
                told
            });
            let end = driver.run();
            (end, lent.join().expect("A"))
        })
    });
    assert_eq!(
        end,
        DriverEnd::Poisoned(Breach::Unexpected {
            owner: O,
            message: "an exit while its ticket is out",
        })
    );
    assert!(told, "A learns the era is poisoned");
}

/// LOW-3 (lead #13966). A's grant channel is closed when its ticket is cut:
/// the grant bounces, the ticket is lost, and the keeper poisons instead of
/// waiting for a ticket that cannot come back.
#[test]
fn l67a_a_grant_to_a_gone_owner_poisons_without_waiting() {
    let end = with_poisoned_era("l67a-gone", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let a = enroll_driver(era, &mut driver, &inbox, O);
        drop(inbox);
        let (done_tx, done) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let (_state, _home, mut raw, grants) = a.start_raw();
                drop(grants);
                let receipt = raw.publish();
                raw.request(receipt);
                let RawOwner { mutator, inbox, .. } = raw;
                // No sender is left, so the old keeper would read a
                // disconnect rather than hang.
                drop(inbox);
                done.recv_timeout(BOUND).expect("the keeper is done");
                drop(mutator);
            });
            let end = driver.run();
            done_tx.send(()).expect("tell A");
            end
        })
    });
    assert_eq!(end, DriverEnd::Poisoned(Breach::Unreachable { owner: O }));
}

/// L9 (lead #14072 nit). The keeper thread panics while O's request is
/// outstanding. The unwind drops the driver and with it O's grant sender, so
/// `request_turn` reads the disconnect as Poisoned instead of waiting on a
/// keeper that is gone. O asks through a relay the keeper reads, so the
/// panic comes only once O has asked. The Loom row L9 drops the driver as
/// this unwind does: a panic cannot unwind inside a Loom model, whose
/// threads are coroutines on one OS thread, because the unwind would switch
/// coroutines with that OS thread's panic count set.
#[test]
fn l67a_a_keeper_panic_answers_the_waiting_owner_poisoned() {
    const PANIC: &str = "the keeper panics with O's request outstanding";
    let (unwound, answer) = with_poisoned_era("l67a-keeper-panic", |era| {
        let (_inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let (relay, relayed) = mpsc::channel();
        let o = enroll_driver(era, &mut driver, &relay, O);
        drop(relay);
        std::thread::scope(|scope| {
            let waiting = scope.spawn(move || {
                let (_state, _home, mut port) = o.start();
                let answer = port
                    .request_turn_rootless(&RootlessTurnWitness::for_test())
                    .map(|_granted| ());
                // The era is poisoned; the mutator is dropped, not retired.
                drop(port.exit());
                answer
            });
            let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _driver = driver;
                // Dropped before the driver, so the era is poisoned before
                // O wakes.
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let asked = relayed.recv_timeout(BOUND);
                assert!(
                    matches!(asked, Ok(KeeperMsg::Request { owner: O, .. })),
                    "O asks before the keeper panics"
                );
                panic!("{PANIC}");
            }));
            let unwound = unwound
                .expect_err("the keeper unwound")
                .downcast_ref::<String>()
                .cloned();
            (unwound, waiting.join().expect("O"))
        })
    });
    assert_eq!(unwound.as_deref(), Some(PANIC), "the keeper's own panic");
    assert_eq!(
        answer,
        Err(PortRefusal::Poisoned),
        "O learns the keeper is gone"
    );
}

/// Lead #14009 nit. The keeper owns a running mutator, so its stop refuses
/// `Busy` with the gate free: it waits on itself, and no retry can help. The
/// driver ends that as `SelfWait` after one contention bound, instead of
/// warning about a held gate forever, and the queued owner reads Poisoned.
#[test]
fn l67a_a_keeper_waiting_on_itself_ends_as_a_self_wait() {
    let (end, answer) = with_poisoned_era("l67a-self-wait", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx).contention_bound(Duration::from_millis(50));
        let a = enroll_driver(era, &mut driver, &inbox, O);
        drop(inbox);
        // The keeper's own running member: a frozen owner the stop waits for
        // on the keeper's own thread.
        let own = activate(
            era.register(L, 0).expect("register the keeper's own owner"),
            era.heap_identity(),
            L,
        );
        std::thread::scope(|scope| {
            let queued = scope.spawn(move || {
                let (_state, _home, mut port) = a.start();
                let answer = port
                    .request_turn_rootless(&RootlessTurnWitness::for_test())
                    .map(|_granted| ());
                drop(port.exit());
                answer
            });
            let end = driver.run();
            let answer = queued.join().expect("A");
            drop(own);
            (end, answer)
        })
    });
    assert_eq!(end, DriverEnd::Poisoned(Breach::SelfWait));
    assert_eq!(
        answer,
        Err(PortRefusal::Poisoned),
        "A learns the era is poisoned"
    );
}

/// Lead #14025 nit. Only a superseded receipt (`Generation`) is sent back
/// to publish. A's receipt is from a publication it has since left: it ran
/// again and then acknowledged the stop as a running owner, so it holds no
/// native publication. The head's check refuses `Publication`, and that is a
/// breach, not a Republish.
#[test]
fn l67a_a_receipt_from_an_owner_no_longer_native_is_a_breach() {
    let (end, told) = with_poisoned_era("l67a-publication", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let a = enroll_driver(era, &mut driver, &inbox, O);
        drop(inbox);
        std::thread::scope(|scope| {
            let owner = scope.spawn(move || {
                let (_state, _home, mut raw, grants) = a.start_raw();
                let receipt = raw.publish();
                raw.leave();
                raw.request(receipt);
                let epoch = retry_native("A sees the stop", || raw.mutator.wait_request());
                retry_native("A stops", || raw.mutator.acknowledge(epoch, &[]));
                let told = matches!(grants.recv_timeout(BOUND), Ok(GrantMsg::Poisoned));
                drop(raw);
                told
            });
            let end = driver.run();
            (end, owner.join().expect("A"))
        })
    });
    assert_eq!(
        end,
        DriverEnd::Poisoned(Breach::Rendezvous(RendezvousError::Publication))
    );
    assert!(told, "A learns the era is poisoned");
}

use super::super::keeper_driver::GroupPort;
use super::super::world_turn::WorldReturned;

/// A running owner the Baton-group rows watch.
const R: u64 = 7206;

/// Enroll the Baton group with the driver; its port crosses to the runner.
fn enroll_group(driver: &mut Driver<'_, '_, '_>, inbox: &mpsc::Sender<KeeperMsg>) -> GroupPort {
    GroupPort::new(inbox.clone(), driver.enroll_group())
}

/// L6.7b b3. The Baton group and an owner are both lent through the
/// keeper's own stops, each in ring order. The group asks while O holds its
/// ticket, so its request is committed after the stop began and is served
/// in the next stop (K4). Both leave and the driver drains.
#[test]
fn l67b_the_group_and_an_owner_take_turns_in_ring_order() {
    with_live_era("l67b-alternate", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        let mut group = enroll_group(&mut driver, &inbox);
        drop(inbox);
        let (holding_tx, holding) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let owner = scope.spawn(move || {
                o.run(|state, home, port| {
                    let (grant, lend) = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("O is granted");
                    let epoch = grant.epoch;
                    let mut turn = begin_turn(state, home, (grant, lend), port, standalone)
                        .ok()
                        .expect("O's grant begins");
                    holding_tx.send(()).expect("tell the group");
                    let seen = turn.with_world(|ev| eval(ev, "(setq sp-live 51)"));
                    turn.end(port).ok().expect("O's host detaches");
                    (epoch, seen)
                })
            });
            let runner = scope.spawn(move || {
                holding.recv_timeout(BOUND).expect("O holds its ticket");
                let (turn, epoch, lend) = group
                    .request_world()
                    .ok()
                    .expect("the group is lent the World");
                let cut = turn.identity();
                group.give_back(lend, WorldReturned::from_end(turn));
                group.exit();
                (epoch, cut)
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let (owner_epoch, seen) = owner.join().expect("O");
            let (group_epoch, cut) = runner.join().expect("the group");
            assert_eq!(seen, "51");
            assert_eq!(
                cut.epoch, group_epoch,
                "the turn names the stop it was cut in"
            );
            assert_eq!(cut.heap, era.heap_identity());
            assert!(
                group_epoch > owner_epoch,
                "the group, committed during O's lend, is served in a later stop \
                 ({owner_epoch} then {group_epoch})"
            );
        });
    });
}

/// L6.7b b3 exclusion (K3). While the group holds the World, the keeper
/// holds its stop, so a running parallel owner makes no progress. Its
/// counter advances before the group asks and again after the turn comes
/// back, so the probe can see progress. No time window is sampled (lead
/// #14111): while the World is out, R must be parked in the World's own stop
/// from its ack on, and still parked there when the group gives the World
/// back, with its counter unmoved.
#[test]
fn l67b_no_parallel_owner_runs_while_the_group_holds_the_world() {
    with_live_era("l67b-exclusion", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let peer = era.register(R, 0).expect("register the running owner");
        let heap = era.heap_identity();
        let mut group = enroll_group(&mut driver, &inbox);
        drop(inbox);
        let progress = AtomicU64::new(0);
        let done = AtomicBool::new(false);
        let parked = AtomicU64::new(0);
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let (progress, done, parked) = (&progress, &done, &parked);
            scope.spawn(move || {
                run_peer_reporting(activate(peer, heap, R), progress, done, Some(parked))
            });
            let runner = scope.spawn(move || {
                let advanced = |from: u64| {
                    let start = Instant::now();
                    while progress.load(Ordering::Acquire) <= from {
                        assert!(start.elapsed() < BOUND, "the running owner advances");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                };
                advanced(0);
                let (turn, epoch, lend) = group
                    .request_world()
                    .ok()
                    .expect("the group is lent the World");
                // R acked this stop before the World was lent; wait only for
                // its own store after the ack.
                let start = Instant::now();
                while parked.load(Ordering::Acquire) != epoch.get() {
                    assert!(
                        start.elapsed() < BOUND,
                        "R is parked in the World's stop: {}",
                        parked.load(Ordering::Acquire)
                    );
                    std::thread::yield_now();
                }
                let before = progress.load(Ordering::Acquire);
                let during = progress.load(Ordering::Acquire);
                assert_eq!(
                    parked.load(Ordering::Acquire),
                    epoch.get(),
                    "R is still parked when the World goes back"
                );
                group.give_back(lend, WorldReturned::from_end(turn));
                advanced(during);
                done.store(true, Ordering::Release);
                group.exit();
                (before, during)
            });
            let end = driver.run();
            let (before, during) = runner.join().expect("the group");
            // The exclusion first: a stop taken without the owner's ack (the
            // red mutation) also ends refused, and that end must not mask it.
            assert_eq!(
                before, during,
                "no parallel owner ran while the group held the World"
            );
            assert_eq!(end, DriverEnd::Drained);
        });
    });
}

/// L6.7b b4.1 (QB2). The group and O are both committed before the stop,
/// group first, so O waits behind the group's interval. The keeper lends
/// the World with the group's waiter word raised, and the group reads it
/// with one Acquire load, as a Green switch point will. The World coming
/// back lowers it, so the group's next interval, with nobody behind it,
/// starts lowered. (No owner can ask during the interval itself: the keeper
/// holds the stop. Loom L14 covers a request that arrives late.)
#[test]
fn l67b_a_waiting_owner_raises_the_group_waiter_word() {
    with_live_era("l67b-waiter", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        let mut group = enroll_group(&mut driver, &inbox);
        drop(inbox);
        // Both requests are in the inbox before the keeper runs, group first.
        group.request().ok().expect("the group asks");
        let (requested_tx, requested) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let owner = scope.spawn(move || {
                let (mut state, home, mut raw, grants) = o.start_raw();
                let receipt = raw.publish();
                let (_, generation, _) = receipt.serial_facts();
                raw.request(receipt);
                requested_tx.send(()).expect("O asked");
                let Ok(GrantMsg::Grant { ticket, epoch }) = grants.recv_timeout(BOUND) else {
                    panic!("O is granted after the group");
                };
                let mut port = raw.port();
                let grant = Grant {
                    ticket,
                    generation,
                    epoch,
                };
                raw_turn(&mut state, home, &mut port, grant, "(setq sp-live 41)");
                raw.inbox
                    .send(KeeperMsg::Exit { owner: O })
                    .expect("O exits");
                retire(raw.mutator);
            });
            requested.recv_timeout(BOUND).expect("O's request is in");
            let runner = scope.spawn(move || {
                let (turn, _epoch, lend) = group
                    .await_world()
                    .ok()
                    .expect("the group is lent the World");
                let behind = group.ring_waiter();
                group.give_back(lend, WorldReturned::from_end(turn));
                let (turn, _epoch, lend) = group
                    .request_world()
                    .ok()
                    .expect("the group is lent the World again");
                let alone = group.ring_waiter();
                group.give_back(lend, WorldReturned::from_end(turn));
                group.exit();
                (behind, alone)
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            owner.join().expect("O");
            let (behind, alone) = runner.join().expect("the group");
            assert!(
                behind,
                "an owner waiting behind the group raises its waiter word"
            );
            assert!(!alone, "an interval nobody waits behind starts lowered");
        });
    });
}

/// L6.7b b4 (lead #14147 QD2). The group's deadlock query is conservative:
/// it answers "idle" only when the keeper is between stops with no live
/// parallel owner and nothing queued. A live owner, which could wake a Baton
/// waiter in its next serial turn, answers "not idle", and so does a queued
/// request.
#[test]
fn l67b_the_deadlock_query_answers_idle_only_with_no_live_owner() {
    with_live_era("l67b-idle", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        let mut group = enroll_group(&mut driver, &inbox);
        drop(inbox);
        let (live_tx, live) = mpsc::channel::<()>();
        let (exit_tx, exit) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            scope.spawn(move || {
                o.run(|_state, _home, _port| {
                    live_tx.send(()).expect("O is live");
                    exit.recv_timeout(BOUND).expect("the group asked");
                })
            });
            let runner = scope.spawn(move || {
                live.recv_timeout(BOUND).expect("O is live");
                let with_owner = group
                    .idle_for_deadlock(BOUND)
                    .ok()
                    .expect("the keeper answers");
                exit_tx.send(()).expect("let O exit");
                // O's exit reaches the keeper before a later query only if
                // the keeper has read it, so ask until it has (bounded).
                let start = Instant::now();
                let alone = loop {
                    let idle = group
                        .idle_for_deadlock(BOUND)
                        .ok()
                        .expect("the keeper answers");
                    if idle || start.elapsed() >= BOUND {
                        break idle;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                };
                group.request().ok().expect("the group asks");
                let queued = group
                    .idle_for_deadlock(BOUND)
                    .ok()
                    .expect("the keeper answers");
                let (turn, _epoch, lend) = group
                    .await_world()
                    .ok()
                    .expect("the group is lent the World");
                group.give_back(lend, WorldReturned::from_end(turn));
                group.exit();
                (with_owner, alone, queued)
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let (with_owner, alone, queued) = runner.join().expect("the group");
            assert!(
                !with_owner,
                "a live parallel owner can wake a Baton waiter: not idle"
            );
            assert!(alone, "no owner and nothing queued: idle");
            assert!(!queued, "a queued request is not idle");
        });
    });
}

/// Lead #14206 nit 1. The deadlock query answers "not idle" while any turn
/// is out: while the group holds the World, and while an owner holds its
/// ticket. Neither is a moment at which nothing could wake a Baton waiter.
#[test]
fn l67b_the_deadlock_query_is_false_while_any_turn_is_out() {
    with_live_era("l67b-idle-out", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        let mut group = enroll_group(&mut driver, &inbox);
        drop(inbox);
        let (start_tx, start) = mpsc::channel::<()>();
        let (holding_tx, holding) = mpsc::channel::<()>();
        let (end_tx, end) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            scope.spawn(move || {
                start
                    .recv_timeout(BOUND)
                    .expect("the group's interval is over");
                o.run(|state, home, port| {
                    let turn = driver_turn(state, home, port, "(setq sp-live 43)");
                    holding_tx.send(()).expect("O holds its ticket");
                    end.recv_timeout(BOUND).expect("the group asked");
                    turn.end(port).ok().expect("the host detaches");
                })
            });
            let runner = scope.spawn(move || {
                let (turn, _epoch, lend) = group
                    .request_world()
                    .ok()
                    .expect("the group is lent the World");
                let world_out = group
                    .idle_for_deadlock(BOUND)
                    .ok()
                    .expect("the keeper answers");
                group.give_back(lend, WorldReturned::from_end(turn));
                start_tx.send(()).expect("let O ask");
                holding.recv_timeout(BOUND).expect("O holds its ticket");
                let ticket_out = group
                    .idle_for_deadlock(BOUND)
                    .ok()
                    .expect("the keeper answers");
                end_tx.send(()).expect("let O end");
                group.exit();
                (world_out, ticket_out)
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let (world_out, ticket_out) = runner.join().expect("the group");
            assert!(!world_out, "the group holding the World is not idle");
            assert!(!ticket_out, "an owner holding its ticket is not idle");
        });
    });
}

/// Lead #14206 nits 1 and 2. A queued collection answers "not idle" between
/// stops. A collection asked while the group holds the World raises the
/// group's waiter word, so the group ends its interval for it.
#[test]
fn l67b_a_collection_blocks_idle_and_raises_the_waiter_word() {
    with_live_era("l67b-collect-waiter", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let mut group = enroll_group(&mut driver, &inbox);
        // Both are in the inbox before the keeper runs: the query is read
        // with the collection queued and no stop taken yet.
        inbox
            .send(KeeperMsg::Collect { reply: None })
            .expect("ask for a collection");
        let (reply, answer) = mpsc::sync_channel(1);
        inbox
            .send(KeeperMsg::IdleQuery { reply })
            .expect("ask the keeper");
        let asker = inbox.clone();
        drop(inbox);
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let runner = scope.spawn(move || {
                let queued = answer.recv_timeout(BOUND).expect("the keeper answers");
                let (turn, _epoch, lend) = group
                    .request_world()
                    .ok()
                    .expect("the group is lent the World");
                let before = group.ring_waiter();
                asker
                    .send(KeeperMsg::Collect { reply: None })
                    .expect("ask for a collection during the World");
                drop(asker);
                let start = Instant::now();
                while !group.ring_waiter() {
                    assert!(
                        start.elapsed() < BOUND,
                        "a collection asked during the World raises the waiter word"
                    );
                    std::thread::yield_now();
                }
                group.give_back(lend, WorldReturned::from_end(turn));
                group.exit();
                (queued, before)
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let (queued, before) = runner.join().expect("the group");
            assert_eq!(
                queued,
                crate::emacs_core::eval::parallel_entry::driver_core::IdleStatus::Busy,
                "a queued collection is not idle"
            );
            assert!(!before, "nothing waited when the World was lent");
        });
    });
}

/// L6.7b b3 (K7 for the group). A Baton thread unwinds while the group
/// holds the World. The guard reports the lost turn, the driver poisons the
/// era, and an owner's request is answered `Poisoned`.
#[test]
fn l67b_a_panic_in_a_group_interval_poisons() {
    let (end, answer) = with_poisoned_era("l67b-unwind", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let b = enroll_driver(era, &mut driver, &inbox, B);
        let mut group = enroll_group(&mut driver, &inbox);
        drop(inbox);
        let (idle_tx, idle_rx) = mpsc::channel::<()>();
        let (holding_tx, holding_rx) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let unwinding = scope.spawn(move || {
                // The group asks only once B is NativeStopped and cannot
                // hold the group's stop open.
                idle_rx.recv_timeout(BOUND).expect("B is idle");
                let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let (_turn, _epoch, _lend) = group
                        .request_world()
                        .ok()
                        .expect("the group is lent the World");
                    holding_tx.send(()).expect("tell B");
                    panic!("an invariant break inside the group's interval");
                }));
                assert!(caught.is_err(), "the interval unwound");
                group.exit();
            });
            let queued = scope.spawn(move || {
                let (_state, _home, mut port) = b.start();
                port.publish_idle().expect("B publishes");
                idle_tx.send(()).expect("tell the group");
                holding_rx
                    .recv_timeout(BOUND)
                    .expect("the group holds the World");
                let answer = port
                    .request_turn_rootless(&RootlessTurnWitness::for_test())
                    .map(|_granted| ());
                drop(port.exit());
                answer
            });
            let end = driver.run();
            unwinding.join().expect("the group's thread");
            let answer = queued.join().expect("B's thread");
            (end, answer)
        })
    });
    assert_eq!(
        end,
        DriverEnd::Poisoned(Breach::GroupAbandoned {
            cause: LendDrop::Unwound,
        })
    );
    assert_eq!(
        answer,
        Err(PortRefusal::Poisoned),
        "B learns the era is poisoned"
    );
}

fn stop_retrying<'k>(era: &'k KeeperEra<'_, '_>) -> AllStopped<'k> {
    let mut stopped = retry_native("stop", || era.stop());
    retry_native("control trace", || stopped.trace(|_stopped, _proof| Ok(())));
    stopped
}

fn complete_retrying(label: &str, mut result: Result<(), AllStoppedFailure<'_>>) {
    let start = Instant::now();
    loop {
        match result {
            Ok(()) => return,
            Err(failure) if failure.reason == RendezvousError::Busy && start.elapsed() < BOUND => {
                std::thread::yield_now();
                result = failure.into_stopped().complete();
            }
            Err(failure) => panic!("{label}: {:?}", failure.reason),
        }
    }
}

/// Like `with_live_era`, also allocating one World-rooted cons survivor and
/// one unrooted garbage cons on the source heap before admission.
fn with_live_era_with_garbage(
    label: &'static str,
    body: impl for<'k, 'service, 'heap> FnOnce(
        &'k KeeperEra<'service, 'heap>,
        neovm_value::tagged::gc::HeapWord,
        neovm_value::tagged::gc::HeapWord,
    ) + Send
    + 'static,
) {
    let mut source = ready();
    let private = Value::string(label);
    source.lexenv = private;
    let survivor = source
        .tagged_heap
        .alloc_cons(Value::fixnum(777), Value::NIL);
    source.set_variable("l67a-k5-survivor", survivor);
    let garbage = source
        .tagged_heap
        .alloc_cons(Value::fixnum(999), Value::NIL)
        .heap_word_for_test();
    let survivor_word = survivor.heap_word_for_test();
    source.tagged_heap.close_alloc_regions();
    let (shell, start) = close(source).prepare_era().unwrap();
    let service = std::thread::spawn(move || {
        keeper_serve(start, |keeper| body(keeper, survivor_word, garbage))
            .map(|(end, ())| end)
            .map_err(|failure| failure.notice())
    });
    let outcome = match service.join() {
        Ok(outcome) => outcome,
        Err(payload) => std::panic::resume_unwind(payload),
    };
    let end = outcome.unwrap_or_else(|notice| panic!("{label}: era refused: {notice:?}"));
    assert!(!neovm_value::tagged::gc::tagged_heap_is_installed());
    let returned = shell.accept_return(end).unwrap();
    finish_fixture(returned, private);
}

/// D-8 (K5). A `KeeperMsg::Collect` and a queued serial turn ride ONE stop:
/// `report.epoch == grant.epoch`, unrooted garbage is reclaimed, the World
/// survivor stays live, the serial turn runs in that same stop, and the driver
/// drains cleanly.
#[test]
fn l67a_collection_request_rides_batch_stop_once() {
    with_live_era_with_garbage("l67a-k5-d8", |era, survivor, garbage| {
        let before = {
            let stopped = stop_retrying(era);
            assert!(era.owns_heap_word_for_test(&stopped, survivor).unwrap());
            assert!(era.owns_heap_word_for_test(&stopped, garbage).unwrap());
            let cycles = era.gc_collections_for_test(&stopped).unwrap();
            complete_retrying("baseline stop", stopped.complete());
            cycles
        };
        let (inbox, inbox_rx) = mpsc::channel();
        let (notices_tx, notices) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx).observe_pending(
            Duration::from_millis(5),
            move |_pending: &StopPending, queued| {
                let _ = notices_tx.send(queued);
            },
        );
        let a = enroll_driver(era, &mut driver, &inbox, O);
        let slow = era.register(L, 0).expect("register slow owner");
        let heap = era.heap_identity();
        let collect_inbox = inbox.clone();
        drop(inbox);
        let (running_tx, running) = mpsc::channel::<()>();
        let (l_go_tx, l_go) = mpsc::channel::<()>();
        let (c_tx, c_rx) = mpsc::sync_channel(1);
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            scope.spawn(move || lagging_owner(slow, heap, L, running_tx, l_go));
            let owner = scope.spawn(move || {
                running.recv_timeout(BOUND).expect("L runs");
                a.run(|state, home, port| {
                    let granted = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("A is granted");
                    let epoch = granted.0.epoch;
                    let mut turn = begin_turn(state, home, granted, port, standalone)
                        .ok()
                        .expect("A begins");
                    let seen = turn.with_world(|ev| eval(ev, "(setq sp-live 81)"));
                    turn.end(port).ok().expect("A ends");
                    (epoch, seen)
                })
            });
            scope.spawn(move || {
                loop {
                    let queued = notices.recv_timeout(BOUND).expect("pending notice");
                    if queued == 1 {
                        collect_inbox
                            .send(KeeperMsg::Collect { reply: Some(c_tx) })
                            .expect("send Collect during pending stop");
                        // Synchronize through the same FIFO inbox so `between_stops`
                        // is guaranteed to have drained `Collect` during `Pending`
                        // before releasing L. A bare `notices.recv_timeout` can pop
                        // a stale pending notice buffered while this helper thread
                        // was preempted under parallel load.
                        let (barrier_tx, barrier_rx) = mpsc::sync_channel(1);
                        collect_inbox
                            .send(KeeperMsg::IdleQuery { reply: barrier_tx })
                            .expect("send inbox barrier");
                        drop(collect_inbox);
                        let idle = barrier_rx
                            .recv_timeout(BOUND)
                            .expect("driver drained Collect during Pending");
                        assert_eq!(
                            idle,
                            crate::emacs_core::eval::parallel_entry::driver_core::IdleStatus::Busy,
                            "driver must not be idle while stop is pending"
                        );
                        l_go_tx.send(()).expect("release L");
                        return;
                    }
                }
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let report = c_rx
                .recv_timeout(BOUND)
                .expect("collect reply")
                .expect("collection succeeded");
            let (grant_epoch, seen) = owner.join().expect("A");
            assert_eq!(seen, "81");
            assert!(report.major);
            assert_eq!(
                report.epoch,
                grant_epoch.get(),
                "collection and serial turn must ride ONE stop"
            );
            assert_eq!(report.cycle, before + 1);
        });
        let stopped = stop_retrying(era);
        assert!(era.owns_heap_word_for_test(&stopped, survivor).unwrap());
        assert!(
            !era.owns_heap_word_for_test(&stopped, garbage).unwrap(),
            "in-stop collection must reclaim unrooted garbage"
        );
        complete_retrying("verify stop", stopped.complete());
    });
}

/// D-8b (K5). With the serial ring empty, `KeeperMsg::Collect` wakes the
/// parked driver, runs one GC-only stop without entering `with_batch`, replies
/// `Ok(report)`, reclaims garbage, and lets later turns proceed normally.
#[test]
fn l67a_collection_runs_with_empty_serial_ring() {
    with_live_era_with_garbage("l67a-k5-d8b", |era, survivor, garbage| {
        let before = {
            let stopped = stop_retrying(era);
            let cycles = era.gc_collections_for_test(&stopped).unwrap();
            complete_retrying("baseline stop", stopped.complete());
            cycles
        };
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let a = enroll_driver(era, &mut driver, &inbox, O);
        let collect_inbox = inbox.clone();
        drop(inbox);
        let (idle_tx, idle_rx) = mpsc::channel::<()>();
        let (after_tx, after_rx) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let owner = scope.spawn(move || {
                a.run(|state, home, port| {
                    port.publish_idle().expect("A parks idle");
                    idle_tx.send(()).expect("A is idle");
                    after_rx.recv_timeout(BOUND).expect("collect finished");
                    let mut turn = driver_turn(state, home, port, "(setq sp-live 82)");
                    let seen = turn.with_world(|ev| eval(ev, "sp-live"));
                    turn.end(port).ok().expect("A ends");
                    seen
                })
            });
            let requester = scope.spawn(move || {
                idle_rx.recv_timeout(BOUND).expect("A parked");
                let (c_tx, c_rx) = mpsc::sync_channel(1);
                collect_inbox
                    .send(KeeperMsg::Collect { reply: Some(c_tx) })
                    .expect("send empty-ring Collect");
                let report = c_rx
                    .recv_timeout(BOUND)
                    .expect("collect reply")
                    .expect("empty-ring collection succeeded");
                drop(collect_inbox);
                after_tx.send(()).expect("release A");
                report
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let report = requester.join().expect("requester");
            assert!(report.major);
            assert_eq!(report.cycle, before + 1);
            assert_eq!(owner.join().expect("A"), "82");
        });
        let stopped = stop_retrying(era);
        assert!(era.owns_heap_word_for_test(&stopped, survivor).unwrap());
        assert!(!era.owns_heap_word_for_test(&stopped, garbage).unwrap());
        complete_retrying("verify stop", stopped.complete());
    });
}

/// D-8c (K5). With no `KeeperMsg::Collect`, published allocation debt reaching
/// `gc_threshold` piggybacks a collection onto the owner's serial stop,
/// reclaims garbage, resets debt, and does not re-collect on the next turn.
#[test]
fn l67a_pacer_debt_piggybacks_collection_on_serial_stop() {
    with_live_era_with_garbage("l67a-k5-d8c", |era, survivor, garbage| {
        let before = {
            let stopped = stop_retrying(era);
            assert!(era.owns_heap_word_for_test(&stopped, garbage).unwrap());
            // Entry 0's published image already carries the allocation debt
            // from `survivor` and `garbage`; lowering the threshold to 1 makes
            // the next serial stop due without any `KeeperMsg::Collect`.
            era.set_gc_threshold_for_test(&stopped, 1).unwrap();
            let cycles = era.gc_collections_for_test(&stopped).unwrap();
            complete_retrying("setup stop", stopped.complete());
            cycles
        };
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let a = enroll_driver(era, &mut driver, &inbox, O);
        drop(inbox);
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let owner = scope.spawn(move || {
                a.run(|state, home, port| {
                    let mut t1 = driver_turn(state, home, port, "(setq sp-live 83)");
                    let s1 = t1.with_world(|ev| eval(ev, "sp-live"));
                    t1.end(port).ok().expect("turn 1 ends");
                    // Second turn after debt reset: must NOT collect again.
                    let mut t2 = driver_turn(state, home, port, "(setq sp-live 84)");
                    let s2 = t2.with_world(|ev| eval(ev, "sp-live"));
                    t2.end(port).ok().expect("turn 2 ends");
                    (s1, s2)
                })
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            assert_eq!(
                owner.join().expect("A"),
                ("83".to_string(), "84".to_string())
            );
        });
        let stopped = stop_retrying(era);
        assert_eq!(
            era.gc_collections_for_test(&stopped).unwrap(),
            before + 1,
            "pacer must collect exactly once on the due stop and reset debt"
        );
        assert!(era.owns_heap_word_for_test(&stopped, survivor).unwrap());
        assert!(!era.owns_heap_word_for_test(&stopped, garbage).unwrap());
        complete_retrying("verify stop", stopped.complete());
    });
}

/// D-8c-serial (lead #13986 condition). With zero published debt across all
/// images and no `KeeperMsg::Collect`, allocation debt charged ONLY on the
/// keeper heap itself (serial-turn debt) drives a due collection on the next
/// serial stop and resets to false afterward.
#[test]
fn l67a_serial_turn_only_debt_drives_due_collection() {
    with_live_era("l67a-k5-d8c-serial", |era| {
        let before = {
            let mut stopped = retry_native("initial stop", || era.stop());
            let report = retry_native("drain baseline debt", || {
                era.collect_requested(&mut stopped)
            });
            assert_eq!(
                era.should_collect_stopped(&mut stopped),
                Ok(false),
                "post-collection baseline debt must be 0"
            );
            let threshold = era.gc_threshold_for_test(&stopped).unwrap();
            // Charge ONLY the keeper heap's own `bytes_since_gc` (zero peer or
            // entry-0 image debt).
            era.charge_serial_bytes_for_test(&stopped, threshold)
                .unwrap();
            complete_retrying("setup stop", stopped.complete());
            report.cycle
        };
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let a = enroll_driver(era, &mut driver, &inbox, O);
        drop(inbox);
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let owner = scope.spawn(move || {
                a.run(|state, home, port| {
                    let mut turn = driver_turn(state, home, port, "(setq sp-live 85)");
                    let seen = turn.with_world(|ev| eval(ev, "sp-live"));
                    turn.end(port).ok().expect("turn ends");
                    seen
                })
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            assert_eq!(owner.join().expect("A"), "85");
        });
        let mut stopped = stop_retrying(era);
        assert_eq!(
            era.gc_collections_for_test(&stopped).unwrap(),
            before + 1,
            "serial-turn-only keeper heap debt must drive a collection"
        );
        assert_eq!(
            era.should_collect_stopped(&mut stopped),
            Ok(false),
            "collection must reset serial-turn keeper heap debt"
        );
        complete_retrying("verify stop", stopped.complete());
    });
}

/// Lead #14137 / peer #14140 nit 1: a REAL allocation on the era's `TaggedHeap`
/// during a live serial turn (no `charge_serial_bytes_for_test` and no
/// `set_gc_threshold_for_test`) crosses `gc_threshold`, causing the keeper's
/// `should_collect_stopped` to trigger a major collection on the next stop,
/// reclaim the unrooted allocation, reset debt, and not re-collect on a third
/// turn.
#[test]
fn l67a_real_serial_turn_allocation_drives_due_collection() {
    let mut source = ready();
    let private = Value::string("l67a-k5-real-serial-alloc");
    source.lexenv = private;
    let heap_addr = source.tagged_heap.heap_root().as_ptr() as usize;
    let (shell, start) = close(source).prepare_era().unwrap();
    let (tx, rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        let outcome = keeper_serve(start, |era| {
            let before = {
                let mut stopped = retry_native("initial stop", || era.stop());
                let report = retry_native("drain baseline debt", || {
                    era.collect_requested(&mut stopped)
                });
                assert_eq!(
                    era.should_collect_stopped(&mut stopped),
                    Ok(false),
                    "post-collection baseline debt must be 0"
                );
                complete_retrying("baseline stop", stopped.complete());
                report.cycle
            };
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let a = enroll_driver(era, &mut driver, &inbox, O);
            drop(inbox);
            let alloc_word = std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let owner = scope.spawn(move || {
                    a.run(|state, home, port| {
                        // Turn 1: baseline debt is 0, so Stop #1 does not
                        // collect. While holding the granted serial turn (the
                        // keeper is blocked in `await_return` with all other
                        // owners stopped), allocate real vectors on the era's
                        // TaggedHeap until `bytes_since_gc >= gc_threshold`.
                        // Note: `dormant_state` builds a separate standalone
                        // `Context` for the turn harness; Lisp-path allocation
                        // on a same-World `SerialTurn` is tracked separately
                        // (see lead #14201 / peer #14213 note 3).
                        let mut t1 = driver_turn(state, home, port, "(setq sp-live 91)");
                        let (first_word, threshold) = {
                            // SAFETY:
                            // 1. Temporal exclusivity: this owner holds the
                            //    granted serial turn inside the keeper's stop;
                            //    no parallel owner is running and the keeper is
                            //    blocked awaiting `GiveBack`.
                            // 2. Pointer stability: `heap_addr` was taken from
                            //    `source.tagged_heap.heap_root()` (`World`'s
                            //    pinned `AliasableBox`), so moving `Context`
                            //    into `close(source).prepare_era()` does not
                            //    move the `TaggedHeap`.
                            // 3. No aliasing: no `&` or `&mut TaggedHeap`
                            //    derived from the era's `World` is live across
                            //    this block (`dormant_state` owns a separate
                            //    standalone `Context`/`World`).
                            let heap = unsafe {
                                &mut *(heap_addr as *mut neovm_value::tagged::gc::TaggedHeap)
                            };
                            let threshold = heap.gc_threshold();
                            assert_eq!(
                                heap.gc_collections(),
                                before,
                                "Stop #1 must not collect while baseline debt is 0"
                            );
                            assert!(
                                heap.bytes_since_gc() < threshold,
                                "turn 1 must start below gc_threshold"
                            );
                            let mut first = None;
                            while heap.bytes_since_gc() < threshold {
                                let v = heap.alloc_vector(vec![Value::NIL; 4096]);
                                if first.is_none() {
                                    assert!(
                                        heap.owns_heap_value_for_test(v),
                                        "positive control: freshly allocated Turn 1 vector must be owned by era heap"
                                    );
                                    first = Some(v.heap_word_for_test());
                                }
                            }
                            (
                                first.expect("allocated at least one vector on era heap"),
                                threshold,
                            )
                        };
                        let s1 = t1.with_world(|ev| eval(ev, "sp-live"));
                        assert_eq!(s1, "91");
                        // End of Turn 1 (after eval, before `t1.end`): prove no
                        // in-turn collection ran and debt is still >= threshold.
                        {
                            // SAFETY: same exclusivity, pinned `heap_root()`
                            // stability, and non-aliasing invariants as above;
                            // `t1.with_world` has returned.
                            let heap = unsafe {
                                &*(heap_addr as *const neovm_value::tagged::gc::TaggedHeap)
                            };
                            assert_eq!(
                                heap.gc_collections(),
                                before,
                                "Turn 1 eval must not run a collection on the era heap"
                            );
                            assert!(
                                heap.bytes_since_gc() >= threshold,
                                "Turn 1 must end with era heap debt still >= gc_threshold"
                            );
                            // SAFETY: `first_word` is a live vector allocated
                            // on this era heap earlier in Turn 1.
                            assert!(
                                heap.owns_heap_value_for_test(unsafe {
                                    Value::from_bits(first_word.bits())
                                }),
                                "Turn 1 vector must remain owned until Stop #2 collects"
                            );
                        }
                        t1.end(port).ok().expect("turn 1 ends");

                        // Turn 2: no `KeeperMsg::Collect`; Stop #2 observes the
                        // real serial-turn allocation debt via
                        // `should_collect_stopped` and collects BEFORE Turn 2
                        // evaluates any Lisp.
                        let granted2 = port
                            .request_turn_rootless(&RootlessTurnWitness::for_test())
                            .ok()
                            .expect("the driver grants Turn 2");
                        let mut t2 = begin_turn(state, home, granted2, port, standalone)
                            .ok()
                            .expect("Turn 2 begins");
                        {
                            // SAFETY: same exclusivity, pinned `heap_root()`
                            // stability, and non-aliasing invariants as above;
                            // Stop #2 has granted Turn 2 and no `with_world`
                            // borrow is active.
                            let heap = unsafe {
                                &*(heap_addr as *const neovm_value::tagged::gc::TaggedHeap)
                            };
                            assert_eq!(
                                heap.gc_collections(),
                                before + 1,
                                "Stop #2 must drive the due collection before Turn 2 evaluates any Lisp"
                            );
                            assert!(
                                heap.bytes_since_gc() < threshold,
                                "Stop #2 collection must reset era heap debt before Turn 2 evaluates"
                            );
                            // SAFETY: bit pattern of the unrooted Turn 1 vector
                            // allocated on this heap (positive-controlled above).
                            assert!(
                                !heap.owns_heap_value_for_test(unsafe {
                                    Value::from_bits(first_word.bits())
                                }),
                                "Stop #2 collection must reclaim the unrooted Turn 1 vector before Turn 2 evaluates"
                            );
                        }
                        t2.with_world(|ev| eval(ev, "(setq sp-live 92)"));
                        let s2 = t2.with_world(|ev| eval(ev, "sp-live"));
                        assert_eq!(s2, "92");
                        t2.end(port).ok().expect("turn 2 ends");

                        // Turn 3: debt was reset by Turn 2's collection; Stop #3
                        // must NOT collect again.
                        let mut t3 = driver_turn(state, home, port, "(setq sp-live 93)");
                        let s3 = t3.with_world(|ev| eval(ev, "sp-live"));
                        assert_eq!(s3, "93");
                        t3.end(port).ok().expect("turn 3 ends");

                        first_word
                    })
                });
                assert_eq!(driver.run(), DriverEnd::Drained);
                owner.join().expect("A")
            });
            let mut stopped = stop_retrying(era);
            assert_eq!(
                era.gc_collections_for_test(&stopped).unwrap(),
                before + 1,
                "real serial-turn allocation must drive exactly one due collection"
            );
            assert_eq!(
                era.should_collect_stopped(&mut stopped),
                Ok(false),
                "due collection must reset serial-turn allocation debt"
            );
            assert!(
                !era.owns_heap_word_for_test(&stopped, alloc_word).unwrap(),
                "unrooted vector allocated in turn 1 must be reclaimed by turn 2's due collection"
            );
            complete_retrying("verify stop", stopped.complete());
        });
        match outcome {
            Ok((end, ())) => tx.send(Ok(end)).expect("send keeper end"),
            Err(failure) => tx.send(Err(failure.notice())).expect("send keeper notice"),
        }
    });
    let outcome = rx.recv().expect("keeper outcome");
    service.join().expect("keeper service thread");
    let end = outcome.unwrap_or_else(|notice| panic!("real serial alloc: era refused: {notice:?}"));
    assert!(!neovm_value::tagged::gc::tagged_heap_is_installed());
    let returned = shell.accept_return(end).unwrap();
    finish_fixture(returned, private);
}

/// D-8d (K5). A permanent in-stop collection failure (`Publication` from a
/// poisoned cons allocator holding a lease) poisons the driver and wakes both
/// the `Collect` waiter (`CollectRefusal::Poisoned`) and queued serial
/// requester (`PortRefusal::Poisoned`) without hanging.
#[test]
fn l67a_collection_failure_in_stop_poisons_and_wakes_waiters() {
    let (end, collect_res, port_res) = with_poisoned_era("l67a-k5-d8d", |era| {
        // Retire one owner with a closed owner-cons lease and poison the cons
        // allocator so `collect_requested` refuses with `Publication`.
        let lease_permit = era.register(B, 0).expect("register leased owner");
        let lease_key = lease_permit.key();
        let heap = era.heap_identity();
        std::thread::scope(|scope| {
            let (parked_tx, parked_rx) = mpsc::channel::<()>();
            let (retire_tx, retire_rx) = mpsc::channel::<()>();
            let leased = scope.spawn(move || {
                let mut owner = activate(lease_permit, heap, B);
                retry_native("enter native", || owner.enter_native(&[]));
                parked_tx.send(()).expect("leased parked");
                retire_rx.recv_timeout(BOUND).expect("retire leased");
                retire(owner);
            });
            parked_rx.recv_timeout(BOUND).expect("leased parked");
            let stopped = stop_retrying(era);
            era.grant_closed_owner_cons_lease_for_test(&stopped, lease_key)
                .unwrap();
            era.poison_cons_allocator_for_test(&stopped).unwrap();
            complete_retrying("poison-setup stop", stopped.complete());
            retire_tx.send(()).expect("retire leased");
            leased.join().expect("leased owner");
        });

        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let a = enroll_driver(era, &mut driver, &inbox, O);
        let (c_tx, c_rx) = mpsc::sync_channel(1);
        let collect_inbox = inbox.clone();
        drop(inbox);
        std::thread::scope(|scope| {
            let owner = scope.spawn(move || {
                let (_state, _home, mut port) = a.start();
                // Queue Collect only after A has activated so A is live when
                // the failing stop poisons the era.
                collect_inbox
                    .send(KeeperMsg::Collect { reply: Some(c_tx) })
                    .expect("queue Collect");
                drop(collect_inbox);
                let res = port
                    .request_turn_rootless(&RootlessTurnWitness::for_test())
                    .map(|_| ());
                drop(port.exit());
                res
            });
            let end = driver.run();
            let collect_res = c_rx.recv_timeout(BOUND).expect("collect waiter woken");
            let port_res = owner.join().expect("A");
            (end, collect_res, port_res)
        })
    });
    assert_eq!(
        end,
        DriverEnd::Poisoned(Breach::Rendezvous(RendezvousError::Publication))
    );
    assert_eq!(collect_res, Err(CollectRefusal::Poisoned));
    assert_eq!(port_res, Err(PortRefusal::Poisoned));
}

/// D-8e' (K5 / K8 r2). A slow owner delays an empty-ring `KeeperMsg::Collect`
/// past the attempt bound without poisoning; a second `KeeperMsg::Collect`
/// arriving during `Pending` is drained via `between_stops`, and once the slow
/// owner parks, BOTH waiters receive `Ok(report)` from the same collection.
#[test]
fn l67a_slow_owner_delays_empty_ring_collect_then_completes() {
    with_live_era("l67a-k5-d8e", |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let (notices_tx, notices) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx).observe_pending(
            Duration::from_millis(5),
            move |pending: &StopPending, queued| {
                let _ = notices_tx.send((pending.epoch(), queued));
            },
        );
        let slow = era.register(L, 0).expect("register slow owner");
        let heap = era.heap_identity();
        let collect_inbox = inbox.clone();
        drop(inbox);
        let (running_tx, running) = mpsc::channel::<()>();
        let (l_go_tx, l_go) = mpsc::channel::<()>();
        let (c1_tx, c1_rx) = mpsc::sync_channel(1);
        let (c2_tx, c2_rx) = mpsc::sync_channel(1);
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            scope.spawn(move || lagging_owner(slow, heap, L, running_tx, l_go));
            scope.spawn(move || {
                running.recv_timeout(BOUND).expect("L runs");
                collect_inbox
                    .send(KeeperMsg::Collect { reply: Some(c1_tx) })
                    .expect("send Collect 1");
                let (epoch1, queued1) = notices.recv_timeout(BOUND).expect("pending notice 1");
                assert!(epoch1.is_some(), "stop is standing");
                assert_eq!(queued1, 0, "empty serial ring");
                // Deliver a second Collect while Pending; the driver drains it
                // through `between_stops` and answers both from this stop.
                collect_inbox
                    .send(KeeperMsg::Collect { reply: Some(c2_tx) })
                    .expect("send Collect 2");
                // Synchronize through the same FIFO inbox so `between_stops`
                // is guaranteed to have drained `Collect 2` during `Pending`
                // before releasing L. A bare `notices.recv_timeout` can pop a
                // stale pending notice buffered while this helper thread was
                // preempted under parallel load, causing Collect 2 to miss
                // Stop #1 and run on Stop #2.
                let (barrier_tx, barrier_rx) = mpsc::sync_channel(1);
                collect_inbox
                    .send(KeeperMsg::IdleQuery { reply: barrier_tx })
                    .expect("send inbox barrier");
                drop(collect_inbox);
                let idle = barrier_rx
                    .recv_timeout(BOUND)
                    .expect("driver drained Collect 2 during Pending");
                assert_eq!(
                    idle,
                    crate::emacs_core::eval::parallel_entry::driver_core::IdleStatus::Busy,
                    "driver must not be idle while stop is pending"
                );
                l_go_tx.send(()).expect("release L");
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let r1 = c1_rx
                .recv_timeout(BOUND)
                .expect("waiter 1")
                .expect("collect 1 ok");
            let r2 = c2_rx
                .recv_timeout(BOUND)
                .expect("waiter 2")
                .expect("collect 2 ok");
            assert!(r1.major);
            assert_eq!(r1.epoch, r2.epoch, "both waiters share the single stop");
            assert_eq!(r1.cycle, r2.cycle);
        });
    });
}

/// D-8f (K5 / C-R1 / C-R4). A closed registration-tagged owner-cons lease from
/// a retired owner is reclaimed when collection rides a batch stop, draining
/// `OwnerConsRetireQueue`, clearing `has_owner_cons_reserves`, and allowing
/// clean era `finish()`.
#[test]
fn l67a_collection_in_batch_stop_reclaims_abandoned_owner_cons_lease() {
    with_live_era("l67a-k5-d8f", |era| {
        let lease_permit = era.register(B, 0).expect("register leased owner");
        let lease_key = lease_permit.key();
        let heap = era.heap_identity();
        std::thread::scope(|scope| {
            let (parked_tx, parked_rx) = mpsc::channel::<()>();
            let (retire_tx, retire_rx) = mpsc::channel::<()>();
            let leased = scope.spawn(move || {
                let mut owner = activate(lease_permit, heap, B);
                retry_native("enter native", || owner.enter_native(&[]));
                parked_tx.send(()).expect("leased parked");
                retire_rx.recv_timeout(BOUND).expect("retire leased");
                retire(owner);
            });
            parked_rx.recv_timeout(BOUND).expect("leased parked");
            let stopped = stop_retrying(era);
            era.grant_closed_owner_cons_lease_for_test(&stopped, lease_key)
                .unwrap();
            assert!(era.has_owner_cons_reserves_for_test(&stopped).unwrap());
            complete_retrying("grant stop", stopped.complete());
            retire_tx.send(()).expect("retire leased");
            leased.join().expect("leased owner");
        });
        assert_eq!(
            era.retired_owner_cons_len_for_test(),
            1,
            "retire_rooted queued the leased registration"
        );

        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let a = enroll_driver(era, &mut driver, &inbox, O);
        let (c_tx, c_rx) = mpsc::sync_channel(1);
        let collect_inbox = inbox.clone();
        drop(inbox);
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let owner = scope.spawn(move || {
                a.run(|state, home, port| {
                    collect_inbox
                        .send(KeeperMsg::Collect { reply: Some(c_tx) })
                        .expect("queue Collect");
                    drop(collect_inbox);
                    let mut turn = driver_turn(state, home, port, "(setq sp-live 86)");
                    let seen = turn.with_world(|ev| eval(ev, "sp-live"));
                    turn.end(port).ok().expect("A ends");
                    seen
                })
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let report = c_rx
                .recv_timeout(BOUND)
                .expect("collect reply")
                .expect("collection ok");
            assert!(report.major);
            assert_eq!(owner.join().expect("A"), "86");
        });
        assert_eq!(
            era.retired_owner_cons_len_for_test(),
            0,
            "in-stop collection must drain OwnerConsRetireQueue"
        );
        let stopped = stop_retrying(era);
        assert!(
            !era.has_owner_cons_reserves_for_test(&stopped).unwrap(),
            "in-stop collection must discharge owner_reserved_blocks before finish()"
        );
        complete_retrying("verify stop", stopped.complete());
    });
}

/// Lead #13986 condition (a4.2): binding an untraced `AllStopped` through
/// `StoppedKeeper::from_scope` must refuse `grant_for` with
/// `RendezvousError::Publication` before any serial lend can be minted.
#[test]
fn l67a_binding_an_untraced_stop_refuses_grant_before_any_lend() {
    let grant_result = with_poisoned_era("l67a-untraced-bind", |era| {
        let permit = era.register(O, 0).expect("register O");
        let key = permit.key();
        let heap = era.heap_identity();
        std::thread::scope(|scope| {
            let (receipt_tx, receipt_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel::<()>();
            let owner = scope.spawn(move || {
                let mut mutator = activate(permit, heap, O);
                let receipt = retry_native("publish", || mutator.publish_native_owner(&[]));
                receipt_tx.send(receipt).expect("send receipt");
                done_rx.recv_timeout(BOUND).expect("done");
                drop(mutator);
            });
            let receipt = receipt_rx.recv_timeout(BOUND).expect("receipt");
            let (_, generation, _) = receipt.serial_facts();
            retry_native("enqueue", || era.enqueue_serial(key, generation));
            // Deliberately do NOT call `trace_serial` or `collect_requested`.
            let stopped = retry_native("untraced stop", || era.stop());
            let grant_error = with_stop_scope(|scope| {
                let mut keeper = StoppedKeeper::from_scope(scope, stopped)
                    .map_err(|(_, _, reason)| reason)
                    .expect("bind succeeds on untraced stop");
                let ready = keeper.ready_request(receipt).expect("receipt ready");
                let err = keeper.grant_for(&ready).err();
                drop(keeper);
                err
            });
            done_tx.send(()).expect("release owner");
            owner.join().expect("owner");
            grant_error
        })
    });
    assert_eq!(
        grant_result,
        Some(RendezvousError::Publication),
        "binding an untraced stop must refuse grant_serial_head before any lend"
    );
}

/// L6.7b b5 (QB3). The group holds the World while O's request is committed
/// behind it, and a Baton thread collects. The keeper ends that stop,
/// collects first in the next one, and lends the group the World again in
/// that same stop, before O: the collecting thread is the next World user
/// and no other client's turn comes between its collection and its resume.
/// The collection reclaims the unrooted garbage.
#[test]
fn l67b_a_group_collection_runs_first_and_the_group_resumes_next() {
    with_live_era_with_garbage("l67b-b5", |era, survivor, garbage| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        let mut group = enroll_group(&mut driver, &inbox);
        drop(inbox);
        let log = std::sync::Mutex::new(Vec::<&'static str>::new());
        let (idle_tx, idle) = mpsc::channel::<()>();
        let (holding_tx, holding) = mpsc::channel::<()>();
        let (sent_tx, sent) = mpsc::channel::<()>();
        let (report_tx, report_rx) = mpsc::sync_channel(1);
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let log = &log;
            let owner = scope.spawn(move || {
                let (mut state, home, mut raw, grants) = o.start_raw();
                // NativeStopped, so the group's stops do not wait on O.
                let receipt = raw.publish();
                let (_, generation, _) = receipt.serial_facts();
                idle_tx.send(()).expect("tell the group");
                holding
                    .recv_timeout(BOUND)
                    .expect("the group holds the World");
                raw.request(receipt);
                sent_tx.send(()).expect("O's request is in the inbox");
                let Ok(GrantMsg::Grant { ticket, epoch }) = grants.recv_timeout(BOUND) else {
                    panic!("O is granted");
                };
                log.lock().expect("log").push("owner");
                let mut port = raw.port();
                raw_turn(
                    &mut state,
                    home,
                    &mut port,
                    Grant {
                        ticket,
                        generation,
                        epoch,
                    },
                    "(setq sp-live 91)",
                );
                raw.inbox
                    .send(KeeperMsg::Exit { owner: O })
                    .expect("O exits");
                retire(raw.mutator);
                epoch
            });
            let runner = scope.spawn(move || {
                idle.recv_timeout(BOUND).expect("O is idle");
                let (turn, first, lend) = group
                    .request_world()
                    .ok()
                    .expect("the group is lent the World");
                log.lock().expect("log").push("group");
                holding_tx.send(()).expect("tell O");
                // O's request precedes the collection in the keeper's inbox.
                sent.recv_timeout(BOUND).expect("O asked");
                let (turn, again, lend) = group
                    .collect(lend, WorldReturned::from_end(turn), Some(report_tx))
                    .ok()
                    .expect("the group resumes after its collection");
                log.lock().expect("log").push("group");
                group.give_back(lend, WorldReturned::from_end(turn));
                group.exit();
                (first, again)
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let (first, again) = runner.join().expect("the group");
            let owner_epoch = owner.join().expect("O");
            let report = report_rx
                .recv_timeout(BOUND)
                .expect("the collection report")
                .expect("the collection ran");
            assert_eq!(
                *log.lock().expect("log"),
                ["group", "group", "owner"],
                "the collecting group resumes before O's turn"
            );
            assert!(again > first, "the collection ended the group's stop");
            assert_eq!(
                report.epoch,
                again.get(),
                "the collection and the group's resume ride one stop"
            );
            assert!(owner_epoch >= again);
        });
        let stopped = stop_retrying(era);
        assert!(era.owns_heap_word_for_test(&stopped, survivor).unwrap());
        assert!(
            !era.owns_heap_word_for_test(&stopped, garbage).unwrap(),
            "the group's collection reclaimed the garbage"
        );
        complete_retrying("verify stop", stopped.complete());
    });
}

/// L6.7c (c), the b5 shape for an owner. O's turn collects while B's request
/// is committed behind it. The keeper ends that stop and holds the ring's
/// HEAD for O; O asks again under a new publication, and the stop that
/// grants it collects first, then lends O before B: no other client's turn
/// comes between O's collection and its resume, as GNU's `garbage-collect`
/// runs synchronously under the global lock. O resumes with the state its
/// turn left, the report reaches O, and the collection reclaims the
/// unrooted garbage.
#[test]
fn l67c_an_owner_collection_runs_first_and_the_owner_resumes_next() {
    with_live_era_with_garbage("l67c-owner-collect", |era, survivor, garbage| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        let b = enroll_driver(era, &mut driver, &inbox, B);
        drop(inbox);
        let log = std::sync::Mutex::new(Vec::<&'static str>::new());
        let (idle_tx, idle) = mpsc::channel::<()>();
        let (holding_tx, holding) = mpsc::channel::<()>();
        let (sent_tx, sent) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let log = &log;
            let queued = scope.spawn(move || {
                let (mut state, home, mut raw, grants) = b.start_raw();
                // NativeStopped, so O's stops do not wait on B.
                let receipt = raw.publish();
                let (_, generation, _) = receipt.serial_facts();
                idle_tx.send(()).expect("tell O");
                holding.recv_timeout(BOUND).expect("O holds its ticket");
                raw.request(receipt);
                sent_tx.send(()).expect("B's request is in the inbox");
                let Ok(GrantMsg::Grant { ticket, epoch }) = grants.recv_timeout(BOUND) else {
                    panic!("B is granted");
                };
                log.lock().expect("log").push("B");
                let mut port = raw.port();
                raw_turn(
                    &mut state,
                    home,
                    &mut port,
                    Grant {
                        ticket,
                        generation,
                        epoch,
                    },
                    "(setq sp-live 72)",
                );
                raw.inbox
                    .send(KeeperMsg::Exit { owner: B })
                    .expect("B exits");
                retire(raw.mutator);
                epoch
            });
            let collecting = scope.spawn(move || {
                idle.recv_timeout(BOUND).expect("B is idle");
                o.run(|state, home, port| {
                    let mut port = EpochPort::new(port);
                    let granted = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("O is granted");
                    let mut turn = begin_turn(state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("the grant begins");
                    turn.with_world(|ev| eval(ev, "(setq sp-live 71)"));
                    log.lock().expect("log").push("O");
                    holding_tx.send(()).expect("tell B");
                    // B's request precedes O's collection in the keeper's inbox.
                    sent.recv_timeout(BOUND).expect("B asked");
                    let (report_tx, report_rx) = mpsc::sync_channel(1);
                    let parked = turn
                        .park_to_collect(Some(report_tx), &mut port)
                        .ok()
                        .expect("the host detaches");
                    let mut turn = parked
                        .resume(&mut port, standalone)
                        .ok()
                        .expect("O resumes after its collection");
                    log.lock().expect("log").push("O");
                    let seen = turn.with_world(|ev| eval(ev, "sp-live"));
                    turn.end(&mut port).ok().expect("the host detaches");
                    let report = report_rx
                        .recv_timeout(BOUND)
                        .expect("the collection report")
                        .expect("the collection ran");
                    (seen, report, port.grants(), port.calls.clone())
                })
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            let (seen, report, grants, calls) = collecting.join().expect("O");
            let b_epoch = queued.join().expect("B");
            assert_eq!(
                *log.lock().expect("log"),
                ["O", "O", "B"],
                "the collecting owner resumes before B's turn"
            );
            assert_eq!(seen, "71", "O resumes with the state its turn left");
            assert_eq!(
                calls,
                [
                    PortCall::Granted(grants[0]),
                    PortCall::GiveBackToCollect,
                    PortCall::Granted(grants[1]),
                    PortCall::GiveBack,
                ],
                "the ticket went back to collect, then O asked again"
            );
            assert!(grants[1] > grants[0], "the collection ended O's stop");
            assert_eq!(
                report.epoch,
                grants[1].get(),
                "the collection and O's resume ride one stop"
            );
            assert!(b_epoch >= grants[1]);
        });
        let stopped = stop_retrying(era);
        assert!(era.owns_heap_word_for_test(&stopped, survivor).unwrap());
        assert!(
            !era.owns_heap_word_for_test(&stopped, garbage).unwrap(),
            "O's collection reclaimed the garbage"
        );
        complete_retrying("verify stop", stopped.complete());
    });
}

/// Peer #14165 / pentry #14164: a Baton thread allocates fresh cons cells on
/// the era's `TaggedHeap` during an active `WorldTurn` (populating the legacy
/// resident young-log shell while entry 0 is frozen), closes its alloc regions,
/// and triggers `GroupPort::collect` (b5). `restore_legacy_for_collection` must
/// merge the shell's young blocks cleanly instead of refusing `RendezvousError::Loan`:
/// the driver drains, the rooted cons survives with car/cdr intact, the unrooted
/// cons is reclaimed, and a subsequent post-collect `WorldTurn` cons also finishes
/// cleanly through `era.finish()`.
#[test]
fn l67b_b5_world_turn_cons_survives_or_reclaims_across_group_collect() {
    let mut source = ready();
    let private = Value::string("l67b-b5-world-turn-cons");
    source.lexenv = private;
    // Allocate a pre-freeze cons so entry 0's frozen young log is non-empty
    // before the WorldTurn allocates into a fresh ConsBlock.
    let _pre_freeze = source.tagged_heap.alloc_cons(Value::fixnum(11), Value::NIL);
    source.tagged_heap.close_alloc_regions();
    let heap_addr = source.tagged_heap.heap_root().as_ptr() as usize;
    let (shell, start) = close(source).prepare_era().unwrap();
    let (tx, rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        let outcome = keeper_serve(start, |era| {
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let mut group = enroll_group(&mut driver, &inbox);
            drop(inbox);
            let (report_tx, report_rx) = mpsc::sync_channel(1);
            let (rooted_word, garbage_word, rooted_handle) = std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let runner = scope.spawn(move || {
                    let (turn, _first, lend) = group
                        .request_world()
                        .ok()
                        .expect("group granted first WorldTurn");
                    // Allocate real cons cells on the era's TaggedHeap during
                    // the active WorldTurn (keeper is stopped in await_world).
                    let (rooted_word, garbage_word, rooted_handle) = {
                        // SAFETY: this thread holds the active WorldTurn under
                        // the keeper's stop; no parallel owner is running and
                        // the keeper is blocked awaiting `WorldReturn`.
                        let heap = unsafe {
                            &mut *(heap_addr as *mut neovm_value::tagged::gc::TaggedHeap)
                        };
                        let rooted = heap.alloc_cons(Value::fixnum(4242), Value::fixnum(9090));
                        // SAFETY: exclusive WorldTurn holder; no collection runs
                        // between allocation and SharedRoot registration.
                        let handle = unsafe {
                            neovm_value::tagged::transport::SharedRoot::new(heap, rooted)
                        };
                        let garbage = heap.alloc_cons(Value::fixnum(7777), Value::NIL);
                        assert!(
                            heap.owns_heap_value_for_test(rooted),
                            "positive control: rooted cons owned before collect"
                        );
                        assert!(
                            heap.owns_heap_value_for_test(garbage),
                            "positive control: garbage cons owned before collect"
                        );
                        // Also fill past one ConsBlock (~2k cells) so a fresh
                        // second block enters the resident shell while entry 0's
                        // frozen log is already non-empty, exercising both
                        // backlink repair and pending_mutators deduplication in
                        // merge_legacy_young_shell.
                        for i in 0..4096usize {
                            let _ = heap.alloc_cons(Value::fixnum(i as i64), Value::NIL);
                        }
                        heap.close_alloc_regions();
                        (
                            rooted.heap_word_for_test(),
                            garbage.heap_word_for_test(),
                            handle,
                        )
                    };
                    let (turn2, _again, lend2) = group
                        .collect(lend, WorldReturned::from_end(turn), Some(report_tx))
                        .ok()
                        .expect("b5 GroupPort::collect must not poison after WorldTurn consing");
                    // Verify the rooted cons survived with car/cdr intact, then
                    // allocate another cons in the resumed WorldTurn with no
                    // subsequent collection to exercise `EraCore::prepare_finish`
                    // merging the resident shell on era finish.
                    {
                        // SAFETY: active resumed WorldTurn under keeper stop.
                        let heap = unsafe {
                            &mut *(heap_addr as *mut neovm_value::tagged::gc::TaggedHeap)
                        };
                        let survived = rooted_handle
                            .materialize(heap)
                            .expect("rooted cons survives on this heap")
                            .value();
                        assert_eq!(survived.bits(), rooted_word.bits());
                        assert_eq!(survived.cons_car_unobserved(), Value::fixnum(4242));
                        assert_eq!(survived.cons_cdr_unobserved(), Value::fixnum(9090));
                        let _post = heap.alloc_cons(Value::fixnum(1234), Value::NIL);
                        heap.close_alloc_regions();
                    }
                    group.give_back(lend2, WorldReturned::from_end(turn2));
                    group.exit();
                    (rooted_word, garbage_word, rooted_handle)
                });
                assert_eq!(driver.run(), DriverEnd::Drained);
                runner.join().expect("group runner")
            });
            let report = report_rx
                .recv_timeout(BOUND)
                .expect("collection report sent")
                .expect("collection succeeded");
            assert!(report.major);
            let stopped = stop_retrying(era);
            assert!(
                era.owns_heap_word_for_test(&stopped, rooted_word).unwrap(),
                "rooted cons allocated in WorldTurn must survive b5 group collection"
            );
            assert!(
                !era.owns_heap_word_for_test(&stopped, garbage_word).unwrap(),
                "unrooted cons allocated in WorldTurn must be reclaimed by b5 group collection"
            );
            complete_retrying("verify stop", stopped.complete());
            drop(rooted_handle);
        });
        match outcome {
            Ok((end, ())) => tx.send(Ok(end)).expect("send keeper end"),
            Err(failure) => tx.send(Err(failure.notice())).expect("send keeper notice"),
        }
    });
    let outcome = rx.recv().expect("keeper outcome");
    service.join().expect("keeper service thread");
    let end = outcome.unwrap_or_else(|notice| panic!("world-turn cons era refused: {notice:?}"));
    assert!(!neovm_value::tagged::gc::tagged_heap_is_installed());
    let returned = shell.accept_return(end).unwrap();
    finish_fixture(returned, private);
}

/// Lead #14210 nit 4: live repeated-era `collect -> cons -> collect again` row.
/// Collect #1 drains and re-freezes entry 0's young log empty via `from_legacy`;
/// consing in the resumed `WorldTurn` then exercises the empty-frozen swap path
/// end-to-end across Collect #2 before finishing the era cleanly.
#[test]
fn l67b_b5_world_turn_collect_cons_collect_again() {
    let mut source = ready();
    let private = Value::string("l67b-b5-collect-cons-collect-again");
    source.lexenv = private;
    source.tagged_heap.close_alloc_regions();
    let heap_addr = source.tagged_heap.heap_root().as_ptr() as usize;
    let (shell, start) = close(source).prepare_era().unwrap();
    let (tx, rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        let outcome = keeper_serve(start, |era| {
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let mut group = enroll_group(&mut driver, &inbox);
            drop(inbox);
            let (report1_tx, report1_rx) = mpsc::sync_channel(1);
            let (report2_tx, report2_rx) = mpsc::sync_channel(1);
            let (rooted_word, garbage_word, rooted_handle) = std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let runner = scope.spawn(move || {
                    let (turn1, _e1, lend1) = group
                        .request_world()
                        .ok()
                        .expect("group granted WorldTurn #1");
                    // Collect #1: leaves entry 0's re-frozen young log empty.
                    let (turn2, _e2, lend2) = group
                        .collect(lend1, WorldReturned::from_end(turn1), Some(report1_tx))
                        .ok()
                        .expect("Collect #1 succeeds");
                    // WorldTurn #2: cons onto the resident shell while frozen log is empty.
                    let (rooted_word, garbage_word, rooted_handle) = {
                        // SAFETY: this thread holds active WorldTurn #2 under the
                        // keeper's stop; `heap_addr` is `World`'s pinned `NonNull`
                        // heap root and no other `&`/`&mut TaggedHeap` is live.
                        let heap = unsafe {
                            &mut *(heap_addr as *mut neovm_value::tagged::gc::TaggedHeap)
                        };
                        let rooted = heap.alloc_cons(Value::fixnum(5150), Value::fixnum(6260));
                        // SAFETY: exclusive WorldTurn holder; no collection runs
                        // between allocation and SharedRoot registration.
                        let handle = unsafe {
                            neovm_value::tagged::transport::SharedRoot::new(heap, rooted)
                        };
                        let garbage = heap.alloc_cons(Value::fixnum(8888), Value::NIL);
                        assert!(
                            heap.owns_heap_value_for_test(rooted),
                            "positive control: rooted cons owned before Collect #2"
                        );
                        assert!(
                            heap.owns_heap_value_for_test(garbage),
                            "positive control: garbage cons owned before Collect #2"
                        );
                        heap.close_alloc_regions();
                        (
                            rooted.heap_word_for_test(),
                            garbage.heap_word_for_test(),
                            handle,
                        )
                    };
                    // Collect #2: merges the resident shell via the empty-frozen swap path.
                    let (turn3, _e3, lend3) = group
                        .collect(lend2, WorldReturned::from_end(turn2), Some(report2_tx))
                        .ok()
                        .expect("Collect #2 must fold resident shell onto empty frozen log");
                    {
                        // SAFETY: active resumed WorldTurn #3 under keeper stop.
                        let heap = unsafe {
                            &mut *(heap_addr as *mut neovm_value::tagged::gc::TaggedHeap)
                        };
                        let survived = rooted_handle
                            .materialize(heap)
                            .expect("rooted cons survives Collect #2")
                            .value();
                        assert_eq!(survived.bits(), rooted_word.bits());
                        assert_eq!(survived.cons_car_unobserved(), Value::fixnum(5150));
                        assert_eq!(survived.cons_cdr_unobserved(), Value::fixnum(6260));
                    }
                    group.give_back(lend3, WorldReturned::from_end(turn3));
                    group.exit();
                    (rooted_word, garbage_word, rooted_handle)
                });
                assert_eq!(driver.run(), DriverEnd::Drained);
                runner.join().expect("group runner")
            });
            let r1 = report1_rx
                .recv_timeout(BOUND)
                .expect("report 1 sent")
                .expect("Collect #1 ok");
            let r2 = report2_rx
                .recv_timeout(BOUND)
                .expect("report 2 sent")
                .expect("Collect #2 ok");
            assert!(r1.major && r2.major);
            assert!(r2.cycle > r1.cycle);
            let stopped = stop_retrying(era);
            assert!(
                era.owns_heap_word_for_test(&stopped, rooted_word).unwrap(),
                "rooted cons must survive Collect #2"
            );
            assert!(
                !era.owns_heap_word_for_test(&stopped, garbage_word).unwrap(),
                "unrooted garbage cons must be reclaimed by Collect #2"
            );
            complete_retrying("verify stop", stopped.complete());
            drop(rooted_handle);
        });
        match outcome {
            Ok((end, ())) => tx.send(Ok(end)).expect("send keeper end"),
            Err(failure) => tx.send(Err(failure.notice())).expect("send keeper notice"),
        }
    });
    let outcome = rx.recv().expect("keeper outcome");
    service.join().expect("keeper service thread");
    let end = outcome.unwrap_or_else(|notice| panic!("repeated-collect era refused: {notice:?}"));
    assert!(!neovm_value::tagged::gc::tagged_heap_is_installed());
    let returned = shell.accept_return(end).unwrap();
    finish_fixture(returned, private);
}

// ---------------------------------------------------------------------------
// The stop-cost rows (PLAN-L6-AMEND K3; lead #14000 QB2/QB3). Measurement
// rows: each also asserts that every turn ran. Test-driver parameters, never
// a product knob:
// - `L6_STOP_PEERS`: running parallel owners that must meet every stop
//   (default 1; the ruled points are 1 and 4).
// - `L6_STOP_ITERS`: turns, intervals or collections per row (default 20).
// Each row prints one `l6_stop_cost=` line with the timed section's elapsed
// nanoseconds and what one iteration measures (a collection row includes its
// GC work); timing runs are local, off the shared hosts.
// ---------------------------------------------------------------------------

fn stop_cost_param(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// Which client the stop-cost row drives through the keeper.
#[derive(Clone, Copy)]
enum StopCostRow {
    /// A parallel owner's serial turns, one stop each.
    OwnerTurns,
    /// Baton-group World intervals, one stop each.
    GroupIntervals,
    /// Baton-initiated collections: two stops each (QB3).
    GroupCollections,
}

impl StopCostRow {
    fn name(self) -> &'static str {
        match self {
            StopCostRow::OwnerTurns => "owner_turns",
            StopCostRow::GroupIntervals => "group_intervals",
            StopCostRow::GroupCollections => "group_collections",
        }
    }

    /// What one timed iteration contains. A collection row's time includes
    /// the collection's own GC work, not only its two stops (lead #14142).
    fn measures(self) -> &'static str {
        match self {
            StopCostRow::OwnerTurns => "stop+lend+form+return",
            StopCostRow::GroupIntervals => "stop+world_lend+return",
            StopCostRow::GroupCollections => "two_stops+gc_included",
        }
    }
}

/// Drive ITERS of ROW through the product driver while PEERS running
/// owners meet every stop, and report the timed section.
fn stop_cost(row: StopCostRow) {
    let peers = stop_cost_param("L6_STOP_PEERS", 1);
    let iters = stop_cost_param("L6_STOP_ITERS", 20);
    with_live_era("l6-stop-cost", move |era| {
        let (inbox, inbox_rx) = mpsc::channel();
        let mut driver = Driver::new(era, inbox_rx);
        let o = enroll_driver(era, &mut driver, &inbox, O);
        let mut group = enroll_group(&mut driver, &inbox);
        let heap = era.heap_identity();
        let permits: Vec<_> = (0..peers)
            .map(|index| {
                let owner = 7300 + index as u64;
                (
                    owner,
                    era.register(owner, 0).expect("register a running peer"),
                )
            })
            .collect();
        drop(inbox);
        let progress = AtomicU64::new(0);
        let done = AtomicBool::new(false);
        let (ready_tx, ready) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let _panic_guard = KeeperPanicGuard { keeper: era };
            let (progress, done) = (&progress, &done);
            for (owner, permit) in permits {
                let ready_tx = ready_tx.clone();
                scope.spawn(move || {
                    let mutator = activate(permit, heap, owner);
                    ready_tx.send(()).expect("the peer runs");
                    run_peer(mutator, progress, done)
                });
            }
            drop(ready_tx);
            let runner = scope.spawn(move || {
                // Every peer is a running member before the first stop.
                for _ in 0..peers {
                    ready.recv_timeout(BOUND).expect("the peers run");
                }
                let mut ran = 0;
                let start = Instant::now();
                match row {
                    StopCostRow::OwnerTurns => {
                        group.exit();
                        o.run(|state, home, port| {
                            for _ in 0..iters {
                                let turn = driver_turn(state, home, port, "(setq sp-live 1)");
                                turn.end(port).ok().expect("the host detaches");
                                ran += 1;
                            }
                        });
                    }
                    StopCostRow::GroupIntervals => {
                        o.run(|_state, _home, _port| ());
                        for _ in 0..iters {
                            let (turn, _epoch, lend) = group
                                .request_world()
                                .ok()
                                .expect("the group is lent the World");
                            group.give_back(lend, WorldReturned::from_end(turn));
                            ran += 1;
                        }
                        group.exit();
                    }
                    StopCostRow::GroupCollections => {
                        o.run(|_state, _home, _port| ());
                        let (mut turn, _epoch, mut lend) = group
                            .request_world()
                            .ok()
                            .expect("the group is lent the World");
                        for _ in 0..iters {
                            (turn, _, lend) = group
                                .collect(lend, WorldReturned::from_end(turn), None)
                                .ok()
                                .expect("the group resumes after its collection");
                            ran += 1;
                        }
                        group.give_back(lend, WorldReturned::from_end(turn));
                        group.exit();
                    }
                }
                (ran, start.elapsed())
            });
            assert_eq!(driver.run(), DriverEnd::Drained);
            done.store(true, Ordering::Release);
            let (ran, elapsed) = runner.join().expect("the stop-cost runner");
            assert_eq!(ran, iters, "every turn ran");
            eprintln!(
                "l6_stop_cost={} measures={} peers={peers} iters={iters} elapsed_ns={} \
                 per_iter_ns={}",
                row.name(),
                row.measures(),
                elapsed.as_nanos(),
                elapsed.as_nanos() / iters.max(1) as u128
            );
        });
    });
}

#[test]
fn l6_stop_cost_owner_turns() {
    stop_cost(StopCostRow::OwnerTurns);
}

#[test]
fn l6_stop_cost_group_intervals() {
    stop_cost(StopCostRow::GroupIntervals);
}

#[test]
fn l6_stop_cost_group_collections() {
    stop_cost(StopCostRow::GroupCollections);
}

// ---------------------------------------------------------------------------
// L6.7c (a) + (b): SerialTurn threshold-GC inhibition (RAII) and
// close_alloc_regions() on SerialHost::detach.
// ---------------------------------------------------------------------------

fn run_l67c_a_serial_turn_make_list_row(pre_freeze_cons: bool) {
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::cache::reset_carrier_tls();
    super::super::source_entry::install_inactive_source_module_probe_for_test();
    let mut source = Box::new(Context::new(crate::test_utils::unit_runtime()));
    source.setup_thread_locals();
    source.gc_collect_exact();
    let private = Value::string(if pre_freeze_cons {
        "l67c-a-nonempty-frozen"
    } else {
        "l67c-a-empty-frozen"
    });
    source.lexenv = private;
    if pre_freeze_cons {
        let _pre = source
            .tagged_heap
            .alloc_cons(Value::fixnum(11), Value::fixnum(22));
    }
    source.tagged_heap.close_alloc_regions();
    let bootstrap = source.capture_green_bootstrap_for_test();
    let (shell, start) = close(source).prepare_era().unwrap();
    let (tx, rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        let outcome = keeper_serve(start, |era| {
            era.keeper_baton_for_test()
                .install_stowed_green_runtime_for_test(bootstrap);
            let before = if !pre_freeze_cons {
                let mut stopped = retry_native("baseline stop", || era.stop());
                let report =
                    retry_native("baseline collect", || era.collect_requested(&mut stopped));
                complete_retrying("baseline stop", stopped.complete());
                report.cycle
            } else {
                let stopped = stop_retrying(era);
                let cycles = era.gc_collections_for_test(&stopped).unwrap();
                complete_retrying("read baseline", stopped.complete());
                cycles
            };
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let owner_kit = enroll_driver(era, &mut driver, &inbox, O);
            drop(inbox);

            let world_handle = era.keeper_baton_for_test().test_world_handle_for_test();
            let (ready_tx, ready_rx) = mpsc::channel::<()>();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let runner = scope.spawn(move || {
                    let ctx = world_handle.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(owner_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("unseated same-World serial Context detaches");
                    let home = owner_kit.home;
                    let mut port = ChannelPort::new(
                        home.owner,
                        activate(owner_kit.permit, home.heap, home.owner),
                        owner_kit.inbox,
                        owner_kit.grants,
                        owner_kit.publishing_owners,
                    );
                    ready_tx.send(()).expect("signal serial owner ready");

                    // Turn 1: cons past gc_threshold via real Lisp `(make-list N nil)`,
                    // then hit an eval safe point `(setq ...)`. Threshold GC must be
                    // inhibited for the whole SerialTurn (no direct minor/STW collection
                    // and no `take_pending_young` panic on duplicate pending id_0).
                    let granted1 = port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("Turn 1 granted");
                    let mut t1 = begin_turn(&mut state, home, granted1, &mut port, standalone)
                        .ok()
                        .expect("Turn 1 begins");
                    let threshold = t1.with_world(|ev| {
                        let threshold = ev.tagged_heap.gc_threshold();
                        let n = (threshold / 16) + 8192;
                        let form = format!("(progn (make-list {n} nil) nil)");
                        assert_eq!(eval(ev, &form), "nil");
                        assert!(
                            ev.tagged_heap.bytes_since_gc() >= threshold,
                            "make-list must push era heap debt past gc_threshold"
                        );
                        assert_eq!(eval(ev, "(setq sp-l67c-a 92)"), "92");
                        assert_eq!(
                            ev.tagged_heap.gc_collections(),
                            before,
                            "L6.7c (a): eval safe point inside SerialTurn must not run direct GC"
                        );
                        assert_eq!(
                            ev.tagged_heap.mark_phase(),
                            neovm_value::tagged::gc::MarkPhase::Idle,
                            "L6.7c (a): SerialTurn must not start a direct minor/sweep cycle"
                        );
                        assert!(
                            ev.tagged_heap.bytes_since_gc() >= threshold,
                            "L6.7c (a): debt must remain >= gc_threshold for the keeper's next stop"
                        );
                        assert!(
                            ev.in_active_serial_turn(),
                            "Q4-(b): SerialTurn must mark ACTIVE_SERIAL_TURN to inhibit threshold GC"
                        );
                        assert_eq!(
                            ev.gc_inhibit_depth_for_test(),
                            0,
                            "Q4-(b): SerialTurn must not bump gc_inhibit_depth"
                        );
                        threshold
                    });
                    t1.end(&mut port).ok().expect("Turn 1 ends cleanly");

                    // Turn 2: Stop #2 observes the real Lisp allocation debt via
                    // `should_collect_stopped` and runs a coordinated major collection.
                    let granted2 = port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("Turn 2 granted");
                    let mut t2 = begin_turn(&mut state, home, granted2, &mut port, standalone)
                        .ok()
                        .expect("Turn 2 begins");
                    t2.with_world(|ev| {
                        assert_eq!(
                            ev.tagged_heap.gc_collections(),
                            before + 1,
                            "Stop #2 must collect the SerialTurn's accumulated Lisp debt"
                        );
                        assert!(
                            ev.tagged_heap.bytes_since_gc() < threshold,
                            "Stop #2 collection must reset era heap debt"
                        );
                        assert_eq!(eval(ev, "sp-l67c-a"), "92");
                    });
                    t2.finish_for_release_for_test()
                        .ok()
                        .expect("Turn 2 detaches for release")
                        .give_back_releasing(&mut port, state);
                    retire(port.exit());
                });

                ready_rx.recv_timeout(BOUND).expect("serial owner ready");
                assert_eq!(driver.run(), DriverEnd::Drained);
                runner.join().expect("serial owner joined");
            });

            let mut stopped = stop_retrying(era);
            assert_eq!(
                era.gc_collections_for_test(&stopped).unwrap(),
                before + 1,
                "exactly one keeper collection must have run"
            );
            assert_eq!(era.should_collect_stopped(&mut stopped), Ok(false));
            complete_retrying("verify stop", stopped.complete());
            era.keeper_baton_for_test()
                .uninstall_green_runtime_for_test();
        });
        match outcome {
            Ok((end, ())) => tx.send(Ok(end)).expect("send keeper end"),
            Err(failure) => tx.send(Err(failure.notice())).expect("send keeper notice"),
        }
    });
    let outcome = rx.recv().expect("keeper outcome");
    service.join().expect("keeper service thread");
    let end = outcome.unwrap_or_else(|notice| panic!("L6.7c (a) era refused: {notice:?}"));
    assert!(!neovm_value::tagged::gc::tagged_heap_is_installed());
    let returned = shell.accept_return(end).unwrap();
    finish_fixture(returned, private);
}

#[test]
fn l67c_a_serial_turn_lisp_make_list_past_threshold_empty_frozen_defers_to_keeper_stop() {
    run_l67c_a_serial_turn_make_list_row(false);
}

#[test]
fn l67c_a_serial_turn_lisp_make_list_past_threshold_nonempty_frozen_no_panic() {
    run_l67c_a_serial_turn_make_list_row(true);
}

#[test]
fn l67c_b_serial_turn_cons_without_safepoint_closes_alloc_regions_on_detach() {
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::cache::reset_carrier_tls();
    super::super::source_entry::install_inactive_source_module_probe_for_test();
    let mut source = Box::new(Context::new(crate::test_utils::unit_runtime()));
    source.setup_thread_locals();
    source.gc_collect_exact();
    let private = Value::string("l67c-b-close-alloc-regions");
    source.lexenv = private;
    source.tagged_heap.close_alloc_regions();
    let bootstrap = source.capture_green_bootstrap_for_test();
    let (shell, start) = close(source).prepare_era().unwrap();
    let (tx, rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        let outcome = keeper_serve(start, |era| {
            era.keeper_baton_for_test()
                .install_stowed_green_runtime_for_test(bootstrap);
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let owner_kit = enroll_driver(era, &mut driver, &inbox, O);
            drop(inbox);

            let world_handle = era.keeper_baton_for_test().test_world_handle_for_test();
            let (ready_tx, ready_rx) = mpsc::channel::<()>();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let runner = scope.spawn(move || {
                    let ctx = world_handle.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(owner_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("unseated same-World serial Context detaches");
                    let home = owner_kit.home;
                    let mut port = ChannelPort::new(
                        home.owner,
                        activate(owner_kit.permit, home.heap, home.owner),
                        owner_kit.inbox,
                        owner_kit.grants,
                        owner_kit.publishing_owners,
                    );
                    ready_tx.send(()).expect("signal serial owner ready");

                    // Cons one cell without crossing gc_threshold or hitting a
                    // safe point (leaves cons bump region open unless
                    // detach_serial_owner closes alloc regions).
                    let granted = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("Turn 1 granted");
                    let mut t1 = begin_turn(&mut state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("Turn 1 begins");
                    t1.with_world(|ev| {
                        assert_eq!(eval(ev, "(setq sp-l67c-cons (cons 42 99))"), "(42 . 99)");
                    });
                    t1.finish_for_release_for_test()
                        .ok()
                        .expect("Turn 1 detaches for release")
                        .give_back_releasing(&mut port, state);
                    retire(port.exit());
                });

                ready_rx.recv_timeout(BOUND).expect("serial owner ready");
                assert_eq!(driver.run(), DriverEnd::Drained);
                runner.join().expect("serial owner joined");
            });

            // A keeper stop + collection after the serial turn must see closed
            // alloc regions (no ImageError::RegionsOpen / RegistrationError::OpenRegion).
            let mut stopped = retry_native("post-turn stop", || era.stop());
            let report = retry_native("post-turn collect", || era.collect_requested(&mut stopped));
            assert!(report.major);
            complete_retrying("post-turn stop", stopped.complete());
            era.keeper_baton_for_test()
                .uninstall_green_runtime_for_test();
        });
        match outcome {
            Ok((end, ())) => tx.send(Ok(end)).expect("send keeper end"),
            Err(failure) => tx.send(Err(failure.notice())).expect("send keeper notice"),
        }
    });
    let outcome = rx.recv().expect("keeper outcome");
    service.join().expect("keeper service thread");
    let end = outcome.unwrap_or_else(|notice| panic!("L6.7c (b) era refused: {notice:?}"));
    assert!(!neovm_value::tagged::gc::tagged_heap_is_installed());
    let returned = shell.accept_return(end).unwrap();
    finish_fixture(returned, private);
}

#[test]
fn l67c_a_serial_turn_gc_inhibit_guard_restores_depth_on_normal_and_unwind() {
    use super::super::serial_turn::TicketOwner;

    #[derive(Clone, Copy)]
    struct Local(u64);
    impl TicketOwner for Local {
        type Owner = u64;
        fn owner(&self) -> u64 {
            self.0
        }
    }

    let ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(ev.gc_inhibit_depth_for_test(), 0);
    assert!(!ev.in_active_serial_turn());
    let mut state = OwnerSerialState::new(77, Box::new(ev))
        .ok()
        .expect("fresh Context detaches");

    // Turn 1: ACTIVE_SERIAL_TURN is live (while gc_inhibit_depth stays 0 under
    // `#14342` Q4-(b)) across with_world, caught panic unwind inside with_world,
    // and park/resume.
    let mut t1 = state.begin(Local(77)).ok().expect("turn 1 begins");
    t1.with_world(|ctx| {
        assert!(
            ctx.in_active_serial_turn(),
            "Q4-(b): ACTIVE_SERIAL_TURN must be active inside SerialTurn"
        );
        assert_eq!(
            ctx.gc_inhibit_depth_for_test(),
            0,
            "Q4-(b): SerialTurn must leave gc_inhibit_depth == 0"
        );
    });
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        t1.with_world(|ctx| {
            assert!(ctx.in_active_serial_turn());
            assert_eq!(ctx.gc_inhibit_depth_for_test(), 0);
            panic!("intentional unwind inside SerialTurn::with_world");
        });
    }));
    assert!(unwound.is_err(), "panic must unwind out of with_world");
    t1.with_world(|ctx| {
        assert!(
            ctx.in_active_serial_turn(),
            "ACTIVE_SERIAL_TURN must remain set after caught unwind inside with_world"
        );
        assert_eq!(ctx.gc_inhibit_depth_for_test(), 0);
    });
    let (parked, _) = t1.park("wait").ok().expect("turn 1 parks");
    let mut resumed = parked.resume(Local(77)).ok().expect("turn 1 resumes");
    resumed.with_world(|ctx| {
        assert!(
            ctx.in_active_serial_turn(),
            "park/resume must clear and re-enter ACTIVE_SERIAL_TURN cleanly"
        );
        assert_eq!(ctx.gc_inhibit_depth_for_test(), 0);
    });
    let _ = resumed.end().ok().expect("turn 1 ends");

    // Turn 2: fresh begin after end must re-enter ACTIVE_SERIAL_TURN with depth == 0.
    let mut t2 = state.begin(Local(77)).ok().expect("turn 2 begins");
    t2.with_world(|ctx| {
        assert!(ctx.in_active_serial_turn());
        assert_eq!(ctx.gc_inhibit_depth_for_test(), 0);
    });
    let _ = t2.end().ok().expect("turn 2 ends");
}

// ---------------------------------------------------------------------------
// L6.7c (c): Explicit `(garbage-collect)` and `(garbage-collect-maybe FACTOR)`
// inside a `SerialTurn` (Context side).
// ---------------------------------------------------------------------------

/// Run a live `KeeperEra` over a full `unit_runtime()` World with a stowed
/// `GreenRuntime`, returning cleanly through `finish_fixture`.
fn with_l67c_c_green_era(
    label: &'static str,
    setup_source: impl FnOnce(&mut Context),
    body: impl for<'k, 'service, 'heap> FnOnce(&'k KeeperEra<'service, 'heap>) + Send + 'static,
) {
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::cache::reset_carrier_tls();
    super::super::source_entry::install_inactive_source_module_probe_for_test();
    let mut source = Box::new(Context::new(crate::test_utils::unit_runtime()));
    source.setup_thread_locals();
    setup_source(&mut source);
    source.gc_collect_exact();
    let private = Value::string(label);
    source.lexenv = private;
    source.tagged_heap.close_alloc_regions();
    let bootstrap = source.capture_green_bootstrap_for_test();
    let (shell, start) = close(source).prepare_era().unwrap();
    let (tx, rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        let outcome = keeper_serve(start, |era| {
            era.keeper_baton_for_test()
                .install_stowed_green_runtime_for_test(bootstrap);
            body(era);
            era.keeper_baton_for_test()
                .uninstall_green_runtime_for_test();
        });
        match outcome {
            Ok((end, ())) => tx.send(Ok(end)).expect("send keeper outcome"),
            Err(failure) => tx.send(Err(failure.notice())).expect("send keeper notice"),
        }
    });
    let outcome = rx.recv_timeout(BOUND).expect("keeper outcome");
    service.join().expect("keeper service thread");
    let end = outcome.unwrap_or_else(|notice| panic!("{label} era refused: {notice:?}"));
    assert!(!neovm_value::tagged::gc::tagged_heap_is_installed());
    let returned = shell.accept_return(end).unwrap();
    finish_fixture(returned, private);
}

/// Same as `with_l67c_c_green_era`, for rows that intentionally poison the era.
fn with_l67c_c_poisoned_green_era<R: Send + 'static>(
    label: &'static str,
    body: impl for<'k, 'service, 'heap> FnOnce(&'k KeeperEra<'service, 'heap>) -> R + Send + 'static,
) -> R {
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::cache::reset_carrier_tls();
    super::super::source_entry::install_inactive_source_module_probe_for_test();
    let mut source = Box::new(Context::new(crate::test_utils::unit_runtime()));
    source.setup_thread_locals();
    source.gc_collect_exact();
    let private = Value::string(label);
    source.lexenv = private;
    source.tagged_heap.close_alloc_regions();
    let bootstrap = source.capture_green_bootstrap_for_test();
    let (_shell, start) = close(source).prepare_era().unwrap();
    let (tx, rx) = mpsc::channel();
    let service = std::thread::spawn(move || {
        let outcome = keeper_serve(start, |era| {
            era.keeper_baton_for_test()
                .install_stowed_green_runtime_for_test(bootstrap);
            tx.send(body(era)).expect("send poisoned outcome");
        });
        drop(outcome);
    });
    let result = rx.recv_timeout(BOUND).expect("keeper poisoned outcome");
    service.join().expect("keeper service thread");
    result
}

/// Row 1: Both subr `(garbage-collect)` and bytecode `(garbage-collect)` inside
/// `O`'s `with_world_collectible` turn route through the keeper, hold ring HEAD
/// so queued owner `B` does NOT run between `O`'s park-to-collect and resume,
/// return well-formed heapsize lists, sync `gcs-done` & `gc-elapsed`, and run
/// doomed finalizers + `post-gc-hook` on `O`'s resumed turn.
#[test]
fn l67c_c_serial_turn_garbage_collect_subr_and_bytecode_run_first_and_resume_at_head() {
    with_l67c_c_green_era(
        "l67c-c-row1",
        |src| {
            assert_eq!(eval(src, "(setq l67c-hook-count 0)"), "0");
            assert_eq!(eval(src, "(setq l67c-fin-ran nil)"), "nil");
            assert_eq!(eval(src, "(setq l67c-peer-ran nil)"), "nil");
        },
        |era| {
            let before = {
                let mut stopped = retry_native("baseline stop", || era.stop());
                let report =
                    retry_native("baseline collect", || era.collect_requested(&mut stopped));
                complete_retrying("baseline stop", stopped.complete());
                report.cycle
            };
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o_kit = enroll_driver(era, &mut driver, &inbox, O);
            let b_kit = enroll_driver(era, &mut driver, &inbox, B);
            drop(inbox);

            let world_handle_o = era.keeper_baton_for_test().test_world_handle_for_test();
            let world_handle_b = era.keeper_baton_for_test().test_world_handle_for_test();
            let log = std::sync::Mutex::new(Vec::<&'static str>::new());
            let peer_ran = AtomicBool::new(false);
            let (b_idle_tx, b_idle_rx) = mpsc::channel::<()>();
            let (o_holding_tx, o_holding_rx) = mpsc::channel::<()>();
            let (b_sent_tx, b_sent_rx) = mpsc::channel::<()>();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let log = &log;
                let peer_ran = &peer_ran;

                let owner_b = scope.spawn(move || {
                    let ctx = world_handle_b.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(b_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("B detaches");
                    let home = b_kit.home;
                    let mut port = ChannelPort::new(
                        home.owner,
                        activate(b_kit.permit, home.heap, home.owner),
                        b_kit.inbox,
                        b_kit.grants,
                        b_kit.publishing_owners,
                    );
                    let receipt = port
                        .publish_idle_receipt_for_test()
                        .ok()
                        .expect("B publishes idle");
                    b_idle_tx.send(()).expect("B idle");
                    o_holding_rx.recv_timeout(BOUND).expect("O holds turn");
                    // Enqueue B's request BEFORE O calls (garbage-collect).
                    let granted_b = {
                        b_sent_tx.send(()).expect("B sending request");
                        port.request_turn_with_receipt_for_test(receipt)
                            .ok()
                            .expect("B granted after O ends")
                    };
                    log.lock().expect("log").push("B");
                    let mut tb = begin_turn(&mut state, home, granted_b, &mut port, standalone)
                        .ok()
                        .expect("B begins");
                    tb.with_world(|ev| {
                        assert_eq!(eval(ev, "(setq l67c-peer-ran t)"), "t");
                    });
                    peer_ran.store(true, Ordering::Release);
                    tb.finish_for_release_for_test()
                        .ok()
                        .expect("B detaches for release")
                        .give_back_releasing(&mut port, state);
                    retire(port.exit());
                });

                let owner_o = scope.spawn(move || {
                    b_idle_rx.recv_timeout(BOUND).expect("wait for B idle");
                    let ctx = world_handle_o.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(o_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("O detaches");
                    let home = o_kit.home;
                    let mut raw_port = ChannelPort::new(
                        home.owner,
                        activate(o_kit.permit, home.heap, home.owner),
                        o_kit.inbox,
                        o_kit.grants,
                        o_kit.publishing_owners,
                    );
                    let mut port = EpochPort::new(&mut raw_port);
                    let granted = port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("O granted");
                    let mut turn = begin_turn(&mut state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("O begins");
                    log.lock().expect("log").push("O-enter");
                    turn.with_world_collectible(&mut port, standalone, |ev| {
                        assert_eq!(
                            eval(
                                ev,
                                "(progn
                                   (setq post-gc-hook
                                         (list (lambda ()
                                                 (setq l67c-hook-count (1+ l67c-hook-count)))))
                                   (make-finalizer (lambda () (setq l67c-fin-ran t)))
                                   nil)"
                            ),
                            "nil"
                        );
                        o_holding_tx.send(()).expect("signal B to request");
                        b_sent_rx.recv_timeout(BOUND).expect("B about to request");
                        // Give B a brief moment to land in the keeper inbox ahead of GiveBack.
                        std::thread::sleep(Duration::from_millis(5));

                        let gc_elapsed_0 = ev
                            .eval_str("gc-elapsed")
                            .expect("read gc-elapsed")
                            .as_number_f64()
                            .expect("gc-elapsed number");

                        // 1. Subr `(garbage-collect)`.
                        let stats1 = ev
                            .eval_str("(garbage-collect)")
                            .expect("subr (garbage-collect) succeeds");
                        let buckets1 = neovm_value::value::list_to_vec(&stats1)
                            .expect("subr (garbage-collect) must return heapsize list, not nil");
                        assert!(!buckets1.is_empty());
                        let conses1 = neovm_value::value::list_to_vec(&buckets1[0])
                            .expect("first bucket (conses SIZE USED FREE)");
                        assert_eq!(print_value(&conses1[0]), "conses");
                        assert!(conses1[2].as_int().expect("conses USED") > 0);
                        assert_eq!(ev.tagged_heap.gc_collections(), before + 1);
                        assert_eq!(
                            ev.eval_str("gcs-done").unwrap().as_int().unwrap(),
                            (before + 1) as i64
                        );
                        assert_eq!(eval(ev, "l67c-fin-ran"), "t", "doomed finalizer must run");
                        assert_eq!(eval(ev, "l67c-hook-count"), "1", "post-gc-hook count == 1");
                        assert!(
                            !peer_ran.load(Ordering::Acquire),
                            "HEAD hold: B must not run during O's subr (garbage-collect)"
                        );
                        assert_eq!(eval(ev, "l67c-peer-ran"), "nil");
                        log.lock().expect("log").push("O-after-subr");

                        // 2. Bytecode GC uses the registered native entry.
                        let stats2 = ev
                            .eval_str(
                                r#"(funcall (make-byte-code 0 "\300\040\207" [garbage-collect] 1))"#,
                            )
                            .expect("bytecode (garbage-collect) succeeds");
                        let buckets2 = neovm_value::value::list_to_vec(&stats2)
                            .expect("bytecode (garbage-collect) must return heapsize list");
                        assert!(!buckets2.is_empty());
                        assert_eq!(ev.tagged_heap.gc_collections(), before + 2);
                        assert_eq!(
                            ev.eval_str("gcs-done").unwrap().as_int().unwrap(),
                            (before + 2) as i64
                        );
                        assert_eq!(eval(ev, "l67c-hook-count"), "2", "post-gc-hook count == 2");
                        let gc_elapsed_2 = ev
                            .eval_str("gc-elapsed")
                            .expect("read gc-elapsed")
                            .as_number_f64()
                            .expect("gc-elapsed number");
                        assert!(
                            gc_elapsed_2 >= gc_elapsed_0,
                            "gc-elapsed must be non-decreasing ({gc_elapsed_2} >= {gc_elapsed_0})"
                        );
                        assert!(
                            !peer_ran.load(Ordering::Acquire),
                            "HEAD hold: B must not run during O's bytecode (garbage-collect)"
                        );
                        assert_eq!(eval(ev, "l67c-peer-ran"), "nil");
                        log.lock().expect("log").push("O-after-bytecode");
                    });
                    turn.finish_for_release_for_test()
                        .ok()
                        .expect("O detaches for release")
                        .give_back_releasing(&mut port, state);
                    let grants = port.grants();
                    let calls = port.calls.clone();
                    retire(raw_port.exit());
                    (grants, calls)
                });

                assert_eq!(driver.run(), DriverEnd::Drained);
                let (grants, calls) = owner_o.join().expect("O joined");
                owner_b.join().expect("B joined");
                assert_eq!(
                    *log.lock().expect("log"),
                    ["O-enter", "O-after-subr", "O-after-bytecode", "B"],
                    "O must resume at ring HEAD after both collections before B runs"
                );
                assert_eq!(grants.len(), 3, "initial grant + 2 collect re-grants");
                assert!(grants[1] > grants[0] && grants[2] > grants[1]);
                assert_eq!(
                    calls,
                    [
                        PortCall::Granted(grants[0]),
                        PortCall::GiveBackToCollect,
                        PortCall::Granted(grants[1]),
                        PortCall::GiveBackToCollect,
                        PortCall::Granted(grants[2]),
                        PortCall::GiveBack,
                    ]
                );
            });
        },
    );
}

/// Row 2: A World cons held ONLY in a local `let` binding on the parked
/// `SerialTurn`'s private `lexenv`/`specpdl` survives `(garbage-collect)` via
/// the parked `RootBatchLease`, while >1 `ConsBlock` of unrooted garbage is
/// reclaimed and the lease retires cleanly on resume.
#[test]
fn l67c_c_serial_turn_garbage_collect_preserves_parked_turn_only_roots_and_reclaims_garbage() {
    with_l67c_c_green_era(
        "l67c-c-row2",
        |_src| {},
        |era| {
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o_kit = enroll_driver(era, &mut driver, &inbox, O);
            drop(inbox);

            let world_handle = era.keeper_baton_for_test().test_world_handle_for_test();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let owner = scope.spawn(move || {
                    let ctx = world_handle.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(o_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("O detaches");
                    let home = o_kit.home;
                    let mut port = ChannelPort::new(
                        home.owner,
                        activate(o_kit.permit, home.heap, home.owner),
                        o_kit.inbox,
                        o_kit.grants,
                        o_kit.publishing_owners,
                    );
                    let granted = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("O granted");
                    let mut turn = begin_turn(&mut state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("O begins");
                    turn.with_world_collectible(&mut port, standalone, |ev| {
                        // Track an unrooted vector (>1 ConsBlock of cons garbage
                        // also allocated inside the `let` body below).
                        let unrooted_vec = ev.tagged_heap.alloc_vector(vec![Value::fixnum(909)]);
                        assert!(
                            ev.tagged_heap.owns_heap_value_for_test(unrooted_vec),
                            "unrooted vector must be live before GC"
                        );
                        let gc0 = ev.tagged_heap.gc_collections();
                        let res = eval(
                            ev,
                            "(let ((only-here (cons 707 808)))
                               (make-list 5000 nil)
                               (garbage-collect)
                               only-here)",
                        );
                        assert_eq!(
                            res, "(707 . 808)",
                            "parked-turn-only let-local cons must survive keeper collection"
                        );
                        assert_eq!(
                            ev.tagged_heap.gc_collections(),
                            gc0 + 1,
                            "explicit (garbage-collect) inside let must run keeper collection"
                        );
                        assert!(
                            !ev.tagged_heap.owns_heap_value_for_test(unrooted_vec),
                            "unrooted garbage must be reclaimed by keeper collection"
                        );
                        assert!(
                            ev.with_green_runtime(|r| r.parked_is_empty_for_test()),
                            "parked RootBatchLease must retire cleanly on resume (Q2)"
                        );
                    });
                    turn.finish_for_release_for_test()
                        .ok()
                        .expect("O detaches for release")
                        .give_back_releasing(&mut port, state);
                    retire(port.exit());
                });
                assert_eq!(driver.run(), DriverEnd::Drained);
                owner.join().expect("O joined");
            });
        },
    );
}

/// Row 3: An inner `with_gc_inhibited` inside `with_world_collectible` raises
/// `gc_inhibit_depth` above `inhibit_base`, suppressing subr/bytecode
/// `(garbage-collect)` and `(garbage-collect-maybe 1)` without taking a keeper
/// stop; leaving the inner guard restores explicit `(garbage-collect)` routing.
#[test]
fn l67c_c_serial_turn_inner_inhibit_suppresses_explicit_garbage_collect() {
    with_l67c_c_green_era(
        "l67c-c-row3",
        |_src| {},
        |era| {
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o_kit = enroll_driver(era, &mut driver, &inbox, O);
            drop(inbox);

            let world_handle = era.keeper_baton_for_test().test_world_handle_for_test();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let owner = scope.spawn(move || {
                    let ctx = world_handle.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(o_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("O detaches");
                    let home = o_kit.home;
                    let mut raw_port = ChannelPort::new(
                        home.owner,
                        activate(o_kit.permit, home.heap, home.owner),
                        o_kit.inbox,
                        o_kit.grants,
                        o_kit.publishing_owners,
                    );
                    let mut port = EpochPort::new(&mut raw_port);
                    let granted = port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("O granted");
                    let mut turn = begin_turn(&mut state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("O begins");
                    turn.with_world_collectible(&mut port, standalone, |ev| {
                        let gc0 = ev.tagged_heap.gc_collections();
                        ev.with_gc_inhibited(|inner| {
                            assert_eq!(eval(inner, "(garbage-collect)"), "nil");
                            assert_eq!(
                                eval(
                                    inner,
                                    r#"(funcall (make-byte-code 0 "\300\040\207" [garbage-collect] 1))"#
                                ),
                                "nil"
                            );
                            let _ = eval(inner, "(garbage-collect-maybe 1)");
                            assert_eq!(
                                inner.tagged_heap.gc_collections(),
                                gc0,
                                "inner with_gc_inhibited must suppress all explicit GC without a keeper stop"
                            );
                        });
                        // After leaving inner inhibit, bare (garbage-collect) must collect.
                        let stats = ev
                            .eval_str("(garbage-collect)")
                            .expect("outer bare (garbage-collect) succeeds");
                        assert!(
                            neovm_value::value::list_to_vec(&stats).is_some_and(|b| !b.is_empty()),
                            "leaving inner inhibit must restore explicit (garbage-collect) routing"
                        );
                        assert_eq!(ev.tagged_heap.gc_collections(), gc0 + 1);
                    });
                    turn.finish_for_release_for_test()
                        .ok()
                        .expect("O detaches for release")
                        .give_back_releasing(&mut port, state);
                    let grants = port.grants();
                    retire(raw_port.exit());
                    grants
                });
                assert_eq!(driver.run(), DriverEnd::Drained);
                let grants = owner.join().expect("O joined");
                assert_eq!(
                    grants.len(),
                    2,
                    "exactly one keeper collect stop (none during inner inhibit, one after)"
                );
            });
        },
    );
}

/// `#15237` Q4-(b) `inhibit_base` condition proof:
/// Removing `gc_inhibit_depth += 1` from `SerialHost::enter_turn` sets
/// `with_world_collectible`'s `inhibit_base = 0` so:
/// 1. Normal `with_world_collectible` (`gc_inhibit_depth == 0`) sees
///    `is_explicit_gc_inhibited() == false` and routes explicit `(garbage-collect)`
///    through the keeper while threshold GC stays inhibited (`in_active_serial_turn()`).
/// 2. An OUTER `gc_inhibit_depth > 0` active BEFORE entering `with_world_collectible`
///    keeps `is_explicit_gc_inhibited() == true` and suppresses explicit `(garbage-collect)`
///    with zero keeper collect stops (never accidentally allowing GC under an outer inhibit).
/// 3. Leaving the outer inhibit restores explicit `(garbage-collect)` routing cleanly.
#[test]
fn l67c_c_q4b_outer_and_nested_inhibit_base_preservation() {
    with_l67c_c_green_era(
        "l67c-c-q4b-inhibit-base",
        |_src| {},
        |era| {
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o_kit = enroll_driver(era, &mut driver, &inbox, O);
            drop(inbox);

            let world_handle = era.keeper_baton_for_test().test_world_handle_for_test();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let owner = scope.spawn(move || {
                    let ctx = world_handle.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(o_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("O detaches");
                    let home = o_kit.home;
                    let mut raw_port = ChannelPort::new(
                        home.owner,
                        activate(o_kit.permit, home.heap, home.owner),
                        o_kit.inbox,
                        o_kit.grants,
                        o_kit.publishing_owners,
                    );
                    let mut port = EpochPort::new(&mut raw_port);
                    let granted = port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("O granted");
                    let mut turn = begin_turn(&mut state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("O begins");

                    // Simulate a genuine outer GC inhibit present BEFORE entering
                    // `with_world_collectible`.
                    turn.with_world(|ev| {
                        assert_eq!(ev.gc_inhibit_depth_for_test(), 0);
                        assert!(ev.in_active_serial_turn());
                        ev.set_gc_inhibit_depth_for_test(1);
                    });
                    turn.with_world_collectible(&mut port, standalone, |ev| {
                        let gc0 = ev.tagged_heap.gc_collections();
                        assert_eq!(ev.active_serial_collect_inhibit_base(), Some(0));
                        assert!(
                            ev.is_explicit_gc_inhibited(),
                            "outer gc_inhibit_depth == 1 must stay inhibited inside with_world_collectible"
                        );
                        assert_eq!(eval(ev, "(garbage-collect)"), "nil");
                        assert_eq!(
                            ev.tagged_heap.gc_collections(),
                            gc0,
                            "outer inhibit must take zero keeper collect stops"
                        );
                        ev.set_gc_inhibit_depth_for_test(0);
                        assert!(
                            !ev.is_explicit_gc_inhibited(),
                            "clearing outer inhibit restores explicit GC inside with_world_collectible"
                        );
                        let stats = ev
                            .eval_str("(garbage-collect)")
                            .expect("explicit (garbage-collect) runs once depth == 0");
                        assert!(
                            neovm_value::value::list_to_vec(&stats).is_some_and(|b| !b.is_empty())
                        );
                        assert_eq!(ev.tagged_heap.gc_collections(), gc0 + 1);
                    });
                    turn.finish_for_release_for_test()
                        .ok()
                        .expect("O detaches for release")
                        .give_back_releasing(&mut port, state);
                    let grants = port.grants();
                    retire(raw_port.exit());
                    grants
                });
                assert_eq!(driver.run(), DriverEnd::Drained);
                let grants = owner.join().expect("O joined");
                assert_eq!(
                    grants.len(),
                    2,
                    "exactly one keeper collect stop (none during outer inhibit, one after)"
                );
            });
        },
    );
}

/// Row 4: `(garbage-collect-maybe 10)` inside `with_world_collectible` routes
/// through the keeper when allocation exceeds `threshold / 10`, resets debt,
/// and a subsequent `(garbage-collect-maybe 1)` returns `nil` without collecting.
#[test]
fn l67c_c_serial_turn_garbage_collect_maybe_routes_through_keeper_when_threshold_met() {
    with_l67c_c_green_era(
        "l67c-c-row4",
        |_src| {},
        |era| {
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o_kit = enroll_driver(era, &mut driver, &inbox, O);
            drop(inbox);

            let world_handle = era.keeper_baton_for_test().test_world_handle_for_test();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let owner = scope.spawn(move || {
                    let ctx = world_handle.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(o_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("O detaches");
                    let home = o_kit.home;
                    let mut raw_port = ChannelPort::new(
                        home.owner,
                        activate(o_kit.permit, home.heap, home.owner),
                        o_kit.inbox,
                        o_kit.grants,
                        o_kit.publishing_owners,
                    );
                    let mut port = EpochPort::new(&mut raw_port);
                    let granted = port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("O granted");
                    let mut turn = begin_turn(&mut state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("O begins");
                    turn.with_world_collectible(&mut port, standalone, |ev| {
                        let gc0 = ev.tagged_heap.gc_collections();
                        let threshold = ev.tagged_heap.gc_threshold();
                        // Allocate ~25% of threshold (above threshold/10, below threshold).
                        let n = (threshold / 64).max(4096);
                        let form = format!("(progn (make-list {n} nil) nil)");
                        assert_eq!(eval(ev, &form), "nil");
                        assert_eq!(ev.tagged_heap.gc_collections(), gc0);
                        assert_eq!(
                            eval(ev, "(garbage-collect-maybe 10)"),
                            "t",
                            "(garbage-collect-maybe 10) must fire when debt > threshold/10"
                        );
                        assert_eq!(
                            ev.tagged_heap.gc_collections(),
                            gc0 + 1,
                            "(garbage-collect-maybe 10) must route through keeper stop"
                        );
                        assert!(
                            ev.tagged_heap.bytes_since_gc_exact() < threshold / 10,
                            "keeper collection must reset era heap debt"
                        );
                        assert_eq!(
                            eval(ev, "(garbage-collect-maybe 1)"),
                            "nil",
                            "subsequent (garbage-collect-maybe 1) must return nil without collecting"
                        );
                        assert_eq!(ev.tagged_heap.gc_collections(), gc0 + 1);
                    });
                    turn.finish_for_release_for_test()
                        .ok()
                        .expect("O detaches for release")
                        .give_back_releasing(&mut port, state);
                    let grants = port.grants();
                    retire(raw_port.exit());
                    grants
                });
                assert_eq!(driver.run(), DriverEnd::Drained);
                let grants = owner.join().expect("O joined");
                assert_eq!(grants.len(), 2, "initial grant + 1 collect re-grant");
            });
        },
    );
}

/// Row 5: When the keeper's collecting stop fails and poisons the era, explicit
/// `(garbage-collect)` inside `with_world_collectible` fails closed cleanly
/// without returning to Lisp or running direct `TaggedHeap` collection, leaves
/// carrier TLS parked, and leaves `OwnerSerialState` in a valid dormant state
/// (`is_detached_for_test() == true`, Catch 1).
#[test]
fn l67c_c_serial_turn_collect_poisoned_era_fails_closed_without_direct_gc() {
    let (end, unwound_err, tls_down, dormant_detached, gc_after_eq_before) =
        with_l67c_c_poisoned_green_era("l67c-c-row5", |era| {
            // Drain baseline debt so Turn 1 does not trigger an automatic
            // collection before O reaches explicit `(garbage-collect)`.
            let before = {
                let mut stopped = retry_native("baseline stop", || era.stop());
                let report =
                    retry_native("baseline collect", || era.collect_requested(&mut stopped));
                complete_retrying("baseline stop", stopped.complete());
                report.cycle
            };
            // Retire a helper owner with a closed owner-cons lease and poison
            // the cons allocator so the NEXT `collect_requested` refuses with
            // `RendezvousError::Publication`.
            let lease_permit = era.register(B, 0).expect("register leased owner");
            let lease_key = lease_permit.key();
            let heap = era.heap_identity();
            std::thread::scope(|scope| {
                let (parked_tx, parked_rx) = mpsc::channel::<()>();
                let (retire_tx, retire_rx) = mpsc::channel::<()>();
                let leased = scope.spawn(move || {
                    let mut owner = activate(lease_permit, heap, B);
                    retry_native("enter native", || owner.enter_native(&[]));
                    parked_tx.send(()).expect("leased parked");
                    retire_rx.recv_timeout(BOUND).expect("retire leased");
                    retire(owner);
                });
                parked_rx.recv_timeout(BOUND).expect("leased parked");
                let stopped = stop_retrying(era);
                era.grant_closed_owner_cons_lease_for_test(&stopped, lease_key)
                    .unwrap();
                era.poison_cons_allocator_for_test(&stopped).unwrap();
                complete_retrying("poison-setup stop", stopped.complete());
                retire_tx.send(()).expect("retire leased");
                leased.join().expect("leased owner");
            });

            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o_kit = enroll_driver(era, &mut driver, &inbox, O);
            drop(inbox);

            let world_handle = era.keeper_baton_for_test().test_world_handle_for_test();
            std::thread::scope(|scope| {
                let owner = scope.spawn(move || {
                    let ctx = world_handle.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(o_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("O detaches");
                    let home = o_kit.home;
                    let mut port = ChannelPort::new(
                        home.owner,
                        activate(o_kit.permit, home.heap, home.owner),
                        o_kit.inbox,
                        o_kit.grants,
                        o_kit.publishing_owners,
                    );
                    let granted = port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("O Turn 1 granted");
                    let mut gc_before_call = before;
                    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let mut turn = begin_turn(&mut state, home, granted, &mut port, standalone)
                            .ok()
                            .expect("O begins Turn 1");
                        turn.with_world_collectible(&mut port, standalone, |ev| {
                            gc_before_call = ev.tagged_heap.gc_collections();
                            // Call `builtin_garbage_collect` directly so the poisoned
                            // cons allocator is not touched by `eval_str` parsing first.
                            let _ =
                                crate::emacs_core::builtins::builtin_garbage_collect(ev, vec![]);
                        });
                        let _ = turn.end(&mut port);
                    }));
                    let tls_down = !neovm_value::tagged::gc::tagged_heap_is_installed();
                    let dormant_detached = state.is_detached_for_test();
                    drop(port.exit());
                    drop_shared_owner_state_without_ticket_for_test(state);
                    crate::emacs_core::eval::green::clear_current_thread_observations_without_ticket();
                    (
                        unwound.is_err(),
                        tls_down,
                        dormant_detached,
                        gc_before_call == before,
                    )
                });
                let end = driver.run();
                let (unwound_err, tls_down, dormant_detached, gc_eq) =
                    owner.join().expect("O joined");
                (end, unwound_err, tls_down, dormant_detached, gc_eq)
            })
        });
    assert_eq!(
        end,
        DriverEnd::Poisoned(Breach::Rendezvous(RendezvousError::Publication)),
        "poisoned cons allocator must poison the driver on collect_requested"
    );
    assert!(
        unwound_err,
        "poisoned era collection must fail closed (panic) instead of returning to Lisp or running direct GC"
    );
    assert!(
        tls_down,
        "fail-closed poison unwind must leave carrier TLS parked"
    );
    assert!(
        dormant_detached,
        "Catch 1: DormantContext::detached must be Some(...) after poisoned collect unwind"
    );
    assert!(gc_after_eq_before);
}

/// Fault-injecting wrapper over `ChannelPort` for Row 6 (D1): panics on the
/// follow-up `request_turn()` right inside the `Driver::head_hold` window
/// (after `give_back_to_collect` has armed `head_hold` and before `Request` is
/// sent), proving `HeadHoldExitGuard` sends `KeeperMsg::Exit` via
/// `abandon_head_hold()` so the era never deadlocks.
struct PanicDuringHeadHoldPort<'p, 'era> {
    port: &'p mut ChannelPort<'era>,
    saw_collect_give_back: bool,
    abandoned_head_hold: bool,
}

impl KeeperPort for PanicDuringHeadHoldPort<'_, '_> {
    type LendGuard = ChannelLend;
    type CollectReply = CollectReply;

    fn give_back(&mut self, returned: ReturnedSerialTicket) {
        self.port.give_back(returned);
    }

    fn give_back_to_collect(&mut self, returned: ReturnedSerialTicket, reply: CollectReply) {
        self.saw_collect_give_back = true;
        self.port.give_back_to_collect(returned, reply);
    }

    fn request_turn_rootless(
        &mut self,
        witness: &RootlessTurnWitness,
    ) -> Result<(Grant, ChannelLend), PortRefusal> {
        if self.saw_collect_give_back {
            panic!("intentional unwind during Driver::head_hold window (D1 Row 6)");
        }
        self.port.request_turn_rootless(witness)
    }

    fn refuse(&mut self, ticket: StoppedSerialTicket, reason: ReceiveReason) {
        self.port.refuse(ticket, reason);
    }

    fn abandon_head_hold(&mut self) {
        self.abandoned_head_hold = true;
        self.port.abandon_head_hold();
    }

    fn collect_root_epoch(&self) -> Option<neovm_value::tagged::gc::FacadeEpochRetention> {
        self.port.collect_root_epoch()
    }
}

/// Row 6 (D1): If `O` unwinds during the `Driver::head_hold` window (after
/// `give_back_to_collect` and before its follow-up `Request`), `HeadHoldExitGuard`
/// invokes `KeeperPort::abandon_head_hold()` (`KeeperMsg::Exit`), releasing
/// `Driver::head_hold` so the requested collection still runs, enrolled peer `B`
/// gets its turn, and `Driver::run()` drains cleanly (`DriverEnd::Drained`)
/// within `BOUND`.
#[test]
fn l67c_c_serial_turn_collect_unwind_during_head_hold_releases_head_via_exit() {
    with_l67c_c_green_era(
        "l67c-c-row6",
        |src| {
            assert_eq!(eval(src, "(setq l67c-row6-b-ran nil)"), "nil");
        },
        |era| {
            let before = {
                let mut stopped = retry_native("baseline stop", || era.stop());
                let report =
                    retry_native("baseline collect", || era.collect_requested(&mut stopped));
                complete_retrying("baseline stop", stopped.complete());
                report.cycle
            };
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o_kit = enroll_driver(era, &mut driver, &inbox, O);
            let b_kit = enroll_driver(era, &mut driver, &inbox, B);
            drop(inbox);

            let world_handle_o = era.keeper_baton_for_test().test_world_handle_for_test();
            let world_handle_b = era.keeper_baton_for_test().test_world_handle_for_test();
            let (b_idle_tx, b_idle_rx) = mpsc::channel::<()>();
            let (o_holding_tx, o_holding_rx) = mpsc::channel::<()>();
            let (b_sent_tx, b_sent_rx) = mpsc::channel::<()>();
            let (retire_o_tx, retire_o_rx) = mpsc::channel::<()>();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let owner_b = scope.spawn(move || {
                    let ctx = world_handle_b.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(b_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("B detaches");
                    let home = b_kit.home;
                    let mut port = ChannelPort::new(
                        home.owner,
                        activate(b_kit.permit, home.heap, home.owner),
                        b_kit.inbox,
                        b_kit.grants,
                        b_kit.publishing_owners,
                    );
                    let receipt = port
                        .publish_idle_receipt_for_test()
                        .ok()
                        .expect("B publishes idle");
                    b_idle_tx.send(()).expect("B idle");
                    o_holding_rx.recv_timeout(BOUND).expect("O holds turn");
                    b_sent_tx.send(()).expect("B requesting");
                    let granted_b = port
                        .request_turn_with_receipt_for_test(receipt)
                        .ok()
                        .expect("B granted after O exits head_hold");
                    let mut tb = begin_turn(&mut state, home, granted_b, &mut port, standalone)
                        .ok()
                        .expect("B begins");
                    let gc_seen_by_b = tb.with_world(|ev| {
                        assert_eq!(eval(ev, "(setq l67c-row6-b-ran t)"), "t");
                        ev.tagged_heap.gc_collections()
                    });
                    tb.finish_for_release_for_test()
                        .ok()
                        .expect("B detaches for release")
                        .give_back_releasing(&mut port, state);
                    retire(port.exit());
                    gc_seen_by_b
                });

                let owner_o = scope.spawn(move || {
                    b_idle_rx.recv_timeout(BOUND).expect("wait for B idle");
                    let ctx = world_handle_o.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(o_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("O detaches");
                    let home = o_kit.home;
                    let mut raw_port = ChannelPort::new(
                        home.owner,
                        activate(o_kit.permit, home.heap, home.owner),
                        o_kit.inbox,
                        o_kit.grants,
                        o_kit.publishing_owners,
                    );
                    let mut fault_port = PanicDuringHeadHoldPort {
                        port: &mut raw_port,
                        saw_collect_give_back: false,
                        abandoned_head_hold: false,
                    };
                    let granted = fault_port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("O Turn 1 granted");
                    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let mut turn =
                            begin_turn(&mut state, home, granted, &mut fault_port, standalone)
                                .ok()
                                .expect("O begins Turn 1");
                        turn.with_world_collectible(&mut fault_port, standalone, |ev| {
                            o_holding_tx.send(()).expect("signal B");
                            b_sent_rx.recv_timeout(BOUND).expect("B requesting");
                            std::thread::sleep(Duration::from_millis(5));
                            let _ = ev.eval_str("(garbage-collect)");
                        });
                        let _ = turn.end(&mut fault_port);
                    }));
                    let saw_gb = fault_port.saw_collect_give_back;
                    let abandoned = fault_port.abandoned_head_hold;
                    let tls_down = !neovm_value::tagged::gc::tagged_heap_is_installed();
                    let dormant_detached = state.is_detached_for_test();
                    retire(raw_port.exit());
                    retire_o_rx.recv_timeout(BOUND).expect("O teardown");
                    drop_shared_owner_state_without_ticket_for_test(state);
                    crate::emacs_core::eval::green::clear_current_thread_observations_without_ticket();
                    (
                        unwound.is_err(),
                        saw_gb,
                        abandoned,
                        tls_down,
                        dormant_detached,
                    )
                });

                assert_eq!(driver.run(), DriverEnd::Drained);
                retire_o_tx.send(()).expect("allow O drop");
                let (unwound_err, saw_gb, abandoned, tls_down, dormant_detached) =
                    owner_o.join().expect("O joined");
                let gc_seen_by_b = owner_b.join().expect("B joined");
                assert!(unwound_err, "Row 6 must unwind during head_hold window");
                assert!(saw_gb, "O must have sent GiveBackToCollect");
                assert!(
                    abandoned,
                    "D1: HeadHoldExitGuard must invoke abandon_head_hold() on unwind"
                );
                assert!(
                    tls_down,
                    "unwind during head_hold leaves carrier TLS parked"
                );
                assert!(
                    dormant_detached,
                    "Catch 1: DormantContext::detached stays Some(...) after unwind"
                );
                assert_eq!(
                    gc_seen_by_b,
                    before + 1,
                    "Driver::exit (Loom L16) must still run O's requested collection before granting B"
                );
            });
            // F4: O unwound before reattach; World teardown retires O's
            // serial_parked lease cleanly (mirroring GreenRuntime::finish_terminated_roots),
            // so `uninstall_green_runtime_for_test` sees empty registry and
            // `finish_returned_fixture` asserts `!facade_mark_is_excluded()`.
            era.keeper_baton_for_test()
                .finish_abandoned_serial_parked_roots_for_test();
        },
    );
}

/// F1 (HIGH): Inside a `SerialTurn::with_world_collectible` turn under default
/// `feature = "jit"`, redefining an active bytecode function while a backtrace
/// frame records its symbol pushes a pin into `REDEFINED_PINS`. Across
/// `(garbage-collect)` park/resume, `ParkedJit::resume` MUST restore that pin
/// using the explicit heap identity (even before `resume_owner` installs heap
/// TLS), so the pin survives and keeps the old bytecode object alive across a
/// second collection while the frame is still live.
#[cfg(feature = "jit")]
#[test]
fn l67c_c_serial_turn_collect_preserves_jit_redefined_function_pin() {
    with_l67c_c_green_era(
        "l67c-c-f1-jit-pin",
        |src| {
            assert_eq!(
                eval(
                    src,
                    r#"(progn
                         (fset 'l67c-f1-inner
                               (lambda ()
                                 (fset 'l67c-f1-fn (make-byte-code 0 "\300\207" [99] 1))
                                 (garbage-collect)
                                 (garbage-collect)
                                 'ok))
                         (fset 'l67c-f1-fn
                               (make-byte-code 0 "\300\040\207" [l67c-f1-inner] 1))
                         nil)"#
                ),
                "nil"
            );
        },
        |era| {
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o_kit = enroll_driver(era, &mut driver, &inbox, O);
            drop(inbox);

            let world_handle = era.keeper_baton_for_test().test_world_handle_for_test();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let owner = scope.spawn(move || {
                    let ctx = world_handle.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(o_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("O detaches");
                    let home = o_kit.home;
                    let mut port = ChannelPort::new(
                        home.owner,
                        activate(o_kit.permit, home.heap, home.owner),
                        o_kit.inbox,
                        o_kit.grants,
                        o_kit.publishing_owners,
                    );
                    let granted = port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("O granted");
                    let mut turn = begin_turn(&mut state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("O begins");
                    turn.with_world_collectible(&mut port, standalone, |ev| {
                        let orig = ev
                            .eval_str("(symbol-function 'l67c-f1-fn)")
                            .expect("read original bytecode function");
                        assert!(orig.is_bytecode(), "positive control: orig is bytecode");
                        let gc0 = ev.tagged_heap.gc_collections();
                        assert_eq!(eval(ev, "(l67c-f1-fn)"), "ok");
                        assert_eq!(
                            ev.tagged_heap.gc_collections(),
                            gc0 + 2,
                            "both explicit (garbage-collect) calls inside l67c-f1-inner ran"
                        );
                        assert!(
                            crate::emacs_core::jit::cache::has_redefined_pins(),
                            "F1: ParkedJit::resume must restore redefined-function pin across collect reattach"
                        );
                        assert!(
                            ev.tagged_heap.owns_heap_value_for_test(orig),
                            "F1: pinned old bytecode function must stay alive across the second collect while frame was live"
                        );
                    });
                    turn.finish_for_release_for_test()
                        .ok()
                        .expect("O detaches for release")
                        .give_back_releasing(&mut port, state);
                    retire(port.exit());
                });
                assert_eq!(driver.run(), DriverEnd::Drained);
                owner.join().expect("O joined");
            });
        },
    );
}

/// F2 (MEDIUM): Every permanent non-`Poisoned` `RendezvousError` from
/// `ChannelPort::publish()` (`WrongThread`, `Identity`, `Loan`, `Publication`,
/// `Generation`, `Capacity`) must map to `PortRefusal::Failed` (never
/// transient `PortRefusal::Retry`), keeping only `Busy` transient so
/// `resume_ticket_for_collect` fails closed instead of spinning forever while
/// `Driver::head_hold` stands.
#[test]
fn l67c_c_channel_port_permanent_publish_error_is_not_transient_retry() {
    assert_eq!(
        ChannelPort::map_publish_error(RendezvousError::Poisoned),
        PortRefusal::Poisoned
    );
    assert_eq!(
        ChannelPort::map_publish_error(RendezvousError::Busy),
        PortRefusal::Retry
    );
    for permanent in [
        RendezvousError::Identity,
        RendezvousError::Loan,
        RendezvousError::Publication,
        RendezvousError::Generation,
        RendezvousError::Readers,
        RendezvousError::Capacity,
        RendezvousError::Root,
        RendezvousError::Registration(neovm_value::tagged::gc::RegistrationError::WrongThread),
        RendezvousError::TelemetryStoppedGcUnavailable,
    ] {
        assert_eq!(
            ChannelPort::map_publish_error(permanent),
            PortRefusal::Failed,
            "F2: permanent {permanent:?} must map to PortRefusal::Failed, not transient Retry"
        );
    }
}

/// Fault-injecting wrapper for F2 live test: returns `Err(PortRefusal::Failed)`
/// on the follow-up `request_turn()` while `Driver::head_hold` stands.
struct PermanentFailDuringHeadHoldPort<'p, 'era> {
    port: &'p mut ChannelPort<'era>,
    saw_collect_give_back: bool,
    request_attempts_after_give_back: usize,
    abandoned_head_hold: bool,
}

impl KeeperPort for PermanentFailDuringHeadHoldPort<'_, '_> {
    type LendGuard = ChannelLend;
    type CollectReply = CollectReply;

    fn give_back(&mut self, returned: ReturnedSerialTicket) {
        self.port.give_back(returned);
    }

    fn give_back_to_collect(&mut self, returned: ReturnedSerialTicket, reply: CollectReply) {
        self.saw_collect_give_back = true;
        self.port.give_back_to_collect(returned, reply);
    }

    fn request_turn_rootless(
        &mut self,
        witness: &RootlessTurnWitness,
    ) -> Result<(Grant, ChannelLend), PortRefusal> {
        if self.saw_collect_give_back {
            self.request_attempts_after_give_back += 1;
            return Err(PortRefusal::Failed);
        }
        self.port.request_turn_rootless(witness)
    }

    fn refuse(&mut self, ticket: StoppedSerialTicket, reason: ReceiveReason) {
        self.port.refuse(ticket, reason);
    }

    fn abandon_head_hold(&mut self) {
        self.abandoned_head_hold = true;
        self.port.abandon_head_hold();
    }

    fn collect_root_epoch(&self) -> Option<neovm_value::tagged::gc::FacadeEpochRetention> {
        self.port.collect_root_epoch()
    }
}

/// F2 + F4 live row: when the follow-up `request_turn()` returns permanent
/// `PortRefusal::Failed` while `Driver::head_hold` stands and peer `B` is
/// enrolled holding an inbox clone, `resume_ticket_for_collect` breaks out
/// after 1 attempt (no infinite spin), `HeadHoldExitGuard` sends
/// `KeeperMsg::Exit` via `abandon_head_hold()`, the requested collection still
/// runs, `B` runs, `Driver::run()` drains cleanly, and World teardown retires
/// the parked `RootBatchLease` with `!facade_mark_is_excluded()` (F4).
#[test]
fn l67c_c_serial_turn_collect_permanent_port_failure_releases_head_via_exit() {
    with_l67c_c_green_era(
        "l67c-c-f2-live-perm-fail",
        |src| {
            assert_eq!(eval(src, "(setq l67c-f2-b-ran nil)"), "nil");
        },
        |era| {
            let before = {
                let mut stopped = retry_native("baseline stop", || era.stop());
                let report =
                    retry_native("baseline collect", || era.collect_requested(&mut stopped));
                complete_retrying("baseline stop", stopped.complete());
                report.cycle
            };
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o_kit = enroll_driver(era, &mut driver, &inbox, O);
            let b_kit = enroll_driver(era, &mut driver, &inbox, B);
            drop(inbox);

            let world_handle_o = era.keeper_baton_for_test().test_world_handle_for_test();
            let world_handle_b = era.keeper_baton_for_test().test_world_handle_for_test();
            let (b_idle_tx, b_idle_rx) = mpsc::channel::<()>();
            let (o_holding_tx, o_holding_rx) = mpsc::channel::<()>();
            let (b_sent_tx, b_sent_rx) = mpsc::channel::<()>();
            let (retire_o_tx, retire_o_rx) = mpsc::channel::<()>();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let owner_b = scope.spawn(move || {
                    let ctx = world_handle_b.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(b_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("B detaches");
                    let home = b_kit.home;
                    let mut port = ChannelPort::new(
                        home.owner,
                        activate(b_kit.permit, home.heap, home.owner),
                        b_kit.inbox,
                        b_kit.grants,
                        b_kit.publishing_owners,
                    );
                    let receipt = port
                        .publish_idle_receipt_for_test()
                        .ok()
                        .expect("B publishes idle");
                    b_idle_tx.send(()).expect("B idle");
                    o_holding_rx.recv_timeout(BOUND).expect("O holds turn");
                    b_sent_tx.send(()).expect("B requesting");
                    let granted_b = port
                        .request_turn_with_receipt_for_test(receipt)
                        .ok()
                        .expect("B granted after O releases head_hold");
                    let mut tb = begin_turn(&mut state, home, granted_b, &mut port, standalone)
                        .ok()
                        .expect("B begins");
                    let gc_seen_by_b = tb.with_world(|ev| {
                        assert_eq!(eval(ev, "(setq l67c-f2-b-ran t)"), "t");
                        ev.tagged_heap.gc_collections()
                    });
                    tb.finish_for_release_for_test()
                        .ok()
                        .expect("B detaches for release")
                        .give_back_releasing(&mut port, state);
                    retire(port.exit());
                    gc_seen_by_b
                });

                let owner_o = scope.spawn(move || {
                    b_idle_rx.recv_timeout(BOUND).expect("wait for B idle");
                    let ctx = world_handle_o.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(o_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("O detaches");
                    let home = o_kit.home;
                    let mut raw_port = ChannelPort::new(
                        home.owner,
                        activate(o_kit.permit, home.heap, home.owner),
                        o_kit.inbox,
                        o_kit.grants,
                        o_kit.publishing_owners,
                    );
                    let mut fault_port = PermanentFailDuringHeadHoldPort {
                        port: &mut raw_port,
                        saw_collect_give_back: false,
                        request_attempts_after_give_back: 0,
                        abandoned_head_hold: false,
                    };
                    let granted = fault_port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("O Turn 1 granted");
                    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let mut turn =
                            begin_turn(&mut state, home, granted, &mut fault_port, standalone)
                                .ok()
                                .expect("O begins Turn 1");
                        turn.with_world_collectible(&mut fault_port, standalone, |ev| {
                            o_holding_tx.send(()).expect("signal B");
                            b_sent_rx.recv_timeout(BOUND).expect("B requesting");
                            std::thread::sleep(Duration::from_millis(5));
                            let _ = ev.eval_str("(garbage-collect)");
                        });
                        let _ = turn.end(&mut fault_port);
                    }));
                    let attempts = fault_port.request_attempts_after_give_back;
                    let abandoned = fault_port.abandoned_head_hold;
                    let tls_down = !neovm_value::tagged::gc::tagged_heap_is_installed();
                    let dormant_detached = state.is_detached_for_test();
                    retire(raw_port.exit());
                    retire_o_rx.recv_timeout(BOUND).expect("O teardown");
                    drop_shared_owner_state_without_ticket_for_test(state);
                    crate::emacs_core::eval::green::clear_current_thread_observations_without_ticket();
                    (
                        unwound.is_err(),
                        attempts,
                        abandoned,
                        tls_down,
                        dormant_detached,
                    )
                });

                assert_eq!(driver.run(), DriverEnd::Drained);
                retire_o_tx.send(()).expect("allow O drop");
                let (unwound_err, attempts, abandoned, tls_down, dormant_detached) =
                    owner_o.join().expect("O joined");
                let gc_seen_by_b = owner_b.join().expect("B joined");
                assert!(unwound_err, "F2: permanent port failure must fail closed");
                assert_eq!(
                    attempts, 1,
                    "F2: permanent PortRefusal::Failed must break immediately without spinning"
                );
                assert!(
                    abandoned,
                    "F2: HeadHoldExitGuard must invoke abandon_head_hold() on permanent failure"
                );
                assert!(tls_down);
                assert!(dormant_detached);
                assert_eq!(gc_seen_by_b, before + 1);
            });
            era.keeper_baton_for_test()
                .finish_abandoned_serial_parked_roots_for_test();
        },
    );
}

/// F3 (MEDIUM): An unbridged `SerialTurn` entered via raw `LiveSerial::with_world`
/// must unconditionally inhibit explicit `(garbage-collect)` (subr and bytecode),
/// `(garbage-collect-maybe 1)`, and direct `Context::gc_collect_exact()` even
/// when `NEOVM_HASH_TEST_PARITY=off`, never falling through to direct
/// `TaggedHeap` STW collection inside an open parallel era.
#[test]
fn l67c_c_raw_with_world_inhibits_explicit_gc_and_direct_collect() {
    with_l67c_c_green_era(
        "l67c-c-f3-raw-with-world",
        |_src| {},
        |era| {
            let before = {
                let mut stopped = retry_native("baseline stop", || era.stop());
                let report =
                    retry_native("baseline collect", || era.collect_requested(&mut stopped));
                complete_retrying("baseline stop", stopped.complete());
                report.cycle
            };
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o_kit = enroll_driver(era, &mut driver, &inbox, O);
            drop(inbox);

            let world_handle = era.keeper_baton_for_test().test_world_handle_for_test();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let owner = scope.spawn(move || {
                    let ctx = world_handle.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(o_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("O detaches");
                    let home = o_kit.home;
                    let mut port = ChannelPort::new(
                        home.owner,
                        activate(o_kit.permit, home.heap, home.owner),
                        o_kit.inbox,
                        o_kit.grants,
                        o_kit.publishing_owners,
                    );
                    let granted = port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("O granted");
                    let mut turn = begin_turn(&mut state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("O begins");
                    // Raw `with_world` (no `with_world_collectible` bridge).
                    turn.with_world(|ev| {
                        assert_eq!(
                            eval(ev, "(garbage-collect)"),
                            "nil",
                            "F3: subr (garbage-collect) in raw with_world must return nil"
                        );
                        assert_eq!(
                            eval(
                                ev,
                                r#"(funcall (make-byte-code 0 "\300\040\207" [garbage-collect] 1))"#
                            ),
                            "nil",
                            "F3: bytecode (garbage-collect) in raw with_world must return nil"
                        );
                        let threshold = ev.tagged_heap.gc_threshold();
                        let n = (threshold / 16) + 4096;
                        let form = format!("(progn (make-list {n} nil) nil)");
                        assert_eq!(eval(ev, &form), "nil");
                        let _ = eval(ev, "(garbage-collect-maybe 1)");
                        assert_eq!(
                            ev.tagged_heap.gc_collections(),
                            before,
                            "F3: explicit Lisp GC inside raw with_world must not run direct TaggedHeap GC"
                        );
                        // Direct Rust `gc_collect_exact()` inside raw `with_world` must also not run direct STW GC.
                        ev.gc_collect_exact();
                        assert_eq!(
                            ev.tagged_heap.gc_collections(),
                            before,
                            "F3: direct gc_collect_exact() inside raw with_world must not run direct TaggedHeap GC"
                        );
                        assert_eq!(
                            ev.tagged_heap.mark_phase(),
                            neovm_value::tagged::gc::MarkPhase::Idle
                        );
                    });
                    turn.finish_for_release_for_test()
                        .ok()
                        .expect("O detaches for release")
                        .give_back_releasing(&mut port, state);
                    retire(port.exit());
                });
                assert_eq!(driver.run(), DriverEnd::Drained);
                owner.join().expect("O joined");
            });
        },
    );
}

#[test]
fn phase_0c_detach_serial_owner_for_collect_panics_inside_heap_mut_closure() {
    with_l67c_c_green_era(
        "phase-0c-detach-for-collect-guard",
        |_src| {},
        |era| {
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let o_kit = enroll_driver(era, &mut driver, &inbox, O);
            drop(inbox);

            let world_handle = era.keeper_baton_for_test().test_world_handle_for_test();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                let owner = scope.spawn(move || {
                    let ctx = world_handle.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(o_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("O detaches");
                    let home = o_kit.home;
                    let mut raw_port = ChannelPort::new(
                        home.owner,
                        activate(o_kit.permit, home.heap, home.owner),
                        o_kit.inbox,
                        o_kit.grants,
                        o_kit.publishing_owners,
                    );
                    let mut port = EpochPort::new(&mut raw_port);
                    let granted = port.request_turn_rootless(&RootlessTurnWitness::for_test()).ok().expect("O granted");
                    let mut turn = begin_turn(&mut state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("O begins");
                    turn.with_world_collectible(&mut port, standalone, |ev| {
                        let v = ev.eval_str("(vector 1 2)").expect("allocate vector");
                        neovm_value::tagged::mutate::with_vector_data_mut(v, |outer| {
                            outer[0] = neovm_value::value::Value::fixnum(30);
                            // Calls `bridge(ev)` -> `detach_serial_owner_for_collect`
                            // directly without passing through `gc_collect_from_current_roots_impl_flow`.
                            let panicked =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    let _ = ev.gc_collect_serial_turn();
                                }));
                            assert!(
                                panicked.is_err(),
                                "detach_serial_owner_for_collect inside active heap mutation closure must panic before AbortOnPanic"
                            );
                            assert_eq!(outer[0], neovm_value::value::Value::fixnum(30));
                        })
                        .expect("vector mutation succeeded");
                    });
                    turn.finish_for_release_for_test()
                        .ok()
                        .expect("O detaches for release after caught panic")
                        .give_back_releasing(&mut port, state);
                    drop(port);
                    retire(raw_port.exit());
                });
                assert_eq!(driver.run(), DriverEnd::Drained);
                owner.join().expect("O joined");
            });
        },
    );
}

#[test]
#[should_panic(expected = "sentinel body panic must surface")]
fn l67a_with_live_era_propagates_body_panic_without_recv_error_masking() {
    with_live_era("l67a-panic-prop", |_era| {
        panic!("sentinel body panic must surface");
    });
}

#[test]
fn shared_owner_serial_state_dropped_off_ticket_panics_immediately() {
    use crate::emacs_core::eval::ThreadingMode;

    let mut main =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let baton = main.start_green_runtime().expect("start Green runtime");
    let main_state: State = OwnerSerialState::new(1, Box::new(main))
        .ok()
        .expect("detach main and stow World carriers");
    let (to_main, from_worker) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        baton.enter();
        let owner = Context::new_green_owner(&baton);
        let state: State = OwnerSerialState::new(91, Box::new(owner))
            .ok()
            .expect("peer detaches cleanly");
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            drop(state);
        }));
        let payload =
            caught.expect_err("dropping shared-World OwnerSerialState off-ticket must panic");
        let msg = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("");
        assert!(
            msg.contains(
                "shared-World OwnerSerialState<Context, _> dropped without holding a serial ticket"
            ),
            "unexpected panic message: {msg:?}"
        );
        crate::emacs_core::eval::green::clear_current_thread_observations_without_ticket();
        to_main.send(baton).expect("return baton");
    });
    let baton = from_worker.recv().expect("baton returns");
    worker.join().expect("worker joined");
    drop_shared_owner_state_without_ticket_for_test(main_state);
    drop(baton);
}

#[test]
fn held_release_ticket_and_retire_dormant_state_drop_shared_owners_under_ticket() {
    with_l67c_c_green_era(
        "typed-harness-giveback",
        |_src| {},
        |era| {
            let (inbox, inbox_rx) = mpsc::channel();
            let mut driver = Driver::new(era, inbox_rx);
            let a_kit = enroll_driver(era, &mut driver, &inbox, O);
            let b_kit = enroll_driver(era, &mut driver, &inbox, B);
            drop(inbox);

            let wh_a = era.keeper_baton_for_test().test_world_handle_for_test();
            let wh_b = era.keeper_baton_for_test().test_world_handle_for_test();
            let (a_setup_tx, a_setup_rx) = mpsc::channel::<()>();
            let (b_setup_tx, b_setup_rx) = mpsc::channel::<()>();

            std::thread::scope(|scope| {
                let _panic_guard = KeeperPanicGuard { keeper: era };
                // Owner A retires its OwnerSerialState via `HeldReleaseTicket::give_back_releasing`.
                let owner_a = scope.spawn(move || {
                    let ctx = wh_a.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(a_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("A detaches");
                    a_setup_tx.send(()).expect("A setup done");
                    b_setup_rx.recv_timeout(BOUND).expect("wait B setup done");
                    let home = a_kit.home;
                    let mut port = ChannelPort::new(
                        home.owner,
                        activate(a_kit.permit, home.heap, home.owner),
                        a_kit.inbox,
                        a_kit.grants,
                        a_kit.publishing_owners,
                    );
                    let granted = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("A granted");
                    let mut turn = begin_turn(&mut state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("A begins");
                    turn.with_world(|ev| {
                        assert_eq!(eval(ev, "(setq typed-giveback-a 11)"), "11");
                    });
                    turn.finish_for_release_for_test()
                        .ok()
                        .expect("A detaches for release")
                        .give_back_releasing(&mut port, state);
                    retire(port.exit());
                });

                // Owner B ends its turn normally and retires its dormant state via
                // `retire_dormant_state_under_ticket_for_test`, concurrently with A.
                let owner_b = scope.spawn(move || {
                    a_setup_rx.recv_timeout(BOUND).expect("wait A setup");
                    let ctx = wh_b.spawn_unseated_serial_context_for_test();
                    let mut state = OwnerSerialState::new(b_kit.home.owner, Box::new(ctx))
                        .ok()
                        .expect("B detaches");
                    b_setup_tx.send(()).expect("B setup done");
                    let home = b_kit.home;
                    let mut port = ChannelPort::new(
                        home.owner,
                        activate(b_kit.permit, home.heap, home.owner),
                        b_kit.inbox,
                        b_kit.grants,
                        b_kit.publishing_owners,
                    );
                    let granted = port
                        .request_turn_rootless(&RootlessTurnWitness::for_test())
                        .ok()
                        .expect("B granted");
                    let mut turn = begin_turn(&mut state, home, granted, &mut port, standalone)
                        .ok()
                        .expect("B begins");
                    turn.with_world(|ev| {
                        assert_eq!(eval(ev, "(setq typed-giveback-b 22)"), "22");
                    });
                    turn.end(&mut port).ok().expect("B ends turn");
                    retire_dormant_state_under_ticket_for_test(
                        state, home, &mut port, BOUND, standalone,
                    )
                    .ok()
                    .expect("B retires dormant state under final ticket");
                    retire(port.exit());
                });

                assert_eq!(driver.run(), DriverEnd::Drained);
                owner_a.join().expect("A joined");
                owner_b.join().expect("B joined");
            });
        },
    );
}
