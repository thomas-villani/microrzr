# /// script
# dependencies = ["hidapi"]
# ///
"""Probe matrix dimensions by checking status of set_row for each row/width."""
from razer_proto import Razer, STATUS
k = Razer()
for row in range(10):
    res = []
    for width in (16, 22, 23, 24, 25, 26, 28, 30):
        r = k.set_row(row, [(0, 0, 40)] * width)
        res.append(f"{width}:{STATUS.get(r[0], hex(r[0]))}")
    print(f"row {row}: " + "  ".join(res))
r = k.apply_custom()
print("apply:", STATUS.get(r[0], hex(r[0])))
