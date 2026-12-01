# /// script
# dependencies = ["hidapi"]
# ///
import hid
for d in hid.enumerate(0x1532, 0x0287):
    path = d["path"]
    try:
        h = hid.device(); h.open_path(path); h.close(); ok = "OPENABLE"
    except Exception as e:
        ok = f"blocked ({e})"
    print(f"if={d['interface_number']} page=0x{d['usage_page']:04X} usage=0x{d['usage']:04X} {ok}\n    {path.decode()}")
