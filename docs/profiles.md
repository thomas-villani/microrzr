# App profiles

A profile changes what keys do, and how the keyboard looks, while an app is in front.
Anything it doesn't change works as usual.

## Make one

1. **Find the app's program name.** Run this, then click the app within three seconds:

    ```powershell
    Start-Sleep 3; microrzr status
    ```

    The `focused` line shows it.

2. **Add a profile** to the config. The name after `profiles.` is up to you. For Microsoft
   Teams:

    ```toml
    [profiles.teams]
    match = { exe = "ms-teams.exe" }
    accent = "#6264a7"                              # tint the lighting

    [profiles.teams.bindings]
    M1 = { keys = "Ctrl+Shift+M" }                  # mute or unmute
    M2 = { keys = "Ctrl+Shift+O" }                  # camera on or off
    M3 = { keys = "Ctrl+Shift+K" }                  # raise or lower hand
    M6 = { hold = { keys = "Ctrl+Shift+H" } }       # hold to leave
    ```

3. **Save**, then switch to the app.

The keys send the app's own shortcuts, so they work while that app is in front. To reach it
from anywhere, put `focus` first:

```toml
[macros.teams-mute]
steps = [{ focus = { exe = "ms-teams.exe" } }, { keys = "Ctrl+Shift+M" }]

[bindings]
"Fn+M1" = { macro = "teams-mute" }
```

## What a profile can set

| Setting | Effect |
|---|---|
| `match = { exe = "a.exe" }` | The app, or a list: `["a.exe", "b.exe"]`. Case doesn't matter. |
| `bindings` | Keys to change, written as in [`[bindings]`](keys.md) |
| `accent` | A color to tint the lighting toward |
| `layer` | Extra [lighting layers](lighting.md), drawn on top |

```toml
[profiles.editor]
match = { exe = ["Code.exe", "devenv.exe"] }
bindings.M2 = { keys = "Ctrl+Shift+B" }

[[profiles.editor.layer]]
type = "static"
groups = [{ color = "#0080ff", keys = ["@fkeys"] }]
```

List each app in only one profile. If two match, which one wins isn't defined.

## Key colors

While the app is in front, the keys its profile changes light up by what they do:

| Color | The key |
|---|---|
| <span style="color:#999">●</span> white | presses keys |
| <span style="color:#00c8ff">●</span> light blue | types text |
| <span style="color:#00c040">●</span> green | opens or focuses something |
| <span style="color:#ffa000">●</span> amber | runs a command |
| <span style="color:#ff40ff">●</span> pink | is a media key |
| <span style="color:#a060ff">●</span> violet | runs a macro, or has hold or double-tap |

To pick a key's color yourself, add `color` to its binding. This makes the mute key red:

```toml
[profiles.teams]
match = { exe = "ms-teams.exe" }
bindings.M1 = { keys = "Ctrl+Shift+M", color = "#ff0000" }
```

To turn all of these colors off, set `show_bindings = false` under `[lighting]`. To change the
colors for every app, see [the reference](reference.md#lighting).
