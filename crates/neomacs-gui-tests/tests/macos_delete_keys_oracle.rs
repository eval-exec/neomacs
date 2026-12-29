#![cfg(target_os = "macos")]

use neomacs_gui_tests::{
    GuiBackend, GuiRunOptions, GuiScenario, GuiTestPlan, ProcessGuiCommandRunner, TestScratchDir,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const DRIVER: &str = r#"#import <AppKit/AppKit.h>
#include <stdlib.h>
#import <dispatch/dispatch.h>

static void post_key(NSWindow *window, unsigned short code, NSString *characters,
                     NSString *charactersIgnoringModifiers,
                     NSEventModifierFlags modifiers) {
    for (NSUInteger i = 0; i < 2; i++) {
        NSEventType type = i == 0 ? NSEventTypeKeyDown : NSEventTypeKeyUp;
        NSEvent *event = [NSEvent keyEventWithType:type
                                        location:NSZeroPoint
                                   modifierFlags:modifiers
                                       timestamp:NSProcessInfo.processInfo.systemUptime
                                    windowNumber:window.windowNumber
                                         context:nil
                                      characters:characters
                     charactersIgnoringModifiers:charactersIgnoringModifiers
                                       isARepeat:NO
                                         keyCode:code];
        [NSApp postEvent:event atStart:NO];
    }
}

@interface DeleteProbe : NSObject
@property unsigned short code;
@property (copy) NSString *characters;
@property (copy) NSString *charactersIgnoringModifiers;
@property NSEventModifierFlags modifiers;
@property (copy) NSString *readyFile;
@property (strong) NSTimer *timer;
- (void)poll:(NSTimer *)timer;
@end

@implementation DeleteProbe
- (void)poll:(NSTimer *)timer {
    if (![NSFileManager.defaultManager fileExistsAtPath:self.readyFile]) {
        return;
    }
    NSWindow *window = NSApp.keyWindow ?: NSApp.mainWindow;
    if (window == nil) {
        for (NSWindow *candidate in NSApp.windows) {
            if (candidate.isVisible && candidate.canBecomeKeyWindow) {
                window = candidate;
                break;
            }
        }
    }
    if (window == nil) {
        return;
    }
    [timer invalidate];
    [window makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];
    fprintf(stderr, "issue961-driver window=%ld key=%d characters=%lu unmodified=%lu flags=%lx\n",
            (long)window.windowNumber, (int)self.code, (unsigned long)self.characters.length,
            (unsigned long)self.charactersIgnoringModifiers.length, (unsigned long)self.modifiers);
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 200 * NSEC_PER_MSEC),
                   dispatch_get_main_queue(), ^{
        post_key(window, self.code, self.characters, self.charactersIgnoringModifiers, self.modifiers);
    });
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 700 * NSEC_PER_MSEC),
                   dispatch_get_main_queue(), ^{
        unichar character = NSF8FunctionKey;
        NSString *f8 = [NSString stringWithCharacters:&character length:1];
        post_key(window, 0x64, f8, f8, NSEventModifierFlagFunction);
    });
}
@end

static NSString *event_characters(const char *value) {
    if (value == NULL || *value == '\0') {
        return @"";
    }
    unichar character = (unichar)strtoul(value, NULL, 0);
    return [NSString stringWithCharacters:&character length:1];
}

