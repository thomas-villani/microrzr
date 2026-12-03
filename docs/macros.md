# Macros

A macro is a named list of steps:

```toml
[macros.search-selection]
steps = [
  { keys = "Ctrl+C" },
  { wait = "100ms" },
  { require = { clipboard = '\S' } },
  { run = "https://duckduckgo.com/?q={clipboard|trim|url}" },
]

[bindings]
M4 = { macro = "search-selection" }
```

A step can also go straight on a key: `M2 = { run = "notepad" }`. If a step fails, the macro
stops and the reason goes to the log.

## Steps

Each step does exactly one of these things.

| Step | What it does | Options |
|---|---|---|
| `keys = "Ctrl+T"` | Presses keys. A list presses them in turn. | `delay` between them (`"10ms"`) |
| `text = "..."` | Types text | |
| `run = "..."` | Opens a program, folder or URL, like Win+R | |
| `pwsh = "..."` `bash = "..."` `cmd = "..."` | Runs a command, hidden | `terminal`, `background` |
| `media = "play"` | `play` `next` `prev` `mute` `volume_up` `volume_down` | |
| `focus = { exe = "...", run = "..." }` | Brings the app to the front, or starts it and waits for its window | |
| `wait = "150ms"` | Pauses | |
| `if = { ... }` | Runs the `then` or the `else` steps | `then`, `else` |
| `require = { ... }` | Stops quietly if the condition is false | |
| `prompt = "Label"` | Asks you for text | `var` (required), `default`, `remember` |
| `clipboard = "..."` | Puts text on the clipboard | |
| `macro = "name"` | Runs another macro | |
| `claude = 2` | Jumps to the [Claude Code session](sessions.md) in slot 2 | |

In `keys`, you can also use `F13` to `F24`, `Ctrl`, `Shift`, `Alt`, `Win`, and `Plus`.

## Feedback

With `feedback = true`, the key pulses white while the macro runs, then flashes green, or red
if it failed. Set it on the macro or on the binding.

```toml
[macros.fetch]
feedback = true
steps = [{ pwsh = "git -C $HOME/project fetch --quiet" }]
```

A command fails when its exit code isn't 0.

## Commands

| Option | Effect |
|---|---|
| `terminal = true` | Runs in a new Windows Terminal tab that stays open |
| `background = true` | Doesn't wait for it to finish, so failures aren't noticed |

Otherwise the macro waits for the command, and stops it if it's still running after 10
minutes. Use `background = true` for anything longer.

PowerShell runs as `pwsh` and Bash as Git Bash. To use something else, see `[shells]` in the
[reference](reference.md#shells).

## Variables

Use these in `text`, `run`, `clipboard`, and a prompt's `default`:

| Variable | Value |
|---|---|
| `{clipboard}` | clipboard text |
| `{url}` | address of the focused browser tab (Edge, Chrome, Firefox, Brave, Vivaldi) |
| `{title}` `{exe}` | focused window's title, and its program |
| `{date}` `{time}` | `2026-01-31`, `14:05` |
| `{env.NAME}` | from `env_file`, or an environment variable |
| `{name}` | a prompt's answer (its `var`) |

Filters change the value: `{clipboard|trim|url}`. They are `url` (escape for a web address),
`trim`, `lower`, `upper` and `first_line`. For a literal brace, write `{{` or `}}`.

### In commands

Variables are never pasted into a command line, so text you've copied can't run as code.
Commands get them as environment variables instead:

| Variable | In PowerShell | In Bash |
|---|---|---|
| `{clipboard}` | `$env:MRZR_CLIPBOARD` | `$MRZR_CLIPBOARD` |
| `{url}` | `$env:MRZR_URL` | `$MRZR_URL` |
| `{title}` `{exe}` | `$env:MRZR_TITLE` `$env:MRZR_EXE` | `$MRZR_TITLE` `$MRZR_EXE` |
| a prompt with `var = "topic"` | `$env:MRZR_TOPIC` | `$MRZR_TOPIC` |

In `cmd`, write `!MRZR_URL!`, not `%MRZR_URL%`. cmd would run any `&` or `|` inside a
`%...%` value as a command, and a web page can put those in its title or a link. microrzr
refuses `%MRZR_...%` in `cmd` steps, and runs them with `!...!` turned on, so a literal `!`
in a `cmd` step needs to be written `^!`.

### Secrets

`env_file` names a file of `KEY=VALUE` lines. A command gets a key from it only if the command
mentions that key by name.

```toml
env_file = '~/.config/microrzr/secrets.env'

[macros.notify]
steps = [{ pwsh = 'Invoke-RestMethod https://example.com/hook -Headers @{ Authorization = "Bearer $env:HOOK_TOKEN" }' }]
```

## Asking for input

```toml
[macros.daily-note]
steps = [
  { prompt = "Topic", var = "topic", default = "{date}" },
  { pwsh = 'Add-Content "$HOME/notes/today.md" "# $env:MRZR_TOPIC"' },
]
```

The last answer is filled in next time; `remember = false` turns that off. Canceling the
prompt stops the macro.

## Conditions

For `if` and `require`. Everything you list must be true.

| Condition | True when |
|---|---|
| `focused = "Code.exe"` | this app (or one of a list) is in front |
| `title = "regex"` | the focused window's title matches |
| `running = "Teams.exe"` | this program (or one of a list) is running |
| `clipboard = "regex"` | the clipboard text matches |
| `not = { ... }` | the condition inside is false |

```toml
[macros.terminal-here]
steps = [
  { if = { running = "WindowsTerminal.exe" }, then = [
      { focus = { exe = "WindowsTerminal.exe" } },
    ], else = [
      { run = "wt" },
    ] },
]
```
