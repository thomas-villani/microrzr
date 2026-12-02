# Command line

| Command | What it does |
|---|---|
| `microrzr status` | Shows the keyboard, focused app, signals and Claude sessions |
| `microrzr check` | Checks the config for errors |
| `microrzr signal NAME STATE` | Sets a [signal](signals.md); `off` clears it |
| `microrzr start` / `stop` | Starts or stops microrzr |
| `microrzr install` / `uninstall` | [Installs or upgrades](getting-started.md#install), or removes it from login |
| `microrzr claude install` / `uninstall` | Adds or removes the [Claude Code hooks](sessions.md) |
| `microrzr daemon` | Runs in this terminal and logs here; Ctrl+C quits |

`check`, `start` and `daemon` take `--config FILE`.

## Testing the keyboard

Stop microrzr first, or it will overwrite these.

| Command | What it does |
|---|---|
| `microrzr info` | Shows the firmware version and mode |
| `microrzr fill COLOR` | Sets every key to one color |
| `microrzr set M1=amber Esc=red` | Sets single keys |
| `microrzr mode normal` / `driver` | Switches the keyboard's mode |
| `microrzr listen` | Prints Fn, macro and media key presses (driver mode only) |

## Files

| File | Contents |
|---|---|
| `%APPDATA%\microrzr\config.toml` | your config |
| `%APPDATA%\microrzr\microrzr.log` | the log |
| `%APPDATA%\microrzr\state.json` | remembered prompt answers |
| `%APPDATA%\microrzr\claude-sessions.json` | Claude sessions, kept across restarts |
| `%LOCALAPPDATA%\Programs\microrzr` | the programs and this guide |
