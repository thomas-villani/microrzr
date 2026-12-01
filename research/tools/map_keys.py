# /// script
# dependencies = ["hidapi"]
# ///
"""Interactive LED-matrix mapper.

Lights one matrix cell at a time; you press the key that lit up.
All keyboard input is swallowed while this runs (it won't type into anything).

  press the lit key        -> record it
  right-click              -> something is lit, but it's not a key (logo / underglow / strip)
  middle-click             -> nothing visible lit
  scroll up                -> undo previous cell
  (no input for 120 s)     -> save and quit; rerun to resume

Results: tools/keymap_raw.json
"""
import ctypes
import ctypes.wintypes as wt
import json
import queue
import threading
import time
from pathlib import Path

import hid

from razer_proto import PID, VID, Razer

ROWS, COLS = 7, 24
OUT = Path(__file__).with_name("keymap_raw.json")
IDLE_TIMEOUT = 120
SPECIAL = {0x01: "Fn", 0x20: "M1", 0x21: "M2", 0x22: "M3", 0x23: "M4", 0x24: "M5", 0x25: "M6",
           0x52: "Mute", 0x53: "Next", 0x54: "Prev", 0x55: "Play"}

events: "queue.Queue[dict]" = queue.Queue()
stop = threading.Event()

# ---------------- input: vendor HID (Fn / M / media) ----------------


def vendor_reader(path: bytes) -> None:
    dev = hid.device()
    dev.open_path(path)
    held: set[int] = set()
    while not stop.is_set():
        data = dev.read(64, 100)
        if not data or data[0] != 0x04:
            continue
        now = {b for b in data[1:] if b}
        for code in now - held:
            events.put({"kind": "special", "code": code, "name": SPECIAL.get(code, f"0x{code:02X}")})
        held = now
    dev.close()


# ---------------- input: low-level hooks ----------------
user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
HOOKPROC = ctypes.WINFUNCTYPE(ctypes.c_ssize_t, ctypes.c_int, wt.WPARAM, wt.LPARAM)
user32.SetWindowsHookExW.argtypes = [ctypes.c_int, HOOKPROC, wt.HINSTANCE, wt.DWORD]
user32.SetWindowsHookExW.restype = wt.HHOOK
user32.CallNextHookEx.argtypes = [wt.HHOOK, ctypes.c_int, wt.WPARAM, wt.LPARAM]
user32.CallNextHookEx.restype = ctypes.c_ssize_t
user32.PostThreadMessageW.argtypes = [wt.DWORD, wt.UINT, wt.WPARAM, wt.LPARAM]
user32.GetKeyNameTextW.argtypes = [wt.LONG, wt.LPWSTR, ctypes.c_int]
kernel32.GetModuleHandleW.restype = wt.HMODULE


class KBD(ctypes.Structure):
    _fields_ = [("vk", wt.DWORD), ("scan", wt.DWORD), ("flags", wt.DWORD), ("time", wt.DWORD),
                ("extra", ctypes.c_size_t)]


class MS(ctypes.Structure):
    _fields_ = [("x", wt.LONG), ("y", wt.LONG), ("data", wt.DWORD), ("flags", wt.DWORD),
                ("time", wt.DWORD), ("extra", ctypes.c_size_t)]


down_keys: set[int] = set()


def key_name(scan, ext):
    buf = ctypes.create_unicode_buffer(64)
    user32.GetKeyNameTextW((scan << 16) | (int(ext) << 24), buf, 64)
    return buf.value or "?"


@HOOKPROC
def kbd_proc(n, wp, lp):
    if n == 0:
        k = ctypes.cast(lp, ctypes.POINTER(KBD)).contents
        if k.flags & 0x10:  # injected by software: let through
            return user32.CallNextHookEx(None, n, wp, lp)
        ext = bool(k.flags & 0x01)
        if wp in (0x100, 0x104):
            if k.vk not in down_keys:
                down_keys.add(k.vk)
                events.put({"kind": "key", "vk": k.vk, "scan": k.scan, "ext": ext,
                            "name": key_name(k.scan, ext)})
        else:
            down_keys.discard(k.vk)
        return 1  # swallow
    return user32.CallNextHookEx(None, n, wp, lp)


