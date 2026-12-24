# Teardown MCP

An MCP server plus an in-game mod ("MCP Bridge") that lets an MCP client drive a running
Teardown 2.x game: run Lua, query the scene, reload the level after editing another mod and wait
until it is back, take screenshots.

## How it talks to the game

Teardown reads `savegame.xml` once at startup and never again, so the save file only works in one
direction (tested in-game, 2026-11-16: outside edits are ignored, even across a level restart, and
overwritten on the game's next save).

| Direction                             | Channel                                                                                                                                                                                                                                                                                        |
| ------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| server → game | a command file for each running game, `%LOCALAPPDATA%\Teardown\mcp_inbox_<name>.lua`: a Lua table that game's mod polls with `loadfile` every 0.1 s |
| game → server, normal game            | `savegame.mod.mcp_*` registry keys; the game writes them to `%LOCALAPPDATA%\Teardown\savegame.xml` within ~0.5 s and the server reads them there                                                                                                                                               |
| game → server, local multiplayer test | the test windows (`teardown_modtest.exe`) never write `savegame.xml`, so the mod puts each result into the window's log file (`log_0.txt`): a failed `LoadSound("MOD/<data>.ogg")` logs its path, and the path carries the result as hex. Padding lines push it through the log's write buffer |

The name is made up by the mod's client half when its script starts and told the way results go: as
`mcp_inst` in the savegame, or as a line `mcpi_<name>` in the window's log. The server reads only
the logs of its own session's test, so it writes only to that test's games.

The server picks the reply channel per call: the log when its session has a test window open,
otherwise the savegame. `TEARDOWN_MCP_REPLY=log` or `=save` forces one.

Save keys (under `<mod><local-mcp-bridge>` in the file):

| Key                            | Meaning                                                                  |
| ------------------------------ | ------------------------------------------------------------------------ |
| `mcp_inst`                     | this game's name: which command file it reads (new with every scene)     |
| `mcp_session`                  | id of the server session the mod accepted                                |
| `mcp_ack`                      | id of the last executed command                                          |
| `mcp_r<id>_n`, `mcp_r<id>_<i>` | result of command `<id>`: chunk count and chunks (percent-encoded JSON)  |
| `mcp_waiting`                  | 1 from a scene-reloading command until the new scene runs                |
| `mcp_halt`                     | 1 while a scene load is pending (nothing runs in the dying scene)        |
| `mcp_scene`                    | number of scenes started; the server waits for it to grow after a reload |
| `mcp_level`                    | level path of the running scene                                          |

A reload command carries `wait_scene=true` in the inbox. The mod acknowledges it, sets
`mcp_waiting`, restarts the level, and the freshly loaded script clears the flag and bumps
`mcp_scene` on its third server tick. The server waits for that (default 1800 s, `timeout_secs`
per call, up to 7200). In the multiplayer test the new scene announces itself in the log instead.

Every game of a test gets the same commands. A `side="remote"` command for one of several clients
carries `client=<player id>`; the other clients look past it (each answers in its own log file,
`log_1.txt`, `log_2.txt`, ...). With more than one client window open the server refuses a remote
command without it.

## Setup

1. Build: `cargo build --release` in `server/`.
2. The mod folder `mod/` must be visible to the game as `Documents\Teardown\mods\mcp-bridge`
   (here: a directory junction). Enable "MCP Bridge" in the game's mod manager.
3. Register the server with your MCP client (`.mcp.json` here is an example).

After a change to the server, build it again and reconnect it in your client (Claude Code: `/mcp`,
`teardown`, Reconnect). Nothing has to be closed for that: a running server gives its file another
name (`teardown-mcp.running-<pid>.exe`, deleted by a later start) and leaves a copy, which the build
replaces. Every session goes on with the build it has until its own server is reconnected.

The server writes `mod/mcp_paths.lua` (where the command files are, as an absolute path, which
`loadfile` needs). The file is not in the repository, and the mod's script does not load without it, so
start the server once before loading a level. The command files are kept outside the mod folder on
purpose: a multiplayer session hashes each mod on host and client, and a file changing inside the
folder gets the client kicked for a mod mismatch.

Environment variables: `TEARDOWN_DIR` (game folder), `TEARDOWN_MCP_MOD_DIR`, `TEARDOWN_SAVEGAME`,
`TEARDOWN_MCP_RESPONSE_TIMEOUT` (seconds without any answer before giving up, default 20),
`TEARDOWN_MCP_SESSION` (below), `TEARDOWN_MCP_ADDONS` (the file with the add-ons, "Add-ons").

## Several sessions at once

Every MCP client starts its own server. They share the PC through one broker (`server/src/broker.rs`:
the same exe, started by the first server that needs it, gone after 10 minutes without work):

- **Line.** `mp_test_start`, `mp_test_join`, `dedicated_start` and `dedicated_join` ask it for room.
  When there is none the call waits, first come first served, says why (as progress), and goes on
  within about a second of the room being free. `queue_secs` (default 600) limits the wait; the
  place is kept for 2 minutes after that. `test_queue` shows all tests and who waits.
- **Room** is free memory, commit memory and video memory, less a reserve for the user, less what
  tests that are still loading will take. What a level really took is kept in `mcp_costs.json` and
  used the next time. A test that would run alone is let in with less, an add-on's program is not.
- **Its own things.** Each test has a slot: log files (`log_0.txt` ... in slot 1, `log_s2_0.txt` ...
  in slot 2; `read_log` takes the plain names in every slot), command files, screen quarters. A server sees and
  closes only its own session's windows, and the normal game.
- **Routing.** A test client always connects to this PC's first address, port 8000, whatever its
  command line says. While a dedicated-server test runs, the broker listens there, looks up which
  process a connection comes from and passes it on to that test's host, which got an address of its
  own (127.0.77.<slot>). The game's own host always takes port 8000 on every address, and of several the one that
  listened first gets the connections: so one test at a time can have the game's host **with
  clients**. Hosts alone (`players: 1`) and dedicated tests run next to it.
- **Keyboard and mouse** exist once: `send_input`, `aim`, and `record` with input take turns.
  `block_input` keeps them for one session from call to call ("Input block" below).
- **Alone.** `exclusive: true` on a start, or `quiet_pc` for work outside the game (a benchmark, a
  heavy build), waits for all other tests to end and holds new ones back.
- **Clean-up.** A test ends with its processes. When its session has ended, it is closed: after a
  minute if somebody waits, else after 30. A living session's test is never closed for another one, so
  stop a test when you are done.
- Tests run at a priority below normal, unless `exclusive`.

A session is the `claude.exe` above the server, so `tools/mcp_call.py` run from a session's shell shares its test.
A script that wants a test of its own calls `own_session("name")` from `mcp_call.py` (it sets
`TEARDOWN_MCP_SESSION=name@pid`; the test ends with that process).

Limits: `%LOCALAPPDATA%\Teardown\mcp_limits.json`, read anew for each decision; every field is optional
(these are the defaults, MB):

```json
{ "max_windows": 4, "max_tests": 6,
  "reserve": { "ram_mb": 2500, "commit_mb": 3000, "vram_mb": 700 },
  "window":  { "ram_mb": 2400, "commit_mb": 5500, "vram_mb": 2900 },
  "host":    { "ram_mb": 2000, "commit_mb": 2500, "vram_mb": 0 },
  "program": { "ram_mb": 5000, "commit_mb": 5500, "vram_mb": 0 } }
```

`window`, `host` and `program` (an add-on's, "Add-ons") count for levels that have not run yet. The broker writes what it does to `mcp_broker.log`, and
its tests to `mcp_leases.json`, from which a new broker takes over should it die (joined dedicated clients lose their
connection then).

Measured 2026-12-24 (16 GB, RTX 4070 laptop): on the playground a game window takes about 0.9 GB of memory, 2.2 GB commit
and 1 GB video memory, tdserver under 0.1 GB; two dedicated tests and a two-window game test ran at once, each client at its own host, with 1.1 to 1.9 GB of memory left.

### Input block (optional)

`send_input` and `aim` keep the user's own keyboard and mouse out of the game while they send
input (`block_user`, default true), so a stray move cannot turn the view mid-throw. Fully only
with Windows' `BlockInput`, which needs administrator rights: the server starts a helper (this
same exe with `--input-helper`) through a scheduled task that runs with highest privileges, and
talks to it over a local pipe; the server itself stays unelevated. Create the task once, in an
administrator PowerShell (use your own path to the exe):

```powershell
$exe = 'C:\path\to\teardown-mcp\server\target\release\teardown-mcp.exe'
Register-ScheduledTask -TaskName 'Teardown MCP input' -Force `
  -Action (New-ScheduledTaskAction -Execute $exe -Argument '--input-helper') `
  -Principal (New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Highest) `
  -Settings (New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit 0 -MultipleInstances IgnoreNew)
```

Remove it with `Unregister-ScheduledTask -TaskName 'Teardown MCP input'`.

- Ctrl+Alt+Del always ends a block (Windows enforces it), and no other key does: what is pressed in
  a block reaches no program. A block also ends with its call, at its deadline (the call's length
  plus 5 s; after a call with `restore_focus: false`, at the next call or after 15 s), when the
  server's pipe closes, and with the helper process (a watchdog ends it when it is stuck).
- The helper serves only a server run from its own folder, and sends input only to game windows.
- Without the task the server blocks with low-level hooks instead, which let part of the user's
  raw mouse and key input through (the game reads raw input); the result of each call says which.
  Pause ends such a block.

**For a whole test** there is `block_input`: the user's keyboard and mouse stay blocked between calls
too, for a test in several steps, one with a gamepad, or a program of its own whose window has to
stay in front. It needs the task above.

- A notice at the top of the screen counts down 5 s, then stays there with the time that is left. It
  takes no clicks and is left out of screen captures.
- It ends with `done: true`, when the process it is for ends (`pid`; by default this session's test),
  when the session ends, after `secs` (default 300, at most 1800; calling again prolongs it), or with
  Ctrl+Alt+Del. After Ctrl+Alt+Del no such block begins for 5 minutes, and that session's input calls
  send nothing and say why.
- Keys and buttons the user holds as it begins are let go, or they would stay down for the game.
- `send_input`, `aim` and `record` work in it as always, from any server of the session. What another
  program sends with `SendInput` is lost like the user's own input. A gamepad, a virtual one too, is not
  blocked.
- It does not need the game's window in front, and brings none there. A program of the test's own that has
  to be in front goes there before the block: a tap of Alt, which lets a program in the background do
  that, is lost in it like all else that a program sends.
- Another session's test window can still come to the front when it starts: use `exclusive: true` or
  `quiet_pc` as well when that matters.

From a script, `mcp_call.py` has it as a `with` block, which ends it whatever happens:

```python
with mcp_call.blocked_input("a crane with the gamepad", secs=120):
    ...
```

## Tools

`ping`, `bridge_status`, `run_lua`, `call_api`, `reload_scene`, `start_level`, `game_command`,
`batch`, `registry_get`, `registry_set`, `registry_clear`, `player_get`, `player_set`, `look_at`, `aim`,
`spawn`,
`delete_entities`, `find_entities`, `describe_entity`, `raycast`, `debug_print`, `screenshot`,
`read_log`, `script_errors`, `check_mod`, `send_input`, `block_input`, `mp_test_start`, `mp_test_stop`, `mp_test_join`, `wait_for_players`,
`game_health`, `game_audio`,
`crash_report`, `dump_game`, `perf_sample`, `profiler_read`, `profiler_ab`. Each is described in
`skill/teardown-modding/references/bridge.md`.

Most take `side`, where the command runs:

| side | Runs in |
|---|---|
| `server` (default) | the host's server half |
| `client` | the host's client half |
| `draw` | the host's `client.draw()`, the only place `Ui*` functions exist |
| `remote` | the joined client's game (local multiplayer test only) |

The mod is a `#version 2` script, so the two halves are separate Lua states; each runs the
commands addressed to it, in order. `run_lua` takes `code` or a Lua `file`.

Calling an API function from the wrong half makes the engine stop that half of the script
instead of raising an error. The bridge replaces the 71 functions known to do this (measured,
lists in `mod/main.lua`) with ones that raise a normal error, so a wrong-side call through the
bridge fails cleanly.

`mp_test_start` launches the game's local multiplayer test (host + client windows,
`teardown_modtest.exe`) for a mod, with the bridge loaded, and waits until both players are in
the level. `mod` is a mod id or a folder name under `Documents\Teardown\mods`; `level` picks a
level XML other than the mod's `main.xml`. `players: 1` starts the host window alone: still a
multiplayer session (`IsMultiplayer()`, server and client halves), in a normal-size window.

