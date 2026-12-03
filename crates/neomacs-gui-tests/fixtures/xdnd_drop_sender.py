#!/usr/bin/env python3
"""Minimal X11 XDND v5 file/directory drop sender for GUI oracle tests.

Speaks the Freedesktop XDND v5 protocol over libX11:
  XdndEnter -> XdndPosition -> wait XdndStatus -> XdndDrop
  -> answer SelectionRequest(XdndSelection, text/uri-list) -> wait XdndFinished.
"""

import ctypes
import os
import select
import sys
import time
import urllib.parse


c_long = ctypes.c_long
c_ulong = ctypes.c_ulong
c_int = ctypes.c_int
c_uint = ctypes.c_uint
c_void_p = ctypes.c_void_p
c_char_p = ctypes.c_char_p

CLIENT_MESSAGE = 33
SELECTION_REQUEST = 30
SELECTION_NOTIFY = 31
PROP_MODE_REPLACE = 0
CURRENT_TIME = 0
PROPERTY_CHANGE_MASK = 1 << 22


class XClientMessageData(ctypes.Union):
    _fields_ = [
        ("b", ctypes.c_char * 20),
        ("s", ctypes.c_short * 10),
        ("l", c_long * 5),
    ]


class XClientMessageEvent(ctypes.Structure):
    _fields_ = [
        ("type", c_int),
        ("serial", c_ulong),
        ("send_event", c_int),
        ("display", c_void_p),
        ("window", c_ulong),
        ("message_type", c_ulong),
        ("format", c_int),
        ("data", XClientMessageData),
    ]


class XSelectionRequestEvent(ctypes.Structure):
    _fields_ = [
        ("type", c_int),
        ("serial", c_ulong),
        ("send_event", c_int),
        ("display", c_void_p),
        ("owner", c_ulong),
        ("requestor", c_ulong),
        ("selection", c_ulong),
        ("target", c_ulong),
        ("property", c_ulong),
        ("time", c_ulong),
    ]


class XSelectionEvent(ctypes.Structure):
    _fields_ = [
        ("type", c_int),
        ("serial", c_ulong),
        ("send_event", c_int),
        ("display", c_void_p),
        ("requestor", c_ulong),
        ("selection", c_ulong),
        ("target", c_ulong),
        ("property", c_ulong),
        ("time", c_ulong),
    ]


class XPropertyEvent(ctypes.Structure):
    _fields_ = [
        ("type", c_int),
        ("serial", c_ulong),
        ("send_event", c_int),
        ("display", c_void_p),
        ("window", c_ulong),
        ("atom", c_ulong),
        ("time", c_ulong),
        ("state", c_int),
    ]


class XEvent(ctypes.Union):
    _fields_ = [
        ("type", c_int),
        ("xclient", XClientMessageEvent),
        ("xselectionrequest", XSelectionRequestEvent),
        ("xselection", XSelectionEvent),
        ("xproperty", XPropertyEvent),
        ("pad", c_long * 24),
    ]


def load_x11():
    lib = ctypes.CDLL("libX11.so.6")
    lib.XOpenDisplay.argtypes = [c_char_p]
    lib.XOpenDisplay.restype = c_void_p
    lib.XCloseDisplay.argtypes = [c_void_p]
    lib.XDefaultScreen.argtypes = [c_void_p]
    lib.XDefaultScreen.restype = c_int
    lib.XRootWindow.argtypes = [c_void_p, c_int]
    lib.XRootWindow.restype = c_ulong
    lib.XCreateSimpleWindow.argtypes = [
        c_void_p, c_ulong, c_int, c_int, c_uint, c_uint, c_uint, c_ulong, c_ulong
    ]
    lib.XCreateSimpleWindow.restype = c_ulong
    lib.XDestroyWindow.argtypes = [c_void_p, c_ulong]
    lib.XSelectInput.argtypes = [c_void_p, c_ulong, c_long]
    lib.XInternAtom.argtypes = [c_void_p, c_char_p, c_int]
    lib.XInternAtom.restype = c_ulong
    lib.XSetSelectionOwner.argtypes = [c_void_p, c_ulong, c_ulong, c_ulong]
    lib.XGetSelectionOwner.argtypes = [c_void_p, c_ulong]
    lib.XGetSelectionOwner.restype = c_ulong
    lib.XTranslateCoordinates.argtypes = [
        c_void_p, c_ulong, c_ulong, c_int, c_int,
        ctypes.POINTER(c_int), ctypes.POINTER(c_int), ctypes.POINTER(c_ulong),
    ]
    lib.XTranslateCoordinates.restype = c_int
    lib.XSendEvent.argtypes = [c_void_p, c_ulong, c_int, c_long, ctypes.POINTER(XEvent)]
    lib.XSendEvent.restype = c_int
    lib.XChangeProperty.argtypes = [
        c_void_p, c_ulong, c_ulong, c_ulong, c_int, c_int, c_char_p, c_int
    ]
    lib.XFlush.argtypes = [c_void_p]
    lib.XSync.argtypes = [c_void_p, c_int]
    lib.XPending.argtypes = [c_void_p]
    lib.XPending.restype = c_int
    lib.XNextEvent.argtypes = [c_void_p, ctypes.POINTER(XEvent)]
    lib.XConnectionNumber.argtypes = [c_void_p]
    lib.XConnectionNumber.restype = c_int
    return lib


