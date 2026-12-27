#!/usr/bin/env python3
"""Regenerate the vendor keysym names Neomacs takes from libX11.

GNU Emacs names a key that has no entry in its own tables with
`XKeysymToString' (`src/xterm.c' `get_keysym_name').  Neomacs answers from the
`keysymdefs' crate, which is older than libX11's table, so the names the crate
lacks are checked in.  This script asks libX11 for the name of every keysym
with the vendor bit (0x10000000-0x1fffffff) and writes two files:

    --fixture  every name libX11 gave, the expectation the unit test reads
    --table    the rows `keysymdefs' has no constant for, as a sorted Rust table

The scan makes 2^28 calls and takes a few minutes.

Usage:
    scripts/extract_libx11_vendor_keysyms.py \\
        --libx11 /path/to/libX11.so.6 --libx11-version 1.8.13 \\
        --keysymdefs-keys /path/to/keysymdefs-0.2.0/src/keys.rs \\
        --keysymdefs-version 0.2.0 \\
        --fixture crates/neovm-eval/src/emacs_core/runtime/eval/keyboard/keysym/tests/libx11_vendor_keysyms.txt \\
        --table   crates/neovm-eval/src/emacs_core/runtime/eval/keyboard/keysym/x11_vendor_names.rs
"""

import argparse
import ctypes
import re
from pathlib import Path

VENDOR_FIRST = 0x1000_0000
VENDOR_LAST = 0x1FFF_FFFF

KEYSYMDEFS_CONST = re.compile(r"^pub const \w+\s*:\s*u32\s*=\s*(0x[0-9a-fA-F]+);", re.M)

FIXTURE_HEADER = """\
# Every keysym with the vendor bit (bit 28) that libX11 {x11} names, as
# "<keysym in hex> <name>".  Produced by calling XKeysymToString on each
# value in 0x10000000-0x1fffffff and keeping the non-NULL answers, so a
# keysym absent from this file is one libX11 leaves unnamed.
"""

TABLE_HEADER = """\
//! Vendor keysyms that libX11 names and the `keysymdefs` registry does not.
//!
//! Generated, not written: each row is `XKeysymToString`'s answer from
//! libX11 {x11} for a keysym with the vendor bit (bit 28) that
//! `keysymdefs` {crate} has no entry for.  Most of it is the evdev block of
//! `XF86keysym.h` (0x10081000-0x10081fff); the rest is the HP, DEC, OSF and
//! Sun vendor blocks and the newer end of 0x1008ff00.  To regenerate, run
//! `scripts/extract_libx11_vendor_keysyms.py`, which calls
//! `XKeysymToString` on every value in 0x10000000-0x1fffffff and keeps the
//! rows where it returns a name and `keysymdefs` has no constant.
//! Rows are sorted by keysym for the binary search.

pub(super) const X11_VENDOR_NAMES: &[(u32, &str)] = &[
"""


def libx11_vendor_names(library):
    name_of = ctypes.CDLL(library).XKeysymToString
    name_of.restype = ctypes.c_char_p
    name_of.argtypes = [ctypes.c_ulong]
    names = {}
    for keysym in range(VENDOR_FIRST, VENDOR_LAST + 1):
        name = name_of(keysym)
        if name is not None:
            names[keysym] = name.decode("ascii")
    return names


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--libx11", required=True)
    parser.add_argument("--libx11-version", required=True)
    parser.add_argument("--keysymdefs-keys", required=True, type=Path)
    parser.add_argument("--keysymdefs-version", required=True)
    parser.add_argument("--fixture", required=True, type=Path)
    parser.add_argument("--table", required=True, type=Path)
    args = parser.parse_args()

    names = libx11_vendor_names(args.libx11)
    keys_source = args.keysymdefs_keys.read_text()
    in_crate = {int(value, 16) for value in KEYSYMDEFS_CONST.findall(keys_source)}
    if not in_crate:
        parser.error(f"no keysym constants found in {args.keysymdefs_keys}")

    fixture = FIXTURE_HEADER.format(x11=args.libx11_version)
    fixture += "".join(f"{keysym:08x} {name}\n" for keysym, name in names.items())
    args.fixture.write_text(fixture)

    table = TABLE_HEADER.format(x11=args.libx11_version, crate=args.keysymdefs_version)
    missing = {keysym: name for keysym, name in names.items() if keysym not in in_crate}
    table += "".join(f'    (0x{keysym:08x}, "{name}"),\n' for keysym, name in missing.items())
    table += "];\n"
    args.table.write_text(table)

    print(f"libX11 names {len(names)} vendor keysyms; {len(missing)} are not in keysymdefs")


if __name__ == "__main__":
    main()
