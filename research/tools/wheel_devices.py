"""Which device did a wheel event come from, and does blocking it in a low-level hook
also hide it from Raw Input?

    uv run python research/tools/wheel_devices.py [seconds_open] [seconds_blocking]

Waits (up to 10 minutes) for the Razer roller, then: phase A (default 20 s) logs each wheel event twice, from the low-level mouse hook
([HOOK]) and from Raw Input ([RAW], with the device). Phase B (default 15 s): the hook
blocks every wheel event; do [RAW] lines still appear?
"""
import ctypes
import ctypes.wintypes as wt
import sys
import time

user32 = ctypes.WinDLL("user32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

OPEN = float(sys.argv[1]) if len(sys.argv) > 1 else 20.0
BLOCK = float(sys.argv[2]) if len(sys.argv) > 2 else 15.0
T0 = time.perf_counter()
started: list[float] = []  # time of the first wheel event
WM_INPUT, WM_MOUSEWHEEL, WM_TIMER = 0x00FF, 0x020A, 0x0113
RIM_TYPEMOUSE, RID_INPUT, RIDI_DEVICENAME = 0, 0x10000003, 0x20000007
RI_MOUSE_WHEEL = 0x0400
RIDEV_INPUTSINK = 0x100

LRESULT = ctypes.c_ssize_t
WNDPROC = ctypes.WINFUNCTYPE(LRESULT, wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM)
HOOKPROC = ctypes.WINFUNCTYPE(LRESULT, ctypes.c_int, wt.WPARAM, wt.LPARAM)
user32.DefWindowProcW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
user32.DefWindowProcW.restype = LRESULT
user32.CallNextHookEx.argtypes = [wt.HANDLE, ctypes.c_int, wt.WPARAM, wt.LPARAM]
user32.CallNextHookEx.restype = LRESULT
user32.SetWindowsHookExW.argtypes = [ctypes.c_int, HOOKPROC, wt.HINSTANCE, wt.DWORD]
user32.SetWindowsHookExW.restype = wt.HANDLE
kernel32.GetModuleHandleW.restype = wt.HMODULE
user32.CreateWindowExW.restype = wt.HWND
user32.CreateWindowExW.argtypes = [wt.DWORD, wt.LPCWSTR, wt.LPCWSTR, wt.DWORD, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wt.HWND, wt.HMENU, wt.HINSTANCE, wt.LPVOID]
user32.SetTimer.argtypes = [wt.HWND, ctypes.c_size_t, wt.UINT, ctypes.c_void_p]
user32.GetRawInputData.argtypes = [wt.HANDLE, wt.UINT, ctypes.c_void_p, ctypes.POINTER(wt.UINT), wt.UINT]
user32.GetRawInputDeviceInfoW.argtypes = [wt.HANDLE, wt.UINT, ctypes.c_void_p, ctypes.POINTER(wt.UINT)]


class WNDCLASSW(ctypes.Structure):
    _fields_ = [("style", wt.UINT), ("lpfnWndProc", WNDPROC), ("cbClsExtra", ctypes.c_int), ("cbWndExtra", ctypes.c_int),
                ("hInstance", wt.HINSTANCE), ("hIcon", wt.HANDLE), ("hCursor", wt.HANDLE), ("hbrBackground", wt.HANDLE),
                ("lpszMenuName", wt.LPCWSTR), ("lpszClassName", wt.LPCWSTR)]


class RAWINPUTDEVICE(ctypes.Structure):
    _fields_ = [("usUsagePage", wt.USHORT), ("usUsage", wt.USHORT), ("dwFlags", wt.DWORD), ("hwndTarget", wt.HWND)]


class RAWINPUTHEADER(ctypes.Structure):
    _fields_ = [("dwType", wt.DWORD), ("dwSize", wt.DWORD), ("hDevice", wt.HANDLE), ("wParam", wt.WPARAM)]


class RAWMOUSE(ctypes.Structure):
    _fields_ = [("usFlags", wt.USHORT), ("_pad", wt.USHORT), ("usButtonFlags", wt.USHORT), ("usButtonData", wt.USHORT),
                ("ulRawButtons", wt.ULONG), ("lLastX", wt.LONG), ("lLastY", wt.LONG), ("ulExtraInformation", wt.ULONG)]


class RAWINPUT(ctypes.Structure):
    _fields_ = [("header", RAWINPUTHEADER), ("mouse", RAWMOUSE)]


class MSLLHOOKSTRUCT(ctypes.Structure):
    _fields_ = [("pt", wt.POINT), ("mouseData", wt.DWORD), ("flags", wt.DWORD), ("time", wt.DWORD), ("dwExtraInfo", ctypes.c_size_t)]


names: dict[int, str] = {}


def device_name(h) -> str:
    if h not in names:
        n = wt.UINT(0)
        user32.GetRawInputDeviceInfoW(h, RIDI_DEVICENAME, None, ctypes.byref(n))
        buf = ctypes.create_unicode_buffer(n.value + 1)
        user32.GetRawInputDeviceInfoW(h, RIDI_DEVICENAME, buf, ctypes.byref(n))
        names[h] = buf.value
    return names[h]


def log(msg: str) -> None:
    print(f"{time.perf_counter() - T0:7.3f}  {msg}", flush=True)


def elapsed() -> float:
    return time.perf_counter() - started[0] if started else 0.0


def blocking() -> bool:
    return bool(started) and elapsed() >= OPEN


@WNDPROC
def wndproc(hwnd, msg, wp, lp):
    if msg == WM_INPUT:
        ri = RAWINPUT()
        size = wt.UINT(ctypes.sizeof(ri))
        user32.GetRawInputData(lp, RID_INPUT, ctypes.byref(ri), ctypes.byref(size), ctypes.sizeof(RAWINPUTHEADER))
        if ri.header.dwType == RIM_TYPEMOUSE and ri.mouse.usButtonFlags & RI_MOUSE_WHEEL:
            delta = ctypes.c_short(ri.mouse.usButtonData).value
            if not started and ri.header.hDevice and "VID_1532" in device_name(ri.header.hDevice).upper():
                started.append(time.perf_counter())
                log(f"phase A started by the Razer roller ({OPEN:.0f}s)")
            log(f"[RAW ] wheel {delta:+5d}  device={ri.header.hDevice or 0:#x} {device_name(ri.header.hDevice) if ri.header.hDevice else "(injected)"}")
    elif msg == WM_TIMER:
        if (started and elapsed() >= OPEN + BLOCK) or time.perf_counter() - T0 > 600:
            user32.PostQuitMessage(0)
    return user32.DefWindowProcW(hwnd, msg, wp, lp)


@HOOKPROC
def hook(code, wp, lp):
    if code >= 0 and wp == WM_MOUSEWHEEL:
        m = ctypes.cast(lp, ctypes.POINTER(MSLLHOOKSTRUCT)).contents
        delta = ctypes.c_short(m.mouseData >> 16).value
        if blocking():
            log(f"[HOOK] wheel {delta:+5d}  BLOCKED")
            return 1
        log(f"[HOOK] wheel {delta:+5d}")
    return user32.CallNextHookEx(None, code, wp, lp)


def main():
    hinst = kernel32.GetModuleHandleW(None)
    wc = WNDCLASSW(lpfnWndProc=wndproc, hInstance=hinst, lpszClassName="wheel_devices")
    user32.RegisterClassW(ctypes.byref(wc))
    hwnd = user32.CreateWindowExW(0, "wheel_devices", "wheel_devices", 0, 0, 0, 0, 0, None, None, hinst, None)
    rid = RAWINPUTDEVICE(0x01, 0x02, RIDEV_INPUTSINK, hwnd)
    if not user32.RegisterRawInputDevices(ctypes.byref(rid), 1, ctypes.sizeof(rid)):
        log(f"RegisterRawInputDevices failed: {ctypes.get_last_error()}")
    h = user32.SetWindowsHookExW(14, hook, hinst, 0)
    if not h:
        log(f"SetWindowsHookExW failed: {ctypes.get_last_error()}")
    user32.SetTimer(hwnd, 1, 200, None)
    log("waiting for the Razer roller")
    msg = wt.MSG()
    announced = False
    while user32.GetMessageW(ctypes.byref(msg), None, 0, 0) > 0:
        if blocking() and not announced:
            log(f"phase B ({BLOCK:.0f}s): wheel BLOCKED - roller, then mouse wheel")
            announced = True
        user32.TranslateMessage(ctypes.byref(msg))
        user32.DispatchMessageW(ctypes.byref(msg))
    user32.UnhookWindowsHookEx(h)
    log("done")


if __name__ == "__main__":
    main()
