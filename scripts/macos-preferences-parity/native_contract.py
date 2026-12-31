#!/usr/bin/env python3
"""Compare the application menu's Preferences item on GNU Emacs and Neomacs.

A test-only image loaded into each harness-owned editor reports the
application menu and performs the Preferences item's own target and action.
The Lisp fixture records the command that ran and the event it read.
"""
import argparse
import hashlib
import json
import os
import subprocess
import sys
import time
from pathlib import Path

PIN = "a360712c9d272d950d8d8255ef74570f7e90b7d9"


def wait_for(child, path, seconds=20):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if path.exists():
            return path.read_text()
        if child.poll() is not None:
            raise RuntimeError(f"editor exited {child.returncode} before {path.name}")
        time.sleep(0.02)
    raise TimeoutError(f"no {path.name} within {seconds}s")


def stop(child):
    if child.poll() is None:
        child.terminate()
        try:
            child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()


def observe(root, artifacts, driver, editor, binary, mode):
    fixture = root / "scripts/macos-preferences-parity/native-contract.el"
    label = f"{editor}-{mode}"
    go = artifacts / f"{label}.go"
    native = artifacts / f"{label}.native.json"
    lisp = artifacts / f"{label}.lisp"
    env = dict(os.environ, NEOMACS_RUNTIME_ROOT=str(root),
               DYLD_INSERT_LIBRARIES=str(driver),
               NEOMACS_PREFS_NATIVE_GO=str(go),
               NEOMACS_PREFS_NATIVE_RESULT=str(native),
               NEOMACS_PREFS_LISP=str(lisp),
               NEOMACS_PREFS_MODE=mode)
    env.pop("DISPLAY", None)
    env.pop("WAYLAND_DISPLAY", None)
    with open(artifacts / f"{label}.log", "w") as log:
        child = subprocess.Popen([str(binary), "-Q", "-l", str(fixture)], env=env,
                                 stdout=log, stderr=log, stdin=subprocess.DEVNULL)
        try:
            ready = wait_for(child, Path(str(lisp) + ".ready"))
            go.write_text("go")
            menu = json.loads(wait_for(child, native))
            assert menu["pid"] == child.pid, "the image reported another process"
            assert menu["chosen_index"] >= 0, f"{label}: no Command-comma item: {menu}"
            result = wait_for(child, Path(str(lisp) + ".result"))
        finally:
            stop(child)
    return ready, menu, result


def run(args):
    if sys.platform != "darwin":
        raise RuntimeError("the native Preferences contract requires a macOS desktop")
    root = Path.cwd()
    artifacts = root / "tmp" / f"native-preferences-contract-{os.getpid()}-{time.time_ns()}"
    artifacts.mkdir(parents=True)
    oracle = args.gnu_prefix / "bin/emacs"
    checker = ["scripts/ci/check-gnu-oracle.sh", str(oracle), "31.1",
               str(args.gnu_prefix / "share/gnu-emacs-oracle/build-manifest"), PIN]
    checked = subprocess.run(checker, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    print("ATTEST", json.dumps(checker), "rc", checked.returncode, checked.stdout, flush=True)
    checked.check_returncode()
    assert "oracle profile: macos-ns" in checked.stdout, "native Cocoa oracle profile required"
    driver = artifacts / "native-driver.dylib"
    subprocess.run(["xcrun", "clang", "-fobjc-arc", "-fblocks", "-dynamiclib",
                    "-framework", "AppKit", "-framework", "Foundation",
                    str(root / "scripts/macos-preferences-parity/native_driver.m"),
                    "-o", str(driver)], check=True)
    subprocess.run(["codesign", "--force", "--sign", "-", str(driver)], check=True)

    failed = False
    observed = {}
    for editor, binary in (("gnu", oracle), ("neo", args.neo_binary)):
        print("BINARY", editor, binary, hashlib.sha256(binary.read_bytes()).hexdigest(), flush=True)
        for mode in ("default", "rebound"):
            ready, menu, result = observe(root, artifacts, driver, editor, binary, mode)
            item = menu["items"][menu["chosen_index"]]
            # The application's own name appears in About (0), Hide (6), and
            # Quit (9); validate that all three share the same non-empty app
            # name before normalizing, then compare the full 10-item GNU
            # application-menu shape (nsterm.m:6070-6099).
            about_title = menu["items"][0]["title"] if menu["items"] else ""
            app_name = (
                about_title.removeprefix("About ")
                if about_title.startswith("About ")
                else ""
            )

            def normalize_title(index, title):
                if app_name:
                    if index == 0 and title == f"About {app_name}":
                        return "About"
                    if index == 6 and title == f"Hide {app_name}":
                        return "Hide"
                    if index == 9 and title == f"Quit {app_name}":
                        return "Quit"
                return title

            shape = [
                (
                    row["separator"],
                    normalize_title(index, row["title"]),
                    row["key_equivalent"],
                    row["modifier_mask"],
                    row["command_only"],
                    row["has_submenu"],
                )
                for index, row in enumerate(menu["items"])
            ]
            observed[editor, mode] = (shape, menu["chosen_index"], item, result)
            print("RESULT", editor, mode, "READY", ready, "MENU", json.dumps(menu["items"]),
                  "CHOSEN", menu["chosen_index"], "KEY_DOWN", menu["current_event_key_down"],
                  "LISP", result, flush=True)
    for mode in ("default", "rebound"):
        gnu, neo = observed["gnu", mode], observed["neo", mode]
        same = gnu == neo
        failed |= not same
        print("COMPARE", mode, "PASS" if same else "FAIL", flush=True)
        if not same:
            print("  GNU", gnu, "\n  NEO", neo, flush=True)
    print("ARTIFACTS", artifacts, flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gnu-prefix", type=Path, required=True)
    parser.add_argument("--neo-binary", type=Path, default=Path("target/release/neomacs").resolve())
    sys.exit(run(parser.parse_args()))
