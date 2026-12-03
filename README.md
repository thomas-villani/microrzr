# microrzr

[![CI](https://github.com/thomas-villani/microrzr/actions/workflows/ci.yml/badge.svg)](https://github.com/thomas-villani/microrzr/actions/workflows/ci.yml)
[![Docs](https://github.com/thomas-villani/microrzr/actions/workflows/docs.yml/badge.svg)](https://thomas-villani.github.io/microrzr/)

A tiny, fast replacement for Razer Synapse on Windows: per-key lighting, macros, and
status signals for Razer keyboards — in a ~2 MB binary using ~25 MB of RAM, instead of
Synapse's ~1.4 GB.

Talks to the keyboard directly over USB (the protocol documented by
[openrazer](https://github.com/openrazer/openrazer)); no Razer software required.

**Supported:** Razer BlackWidow V4 (`1532:0287`, US ANSI). Other models that share the
protocol can be added with a layout file — see [Adding a keyboard](#adding-a-keyboard).

## Features

- **Lighting layers** — static key groups, waves, breathing, reactive (keypress) flashes.
- **Signals** — named keys that other programs light up: `microrzr signal git dirty`.
- **Claude Code sessions** — one key per session: working, waiting for you, or done;
  Fn+key jumps to that session's terminal tab.
- **Macros** — key chords, typed text, Run-dialog launches, hidden or in-terminal
  PowerShell/Bash/cmd, media keys, focus-or-launch, prompts, conditions, variables.
- **Gestures** — tap / hold / double-tap per key.
- **Fn layer** — bind `Fn+<any key>`, including `Fn+WheelUp` on the roller. Ctrl, Shift
  and Alt work too (`Ctrl+WheelUp`), and the mouse wheel isn't mistaken for the roller.
- **Per-app profiles** — bindings that change with the focused app.
- **Context lighting** — per-app accent tint and layers; keys with app-specific
  bindings glow by type; tap Fn alone for a cheat sheet of every Fn binding.
- **Feedback** — a macro's key pulses while it runs, then flashes green or red.
- **Power saving** — dims and turns off when idle; signals can stay lit.
- **Hot reload** — save the config and it applies immediately.

## Usage

```
microrzr install                # copy to %LOCALAPPDATA%\Programs\microrzr, start at login, start now
microrzr status                 # what's running: keyboard, signals, Claude sessions
microrzr stop / start           # stop (keyboard back to normal mode) / start again
microrzr uninstall              # don't start at login anymore
microrzr check                  # validate the config
microrzr signal git dirty       # set a signal (or `off`, or any #rrggbb)
microrzr daemon                 # run in the foreground, logging to the console
microrzr set M1=amber Esc=red   # quick per-key test (daemon stopped)
```

The background daemon (`microrzrd.exe`) has no console window. It logs to
`%APPDATA%\microrzr\microrzr.log` and has a notification-area icon to turn the lighting
off, edit or reload the config, open the log or the user guide, and quit. Running `install` again upgrades
in place.

**User guide:** [online](https://thomas-villani.github.io/microrzr/), or the Markdown pages
in [`docs/`](docs/index.md). Release builds also render them to HTML with MkDocs (run through
[uv](https://docs.astral.sh/uv/), nothing to install); open that copy with **Help** in the
tray menu.

Config lives at `%APPDATA%\microrzr\config.toml`; start from
[`examples/config.toml`](examples/config.toml), which documents every option.

Quit Razer Synapse first (and stop it from starting at login) — the two will fight
over the keyboard.

## Claude Code sessions

```
microrzr claude install         # add hooks to ~/.claude/settings.json (backed up first)
```

Each Claude Code session gets the next free slot key (`[claude] slots`, e.g. the
numpad): dim while idle, pulsing blue while working, blinking amber when it needs
permission or input, green when it's done and waiting for you. A summary signal (e.g.
on Num Lock) shows the most urgent state. Fn+slot key brings that session's Windows
Terminal tab (and split pane) to the front: instantly for normal tabs; renamed tabs and
inactive panes are found by their screen text, which flips through the tabs briefly.
Slots free up when a session ends or its terminal closes, and survive daemon restarts.

### Git status

With `[git] signal = "git"`, that signal follows the repo of the Claude Code session you
used last: the one you typed into, started, jumped to, or focused (by its terminal title,
or for renamed tabs, a tab named after its folder). `microrzr status` marks it with `*`.
`git status` runs there every few seconds (without taking git's index lock): conflict
(blinking red) > dirty (amber) > ahead, i.e. unpushed commits (purple) > clean (green);
off outside a repo. Untracked files count as dirty unless `untracked = false`.

## Security note

Macro variables (clipboard, URL, window title, prompt answers) are never spliced into
shell command lines. Shell steps receive them as environment variables
(`$env:MRZR_CLIPBOARD`, ...), so selected text from a web page can't inject commands. In
`cmd` steps, use `!MRZR_X!`; `%MRZR_X%` is refused, since cmd re-parses it.

The local IPC port (`127.0.0.1:47321`) requires a token that only your account can read
(`%APPDATA%\microrzr\ipc-token`), so other users on the same PC can't drive it.

## Adding a keyboard

1. Find the USB product ID and check the control protocol with
   `research/tools/razer_cmd.py probe` (Python, run via `uv run`).
2. Map the LED matrix with `research/tools/map_keys.py`: it lights one cell at a time and
   records the key you press.
3. Add the resulting layout under `devices/`.

See [`research/NOTES.md`](research/NOTES.md) for the protocol details.

## Ideas / roadmap

- Integrations: git + CI status, meeting countdown, mic mute, system meters.
- Start at login on Linux/macOS (a systemd user service / a LaunchAgent).
- Pomodoro / focus mode with a progress bar across the number row.
- Linux/macOS support.

## License

MIT OR Apache-2.0
