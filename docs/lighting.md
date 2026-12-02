# Lighting

Lighting is a stack of layers. Later layers are drawn over earlier ones, and each covers only
the keys it lists.

```toml
[lighting]
brightness = 0.8

[[lighting.layer]]
type = "static"
groups = [
  { color = "#00fe88", keys = ["@numrow", "@numpad"] },
  { color = "#ff00ff", keys = ["@arrows", "@mods"] },
]

[[lighting.layer]]
type = "wave"
keys = ["@letters"]
colors = ["#ff0000", "#36ff48", "#000cff", "#ff0000"]
```

## Choosing keys

List [key names](keys.md#which-keys-you-can-bind) or groups:

`@all` `@letters` `@numrow` `@fkeys` `@numpad` `@arrows` `@mods` `@media` `@macro`

## Choosing colors

Use `"#rrggbb"`, or one of `white` `red` `green` `blue` `amber` `yellow` `cyan` `magenta`
`purple` `off`.

## Layer types

### static

Fixed colors. Takes `groups`, each with a `color` and `keys`.

### wave

A gradient that moves across the keys.

| Setting | Default | Meaning |
|---|---|---|
| `colors` | required | The gradient. End with the first color for a seamless loop. |
| `angle` | `0` | Degrees. 0 moves left to right; 90 moves top to bottom. |
| `wavelength` | `12` | Length of the gradient, in keys |
| `period` | `"3s"` | Time for one full cycle |
| `split` | `false` | Mirror it, moving outward from the center |

!!! tip "Use `angle = 0` with `split`"
    `split` mirrors left and right, so the steeper the angle, the less you see of it.

### breathing

Fades in and out, moving through `colors`. Each breath takes `period` (`"3s"`).

### reactive

Pressed keys flash `color`, then fade over `fade` (`"800ms"`).

```toml
[[lighting.layer]]
type = "breathing"
keys = ["@fkeys"]
colors = ["#0040ff", "#8000ff"]
period = "6s"

[[lighting.layer]]
type = "reactive"
keys = ["@letters"]
color = "white"
fade = "1s"
```

## What's drawn on top

From bottom to top: layers, the [app profile's](profiles.md) accent and layers, bound-key
colors, [signals](signals.md) and Claude keys, then macro feedback.

## Dimming

```toml
[power]
dim_after = "10m"        # no keyboard or mouse input for this long
dim_brightness = 0.25
off_after = "30m"
keep_signals = true      # leave signals and Claude keys lit
```
