# Razer BlackWidow V4 — reverse-engineering notes

Device: USB `1532:0287` (BlackWidow V4, wired), firmware v1.3. No command dial.

## HID collections (hidapi on Windows)

| Interface | Usage page/usage | Readable? | Role |
|---|---|---|---|
| 0 | 0x01/0x06 | no (OS-owned) | main keyboard |
| 1 Col01 | 0x01/0x06 | no | keyboard |
| 1 Col02 | 0x0C/0x01 | yes | consumer control (media in device mode) |
| 1 Col03 | 0x01/0x80 | yes | system control |
| 1 Col04/05 | 0x01/0x00 | yes | **vendor: Fn / M-keys / media keys (report id 0x04)** |
| 2 | 0x01/0x02 | no | mouse (roller in driver mode) |
| 3 | 0x01/0x00 | feature only | **Razer control protocol (90-byte feature reports, tid 0x1F)** |
| 4 | 0x59/0x01 | no | HID LampArray (Windows Dynamic Lighting) |

## Device modes (class 0x00, cmd 0x04 set / 0x84 get)

Not persistent — resets on replug.

### 0x00 normal (device) mode
- M1 → F13 (vk 0x7C). M2–M6 mapped in Synapse were swallowed by Razer services; presumably F14–F18 by default (unverified).
- Roller → consumer Volume Up/Down (0xE9/0xEA). Roller does not press.
- Media keys → consumer usages (Play 0xCD, Mute 0xE2, ...); Synapse per-app remaps applied in software.
- Fn → vendor report `04 01`.

### 0x03 driver mode
Report `04 k1 k2 ...` on if=1 vendor collection = list of currently held special keys (`04 00` = none held).

| Key | Code |
|---|---|
| Fn | 0x01 |
| M1–M6 | 0x20–0x25 |
| Prev | 0x54 |
| Play | 0x55 |
| Next | 0x53 |
| Mute | 0x52 |

- Media keys do nothing natively — software must act on them.
- Roller → mouse wheel (WM_MOUSEWHEEL ±120) via if=2. Distinguish from the real mouse with Raw Input (hDevice), suppress with WH_MOUSE_LL.
- Normal keys are unaffected; Fn+number still types the number.

## Lighting (extended matrix, class 0x0F)

- Set row: cmd 0x03, args `00 00 row start stop rgb...`. Rows 0–6 and up to 24 columns accepted; row 6 and
  columns 0/23 have no physical LEDs. Effective grid: 6 × 24.
- Apply custom frame: cmd 0x02, size 0x0C, args `00 00 08`.
- No underglow/logo LEDs on this model.
- Grid = Chroma SDK 6×22 layout shifted right by one column. (3,14) is the ISO `#` slot, (4,3) the ISO `\` slot — empty on ANSI.
- Full key → cell map: `devices/blackwidow_v4.json`. Keys are identified by **scan code + extended flag**, not VK
  (VKs of numpad keys change with NumLock).

## Tools
- `research/tools/key_sniffer.py [secs]` — log raw HID + keyboard/mouse hooks.
- `research/tools/razer_cmd.py probe | mode <0|3>` — Razer control protocol.
- `research/tools/razer_proto.py` — shared protocol helpers (modes, row frames).
- `research/tools/map_keys.py` — interactive LED-matrix mapper → `research/tools/keymap_raw.json`.

## Firmware Fn overlay

While Fn is physically held, the firmware takes over the LEDs: everything goes dark except
F9–F12 and Pause (its own Fn functions), and custom frames sent during the hold are not
shown (tested: a signal key changing color every 1.5 s stayed dark). This happens in driver
mode too, and Synapse showed the same thing. No command to disable it is known, so
microrzr shows its Fn cheat sheet after a *lone Fn tap* instead of during the hold.