The test windows start **muted**: the server sets Windows' own per-program mute switch (the one
in the Volume Mixer) on their audio sessions, so the game's volume settings stay untouched.
`mute: false` on `mp_test_start` starts them with sound; `game_audio { "mute": false }` turns
sound on for running test windows and for later starts, `game_audio {}` reports each window's
state, and `window` picks one window (the normal game too). `TEARDOWN_MCP_MUTE=0` in the
server's environment makes sound the default.

## Add-ons

The server can pass on the tools of other programs on this PC, for work that needs something only some PCs have. An
add-on is an MCP server itself, over its own standard input and output. `mcp_addons.json` in the log folder
(`%LOCALAPPDATA%\Teardown`; `TEARDOWN_MCP_ADDONS` names another file) says which there are:

```json
{ "<name>": { "command": ["C:/path/program.exe", "argument"], "env": { "NAME": "value" } } }
```

- **Only where it is.** Without the file, or without the program, its tools are not listed, so no session tries to
  use them. Where they are, each description begins with `INTERNAL (<name>)`, and what the program says of itself in its
  `instructions` stands at the end of this server's. A session that was open when an add-on was registered has to
  reconnect the server.
- **It runs only while it is needed.** The program is started to ask for its tools and for each call, and ended
  after it unless it holds something open. Its error output goes to `mcp_addon_<name>.log` in the log folder; when it
  ends by itself, the call's error has the last lines.
