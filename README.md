# microrzr

A tiny, fast replacement for Razer Synapse on Windows: per-key lighting, macros, and
status signals for Razer keyboards — in a ~2 MB binary using ~25 MB of RAM, instead of
Synapse's ~1.4 GB.

Talks to the keyboard directly over USB (the protocol documented by
[openrazer](https://github.com/openrazer/openrazer)); no Razer software required.

**Supported:** Razer BlackWidow V4 (`1532:0287`, US ANSI). Other models that share the
protocol can be added with a layout file — see [Adding a keyboard](#adding-a-keyboard).

## Features

- **Lighting layers** — static key groups, waves, breathing, reactive (keypress) flashes.
- **Signals** — named keys that other programs light up: `microrzr signal claude waiting`.
- **Macros** — key chords, typed text, Run-dialog launches, hidden or in-terminal
  PowerShell/Bash/cmd, media keys, focus-or-launch, prompts, conditions, variables.
- **Gestures** — tap / hold / double-tap per key.
- **Fn layer** — bind `Fn+<any key>`, including `Fn+WheelUp` on the roller.
- **Per-app profiles** — bindings that change with the focused app.
- **Context lighting** — per-app accent tint and layers; keys with app-specific
  bindings glow by type; tap Fn alone for a cheat sheet of every Fn binding.
- **Feedback** — a macro's key pulses while it runs, then flashes green or red.
- **Power saving** — dims and turns off when idle; signals can stay lit.
- **Hot reload** — save the config and it applies immediately.

## Usage

```
microrzr daemon                 # run the background service
microrzr check                  # validate the config
microrzr signal git dirty       # set a signal (or `off`, or any #rrggbb)
microrzr set M1=amber Esc=red   # quick per-key test (daemon not running)
microrzr mode normal            # hand the keyboard back to default behavior
```

Config lives at `%APPDATA%\microrzr\config.toml`; start from
[`examples/config.toml`](examples/config.toml), which documents every option.

Quit Razer Synapse first — the two will fight over the keyboard.

## Security note

Macro variables (clipboard, URL, window title, prompt answers) are never spliced into
shell command lines. Shell steps receive them as environment variables
(`$env:MRZR_CLIPBOARD`, ...), so selected text from a web page can't inject commands.

## Adding a keyboard

1. Find the USB product ID and check the control protocol with
   `research/tools/razer_cmd.py probe` (Python, run via `uv run`).
2. Map the LED matrix with `research/tools/map_keys.py`: it lights one cell at a time and
   records the key you press.
3. Add the resulting layout under `devices/`.

See [`research/NOTES.md`](research/NOTES.md) for the protocol details.

## Ideas / roadmap

- Integrations: Claude Code sessions, git + CI status, meeting countdown, mic mute,
  system meters.
- Pomodoro / focus mode with a progress bar across the number row.
- Linux/macOS support.

## License

MIT OR Apache-2.0
