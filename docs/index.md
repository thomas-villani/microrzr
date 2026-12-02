# microrzr

microrzr runs your Razer BlackWidow V4: lighting, macros, and keys that show you what other
programs are doing. It replaces Razer Synapse, and everything is set in one text file.

## Where to look

| You want to | Read |
|---|---|
| Install it, or find the config file | [Getting started](getting-started.md) |
| Put something on a key, Fn+key, or the roller | [Keys and the roller](keys.md) |
| Type text, run commands, ask for input, chain steps | [Macros](macros.md) |
| Have keys do different things in different apps | [App profiles](profiles.md) |
| Change colors and effects | [Lighting](lighting.md) |
| Light a key from a script | [Signals](signals.md) |
| See Claude Code sessions and git status on the keys | [Claude Code and git](sessions.md) |
| Look up a setting | [Config reference](reference.md) |
| Fix something | [Troubleshooting](troubleshooting.md) |

## Reading the keyboard

These are the built-in looks. Every color can be changed.

| Key | Looks like | Meaning |
|---|---|---|
| Claude slot key | <span style="color:#4a6a9a">●</span> dim | session is idle |
| | <span style="color:#0060ff">●</span> blue, pulsing | Claude is working |
| | <span style="color:#ffa000">●</span> amber, blinking | Claude needs you |
| | <span style="color:#00c030">●</span> green | Claude is done |
| Git signal key ([example config](example.md)) | <span style="color:#00c030">●</span> green | clean |
| | <span style="color:#ffa000">●</span> amber | uncommitted changes |
| | <span style="color:#a000ff">●</span> purple | commits to push |
| | <span style="color:#ff0000">●</span> red, blinking | merge conflict |
| A macro key with `feedback` | white, pulsing | running |
| | <span style="color:#00c030">●</span> green flash | finished |
| | <span style="color:#ff0000">●</span> red flashes | failed; the reason is in the log |

**Tap Fn** by itself to light every key that has an Fn binding. Press any other key to
dismiss it, or wait four seconds.
