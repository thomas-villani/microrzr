# Getting started

## Install

1. **Quit Razer Synapse** and stop it from starting at login. The two programs fight over
   the keyboard.
2. Build and install:

    ```powershell
    cargo build --release
    target\release\microrzr.exe install
    ```

3. Put a config file at `%APPDATA%\microrzr\config.toml`. Start from the
   [example config](example.md).

`install` copies the programs and this guide to `%LOCALAPPDATA%\Programs\microrzr`, starts
microrzr at every login, and starts it now. No administrator rights are needed. To upgrade,
build and run `install` again.

!!! tip
    Add `%LOCALAPPDATA%\Programs\microrzr` to your `PATH` to run `microrzr` from any terminal.

If the config is missing or has an error when microrzr starts, it shows a message and exits.

## Change the config

Choose **Edit config** from the tray menu, make a change, and save. It applies within about
a second; there's nothing to restart.

If the file has an error, microrzr keeps using the previous version and writes the error to
the log. To check the file yourself:

```powershell
microrzr check
```

The file is [TOML](https://toml.io). Three things trip people up:

- Names containing `+` need quotes: `"Fn+M6" = ...`
- Use single quotes when a value contains backslashes: `'C:\Tools\app.exe'`
- Everything after a `[section]` line belongs to it until the next one.

## The tray icon

| Menu item | What it does |
|---|---|
| **Lighting** | Turns all the lights off or on, signals included |
| **Edit config** | Opens the config file |
| **Reload config** | Reads it again now |
| **Open log** | Opens `%APPDATA%\microrzr\microrzr.log` |
| **Help** | Opens this guide |
| **Quit** | Stops microrzr and hands the keyboard back |

After **Quit**, the media keys and roller go back to normal, but the keyboard keeps showing
its last colors until something else changes them.

## Uninstall

```powershell
microrzr claude uninstall   # if you installed the Claude Code hooks
microrzr uninstall
```

This stops microrzr and removes it from login. The programs and your config stay on disk
until you delete them.