def get_server_timestamp(lib, dpy, win, atom):
    lib.XSelectInput(dpy, win, PROPERTY_CHANGE_MASK)
    lib.XChangeProperty(dpy, win, atom, atom, 8, PROP_MODE_REPLACE, b"", 0)
    lib.XFlush(dpy)
    ev = XEvent()
    fd = lib.XConnectionNumber(dpy)
    deadline = time.monotonic() + 5.0
    while time.monotonic() < deadline:
        while lib.XPending(dpy) > 0:
            lib.XNextEvent(dpy, ctypes.byref(ev))
            if ev.type == 28 and ev.xproperty.window == win:  # PropertyNotify
                return ev.xproperty.time
        select.select([fd], [], [], 0.05)
    return CURRENT_TIME


def send_client_msg(lib, dpy, target_win, msg_type, l0, l1, l2, l3, l4):
    ev = XEvent()
    ev.xclient.type = CLIENT_MESSAGE
    ev.xclient.window = target_win
    ev.xclient.message_type = msg_type
    ev.xclient.format = 32
    ev.xclient.data.l[0] = l0
    ev.xclient.data.l[1] = l1
    ev.xclient.data.l[2] = l2
    ev.xclient.data.l[3] = l3
    ev.xclient.data.l[4] = l4
    lib.XSendEvent(dpy, target_win, 0, 0, ctypes.byref(ev))
    lib.XFlush(dpy)


def path_to_uri(path):
    encoded = urllib.parse.quote(path, safe="/")
    return f"file://{encoded}"


