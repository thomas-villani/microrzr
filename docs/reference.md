# Config reference

Times are written like `"150ms"`, `"3s"` or `"10m"`. Brightness values run from 0 to 1.

## Top level

| Setting | Default | Meaning |
|---|---|---|
| `env_file` | none | File of `KEY=VALUE` lines for [`{env.KEY}`](macros.md#secrets). Put it above the first `[section]`. |

## [bindings]

`key = step` or `key = { tap, hold, double }`. See [Keys and the roller](keys.md).

Either form can also have `color`, any [color](lighting.md#choosing-colors). It replaces the
key's [usual color](profiles.md#key-colors) while its app is in front, or on the Fn cheat sheet
for Fn bindings.

## [macros.NAME]

| Setting | Default | Meaning |
|---|---|---|
| `steps` | required | list of [steps](macros.md#steps) |
| `feedback` | `false` | light the key while it runs |

## [profiles.NAME]

| Setting | Default | Meaning |
|---|---|---|
| `match` | required | `{ exe = "app.exe" }`, or a list of them |
| `bindings` | none | overrides for `[bindings]` |
| `accent` | none | color to tint the lighting toward |
| `layer` | none | extra lighting layers |

## [lighting] { #lighting }

| Setting | Default | Meaning |
|---|---|---|
| `brightness` | `1.0` | overall brightness |
| `layer` | none | `[[lighting.layer]]` entries; see [layer types](lighting.md#layer-types) |
| `accent_strength` | `0.5` | how strongly a profile's accent tints |
| `show_bindings` | `true` | light the keys the focused app's profile changes |
| `fn_overlay` | `true` | show the cheat sheet when you tap Fn |
| `fn_overlay_time` | `"4s"` | how long it stays |
| `fn_dim` | `0.08` | brightness of the other keys meanwhile |
| `binding_colors` | | colors for bound keys, below |

```toml
[lighting.binding_colors]
keys = "#ffffff"
text = "#00c8ff"
run = "#00ff50"
shell = "#ffa000"
media = "#ff40ff"
macro = "#a060ff"
```

## [power]

| Setting | Default | Meaning |
|---|---|---|
| `dim_after` | never | dim after this long without input |
| `dim_brightness` | `0.25` | brightness when dimmed |
| `off_after` | never | turn off after this long |
| `keep_signals` | `true` | keep signals and Claude keys lit |

## [signals.NAME]

| Setting | Default | Meaning |
|---|---|---|
| `key` | required | key to light |
| `states.STATE` | none | a color, or `{ color, effect, ttl }` |

## [claude]

| Setting | Default | Meaning |
|---|---|---|
| `slots` | none | keys for sessions, in order; none turns the feature off |
| `summary` | none | signal that shows the most urgent state |
| `done_fade` | `"10m"` | when `done` becomes `idle` |
| `jump` | `true` | Fn+slot key jumps to the session |
| `states.STATE` | built in | looks for `idle`, `working`, `waiting`, `done`, and `focused` (the session in front; off unless set) |

## [git]

| Setting | Default | Meaning |
|---|---|---|
| `signal` | none | signal to drive; none turns the feature off |
| `interval` | `"3s"` | how often to check (at least `"500ms"`) |
| `untracked` | `true` | untracked files count as dirty |

## [shells] { #shells }

| Setting | Default | Meaning |
|---|---|---|
| `pwsh` | `"pwsh"` | PowerShell program |
| `bash` | Git Bash | Bash program |
| `terminal` | `"wt"` | Windows Terminal program for `terminal = true` |