__attribute__((constructor))
static void load_probe(void) {
    const char *ready = getenv("ISSUE961_READY");
    if (ready == NULL) {
        return;
    }
    fprintf(stderr, "issue961-driver loaded\n");
    dispatch_async(dispatch_get_main_queue(), ^{
        DeleteProbe *probe = [DeleteProbe new];
        probe.readyFile = [NSString stringWithUTF8String:ready];
        probe.code = (unsigned short)strtoul(getenv("ISSUE961_KEYCODE"), NULL, 0);
        probe.characters = event_characters(getenv("ISSUE961_CHARACTER"));
        const char *unmodified = getenv("ISSUE961_UNMODIFIED_CHARACTER");
        probe.charactersIgnoringModifiers = unmodified == NULL
            ? probe.characters : event_characters(unmodified);
        const char *modifiers = getenv("ISSUE961_MODIFIERS");
        probe.modifiers = modifiers == NULL ? 0 : strtoul(modifiers, NULL, 0);
        probe.timer = [NSTimer timerWithTimeInterval:0.05 target:probe
                                            selector:@selector(poll:) userInfo:nil repeats:YES];
        [NSRunLoop.mainRunLoop addTimer:probe.timer forMode:NSRunLoopCommonModes];
    });
}
"#;
const KEY_PROBE: &str = r#";; -*- lexical-binding: t; -*-
(defvar issue961-events nil)
(defun issue961-write (path value)
  (let ((inhibit-message t))
    (write-region (concat (prin1-to-string value) "\n") nil path nil 'quiet)))
(defun issue961-record ()
  (when (and this-command
             (not (memq this-command '(issue961-finish handle-switch-frame))))
    (push (list this-command (this-command-keys-vector)
                (this-single-command-raw-keys) last-command-event
                (point) (buffer-string))
          issue961-events)))
(defun issue961-finish ()
  (interactive)
  (issue961-write (getenv "ISSUE961_RESULT")
                  (list (point) (buffer-string) (reverse issue961-events)))
  (kill-emacs 0))
(defun issue961-start ()
  (switch-to-buffer (get-buffer-create "issue961-delete-probe"))
  (let ((read-event-only (getenv "ISSUE961_READ_EVENT")))
    (unless read-event-only
      (normal-erase-is-backspace-mode 0)
      (insert "abcd")
      (goto-char 3)
      (global-set-key [f8] #'issue961-finish)
      (add-hook 'post-command-hook #'issue961-record)
      (run-at-time 6 nil #'issue961-finish))
    (issue961-write
     (getenv "ISSUE961_READY")
     (list (emacs-pid) window-system (display-symbol-keys-p)
           (terminal-parameter nil 'normal-erase-is-backspace)
           (lookup-key local-function-key-map [kp-delete])
           (lookup-key local-function-key-map [delete])
           (lookup-key local-function-key-map [backspace])
           (key-binding [deletechar])))
    (when read-event-only
      (issue961-write (getenv "ISSUE961_RESULT") (read-event nil nil 5))
      (kill-emacs 0))))
(run-at-time 0.25 nil #'issue961-start)
"#;
const POLICY_PROBE: &str = r#";;; -*- lexical-binding: t; -*-
(defun mac-delete-snapshot ()
  (erase-buffer)
  (insert "abcd")
  (goto-char 3)
  (execute-kbd-macro [kp-delete])
  (list (terminal-parameter nil 'normal-erase-is-backspace)
        (lookup-key local-function-key-map [kp-delete])
        (point) (buffer-string)))

(defun mac-delete-policy-probe ()
  (switch-to-buffer (get-buffer-create "mac-delete-policy"))
  (let ((initial (mac-delete-snapshot))
        (normal-erase-is-backspace nil))
    (set-terminal-parameter nil 'normal-erase-is-backspace nil)
    (normal-erase-is-backspace-setup-frame)
    (let ((result (list initial (mac-delete-snapshot))))
      (with-temp-file (getenv "ISSUE961_RESULT")
        (prin1 result (current-buffer)))))
  (kill-emacs 0))

(run-at-time 0.25 nil #'mac-delete-policy-probe)
"#;

fn editors(root: &Path) -> [(&'static str, PathBuf); 2] {
    let oracle = neomacs_test_oracle::gnu::gnu_oracle();
    assert!(
        oracle.is_attested(),
        "set GNU_EMACS_ORACLE_BIN to the pinned macos-ns GNU Emacs"
    );
    let neo = neomacs_test_env::neomacs_binary_path(root);
    [("gnu", oracle.executable_path()), ("neo", neo)]
}

fn run_probe(
    root: &Path,
    scratch: &TestScratchDir,
    binary: &Path,
    label: &str,
    probe: &str,
    environment: &[(&str, &str)],
) -> String {
    let output = scratch.join(format!("{label}.result"));
    let script = scratch.join(format!("{label}.el"));
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&script, probe).expect("write macOS delete key probe");
    let mut plan = GuiTestPlan::new(
        GuiBackend::Macos,
        root,
        scratch,
        GuiScenario::new(label, &script),
    )
    .without_paint_proof()
    .with_program(binary.to_path_buf())
    .with_args([
        "-Q".to_owned(),
        "-l".to_owned(),
        script.display().to_string(),
    ])
    .with_env("ISSUE961_RESULT", output.display().to_string());
    for (name, value) in environment {
        plan = plan.with_env(*name, (*value).to_owned());
    }
    let outcome = plan
        .run_with(
            &mut ProcessGuiCommandRunner,
            GuiRunOptions::with_timeout(Duration::from_secs(20)),
        )
        .expect("launch macOS delete key probe");
    let stderr = fs::read_to_string(&outcome.artifacts.stderr).unwrap_or_default();
    assert_eq!(outcome.exit_code, Some(0), "{label} {outcome:#?}\n{stderr}");
    fs::read_to_string(output)
        .unwrap_or_else(|error| panic!("{label} did not write its result: {error}\n{stderr}"))
        .trim()
        .to_owned()
}

#[test]
fn macos_appkit_forward_delete_uses_keypad_identity() {
    let root = neomacs_infra::workspace_root();
    let scratch = TestScratchDir::new("macos-delete-raw").expect("create owned scratch");
    let source = scratch.join("driver.m");
    let driver = scratch.join("driver.dylib");
    #[expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]
    fs::write(&source, DRIVER).expect("write AppKit key driver");
    assert!(
        Command::new("xcrun")
            .args([
                "clang",
                "-fobjc-arc",
                "-fblocks",
                "-dynamiclib",
                "-framework",
                "AppKit"
            ])
            .arg(&source)
            .arg("-o")
            .arg(&driver)
            .status()
            .expect("compile AppKit key driver")
            .success()
    );
    assert!(
        Command::new("codesign")
            .args(["--force", "--sign", "-"])
            .arg(&driver)
            .status()
            .expect("sign AppKit key driver")
            .success()
    );

    // NSEventModifierFlags values used by the synthetic AppKit driver.
    const SHIFT: u32 = 1 << 17;
    const CONTROL: u32 = 1 << 18;
    const NUMERIC_PAD: u32 = 1 << 21;
    const FUNCTION: u32 = 1 << 23;

    enum Expected {
        BackwardDelete(&'static str),
        Event(&'static str),
    }
    use Expected::{BackwardDelete, Event};

    for (editor, binary) in editors(&root) {
        for (case, scan, character, unmodified, modifiers, expected) in [
            (
                "backspace",
                "0x33",
                "0x7f",
                None,
                0,
                BackwardDelete("backspace"),
            ),
            (
                "extended-delete",
                "0x75",
                "0xf728",
                None,
                FUNCTION,
                BackwardDelete("kp-delete"),
            ),
            (
                "fn-backspace",
                "0x33",
                "0xf728",
                None,
                FUNCTION,
                BackwardDelete("kp-delete"),
            ),
            (
                "numpad-one",
                "0x53",
                "0x31",
                None,
                NUMERIC_PAD,
                Event("kp-1"),
            ),
            (
                "numpad-one-empty",
                "0x53",
                "",
                None,
                NUMERIC_PAD,
                Event("kp-1"),
            ),
            (
                "numpad-enter",
                "0x4c",
                "0x03",
                None,
                NUMERIC_PAD,
                Event("kp-enter"),
            ),
            ("fn-left", "0x7b", "0xf729", None, FUNCTION, Event("home")),
            ("help", "0x72", "0xf746", None, FUNCTION, Event("help")),
            ("f1", "0x7a", "0xf704", None, FUNCTION, Event("f1")),
            (
                "shift-fn-backspace",
                "0x33",
                "0xf728",
                None,
                FUNCTION | SHIFT,
                Event("S-kp-delete"),
            ),
            (
                "control-fn-backspace",
                "0x33",
                "0xf728",
                None,
                FUNCTION | CONTROL,
                Event("C-kp-delete"),
            ),
            // AppKit's modified characters contain TAB for Control-I. The
            // unmodified string is "i", and this is a chord on a letter.
            (
                "control-i",
                "0x22",
                "0x09",
                Some("0x69"),
                CONTROL,
                Event("9"),
            ),
        ] {
            let label = format!("{editor}-{case}");
            let ready = scratch.join(format!("{label}.ready"));
            let modifiers = modifiers.to_string();
            let mut environment = vec![
                (
                    "DYLD_INSERT_LIBRARIES",
                    driver.to_str().expect("driver path"),
                ),
                ("ISSUE961_READY", ready.to_str().expect("ready path")),
                ("ISSUE961_KEYCODE", scan),
                ("ISSUE961_CHARACTER", character),
                ("ISSUE961_MODIFIERS", modifiers.as_str()),
            ];
            if let Some(unmodified) = unmodified {
                environment.push(("ISSUE961_UNMODIFIED_CHARACTER", unmodified));
            }
            let expected = match expected {
                // Test raw AppKit identity with forward erase explicitly disabled.
                BackwardDelete(raw) => {
                    format!(r#"(2 "acd" ((delete-backward-char [127] [{raw}] 127 2 "acd")))"#)
                }
                // Read the native event directly to avoid default bindings.
                Event(raw) => {
                    environment.push(("ISSUE961_READ_EVENT", "1"));
                    raw.to_owned()
                }
            };
            let output = run_probe(&root, &scratch, &binary, &label, KEY_PROBE, &environment);
            assert_eq!(output, expected, "{label}");
        }
    }
}

#[test]
fn macos_delete_defaults_forward_and_respects_explicit_backward_policy() {
    let root = neomacs_infra::workspace_root();
    let scratch = TestScratchDir::new("macos-delete-policy").expect("create owned scratch");
    for (editor, binary) in editors(&root) {
        let output = run_probe(&root, &scratch, &binary, editor, POLICY_PROBE, &[]);
        assert_eq!(
            output, r#"((1 [deletechar] 3 "abd") (0 [127] 2 "acd"))"#,
            "{editor}"
        );
    }
}
