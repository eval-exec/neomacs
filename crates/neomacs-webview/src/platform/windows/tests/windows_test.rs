use super::ApartmentScoped;
use std::cell::RefCell;
use std::rc::Rc;

struct DropRecorder {
    label: &'static str,
    log: Rc<RefCell<Vec<&'static str>>>,
}

impl Drop for DropRecorder {
    fn drop(&mut self) {
        self.log.borrow_mut().push(self.label);
    }
}

struct FakePlatformResources {
    _completions: DropRecorder,
    _hosts: DropRecorder,
    _composition_device: DropRecorder,
    _environment: DropRecorder,
}

#[test]
fn apartment_scoped_drops_com_resources_before_apartment_on_drop_and_unwind() {
    let log = Rc::new(RefCell::new(Vec::new()));
    {
        let _scoped = ApartmentScoped::new(
            FakePlatformResources {
                _completions: DropRecorder {
                    label: "completions",
                    log: Rc::clone(&log),
                },
                _hosts: DropRecorder {
                    label: "hosts",
                    log: Rc::clone(&log),
                },
                _composition_device: DropRecorder {
                    label: "composition_device",
                    log: Rc::clone(&log),
                },
                _environment: DropRecorder {
                    label: "environment",
                    log: Rc::clone(&log),
                },
            },
            Some(DropRecorder {
                label: "apartment",
                log: Rc::clone(&log),
            }),
        );
    }
    assert_eq!(
        *log.borrow(),
        vec![
            "completions",
            "hosts",
            "composition_device",
            "environment",
            "apartment",
        ]
    );

    log.borrow_mut().clear();
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _scoped = ApartmentScoped::new(
            FakePlatformResources {
                _completions: DropRecorder {
                    label: "completions",
                    log: Rc::clone(&log),
                },
                _hosts: DropRecorder {
                    label: "hosts",
                    log: Rc::clone(&log),
                },
                _composition_device: DropRecorder {
                    label: "composition_device",
                    log: Rc::clone(&log),
                },
                _environment: DropRecorder {
                    label: "environment",
                    log: Rc::clone(&log),
                },
            },
            Some(DropRecorder {
                label: "apartment",
                log: Rc::clone(&log),
            }),
        );
        panic!("simulated unwind");
    }));
    assert!(unwind.is_err());
    assert_eq!(
        *log.borrow(),
        vec![
            "completions",
            "hosts",
            "composition_device",
            "environment",
            "apartment",
        ]
    );
}

#[test]
fn user_data_dir_parsing_is_exact_and_quote_aware() {
    let command = r#""C:\Program Files\WebView2\msedgewebview2.exe" --embedded-browser-webview=1 --user-data-dir="C:\Users\me\AppData\Local\neomacs\webview\EBWebView" --no-first-run"#;
    assert_eq!(
        super::user_data_dir_argument(command).as_deref(),
        Some(r"C:\Users\me\AppData\Local\neomacs\webview\EBWebView")
    );
    assert_eq!(
        super::user_data_dir_argument("--user-data-dir=C:\\p\\wv\\EBWebView --type=renderer")
            .as_deref(),
        Some(r"C:\p\wv\EBWebView")
    );
    // The flag is case-insensitive and must start a token.
    assert_eq!(
        super::user_data_dir_argument("--USER-DATA-DIR=C:\\p\\wv\\EBWebView").as_deref(),
        Some(r"C:\p\wv\EBWebView")
    );
    assert_eq!(
        super::user_data_dir_argument("--other=--user-data-dir=C:\\x"),
        None
    );
    assert_eq!(super::user_data_dir_argument("--user-data-dir"), None);
}

#[test]
fn process_command_line_reads_this_process() {
    // The profile browser scan depends on this query; a malformed buffer or a
    // faulting call must fail here, in a small test, not inside teardown.
    let command =
        super::process_command_line(std::process::id()).expect("read this process's command line");
    assert!(
        !command.is_empty(),
        "this process has an empty command line"
    );
}