def main():
    args = sys.argv[1:]
    label = "xdnd"
    extra_windows = 0
    while len(args) >= 2 and args[0] in ("--label", "--extra-windows"):
        if args[0] == "--label":
            label = args[1]
        elif args[0] == "--extra-windows":
            extra_windows = int(args[1])
        args = args[2:]
    if len(args) < 4:
        print(
            f"usage: {sys.argv[0]} [--label LABEL] [--extra-windows N] TARGET_WIN X Y PATH [PATH ...]",
            file=sys.stderr,
        )
        return 2

    target_win = int(args[0], 0)
    drop_x = int(args[1])
    drop_y = int(args[2])
    paths = args[3:]
    uri_payload = ("\r\n".join(path_to_uri(p) for p in paths) + "\r\n").encode("utf-8")

    lib = load_x11()
    display_name = os.environ.get("DISPLAY")
    dpy = lib.XOpenDisplay(display_name.encode("utf-8") if display_name else None)
    if not dpy:
        print(f"failed to open DISPLAY={display_name!r}", file=sys.stderr)
        return 1

    try:
        screen = lib.XDefaultScreen(dpy)
        root = lib.XRootWindow(dpy, screen)
        dummy_wins = [
            lib.XCreateSimpleWindow(dpy, root, 0, 0, 1, 1, 0, 0, 0)
            for _ in range(extra_windows)
        ]
        source_win = lib.XCreateSimpleWindow(dpy, root, 0, 0, 1, 1, 0, 0, 0)
        for w in dummy_wins:
            lib.XDestroyWindow(dpy, w)
        dummy_wins = []

        atom = lambda name: lib.XInternAtom(dpy, name.encode("ascii"), 0)
        a_enter = atom("XdndEnter")
        a_position = atom("XdndPosition")
        a_status = atom("XdndStatus")
        a_drop = atom("XdndDrop")
        a_finished = atom("XdndFinished")
        a_selection = atom("XdndSelection")
        a_action_copy = atom("XdndActionCopy")
        a_uri_list = atom("text/uri-list")
        a_targets = atom("TARGETS")
        a_atom = atom("ATOM")

        ts = get_server_timestamp(lib, dpy, source_win, a_selection)
        lib.XSetSelectionOwner(dpy, a_selection, source_win, ts)
        lib.XSync(dpy, 0)
        if lib.XGetSelectionOwner(dpy, a_selection) != source_win:
            print("failed to claim XdndSelection ownership", file=sys.stderr)
            return 1

        rx = c_int(0)
        ry = c_int(0)
        child = c_ulong(0)
        lib.XTranslateCoordinates(
            dpy, target_win, root, drop_x, drop_y,
            ctypes.byref(rx), ctypes.byref(ry), ctypes.byref(child),
        )
        packed_pos = ((rx.value & 0xFFFF) << 16) | (ry.value & 0xFFFF)

        # XDND v5 Enter with 1 type (text/uri-list) inline in data.l[2..4]
        send_client_msg(lib, dpy, target_win, a_enter, source_win, 5 << 24, a_uri_list, 0, 0)
        send_client_msg(
            lib, dpy, target_win, a_position, source_win, 0, packed_pos, ts, a_action_copy
        )

        fd = lib.XConnectionNumber(dpy)
        ev = XEvent()
        got_status = False
        sent_drop = False
        served_selection = False
        got_finished = False
        start = time.monotonic()
        deadline = start + 10.0

        def state_summary():
            return (
                f"label={label} source_win=0x{source_win:x} target_win=0x{target_win:x} "
                f"got_status={got_status} sent_drop={sent_drop} "
                f"served_selection={served_selection} got_finished={got_finished} "
                f"elapsed={time.monotonic() - start:.2f}s"
            )

        while time.monotonic() < deadline and not got_finished:
            if lib.XPending(dpy) == 0:
                ready, _, _ = select.select([fd], [], [], 0.05)
                if not ready:
                    continue
            while lib.XPending(dpy) > 0:
                lib.XNextEvent(dpy, ctypes.byref(ev))
                if ev.type == CLIENT_MESSAGE:
                    mt = ev.xclient.message_type
                    if mt == a_status and not sent_drop:
                        got_status = True
                        accepted = (ev.xclient.data.l[1] & 1) != 0
                        if not accepted:
                            print(
                                f"target rejected XdndPosition (flags={ev.xclient.data.l[1]}, {state_summary()})",
                                file=sys.stderr,
                            )
                            return 1
                        send_client_msg(lib, dpy, target_win, a_drop, source_win, 0, ts, 0, 0)
                        sent_drop = True
                    elif mt == a_finished:
                        if ev.xclient.window == source_win:
                            got_finished = True
                            break
                        print(
                            f"ignoring XdndFinished for wrong window 0x{ev.xclient.window:x} (expected 0x{source_win:x})",
                            file=sys.stderr,
                        )
                elif ev.type == SELECTION_REQUEST:
                    req = ev.xselectionrequest
                    prop = req.property if req.property != 0 else req.target
                    notify = XEvent()
                    notify.xselection.type = SELECTION_NOTIFY
                    notify.xselection.requestor = req.requestor
                    notify.xselection.selection = req.selection
                    notify.xselection.target = req.target
                    notify.xselection.time = req.time
                    if req.target == a_uri_list:
                        lib.XChangeProperty(
                            dpy, req.requestor, prop, a_uri_list, 8,
                            PROP_MODE_REPLACE, uri_payload, len(uri_payload),
                        )
                        notify.xselection.property = prop
                        served_selection = True
                    elif req.target == a_targets:
                        atoms_arr = (c_ulong * 2)(a_targets, a_uri_list)
                        lib.XChangeProperty(
                            dpy, req.requestor, prop, a_atom, 32,
                            PROP_MODE_REPLACE,
                            ctypes.cast(atoms_arr, c_char_p), 2,
                        )
                        notify.xselection.property = prop
                    else:
                        notify.xselection.property = 0
                    lib.XSendEvent(dpy, req.requestor, 0, 0, ctypes.byref(notify))
                    lib.XFlush(dpy)

        if not got_status:
            print(f"timed out waiting for XdndStatus ({state_summary()})", file=sys.stderr)
            return 1
        if not served_selection:
            print(
                f"target never requested text/uri-list selection ({state_summary()})",
                file=sys.stderr,
            )
            return 1
        if not got_finished:
            print(f"timed out waiting for XdndFinished ({state_summary()})", file=sys.stderr)
            return 1
        return 0
    finally:
        lib.XDestroyWindow(dpy, source_win)
        for w in dummy_wins:
            lib.XDestroyWindow(dpy, w)
        lib.XCloseDisplay(dpy)


if __name__ == "__main__":
    sys.exit(main())
