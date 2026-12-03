# Signals

A signal is a key that another program lights up: a build, a timer, a script.

## Define one

```toml
[signals.build]
key = "F11"
states.running = { color = "#0060ff", effect = "pulse" }
states.passed = { color = "#00ff40", ttl = "30s" }
states.failed = { color = "#ff0000", effect = "blink" }
```

A state is a color, or a table with:

| Setting | Default | Meaning |
|---|---|---|
| `color` | required | any [color](lighting.md#choosing-colors) |
| `effect` | `"solid"` | `solid`, `pulse` or `blink` |
| `ttl` | none | turn off after this long |

## Set it

```powershell
microrzr signal build running
microrzr signal build off
microrzr signal build "#ff8000"    # any color works, too
```

For example, in PowerShell:

```powershell
microrzr signal build running
cargo test
microrzr signal build ($LASTEXITCODE -eq 0 ? 'passed' : 'failed')
```

Signals survive config reloads, but not a restart of microrzr.

## From a program

You can skip the command line: connect to `127.0.0.1:47321`, send one line of JSON, and read
one line back. Include the token from `%APPDATA%\microrzr\ipc-token`. microrzr writes a new
one each time it starts, so read it for each request.

```json
{"token": "<contents of ipc-token>", "cmd": "signal", "name": "build", "state": "running"}
```

The answer is `{"ok":true}`, or `{"ok":false,"error":"..."}`. Other people's accounts on
this PC can connect too, but they can't read your token, so they can't do anything.

```powershell
$token = Get-Content "$env:APPDATA\microrzr\ipc-token"
$c = [Net.Sockets.TcpClient]::new('127.0.0.1', 47321)
$s = [IO.StreamWriter]::new($c.GetStream()); $s.AutoFlush = $true
$s.WriteLine((@{ token = $token; cmd = 'signal'; name = 'build'; state = 'running' } | ConvertTo-Json -Compress))
[IO.StreamReader]::new($c.GetStream()).ReadLine(); $c.Close()
```
