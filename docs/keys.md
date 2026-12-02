# Keys and the roller

Bindings go in the `[bindings]` section: a key on the left, what it does on the right.

```toml
[bindings]
M1 = { keys = "Ctrl+Shift+T" }        # press keys
M2 = { run = "notepad" }              # run something, like Win+R
M3 = { text = "Best regards," }       # type text
Play = { media = "play" }             # media keys
"Fn+Esc" = { keys = "Win+D" }         # Fn layer
"Ctrl+WheelUp" = { media = "volume_up" }
```

A bound key no longer does its normal job. [Macros](macros.md) lists everything a key can do.

## Which keys you can bind

Any key on the keyboard except Fn alone. Names aren't case-sensitive.

| Keys | Names |
|---|---|
| Macro keys | `M1` to `M6` |
| Media keys | `Prev` `Play` `Next` `Mute` |
| Roller | `WheelUp` `WheelDown` |
| Letters and numbers | `A` to `Z`, `0` to `9`, `F1` to `F12` |
| Numpad | `Num0` to `Num9` `NumLock` `NumDivide` `NumMultiply` `NumSubtract` `NumAdd` `NumEnter` `NumDecimal` |
| Editing | `Esc` `Tab` `CapsLock` `Backspace` `Enter` `Space` `Insert` `Delete` `Home` `End` `PageUp` `PageDown` |
| Arrows | `ArrowUp` `ArrowDown` `ArrowLeft` `ArrowRight` |
| Punctuation | `Grave` `Minus` `Equal` `LeftBracket` `RightBracket` `Backslash` `Semicolon` `Quote` `Comma` `Period` `Slash` |
| Other | `PrintScreen` `ScrollLock` `Pause` `Menu` `LeftShift` `RightShift` `LeftCtrl` `RightCtrl` `LeftAlt` `RightAlt` `LeftWin` |

!!! warning "Bind the media keys"
    While microrzr runs, `Prev`, `Play`, `Next` and `Mute` do nothing unless they're bound.
    Keep the four lines for them from the example config.

## Fn, Ctrl, Shift and Alt

Put the modifiers first: `"Fn+C"`, `"Ctrl+M1"`, `"Ctrl+Fn+F5"`.

- `Ctrl`, `Shift` and `Alt` must match exactly: `"Ctrl+M1"` doesn't fire for Ctrl+Shift+M1.
- If nothing is bound to the exact combination, a binding without Ctrl, Shift or Alt still
  fires. So `M1` also runs on Ctrl+M1, unless you bind `"Ctrl+M1"`.
- While the macro sends keys, the modifiers in its trigger are let go. If `"Ctrl+M1"` sends
  `F13`, the app sees F13, not Ctrl+F13.
- Win can't be used in a trigger. It can be used in `keys`.

While you hold Fn, the keyboard's own firmware darkens the lights. microrzr can't change
that, so it shows its cheat sheet when you **tap** Fn instead.

## The roller

`WheelUp` and `WheelDown` are the keyboard's roller. Your mouse wheel is never affected, and
an unbound roller scrolls.

```toml
[bindings]
"Fn+WheelUp" = { keys = "Ctrl+Equal" }      # zoom
"Fn+WheelDown" = { keys = "Ctrl+Minus" }
"Ctrl+WheelUp" = { media = "volume_up" }    # volume
"Ctrl+WheelDown" = { media = "volume_down" }
```

## Tap, hold, double-tap

One key can do up to three things. Each is a step, or the name of a [macro](macros.md):

```toml
[bindings]
M4 = { tap = { keys = "Ctrl+C" }, hold = { keys = "Ctrl+X" }, double = "paste-plain" }

[macros.paste-plain]
steps = [{ text = "{clipboard}" }]
```

| Option | Default | Meaning |
|---|---|---|
| `hold_time` | `"350ms"` | how long counts as a hold |
| `double_time` | `"250ms"` | how quickly the second tap must come |
| `feedback` | off | light the key while it runs, then flash green or red |

A key with `double` waits `double_time` before its tap fires. The roller only taps.