- **It waits in line** like a test when it needs much memory ("Several sessions at once"): it has room of its own
  beside the session's test, `test_queue` lists it, and what it really took is used the next time.
- Progress and cancellation go through. A name that this server or an earlier add-on has already is left out.

What an add-on can say in `_meta` (both optional): of a tool, `"teardown-mcp/room": ["argument", ...]`, which means that a call
may take much memory, and that these arguments decide how much; of a result, `"teardown-mcp/open": true | false`, whether it holds something for
the next call. Without the second one the program stays until this server ends.

## Diagnostics

`game_health`, `crash_report` and `dump_game` work from outside the game (Win32 process APIs,
dbghelp), so they work while the game is hung, paused or gone. `crash_report` reads the game's
own crash reports in `%LOCALAPPDATA%\Teardown\crash\`. Engine function names come from
per-build tables in `server/names/` (`<exe>-<PE timestamp>.tsv`), used only for exactly that
exe and build. The first is [Teardown-PhysX](https://github.com/slopkhayzo/Teardown-PhysX)'s
reverse-engineered table for teardown.exe 0x6ae468bd (MIT); the others are ported from it and
add names found here (see "Function names" below).

### Keep a copy of each build's code

teardown.exe's code is encrypted on disk (Steam's DRM wrapper) and decrypted by the game in
memory at start. `save_game_code` reads the running exe's image out of memory and saves it to
`%LOCALAPPDATA%\Teardown\mcp_code\<exe>-<PE timestamp>.exe`, laid out like the loaded image
(section file offsets equal their addresses, ImageBase set to where it was loaded), so
`tools/port_names.py` and disassemblers (Ghidra, IDA) can read it. It does not touch the game's
files. The copies are the game's own code: they stay on this machine and are never committed.

Save one of `teardown.exe` (normal game, window "Teardown") and one of `teardown_modtest.exe`
(multiplayer test, "TD - Host") for every build while it is installed: after an update the old
build cannot be run again, and porting compares code only when both sides are such copies.

### After a game update

The game updates without changing its version string. When `crash_report` or `dump_game` says a
build has no name table, save the new build's code (`save_game_code` for both exes) and port the
names (a few seconds):

```
python -I tools/port_names.py --old <crash report folder>/teardown.exe --new "<game folder>/teardown.exe" --write
python -I tools/port_names.py --old <same old exe> --new "<game folder>/teardown_modtest.exe" --write
```

then rebuild the server. `--old` is a `save_game_code` copy of a build that has a table, or
failing that any exe of such a build (every crash report keeps the exe that crashed); `--new` is
the new build's copy, or its exe. With copies on both sides the tool compares the functions' code
(call targets and data references masked out); otherwise only the function tables (.pdata: size
and prologue shape from the unwind info), since the files on disk are encrypted. It then pairs
changed functions that stayed in place, and carries a name over only when the alignment around it
holds. `--expect
OLD:NEW` checks pairs of return addresses known to match (the same crash stack in a report from
each build); `--write` refuses when one fails. On the 0x6ae468bd to 0x6afda5ed update: 95% of
functions aligned, 89 of 105 names ported (95 since leaf functions are ported too), 8 of 8 crash-stack pairs right (function tables only:
no copy of the old build's code existed). From teardown.exe 0x6afda5ed to teardown_modtest.exe
0x6afda615 both ways gave the same 89 addresses; comparing code found 14 of those functions
changed between the two exes, which the table comparison had counted as identical. `perf_sample` takes frame times from the bridge (a ring of
`client.tick` dt values) and process counters from outside; GPU figures come from `nvidia-smi`
when it is installed.

### Documents written from the game's code

`tools/code_map.py --docs <folder> --write` reads a folder of Markdown documents that cite the game's code
("mt2 0x194540", or a function name of the current table), resolves every citation to its function, and writes
`code-map.md` there: per document section the functions it was read from, and per function the sections that
cite it. After a game update, `--new <the new build's save_game_code copy>` carries those functions to the new
build and writes `code-map-update-<stamp>.md`: the sections whose functions changed or were not found (read
them again) and the new address of every unchanged one. Tried on the 0x6afda615 to 0x6b17ca5e update: of 604
cited functions 311 were unchanged. The dedicated server's documents (`docs/code-map.md` in that project) are
kept this way. It needs the builds' `save_game_code` copies and writes only addresses, table names and the
documents' own headings.