@HOOKPROC
def mouse_proc(n, wp, lp):
    if n == 0:
        if wp == 0x204:  # right down
            events.put({"kind": "nonkey"}); return 1
        if wp == 0x207:  # middle down
            events.put({"kind": "empty"}); return 1
        if wp in (0x205, 0x208):
            return 1
        if wp == 0x20A:
            m = ctypes.cast(lp, ctypes.POINTER(MS)).contents
            if ctypes.c_short(m.data >> 16).value > 0:
                events.put({"kind": "undo"})
            return 1
    return user32.CallNextHookEx(None, n, wp, lp)


# ---------------- mapping loop ----------------


def light(k: Razer, r: int, c: int) -> None:
    for row in range(ROWS):
        colors = [(0, 0, 0)] * COLS
        if row == r:
            colors[c] = (255, 255, 255)
        k.set_row(row, colors)
    k.apply_custom()


def describe(e: dict) -> str:
    return {"key": lambda: f"{e['name']} (vk=0x{e['vk']:02X})", "special": lambda: e["name"],
            "nonkey": lambda: "<lit, not a key>", "empty": lambda: "<nothing>"}[e["kind"]]()


def worker(main_tid: int) -> None:
    k = Razer()
    k.set_mode(0x03)
    cells = [(r, c) for r in range(ROWS) for c in range(COLS)]
    results: dict[str, dict] = json.loads(OUT.read_text()) if OUT.exists() else {}
    i = 0
    while i < len(cells) and f"{cells[i][0]},{cells[i][1]}" in results:
        i += 1
    if i:
        print(f"Resuming at cell {i}/{len(cells)}")
    try:
        while i < len(cells):
            r, c = cells[i]
            light(k, r, c)
            print(f"[{i + 1:3}/{len(cells)}] row {r} col {c:2}: ", end="", flush=True)
            try:
                e = events.get(timeout=IDLE_TIMEOUT)
            except queue.Empty:
                print("\nIdle - saving and quitting. Rerun to resume.")
                break
            if e["kind"] == "undo":
                print("undo")
                if i > 0:
                    i -= 1
                    results.pop(f"{cells[i][0]},{cells[i][1]}", None)
                continue
            dup = [cell for cell, v in results.items()
                   if e["kind"] in ("key", "special") and v.get("name") == e.get("name")]
            print(describe(e) + (f"   !! also at {dup}" if dup else ""))
            results[f"{r},{c}"] = e
            OUT.write_text(json.dumps(results, indent=1))
            i += 1
        else:
            print("All cells mapped!")
    finally:
        k.frame([[(0, 0, 40)] * COLS for _ in range(ROWS)])
        k.close()
        stop.set()
        user32.PostThreadMessageW(main_tid, 0x0012, 0, 0)


def main() -> None:
    for info in hid.enumerate(VID, PID):
        if info["interface_number"] == 1 and info["usage_page"] == 0x01 and info["usage"] == 0x00:
            threading.Thread(target=vendor_reader, args=(info["path"],), daemon=True).start()
    mod = kernel32.GetModuleHandleW(None)
    kh = user32.SetWindowsHookExW(13, kbd_proc, mod, 0)
    mh = user32.SetWindowsHookExW(14, mouse_proc, mod, 0)
    threading.Thread(target=worker, args=(kernel32.GetCurrentThreadId(),), daemon=True).start()
    msg = wt.MSG()
    while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
        user32.TranslateMessage(ctypes.byref(msg))
        user32.DispatchMessageW(ctypes.byref(msg))
    user32.UnhookWindowsHookEx(kh)
    user32.UnhookWindowsHookEx(mh)


if __name__ == "__main__":
    main()
