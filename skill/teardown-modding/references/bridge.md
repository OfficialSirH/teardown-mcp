# The `teardown` MCP tools

The server drives a running game through the "MCP Bridge" mod. Commands go to the game through
a file the mod polls; answers come back through the mod's savegame data (normal game) or the
game's log file (multiplayer test). You do not need to care which: the server picks.

## Contents

1. Tools
2. Recipes
3. When a call fails
4. Limits

## 1. Tools

Most tools take `side` (`server` default, `client`, `draw`, `remote`): see SKILL.md.
With more than one test client, the tools that take `side` or `window` also take `client: <player id>`:
it picks which client's game runs a `side: remote` command and which window the window tools use (all
clients' windows are titled "TD - Client1"). `window: "pid:N"` names any game window by process id.
Player ids map to windows for the clients of this session's test (`mp_test_start` and
`mp_test_join` list them).

Several sessions can test at once (README of Teardown-MCP, "Several sessions at once"): every tool sees only its own
session's test and the normal game. A start waits in line when there is no room, so it can take minutes; stop your
test as soon as you are done with it, as others may be waiting.

Tools whose description begins with `INTERNAL (<name>)` belong to an add-on program that is on this PC only (README, "Add-ons").
They are listed where they work: when you see none, there are none, so do not look for them or tell others to use them.