### Function names

Each table line is: RVA, name, how the name got to this build (`found`: named in this build;
`same` / `changed ...`: ported), and its source: a method tag, then a note in our own words.
`crash_report` and `dump_game` show "in Name+0x1a", "in Name, a later chunk (...)" (cold code
of the same function, found through chained unwind info) or "in Name+0x4, a leaf function" (no
.pdata entry; only ever the innermost frame). `tools/port_names.py` keeps the source column and
ports leaf names when the gap around them is unchanged.

The 0x6afda5ed and 0x6afda615 tables (about 2,500 names each, 2026-12-05) were found by reading
the `save_game_code` copies statically (llvm-objdump listings and small Python passes over
strings, data tables and call sites; no game window, hook or debugger). Tags, most reliable first:

| Tag | How | Count (modtest) |
|---|---|---|
| `read:lua-register` | the Lua API registration: each `(name, C function)` pair; `LuaGetPlayerTransform` is the C function behind `GetPlayerTransform`. Since 2026-12-10 (build 0x6b17ca5e only) also the functions of the three tables without a side check (math, registry, input, `Ui*`) and each checked function's thunk (`LuaThunkGetPlayerTransform`: side mask, name and C function to `LuaApiCall`) | 1,237 |
| `read:lua-lib` | Lua 5.1's own library tables (`Lua51_string_format`, ...) | 126 |
| `read:lua51-string` | Lua 5.1 interpreter functions that alone use one of its error strings (`Lua51_luaV_execute`); others may be inlined into them | 30 |
| `read:fn-string` | a `Class::method` string used by exactly one function (D3D12 error checks, `NetworkSession::handleMessage`) | 26 |
| `read:rtti` | virtual table slots from the C++ type information: `Class::vfN` is slot N, `_subN` a second base's table | 1,397 |
| `read:msg-switch` | the network dispatch switches (type byte at +8 of a message; ids and names from the game's own id/name table): the function a case tail-jumps to, `NetOnInput` | 12 |
| `read:code`, `read:prior-session` | read by hand: the bit stream readers / writers, the message readers, the dispatch switches, the player input and state functions described in the dedicated server's `docs/player-physics.md` | 67 |
| `guessed:msg-case` | the function a message case calls after reading the message, named after the message (`PlayerGrab`) | 82 |
| `guessed:msg-send` | a function that builds one message type and no other (`NetSendExplosion`) | 94 |
| `guessed:lua-callee` | the one engine function a Lua API function calls besides the argument helpers (`SetPlayerToolImpl`) | 73 |
| `guessed:code` | read by hand, purpose inferred (`VehiclesPhysicsUpdate`) | 4 |
| `physx` | the Teardown-PhysX names, ported | 83 |

Checks: the automatic passes were run on both exes separately, and the modtest names ported to
teardown.exe land on the same function as the direct finds there for all 2,177 that both have
(0 differ). The RTTI pass independently gives 9 of the Teardown-PhysX job names (`JobBroadPhase`
is `BroadPhaseJob::vf1`, ...). Seven Teardown-PhysX or guessed names turned out wrong when the code was read and were replaced
(2026-12-07; the old name is in each line's note): `SetBodyDynamicImpl` (was `SplitBodyOp`),
`EntityMakeLocal` (`SceneShapesChanged`), `WakeBodiesInBox` / `WakeBodyInBox` (`PhysicsBodiesUpdate` /
`PhysicsBodyUpdate`), `VoxRebuildOpenFaces` / `VoxRebuildOpenFacesPart` (`BreakIslands` / `Destr_de30`),
`RandomInt` (`SpawnParticleImpl`). On 2026-12-09 `NetEffectsReplicatorReset` (was `NetSendSpawnFire`: it
only starts the empty per-frame SPAWN_FIRE message) in all four tables. On 2026-12-09 also
`SceneQueueChangedBox` (was `ClearShape`: it only queues the shape's world box; its callers do the clearing)
in all four tables. On 2026-12-10 `PtrListReserve` (was `SplitIslands`: it only grows a list of 8-byte
entries, the same code in the three saved builds) in all four tables. Also on 2026-12-10 `LuaApiCall` (was
`LuaRegisterFunction`: it runs at every call of a checked API function, checking the side, and registers
nothing) in all four tables. Names are not verified at run time.

## The skill

`skill/teardown-modding/` is a Claude skill: how to work with the bridge, an index of every API
function with the side it may be called from, and the engine behaviour measured through the
bridge. To install it for Claude Code, link or copy the folder to
`~/.claude/skills/teardown-modding`. `tools/probe/` holds the probes behind it.

## The playground

`playground/` is a small level mod used to try the API in real use: a hand-built buggy with a
server autopilot and a speed HUD, a target range with a turret, synced score and effects, a
"director" with an orbit camera, a weather fade and an overlay panel, a gate on a motorised
hinge opened by a trigger zone, a custom hand tool (the Blaster), and a clickable menu (M). Link it to
`Documents\Teardown\mods\mcp-playground` and start it with
`mp_test_start { "mod": "mcp-playground" }`. Each script is switched on through a registry
flag (`level.buggy.autopilot`, `level.range.fire`, `level.director.orbit`,
`level.director.dusk`, `level.gate.force`, `level.blaster.fire`). `tools/lua/` has small reader scripts for `run_lua`.

## Limits

- In single-player, mod scripts do not run in the pause menu or the main menu. `send_input` can
  click the game out of the pause menu (verified); everything else waits until a level runs
  again. The multiplayer test does not pause at all.
- `send_input` sends real keyboard and mouse events: it brings the game window to the front and
  the user loses keyboard focus while it runs.
- `start_level` with a path the engine cannot load drops the game to the main menu. A successful
  `start_level` has not been verified yet.
- `run_lua` runs inside the bridge's script: it has the whole engine API and the registry, but
  not other scripts' Lua globals.
- Only the host's game answers; a joined client's game ignores the inbox. Tested in the local
  multiplayer test (host + client windows), not in a real online session.
- In the multiplayer test every result adds about 6 KB of "Couldn't find sound bank" lines to
  the host window's log.
- `screenshot` takes `window`: "TD - Host", "TD - Client1" or "Teardown".
- Every result is a write to `savegame.xml` (the game rewrites the whole file).

## Testing by hand

`server/tests/call.ps1 '{"name":"ping","arguments":{}}'` sends tool calls over stdio.
