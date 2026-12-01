# /// script
# dependencies = ["hidapi"]
# ///
"""Minimal Razer control protocol (90-byte feature reports, as documented by openrazer).

Usage:
  uv run tools/razer_cmd.py probe          # find the control collection, read firmware + device mode
  uv run tools/razer_cmd.py mode <0|3>     # 0x00 = device/normal mode, 0x03 = driver mode
"""
import sys
import time

import hid

VID, PID = 0x1532, 0x0287
TRANSACTION_IDS = (0x1F, 0xFF, 0x3F)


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


def transact(dev, tid, cls, cmd, args=b"", size=None):
    dev.send_feature_report(b"\x00" + build(tid, cls, cmd, args, size))
    time.sleep(0.05)
    resp = bytes(dev.get_feature_report(0x00, 91))
    # hidapi on Windows returns the report id as the first byte
    if len(resp) == 91:
        resp = resp[1:]
    return resp


STATUS = {0x00: "new", 0x01: "busy", 0x02: "OK", 0x03: "FAIL", 0x04: "timeout", 0x05: "not supported"}


def find_control():
    for info in hid.enumerate(VID, PID):
        dev = hid.device()
        try:
            dev.open_path(info["path"])
        except Exception:
            continue
        for tid in TRANSACTION_IDS:
            try:
                resp = transact(dev, tid, 0x00, 0x81, size=0x02)  # get firmware version
            except Exception:
                break
            if resp and resp[0] == 0x02 and resp[6:8] == b"\x00\x81":
                return dev, info, tid, resp
        dev.close()
    return None


def main():
    found = find_control()
    if not found:
        sys.exit("No collection answered the Razer control protocol.")
    dev, info, tid, fw = found
    print(f"control: if={info['interface_number']} page=0x{info['usage_page']:04X}/0x{info['usage']:04X} "
          f"tid=0x{tid:02X}")
    print(f"firmware: v{fw[8]}.{fw[9]}")
    cmd = sys.argv[1] if len(sys.argv) > 1 else "probe"
    if cmd == "mode":
        mode = int(sys.argv[2], 0)
        r = transact(dev, tid, 0x00, 0x04, bytes([mode, 0x00]))
        print(f"set mode 0x{mode:02X}: {STATUS.get(r[0], hex(r[0]))}")
    r = transact(dev, tid, 0x00, 0x84, size=0x02)
    print(f"device mode now: 0x{r[8]:02X} (status {STATUS.get(r[0], hex(r[0]))})")
    dev.close()


if __name__ == "__main__":
    main()
