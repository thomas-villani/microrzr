# /// script
# dependencies = ["hidapi"]
# ///
"""Log everything the BlackWidow V4 sends, for N seconds.

Two views at once:
  [HID ...]  raw input reports read straight from each HID collection
  [HOOK]     what Windows delivers as keystrokes (low-level keyboard hook)
  [MOUSE]    wheel/button events (low-level mouse hook; movement ignored)

Usage: uv run tools/key_sniffer.py [seconds]
"""
import ctypes
import ctypes.wintypes as wt
import sys
import threading
import time

import hid

VID, PID = 0x1532, 0x0287
DURATION = float(sys.argv[1]) if len(sys.argv) > 1 else 30.0
T0 = time.perf_counter()
lock = threading.Lock()
stop = threading.Event()


def log(msg: str) -> None:
    with lock:
        print(f"{time.perf_counter() - T0:7.3f}  {msg}", flush=True)


# ---------- raw HID readers ----------
def reader(info: dict) -> None:
    tag = f"HID if={info['interface_number']} page=0x{info['usage_page']:04X}/0x{info['usage']:04X}"
    dev = hid.device()
    try:
        dev.open_path(info["path"])
    except Exception as e:
        log(f"[{tag}] open failed: {e}")
        return
    last = None
    try:
        while not stop.is_set():
            try:
                data = dev.read(64, 100)
            except Exception as e:
                log(f"[{tag}] read not allowed ({e})")
                return
            if data and data != last:
                log(f"[{tag}] {bytes(data).hex(' ')}")
                last = data
    finally:
        dev.close()


# ---------- low-level keyboard hook ----------
user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
LRESULT = ctypes.c_ssize_t
HOOKPROC = ctypes.WINFUNCTYPE(LRESULT, ctypes.c_int, wt.WPARAM, wt.LPARAM)


class KBDLLHOOKSTRUCT(ctypes.Structure):
    _fields_ = [("vkCode", wt.DWORD), ("scanCode", wt.DWORD), ("flags", wt.DWORD),
                ("time", wt.DWORD), ("dwExtraInfo", ctypes.c_size_t)]


user32.SetWindowsHookExW.argtypes = [ctypes.c_int, HOOKPROC, wt.HINSTANCE, wt.DWORD]
user32.SetWindowsHookExW.restype = wt.HHOOK
user32.CallNextHookEx.argtypes = [wt.HHOOK, ctypes.c_int, wt.WPARAM, wt.LPARAM]
user32.CallNextHookEx.restype = LRESULT
user32.PostThreadMessageW.argtypes = [wt.DWORD, wt.UINT, wt.WPARAM, wt.LPARAM]
kernel32.GetModuleHandleW.restype = wt.HMODULE
user32.GetKeyNameTextW.argtypes = [wt.LONG, wt.LPWSTR, ctypes.c_int]

class MSLLHOOKSTRUCT(ctypes.Structure):
    _fields_ = [("x", wt.LONG), ("y", wt.LONG), ("mouseData", wt.DWORD), ("flags", wt.DWORD),
                ("time", wt.DWORD), ("dwExtraInfo", ctypes.c_size_t)]


MOUSE_NAMES = {0x20A: "wheel", 0x20E: "hwheel", 0x201: "Ldown", 0x202: "Lup", 0x204: "Rdown",
               0x205: "Rup", 0x207: "Mdown", 0x208: "Mup", 0x20B: "Xdown", 0x20C: "Xup"}


@HOOKPROC
def mouse_proc(n_code, w_param, l_param):
    if n_code == 0 and w_param in MOUSE_NAMES:
        m = ctypes.cast(l_param, ctypes.POINTER(MSLLHOOKSTRUCT)).contents
        hi = ctypes.c_short(m.mouseData >> 16).value
        injected = " INJECTED" if m.flags & 0x01 else ""
        log(f"[MOUSE] {MOUSE_NAMES[w_param]:6} data={hi}{injected}")
    return user32.CallNextHookEx(None, n_code, w_param, l_param)


MSG_NAMES = {0x100: "down", 0x101: "up", 0x104: "sysdown", 0x105: "sysup"}


def key_name(scan: int, extended: bool) -> str:
    buf = ctypes.create_unicode_buffer(64)
    user32.GetKeyNameTextW((scan << 16) | (extended << 24), buf, 64)
    return buf.value or "?"


@HOOKPROC
def hook_proc(n_code, w_param, l_param):
    if n_code == 0:
        k = ctypes.cast(l_param, ctypes.POINTER(KBDLLHOOKSTRUCT)).contents
        ext = bool(k.flags & 0x01)
        injected = " INJECTED" if k.flags & 0x10 else ""
        log(f"[HOOK] {MSG_NAMES.get(w_param, hex(w_param)):7} vk=0x{k.vkCode:02X} "
            f"scan=0x{k.scanCode:02X}{' ext' if ext else ''} ({key_name(k.scanCode, ext)}){injected}")
    return user32.CallNextHookEx(None, n_code, w_param, l_param)


def main() -> None:
    devices = hid.enumerate(VID, PID)
    if not devices:
        sys.exit("Keyboard not found")
    for info in devices:
        threading.Thread(target=reader, args=(info,), daemon=True).start()

    hook = user32.SetWindowsHookExW(13, hook_proc, kernel32.GetModuleHandleW(None), 0)  # WH_KEYBOARD_LL
    mhook = user32.SetWindowsHookExW(14, mouse_proc, kernel32.GetModuleHandleW(None), 0)  # WH_MOUSE_LL
    if not hook:
        log(f"hook failed: {ctypes.get_last_error()}")

    main_tid = kernel32.GetCurrentThreadId()

    def stopper():
        time.sleep(DURATION)
        stop.set()
        user32.PostThreadMessageW(main_tid, 0x0012, 0, 0)  # WM_QUIT

    threading.Thread(target=stopper, daemon=True).start()
    log(f"Listening for {DURATION:.0f}s - press keys now...")
    msg = wt.MSG()
    while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
        user32.TranslateMessage(ctypes.byref(msg))
        user32.DispatchMessageW(ctypes.byref(msg))
    user32.UnhookWindowsHookEx(hook)
    user32.UnhookWindowsHookEx(mhook)
    time.sleep(0.2)
    log("done")


if __name__ == "__main__":
    main()