| Tool | What it does |
|---|---|
| `mp_test_join` / `mp_test_stop` `client_only` | A late join: start a client window to join a running host (e.g. one started with `players: 1`), waiting until its player is in (about 10 s). Clients already in stay: each call adds one, with its own log file (`log_<n>.txt`), and the answer gives its player id and pid. `client_only` closes one client window (with several: `client` or `window: "pid:N"`), so its player leaves. A rejoining player gets a new id (3, 4, ...) |
| `mp_test_start` | Start the two-window multiplayer test for `mod` (id or folder name), optional `level` (XML relative to the mod folder), `restart: true` to replace a running test, `players: 1` for the host window alone (still a multiplayer session: two script halves, multiplayer rules; normal-size window, starts in about 13 s), `players: 3` or `4` for further clients (they join one after another; the answer lists each one's player id, pid and log file; host and two clients were up in 26 s on 2026-12-09), `game_mode` to start a game mode: a content mode (`"local-my-mod.my-mode"`; its `layers` are read from the mod's `gamemodes.txt` unless given), a global one with its mod in `extra_mods` (`"builtin-mpclassics.deathmatch"`, `["builtin-mpclassics"]`; the mod need not be enabled); authoring.md section 13. The windows start muted (Windows' per-program mute; `mute: false` when the user needs to hear the game). Returns when the players are in the level |
| `mp_test_stop` | Close this session's test (windows, dedicated host); never another session's |
| `test_queue` | Every session's tests with windows, memory and age, who waits in line and why nothing starts, free memory and the limits |
| `quiet_pc` | For work that needs a quiet PC but starts no test here (a benchmark): waits until no test runs and holds new ones back until process `pid` ends (or `done: true`). For a test to be measured use `exclusive: true` on its start instead |
| `dedicated_start` / `dedicated_join` / `dedicated_stop` | **Internal**: only for the project owner, who has the private dedicated-server host program (not published). Anyone else: use `mp_test_start`. A dedicated-server test: a host program that is not the game (`exe`, or the `TEARDOWN_TDSERVER` environment variable; `args` passed as they are; `cwd`) and `clients` test client windows (default 1, up to 4) that find that host on their own. Waits until the host prints `ready_text` (default "waiting for test clients"), then per client until its bridge answers, or with `client_ready_text` until the host prints one more line with that text. The host's output goes to `log_dedicated_host.txt` (`read_log`); clients log to `log_d1.txt`, ... There is no host game: only `side: remote` runs (`client` with several clients, when their player ids are known), and the window tools work on the client windows (titled "TD - Client" plus the name the host gives, e.g. "TD - Client0"; use `window: "pid:N"` when ids are unknown). `dedicated_join` adds a client; `dedicated_stop` closes this server's clients by process id and the host program. `tools/mcp_call.py` run from the session's shell works on the same test. The host is told where to listen (`--listen 127.0.77.<slot>`, `listen_arg`) and the broker takes the clients there. `window: "client"` (or "TD - Client") picks the one client window, `"client N"` the window "TD - ClientN" (a dedicated test numbers from 0). A client that cannot reach the host (its log repeats CONNECTING, OFFLINE and never ONLINE; `mcp_broker.log` has the router's side) is closed after three rounds (about 20 s from the start), with the address it tried and the host's output, instead of waiting out the timeout; the client's log from the last run is removed first, since the game writes it in 4 KB blocks. With one client, window tools (`screenshot`, `send_input`, `aim`) default to its window. Refuses while this session's last test still runs (`restart: true`). Tested 2026-12-09 with two clients: both bridges answered with their player ids (2 and 3), and `run_lua` / `screenshot` / `record` with `client`, `script_errors` and `dedicated_stop` worked. An older host build loaded the level wrong and ran no scripts on the clients, so their bridges never answered |
| `wait_for_players` | Wait until `count` players are in with their scripts running. Use it after anything that makes a client rejoin or reload, instead of reading logs |
| `ping` | Is the game answering; level path, players (server side: `ready` per player), `state` ("PLAY"), `paused` (a pause menu is open), `paused_sp` (single-player pause: only `side: client` runs) |
| `bridge_status` | File paths and saved bridge state, without talking to the game |
| `reload_scene` | Restart the level and wait for the new scene. `side: client` if the server half is dead. `timeout_secs` default 1800 |
| `run_lua` | Run `code`, or a Lua `file` by absolute path. Returns return values and `print` output. An expression works: `GetPlayerHealth()` |
| `call_api` | Call one API function by name with JSON arguments |
| `batch` | Several actions in one round trip; commands after a `restart` run in the new scene. All other actions in a batch run in the **same game tick**: a `run_lua` "wait" between them lets no time pass, so to see physics or timers move, use separate calls |
| `registry_get` / `registry_set` / `registry_clear` | Read a key with its children (`depth`), write (`type`, `sync`), delete |
| `player_get` / `player_set` | Transform, camera, velocity, health, vehicle, tool, and for the game's local player `local_state` (the engine's `game.player.*`: `canusetool`, `cangrab`, `caninteract`, `grabbing`, `disableinput`, `usevehicle`, ...); teleport / velocity / health |
| `look_at` | Show a `target` (position or entity handle: a body's bounds' centre) from offset `from` (default `[-5, 2, 5]`). Use before `screenshot`. Server side (default): teleports the player there, facing it. `side` `client` / `remote` (the default when `client` is given, and always in a dedicated-server test): the player stays put and that game's camera is held there for `hold_secs` (default 10; `0` ends it), so a joined or dedicated test client can show something: `look_at { "target": [69.2, 9.6, -45.5], "from": [0, 1, 3], "client": 2 }`, then `screenshot { "client": 2 }` within those seconds. Tested 2026-12-10 in the multiplayer test: `GetCameraTransform()` read the held point on the host and on the joined client while their players stayed where they were, and the client's camera was back at its eye after `hold_secs: 0`; the same on a dedicated-server test client, with the screenshot showing the held view |
| `aim` | Turns a player's real view at a `target` (entity handle: a body's or shape's bounds' centre, or `point` in its own coordinates; or a world position) with mouse moves, reading the view back until it is within `tolerance_deg` (default 0.5). Reports `eye_distance`, `within_reach` (3 m), `pick` (`is_target`), `view_ray` (what the centre of the view hits, 10 m), `blocked_by` (what a line from the eye to the target meets first, if not the target) and the moves sent. `approach`: `teleport` (server side, not in a dedicated-server test) or `walk` (holds the forward key) to about 2.2 m first. `client` for a test client. Takes focus like `send_input` |
| `send_input` | Real key presses, clicks, drags and mouse movement in the game window: play as a player would. Takes window focus while it runs, and blocks the user's own keyboard and mouse meanwhile (`block_user`, default true): through Windows' `BlockInput` in an elevated helper when the scheduled task is set up (README "Input block"; Ctrl+Alt+Del ends a block), else with low-level hooks, which let part of the user's raw input through (2026-12-13: about 1 in 8 mouse events, and a key press). `aim` blocks for its whole call; after `restore_focus: false` the block stays until the next call (15 s at most). The result says which way input was blocked. Tested 2026-12-13 with the user moving the mouse and pressing keys throughout: a 300,100 move ended at the same view as hands-off (-34.3775, -11.4591), the player did not move, and `aim` walked and turned onto a cube in three moves (0.1 degree off). The block is held 400 ms after the focus goes back: the game notices the focus change a frame or more later, and input let through at once still turned the view |
| `block_input` | Keeps the user's own keyboard and mouse blocked for a whole test, between calls too: for a test in several steps, with a (virtual) gamepad, or with a program of its own whose window has to stay in front. Returns once the block is on: a notice counts down 5 s on the user's screen first. `what` says on it what is tested. Ends with `done: true`, when process `pid` ends (default: this session's test, so `mp_test_stop` ends it), when the session ends, after `secs` (default 300, at most 1800; calling again prolongs it), or when the user presses Ctrl+Alt+Del: then input calls send nothing for 5 minutes and say so, and you stop and tell the user what is left. The user cannot use their PC meanwhile: start the test first, block only while input matters, end it at once. Keys a program sends by itself (`SendInput`) are lost in the block. `front: <pid>` brings the window of a test's own program to the front as the block begins. Needs the input helper (README "Input block"). Measured 2026-12-24 on Windows: a script's `mouse_event` moved the cursor before and after the block and in none of five tries inside; a virtual gamepad (XInput) was read throughout; the notice is not in a picture of the screen; input was free 0.26 s after the process had ended, and after 5.1 s with `secs: 5`. Not verified: Ctrl+Alt+Del, `front` |
| `record` | Samples Lua expressions over time, per side: `exprs: {"server": [...], "client": [...], "remote": [...]}`, `seconds` (default 5), `interval` (default 0: every tick). Each game evaluates them in its own tick callback, so the rate is that game's tick rate (about 41 samples a second on each side with three test windows on one laptop, 2026-12-09), not the bridge's 0.1 s polling. `remote` records every test client this server started (or `clients: [ids]`). `input` (send_input actions, `input_window`) runs once recording has started. Writes one JSON-lines file (header, then `{side, client, t, tick, v}` per sample; default `%LOCALAPPDATA%/Teardown/mcp_records/`) and returns per expression the first / last value, min / max for numbers and the errors. `t` is that game's time since its recorder started: sides start up to a few hundred ms apart |
| `find_entities` | By `tag` and/or `type` (body, shape, vehicle, light, location, joint, trigger, screen) |
| `describe_entity` | Type, tags with values, transform, type-specific data |
| `spawn` / `delete_entities` | Prefab path or XML string at a position; delete by handle |
| `raycast` | From `origin` along `dir`, or from the player's camera |
| `debug_print` | A line in the game's on-screen console |
| `screenshot` | A game window: `window` is "TD - Host" (default when present), "TD - Client1" or "Teardown"; `region: [x0, y0, x1, y1]` (window fractions) cuts out a part at full resolution, e.g. `[0, 0, 0.35, 1]` for the engine profiler panel (readable numbers at 896 × 1600 on a 2560 × 1600 window) |
| `script_errors` | What went wrong in scripts since the last reload / test start / join (`since: "last_check"`: since the previous call), from both windows' logs: wrong-side calls with full path, line, side and call chain, missing includes and scripts, scripts that raise Lua errors, missing files; repeats counted. `reload_scene`, `start_level`, `mp_test_start` and `mp_test_join` add the same list to their answer. Normal game: log.txt is written in bursts, so it can be empty |
| `check_mod` | The static checker, without the game: `mod` (id, folder name or path), `exclude`, `only`, `skip`, `file`, `info`, `max`; `run: true` also plays every script in the mock engine; `list: true` explains the checks. Findings are places to look at |
| `read_log` | End of a log file; `file` is `log.txt` (normal game, complete only after a normal exit), `log_0.txt` (test host), `log_1.txt` (test client; further clients `log_2.txt`, ...), `log_sentry.txt` (the last crashed session); `level: error`, `contains`; the bridge's own reply lines are hidden unless `bridge_lines: true` |
| `game_health` | From outside the game: each game window's process (responding or hung, CPU, memory, threads), processes that ended since the last check with their exit code, the game's recent crash reports, GPU load. Works when the game is hung, paused, in a menu or gone |
| `game_audio` | Mute (`mute: true`) or unmute (`false`) the test windows through Windows' per-program mute switch, now and for later starts; `window` for one window ("Teardown": the normal game); no arguments: report each window's state. The game's own volume settings are not touched. Unmute when the user asks to hear something, and say so |
| `crash_report` | One of the game's own crash reports (`index` 0 = newest): message, Lua stack, native stack with function names where known, memory, the log up to the crash |
| `dump_game` | Call stacks of a hung or slow game's main thread and busiest threads; `write_dump: true` adds a minidump file |
| `save_game_code` | The running exe's decrypted code to `%LOCALAPPDATA%/Teardown/mcp_code/` (for `tools/port_names.py` and disassemblers; stays on this machine). Save one per build of each exe |
| `profiler_read` | The engine profiler panel's numbers averaged over `seconds` (default 4): `cpu_total_ms`, `engine_ms` (Script, Script (server), Physics, Rendering, ...), `lua_scripts_ms` (its top-ten list, sorted by mean; `partial: true` = in the list for only part of the time), `stats` (bodies, shapes, lights, particles), each with mean, sd, min, max, n. Reads the pixels about 10 times a second: no bridge command, no input. The panel must be open (`open: true` presses Shift+Alt+F3, taking focus); `image: true` adds the last capture and its numbers (`last_reading`) to check against. `rows: ["CPU total", "Script (server)", "goreai_main.lua"]` keeps only those rows (case-insensitive; names no reading had come back in `rows_not_read`); `compact: true` gives one line per row (`"name: mean ±sd (n N)"`) and only Bodies / Simulated bodies of the counts (`scene`): about 1 kB instead of 6. Warnings in the answer: `names_cut` (narrow window: script names cut to about 8 characters, ending in "…"; use a full-width window for full names), `cpu_total_missing` (panel scrolled down), `timings_frozen` (no time changed: seen with the pause menu open). `scroll: true`: in a short window (panel with a scrollbar) first scroll the panel so the CPU total line and the whole script list are in view: Esc, drag of the scrollbar, Esc (keyboard focus for a few seconds; no Esc when the game is already paused, nothing at all when everything is in view) |
| `profiler_ab` | A/B with the profiler: switches registry `key` between `a` and `b` (`registry_set`, `side`, `type`) for `rounds` (default 3) in A B / B A order, samples `seconds` (default 3) after `settle_seconds` (default 1.5), returns `under_a`, `under_b` (as `profiler_read`), `b_minus_a` with `plus_minus` (2 standard errors) per row and per-round CPU totals; restores the key afterwards. Takes `rows` and `scroll` like `profiler_read`; `compact: true` returns only `b_minus_a` (one line per row: `"name: +d ±2se (a x, b y)"`), `rounds_cpu_total` and `scene` (mean Bodies / Simulated bodies under a and b, to spot drift): about 1 kB instead of 8k tokens. A difference inside its margin is marked (`noise: true`, compact `within noise`): the larger of two standard errors of the readings and the 95 % margin of the per-round differences, so few rounds give a wide margin |
| `perf_sample` | Over `seconds` (default 5): `frame_ms_wall` / `fps_wall` (real time per frame, from the clock: compare with these), frame times from inside the game (avg, p50/p95/p99, frames over 33 / 50 ms; dt is capped at 33.33 ms, so these understate slow frames), CPU and memory of the process, entity counts, GPU load |
| `game_command` | `Command(...)`, e.g. `game.quicksave` |
| `start_level` | `StartLevel`. Risky: a path the engine cannot load drops to the main menu. An absolute path is put under `data/level/` and loads an empty level. Never `Menu()` in the multiplayer test: both windows go black. Built-in levels take the file name alone: the campaign hub is mission `hub10`, file `hub.xml`, layers `part1 v10` (worked in the multiplayer test from `side: client`; the joined client follows; quirks.md section 11) |

## 2. Recipes

**Edit, reload, check.** Edit files, then (after some play, `script_errors {}`):

```
check_mod    { "mod": "my-mod" }          (seconds, before the game)
reload_scene {}                           (its answer lists the new errors)
look_at    { "target": [0, 1, -22], "from": [6, 0.2, 10] }
screenshot {}
```

A Lua runtime error shows as red text on screen with its message and line number
(`screenshot`); the log only gets `WARNING ... <script path>` for it, every time it happens,
with no message (measured 2026-11-28). So: `screenshot` for the error, `read_log` with
`contains: ".lua"` to see which script keeps failing. In the multiplayer
test the log also fills with `Couldn't find sound bank ...mcp-bridge/mcpr_...` lines (hundreds
a minute): those are the bridge's own replies. `read_log` hides them and says how many it hid
(`bridge_lines: true` shows them; a server older than 2026-11-28 does not hide them: then
always pass `contains`). To find your own mod's lines, `contains` its folder name; for missing
sounds, `contains: "data/snd"` (game sounds) or `"Couldn't find sound"` (loops log
`Couldn't find sound loop:`, one-shots `Couldn't find sound bank`).

A moving target has moved on by the time the screenshot is taken: pass the entity handle as
`target` and take the screenshot in the same turn, or look at where it is going.

**Read a mod's state.** A mod's Lua variables and its `shared` table are not reachable. Its
registry keys are:

```
registry_get { "key": "level", "depth": 1 }
```

For anything else, add a temporary `SetString("level.debug.x", tostring(x))` (or
`DebugWatch`) to the mod, reload, read.

**Host versus joined client.** Run the same reader on both and compare:

```
batch { "commands": [
  { "action": "run_lua", "side": "client", "args": { "file": "C:/.../read.lua" } },
  { "action": "run_lua", "side": "remote", "args": { "file": "C:/.../read.lua" } } ] }
```

A value present on the host and missing on `remote` is the classic unsynced registry key.
`screenshot` with `window: "TD - Client1"` shows the client's view.

**Test UI code.** `Ui*` only exists in draw:

```
run_lua { "side": "draw", "code": "UiFont('regular.ttf', 24) return UiGetTextSize('hello')" }
```

It runs for one frame, so it can measure, not show: for something to stay on screen it must be
in a script's own `client.draw`.

**Play it like a player.** `send_input` takes `actions`, run in order:

```
send_input { "actions": [
  { "key": "w", "hold_ms": 800 },                       walk forward
  { "move": [400, 0] },                                 turn right about 46 degrees
  { "key": "space" },                                   jump
  { "click": "left" },                                  use the held tool at the crosshair
  { "key": "m" }, { "wait_ms": 300 },                   a mod's own key binding
  { "click": "left", "x": 0.5, "y": 0.287 },            click a UI button
  { "drag": [0.5, 0.385], "to": [0.6, 0.385], "hold_ms": 300 }   drag a slider
] }
```

To hold a button or key while other actions run, press it with `down` and let it go with `up`
(a mouse button `left` / `right` / `middle`, or a key or combo as in `key`). Anything still down
is let go at the end of the call. `{ "action": "grab", "press": "down" }` does the same with
the player's binding. Grab, wind up and throw:

```
send_input { "actions": [
  { "down": "right" }, { "wait_ms": 1000 },             grab what the crosshair is on and hold it
  { "scroll": 1 },                                      the wheel while holding: hold it further away
  { "click": "left", "hold_ms": 400 },                  press: wind up the throw; release: throw
  { "up": "right" }
] }
```

Tested 2026-12-10 against a dedicated-server test client: the host saw the right press, the left
press 1.1 s later and its release 0.4 s after that, and threw the plank.

Since everything is let go at the end of a call, grabbing, turning the view and throwing go in
one call. Aim first with `aim`, which also says whether the target is within reach and what
the pick is on (grab and tools reach 3 m from the eye; something in front of the target takes
the pick):

```
aim { "target": 67, "approach": "teleport", "restore_focus": false }
  -> "aimed": true, "eye_distance": 2.2, "within_reach": true, "pick": {"body": 67, "is_target": true}
send_input { "actions": [ { "down": "right" }, { "wait_ms": 800 }, { "move": [0, -200] }, ... ] }
```

`aim` tested 2026-12-10 in the multiplayer test: the host's player 6.5 m from a cube aimed in
one move (0.09 degrees off, `within_reach` false), teleported and aimed (pick on the cube); the
joined client's player turned, walked 0.66 s and aimed (pick on the cube), then aimed at an
offset `point` to 0.04 degrees.

- `x`, `y` are fractions of the window: take a `screenshot`, read the pixel position of the
  control, divide by the image's width and height. That was accurate enough to hit 70-pixel
  buttons every time.
- Read the result from the mod's state afterwards (registry keys, `player_get`), not from the
  fact that the input was sent.
- It brings the game window to the front and the user loses keyboard focus meanwhile; it sends
  nothing if the window does not get focus. Pass `restore_focus: false` between consecutive
  calls so the window does not flip back and forth, and leave it at the default on the last.
- **The first click after the window comes to the front could be lost** (2026-11-20, the
  multiplayer test's host window, several times, intermittent): a 1-second hold sent as the
  first action of a call never reached `InputDown("usetool")`, while the same hold after a
  throwaway `{ "click": "left", "hold_ms": 40 }, { "wait_ms": 300 }` always did. Likely cause:
  the game resets input when it notices the focus change, wiping a press that came first.
  The server now waits 400 ms after taking focus and nudges the mouse one pixel before the
  first button press; 5 of 5 single first clicks fired after that (the fault was not
  reproducible on demand, so this is not proof). If a first click still goes missing, the
  throwaway click above is the fallback.
- **Game actions by name:** `{ "action": "interact" }` (or `usetool`, `grab`, `jump`, `crouch`,
  `flashlight`, `map`, `vehicle_raise`, ...) presses whatever the player has bound to it, read
  from `game.input.<action>` in that window's game; the reply names the binding used. Prefer it
  to fixed keys: a rebound key then still works. An unbound action fails with the list of bound
  ones. (Verified 2026-11-21: `flashlight` resolved to `f` and toggled the light.)
- When an input test does nothing, `player_get` (`side: client`) `local_state` tells whether
  the engine lets the player act: `canusetool`, `caninteract`, `cangrab`, `disableinput`.
- In a vehicle: `w` / `s` drive, `a` / `d` steer, `e` gets in and out.
- `esc` opens the pause menu. In single-player scripts stop there except `client.render`, so
  only `side: client` commands answer; in the multiplayer test everything keeps running. A
  second `esc`, a click on Continue (hold it 300 ms: a 120 ms click was missed), or `run_lua`
  `side: client` `SetPaused(false)` closes it; `screenshot` shows which.
- `registry_set` / `registry_get` on `savegame.mod.*` reach the **bridge's** own save data,
  not the mod under test's: give a mod a `level.*` debug switch if it must be driven from
  here.
- Key combos: join names with `+`, pressed in order and released in reverse.
- **The engine profiler** (CPU per system and per Lua script, per-callback graphs, a log
  viewer and a live registry viewer): `{ "key": "shift+alt+f3" }` opens, `{ "key": "f3" }`
  closes. Its mouse works only with the pause menu open (`esc` first, `esc` again to resume).
  An open Log or Registry window blocks all game input: close it by its x (while paused)
  before sending game input. Use `hold_ms: 200` for clicks when the frame rate is low.
  `profiler_read` reads its numbers off the screen and averages them; it needs no clicks.
  Details in quirks.md, "The engine profiler".
- `window: "TD - Client1"` drives the joined client instead of the host.
- Text fields: click the field, then one `key` action per character (`backspace` deletes);
  click outside to release it, Enter does not.
- Use registry switches (see authoring.md) when the point is the mod's logic, and
  `send_input` when the point is the input path itself (`InputPressed`, UI hit-testing,
  driving feel).

**It crashed, hung or got slow.**

```
game_health  {}                         alive? responding? exit code? new crash reports?
crash_report {}                         the newest crash: message, Lua stack, native stack, log tail
dump_game    {}                         hung: where the main thread is stuck
perf_sample  { "seconds": 5 }           slow: frame times, CPU, memory, entity counts
profiler_read { "seconds": 5 }          which script / engine system costs it (profiler open)
```

- A Lua error never crashes the game (it shows as red text). A crash with `lua_callstack`
  entries points at a script; an empty one is native. Native frames named
  `PhysicsUpdate`, `Destr*`, `Split*`, `Vox*` mean physics or destruction: look at what the mod
  spawns, breaks or moves in that moment (too many bodies, huge shapes, joints).
- `crash_report` and `dump_game` name engine functions only when there is a table for exactly
  that exe and build (`names_table` says where it came from); otherwise they give function
  starts, still enough to see whether two crashes of one build are the same. "name ported to
  changed code" means the function changed in that update: the name is likely, the offset in it
  is not comparable to other builds.
- To find which script costs the frame time, open the engine profiler (below) and run
  `profiler_read`; the per-callback graphs (select a script, game paused) say which callback.
  `perf_sample` before and after a change tells whether the frame got faster.
- **Comparing two code paths:** one profiler screenshot is useless for this (a script's ms
  swing by half from frame to frame). Give the mod a `level.*` debug switch read every tick
  and run `profiler_ab { "key": "level.mymod.newpath", "a": false, "b": true, "compact": true,
  "rows": ["CPU total", "Script (server)", "mymod_main.lua"] }`; a row marked `within noise`
  shows no difference. If `scene` shows different body counts under a and b, the scene changed, not only
  the code path. Without a switch: `profiler_read` for 10 s or
  more on each version, in the same spot, and compare means with sd / sqrt(n) in mind. A
  null test (a key nothing reads) on a busy scene gave b - a = +0.5 ms CPU total and
  +0.13 ms for the busiest script with 4 windows of 3 s: smaller differences need more rounds.
- `dump_game` pauses each thread it reads for a moment. A main thread in the graphics driver
  is rendering; one waiting (`NtWaitFor...`) is waiting for worker threads; one in teardown.exe
  frames is computing (physics, scripts).

**Longer experiments.** Write a `.lua` file that returns a string or table and pass it as
`file`. Results over about 240 000 characters are refused; return less.

**Code that must run every physics step** (driving `DriveVehicle` each frame, `Constrain*`
calls, which belong in `update`, per-step measurements). `run_lua` cannot add `server.update`:
the engine only calls callbacks a script had when it loaded. The bridge defines `update` and
`postUpdate` on both halves for this and parks them on `GetTime` (about free) until a hook is
set. In `run_lua`, in the half the hook is for:

```lua
mcpHook("update", function(dt)           -- also "postUpdate" and "tick"
  DriveVehicle(car, 1, 0, false)         -- once per 1/60 s physics step
end)
-- later
mcpHook("update", nil)                   -- removes it and parks the callback again
```

A hook's Lua errors are caught and counted: `mcpHookErrors.update` = `{count, last}` (read it
with `run_lua`). Hooks live until the level reloads. `record` is the simpler choice for
sampling values over time. Measured 2026-12-10 (one-window multiplayer test): 13 `update` and
13 `postUpdate` calls in 0.206 s of game time on each half, 22 ticks.

**Starting in a mod's game level.** `mp_test_start { "mod": "My Mod", "level": "levels/x.xml" }`
skips the mod's `main.xml` (often a menu). Whatever the menu would have written to the savegame
or registry is then missing; write it with `registry_set` first if the level needs it.

## 3. When a call fails

| Message | Meaning | Do |
|---|---|---|
| `N multiplayer test clients are open: a side=remote command needs client` / `N windows are titled "TD - Client1"` | Several test clients: every one would run the command (and answer under the same id), and a title names no single window | Pass `client: <player id>` (from `mp_test_start` / `mp_test_join`), or `window: "pid:N"` |
| `a dedicated-server test is running: its host is not a game, so side=... has nothing to run in` | Only the clients are games in a dedicated-server test | `side: remote` (with `client`), or `dedicated_stop` |
| `player N is not a test client this MCP server started` | No client of this session's test has that player id | `window: "pid:N"` (`game_health` lists pids) |
| `The user ended this test's input block with Ctrl+Alt+Del` | They want their PC now | Stop what needs keyboard and mouse, tell them what is left. Tests without input can go on |
| `no room for this test after waiting N s: ...` | Other sessions' tests leave no room; the message says what is missing and who runs | Call again to go on waiting (the place in line is kept for 2 minutes), ask for fewer windows, or look at `test_queue` |
| `only one of the game's own test hosts can have clients at a time` (while waiting) | The game's host has a fixed port | Wait, or use `players: 1` or a dedicated test |
| `This session has no test running` | It was stopped, its windows closed, or it belongs to another session | `test_queue`; start one |
| `Steam is not running: ask the user to start Steam first` | `mp_test_start` / `mp_test_join` found no `steam.exe` and started nothing (without Steam the test exe exits and Steam later opens the normal game next to the next test window) | Ask the user to start Steam; the server never starts it. Then repeat the call |
| `Note: the normal game (teardown.exe, pid N) started during this call` | A `teardown.exe` process appeared while the test started, probably from Steam | Tell the user; it is left open. Never close it by image name |
| `Teardown is not running: no game window ... Nothing was sent` | The server looked before sending and found no game | Ask the user to start the game, or `mp_test_start`. Do not retry the same call |
| The same, after `run_lua` wrapped the bridge's own `server.tick` or `client.tick` | An error in the added code, a blocked wrong-side call included, ends the callback before the bridge's part runs, every tick (seen 2026-12-04). It is not the engine stopping the half | In a wrapper, call the old function first and put your code in `pcall`. To recover: `reload_scene` from the other half, or restart the test |
| `the game window "..." is not responding` | The game is hung (Windows' view) | `game_health`, `dump_game` |
| `the multiplayer test's client ("TD - Client1", pid N) has exited with 0x...` | The joined client crashed or left, before or while a `side: remote` call (or a wait for it to join) ran. Host commands still work | `read_log` with `file: log_1.txt`, `crash_report`; `mp_test_join` for a new client. Do not retry remote calls until then |
| `the game window "..." (pid N) has closed: exit code 0x...` | The host or single-player game ended while the call waited | `game_health`, `crash_report`; `mp_test_start` |
| `X is not available in client script. The bridge blocked the call...` | Wrong side; nothing ran | Repeat with the side it names |
| `no answer from the game within 20 s` | No level running, in a menu, mod not enabled, or that bridge half was stopped (or paused with a bridge mod older than 2026-11-21) | `screenshot`. If a log line is quoted, a wrong-side call stopped that half: `reload_scene` with the other `side`, or `mp_test_start` with `restart: true`. If the screenshot shows the pause menu, `send_input` a click on Continue; in the main menu, ask the user |
| `the game stopped answering ...` | Same, after some commands had run | Same |
| `the game is paused (single-player pause menu) ...` | A non-client command reached a paused single-player game | `run_lua` `side: client` with `SetPaused(false)`, then repeat; or run it with `side: client` |
| `the command ended the script callback without returning` | The call ended the callback in a way `pcall` cannot catch; it was not retried | Split the code to find the call; note it in quirks.md |
| `the scene did not report back within N s` | The reload did not finish in time or the level failed to load | `screenshot`, `read_log`; raise `timeout_secs` for heavy mods |
| `this session's test is already running` | | `restart: true`, or use the running one |
| `the host is up ... but the client did not join` | Client kicked or stuck | `read_log` with `file: log_0.txt`, look for "mismatch" or the client state lines |
| `result too large` | | Return less |

## 4. Limits

- The bridge's Lua side runs only inside a level. In the main menu only `screenshot` and
  `send_input` still work (they do not go through the game's scripts). In the single-player
  pause menu `side: client` commands work too (from `client.render`); the other sides answer
  with a "paused" error. While paused it sets `savegame.mod.mcp_paused` to 1.
- The server checks that a game window is open and responding (from outside, in a few
  milliseconds) before the first command after 5 minutes without an answer, after a failed
  call and after `mp_test_stop`; a closed or hung game is then reported at once and nothing is
  sent. It cannot tell from outside whether the open game is in a level or in the main menu:
  that still shows as the 20 s timeout. While a call waits it looks once a second whether the
  host window is still open, and for `side: remote` calls the client window too (also before
  sending one): a game that crashes or closes fails the call within about a second, with its
  exit code. `mp_test_start`, `mp_test_join` and `wait_for_players` stop the same way when the
  client's window closes while it joins.
- Two servers of one session (the MCP server and a `tools/mcp_call.py` run) share its test: one at a time should
  send commands, as the later one replaces the other's. Different sessions do not meet.
- `remote` exists only in the local multiplayer test (the client's game reads the same file
  on the same PC).
- In the multiplayer test each answer adds about 6 KB of lines to the test window's log.
