"""Razer USB control protocol (90-byte feature reports), per openrazer's documentation.

Shared by the throwaway Python tools in this folder.
"""
import time

import hid

VID, PID = 0x1532, 0x0287
STATUS = {0x00: "new", 0x01: "busy", 0x02: "OK", 0x03: "FAIL", 0x04: "timeout", 0x05: "not supported"}


def build(tid: int, cls: int, cmd: int, args: bytes = b"", size: int | None = None) -> bytes:
    r = bytearray(90)
    r[1] = tid
    r[5] = len(args) if size is None else size
    r[6], r[7] = cls, cmd
    r[8:8 + len(args)] = args
    crc = 0
    for b in r[2:88]:
        crc ^= b
    r[88] = crc
    return bytes(r)


class Razer:
    def __init__(self, tid: int = 0x1F):
        self.tid = tid
        self.dev = None
        for info in hid.enumerate(VID, PID):
            if info["interface_number"] == 3:
                self.dev = hid.device()
                self.dev.open_path(info["path"])
                break
        if self.dev is None:
            raise RuntimeError("control interface (if=3) not found")

    def close(self):
        self.dev.close()

    def transact(self, cls, cmd, args=b"", size=None, wait=True) -> bytes:
        self.dev.send_feature_report(b"\x00" + build(self.tid, cls, cmd, args, size))
        if not wait:
            return b""
        for _ in range(20):
            time.sleep(0.002)
            resp = bytes(self.dev.get_feature_report(0x00, 91))
            if len(resp) == 91:
                resp = resp[1:]
            if resp[0] != 0x01:  # not busy
                return resp
        return resp

    # --- modes ---
    def set_mode(self, mode: int):
        return self.transact(0x00, 0x04, bytes([mode, 0x00]))

    # --- lighting (extended matrix) ---
    def set_row(self, row: int, colors: list[tuple[int, int, int]], start: int = 0, wait=True):
        stop = start + len(colors) - 1
        rgb = bytes(c for col in colors for c in col)
        return self.transact(0x0F, 0x03, bytes([0x00, 0x00, row, start, stop]) + rgb, wait=wait)

    def apply_custom(self, wait=True):
        return self.transact(0x0F, 0x02, bytes([0x00, 0x00, 0x08]), size=0x0C, wait=wait)

    def frame(self, grid: list[list[tuple[int, int, int]]]):
        for r, row in enumerate(grid):
            self.set_row(r, row)
        self.apply_custom()
