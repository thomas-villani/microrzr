# Troubleshooting

Start with `microrzr status` and the log (**Open log** in the tray menu).

## A config change does nothing

Run `microrzr check`. While the file has an error, microrzr keeps using the previous version.

## The lights flicker or revert

Razer Synapse is probably running. Quit it and stop it from starting at login.

## Media keys do nothing

They need bindings while microrzr runs. See [Keys](keys.md#which-keys-you-can-bind).

## A key or macro does nothing

- Add `feedback = true`. Red flashes mean it failed, and the log says why.
- If the app in front runs as administrator, Windows blocks key presses from microrzr, and
  microrzr can't see yours.
- Check whether the app's [profile](profiles.md) binds the key to something else.
- In a macro, some apps need a short `wait` after `focus` or `Ctrl+C`.

## Everything goes dark while I hold Fn

The keyboard's firmware does that. Tap Fn for the cheat sheet instead.

## A Claude session has no key

- Restart the session if it was running before you ran `microrzr claude install`.
- Check that the session's hooks point to the right program: run `microrzr claude install`
  again.
- All the slots may be taken. Add more keys to `slots`.

## Jumping to a session doesn't work

It needs Windows Terminal. In a renamed tab or split pane, the session is found by its screen
text, so a nearly empty screen can't be told apart. The log shows why a jump failed.

## The git key shows the wrong repo

It follows the session marked `*` in `microrzr status`. Type in the session you want, or jump
to it.

## The Help menu item is gray

This guide wasn't built. Building it needs [uv](https://docs.astral.sh/uv/): install uv, run
`cargo build --release` again, and then `microrzr install`.

## The keyboard froze on some colors after I quit

That's the last picture microrzr sent. Replugging the keyboard resets it.
