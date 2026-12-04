# Claude Code and git

## Session keys

Each Claude Code session gets a key that shows what it's doing.

1. Choose the keys:

    ```toml
    [claude]
    slots = ["Num7", "Num8", "Num9", "Num4", "Num5", "Num6"]
    ```

2. Add the hooks to Claude Code (your settings file is backed up first):

    ```powershell
    microrzr claude install
    ```

3. Restart any sessions that were already running.

| State | Default look | Means |
|---|---|---|
| `idle` | dim | nothing going on |
| `working` | blue, pulsing | Claude is working |
| `waiting` | amber, blinking | Claude needs permission or an answer |
| `done` | green | Claude finished and you haven't looked yet |

`done` becomes `idle` after `done_fade` (10 minutes), or when you jump to the session.

A new session takes the first free key. The key frees up when the session ends or its terminal
closes. If every key is taken, the session isn't shown.

### Change the colors

```toml
[claude]
slots = ["Num7", "Num8", "Num9"]
states.idle = "#101828"
states.working = { color = "#8000ff", effect = "pulse" }
states.waiting = { color = "#ff0000", effect = "blink" }
states.done = "#00ff40"
```

### Show the session in front

Give `focused` a look, and the key of the session whose terminal tab is in front uses it,
whatever that session is doing. It goes back to its state's look when you switch tabs or
leave the terminal.

```toml
[claude]
slots = ["Num7", "Num8", "Num9"]
states.focused = "#ffffff"
```

It's off unless you set it. `microrzr status` marks that session `(in front)`.

A renamed tab is recognized by its name if that matches the session's folder. Otherwise, the
first time you switch to it, it's recognized by the text on screen, which takes a moment; after
that its name is remembered.

### Jump to a session

Press **Fn+its key** to bring its Windows Terminal tab and pane to the front.

- Normal tabs are instant.
- Renamed tabs and inactive panes are found by the text on screen, so you'll briefly see the
  tabs flip by.

If you bind that Fn+key yourself, your binding wins. `jump = false` turns jumping off.

### One key for all of them

`summary` names a [signal](signals.md) that shows the most urgent state: waiting, then
working, then done. It's off when every session is idle.

```toml
[claude]
slots = ["Num7", "Num8", "Num9"]
summary = "claude"

[signals.claude]
key = "NumLock"
states.working = { color = "#0060ff", effect = "pulse" }
states.waiting = { color = "#ffa000", effect = "blink" }
states.done = "#00ff40"
```

## Git status

A signal can follow the repo of the Claude Code session you used last:

```toml
[git]
signal = "git"
interval = "3s"

[signals.git]
key = "F12"
states.clean = "#00ff40"
states.dirty = "#ffa000"
states.ahead = "#a000ff"
states.conflict = { color = "#ff0000", effect = "blink" }
```

| State | Means |
|---|---|
| `conflict` | a merge conflict to resolve |
| `dirty` | uncommitted changes or untracked files |
| `ahead` | everything is committed, but not pushed |
| `clean` | nothing to do |

All four states are required. The key is off outside a repo.

- **Which repo?** The one for the session you last typed in, started, jumped to, or focused.
  `microrzr status` marks it with `*`. Renamed tabs count too (see
  [Show the session in front](#show-the-session-in-front)).
- **Untracked files** count as dirty. Set `untracked = false` to ignore them.
- `ahead` compares with the branch's upstream, as of your last fetch. It needs an upstream.
