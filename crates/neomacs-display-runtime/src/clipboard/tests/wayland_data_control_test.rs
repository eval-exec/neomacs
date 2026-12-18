//! Transfer-mechanics tests for the data-control reader.  The MIME policy it
//! shares with the other backends is tested in `text_policy_test.rs`.

use super::*;

#[test]
fn transfer_reads_until_the_owner_closes_its_end() {
    use std::io::Write;
    let (mut reader, mut writer) = std::io::pipe().unwrap();
    let owner = std::thread::spawn(move || {
        writer.write_all(b"first ").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        writer.write_all(b"second").unwrap();
    });
    let bytes = read_to_end_before(&mut reader, Instant::now() + Duration::from_secs(5)).unwrap();
    owner.join().unwrap();
    assert_eq!(bytes, b"first second");
}

#[test]
fn transfer_drain_enforces_byte_limit_and_read_budget() {
    use std::io::Write;

    let (mut reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(&[7_u8; 32]).unwrap();
    drop(writer);
    let mut bytes = Vec::new();
    let mut progress = Instant::now();
    let now = progress;
    let result = drain_transfer_available(&mut reader, &mut bytes, &mut progress, now, 16, 64);
    assert_eq!(result, Err(SelectionError::TooLarge { limit: 16 }));
    assert!(bytes.len() <= 16);

    let (mut reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(&[3_u8; 24]).unwrap();
    drop(writer);
    let mut bytes = Vec::new();
    let mut progress = Instant::now();
    let now = progress;
    let first =
        drain_transfer_available(&mut reader, &mut bytes, &mut progress, now, 1024, 8).unwrap();
    assert!(first.is_none());
    assert_eq!(bytes.len(), 8, "one turn must respect its read budget");
    let rest =
        drain_transfer_available(&mut reader, &mut bytes, &mut progress, now, 1024, 1024).unwrap();
    assert_eq!(rest.as_deref(), Some(&[3_u8; 24][..]));
}

#[test]
fn stalled_selection_owner_times_out() {
    let (mut reader, writer) = std::io::pipe().unwrap();
    let started = Instant::now();
    let result = read_to_end_before(&mut reader, started + Duration::from_millis(50));
    assert_eq!(result, Err("data-control transfer timed out".to_owned()));
    assert!(started.elapsed() < Duration::from_secs(2));
    drop(writer);
}

#[test]
fn stalled_registry_handshake_times_out_at_deadline() {
    use std::os::unix::net::UnixStream;
    let (client, _server) = UnixStream::pair().expect("socketpair");
    let connection = Connection::from_socket(client).expect("connection");
    let started = Instant::now();
    let result =
        DataControlReader::connect_connection(connection, started + Duration::from_millis(50));
    assert!(matches!(result, Err(ConnectError::TimedOut)));
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn registry_handshake_honors_absolute_deadline_across_eintr() {
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SIG_HITS: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn handle_sigusr1(_sig: libc::c_int) {
        SIG_HITS.fetch_add(1, Ordering::Relaxed);
    }

    struct SigUsr1Guard(libc::sigaction);
    impl Drop for SigUsr1Guard {
        fn drop(&mut self) {
            // SAFETY: restores the previous SIGUSR1 disposition saved by sigaction.
            unsafe {
                libc::sigaction(libc::SIGUSR1, &self.0, std::ptr::null_mut());
            }
        }
    }

    SIG_HITS.store(0, Ordering::Relaxed);
    let mut prev: libc::sigaction = unsafe { std::mem::zeroed() };
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = handle_sigusr1 as *const () as libc::sighandler_t;
    action.sa_flags = 0; // Omit SA_RESTART so poll() returns EINTR.
    // SAFETY: valid async-signal-safe handler (only AtomicUsize::fetch_add).
    assert_eq!(
        unsafe { libc::sigaction(libc::SIGUSR1, &action, &mut prev) },
        0
    );
    let _guard = SigUsr1Guard(prev);

    // SAFETY: pthread_self returns the current thread handle, kept alive until
    // the helper joins below.
    let target = unsafe { libc::pthread_self() };
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_kicker = std::sync::Arc::clone(&done);
    let (client, _server) = UnixStream::pair().expect("socketpair");
    let connection = Connection::from_socket(client).expect("connection");
    let kicker = std::thread::spawn(move || {
        let cap = Instant::now() + Duration::from_secs(2);
        while !done_kicker.load(Ordering::Acquire) && Instant::now() < cap {
            std::thread::sleep(Duration::from_millis(10));
            if done_kicker.load(Ordering::Acquire) {
                break;
            }
            // SAFETY: target is the test thread blocked in connect_connection
            // and sets `done` + joins this thread before returning.
            unsafe {
                libc::pthread_kill(target, libc::SIGUSR1);
            }
        }
    });

    let started = Instant::now();
    let result =
        DataControlReader::connect_connection(connection, started + Duration::from_millis(90));
    let elapsed = started.elapsed();
    done.store(true, Ordering::Release);
    kicker.join().expect("join signal kicker");

    assert!(matches!(result, Err(ConnectError::TimedOut)));
    assert!(
        SIG_HITS.load(Ordering::Relaxed) >= 3,
        "expected continuous SIGUSR1 deliveries across poll() to exercise EINTR"
    );
    assert!(
        elapsed >= Duration::from_millis(75) && elapsed < Duration::from_secs(1),
        "EINTR must neither abort early nor reset the per-poll deadline: elapsed={elapsed:?}"
    );
}

#[test]
fn data_control_targets_hide_the_owner_marker_and_keep_order() {
    let mimes = vec![
        "text/plain".to_owned(),
        "application/x-neomacs-selection-owner-abc-1".to_owned(),
        "image/png".to_owned(),
        "text/plain".to_owned(),
    ];
    assert_eq!(
        offer_targets(&mimes).as_slice(),
        &[
            SelectionTarget::from_known(neomacs_display_protocol::KnownTarget::TextPlain),
            SelectionTarget::new("image/png").unwrap(),
        ]
    );
}

#[test]
fn data_control_mime_choice_is_target_aware() {
    let mimes = vec!["text/plain".to_owned(), "image/png".to_owned()];
    match choose_mime_for_request(&mimes, &SelectionTarget::new("image/png").unwrap()) {
        DcMimeChoice::Transfer { mime, encoding } => {
            assert_eq!(mime, "image/png");
            assert_eq!(encoding, ForeignSelectionEncoding::String);
        }
        DcMimeChoice::Missing => panic!("image/png should match exactly"),
    }
    match choose_mime_for_request(
        &mimes,
        &SelectionTarget::from_known(neomacs_display_protocol::KnownTarget::Utf8String),
    ) {
        DcMimeChoice::Transfer { mime, encoding } => {
            assert_eq!(mime, "text/plain");
            assert_eq!(encoding, ForeignSelectionEncoding::String);
        }
        DcMimeChoice::Missing => panic!("text target should use text MIME policy"),
    }
    assert!(matches!(
        choose_mime_for_request(
            &mimes,
            &SelectionTarget::new("application/x-custom").unwrap()
        ),
        DcMimeChoice::Missing
    ));
}
