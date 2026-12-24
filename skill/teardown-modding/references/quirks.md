# Measured engine behaviour

Everything here was measured through the bridge on Teardown **2.2.0** (Windows, Steam),
2026-11-16 to 20, in built-in levels (Villa Gordon, the Lee sandbox) and test levels of our own,
single-player and the local multiplayer test (host + one client on one PC), plus findings
from porting a large mod (2026-11-21, builds 0x6ae468bd and 0x6afda5ed). The entries describe
the engine; the numbers in them come from those tests. Entries marked *observed* were seen
in logs, crash reports or play but not isolated; the rest were measured. "Not verified"
items are listed at the end. Re-measure after a game update: the probes are in
`tools/probe/` of the teardown-mcp repo.

## Contents

1. Script model
2. Wrong-side calls
3. Functions that cannot be used at all
4. Registry, `shared`, and what reaches whom
   (with engine events)
5. Entities and handles: tags the engine reads, spawn and prefabs, deleting things, shape editing, materials and
   .vox files, destruction and debris, bodies moved by script, the built-in tools in play,
   client-side entities and animation, light and environment
6. Players
7. Lua sandbox and files: engine vector and quaternion functions
8. Savegame
9. Logs and errors
10. Local multiplayer test
11. Level loading, pause, menus
11b. Crashes, hangs, performance: Lua allocation and the collector, physics of constraint-held ragdolls
12. Not verified
13. Extending this knowledge

## 1. Script model

- `#version 2` scripts have a server half and a client half. Each half is its own Lua state:
  the server state has a `server` table and no `client` table, the client state the reverse.
  Both have `shared`. Globals set in one half do not exist in the other, also on the host.
  The official multiplayer tutorial (part 10, "Advanced topics") says how: the whole file is
  loaded in both states, then the server state drops the `client` table and the client state
  the `server` table. So top-level code and globals outside those two tables run and exist in
  **both** states, as two unsynchronized copies; Tuxedo Labs recommend keeping a half's
  globals inside its own table (`server.ammo = {}`) to avoid name clashes.
- `Ui*` functions (138 of them) are `nil` everywhere except inside `client.draw()`. Checking
  `type(UiText)` in `client.tick` gives `"nil"`. `UiWidth()`/`UiHeight()` in the multiplayer
  test's half-screen window returned 1920 x 2280.
- Every other documented function exists as a global in both halves. Existence says nothing
  about whether the call is allowed there (next section).
- **`server.update` runs once per 1/60 s physics step**, so 2 or 3 times in one slow frame;
  `tick` runs once per frame. The engine profiler runs one physics update per frame, so its
  per-update numbers differ from normal play.
- **The old official scripting tutorials** (ten videos from before multiplayer, version 1
  scripts; transcripts read 2026-11-29) still explain the ideas well: handles and `Find*`,
  input, vectors, bodies and joints, UI, registry, queries, sounds and particles, `tick`
  versus `update`. Where they differ from version 2 or from measurements here:

  | Tutorial (version 1) | Now |
  |---|---|
  | Plain globals `init`, `tick`, `update`, `draw` | `server.*` / `client.*` halves (above); `draw` is `client.draw`; `update` is `server.update` |
  | Never read input in `update` (a press can fall between two updates) | Still true. Read a player's input in `server.tick` with the player id (`InputPressed("interact", p)`), or the local player's in `client.tick` |
  | `update` runs at most twice per frame; below 30 FPS the game runs in slow motion (time step capped at 1/30 s) | Measured here: 2 or 3 times in a slow frame. The dt cap at 1/30 s is measured (section 11b) |
  | The registry is shared by all scripts | Within one machine. Between machines only synced keys travel, server to clients (section 4) |
  | `savegame.mod` is persistent mod data | Per machine; a joined client has its own (section 8) |
  | Call `DrawSprite` from `tick`, not from `draw` | Measured: works from `client.tick`, `client.render` and `client.draw`; `client.render` for sprites on moving bodies (section 5) |
  | Only the `math`, `string` and `table` libraries | Also `coroutine`, `loadstring` and more (section 7) |
  | Change an `interact` prompt with `SetTag` from any script | From the server only: clients cannot change server entities (section 5) |
- **`server.postUpdate(dt)` and `client.postUpdate(dt)` exist** (undocumented in
  `script_defs.lua`; the game's own `script/playerbody.lua` uses `client.postUpdate`). Counted
  per second (2026-11-21, 2.2.0, multiplayer test host): tick 118, update 60, postUpdate 60
  on both halves, so postUpdate runs once per physics step like update. It runs **after** the
  step: for a walking body, the transform read in `client.postUpdate` differed from the one
  `client.tick` read earlier in the same frame in about 60 calls a second, so code that places
  things on a moving body sees its current position there. A callback assigned later from
  another chunk (`server.postUpdate = f` from the bridge's `run_lua`, after init) was never
  called: define it when the script loads.
- **Callbacks that existed at load are looked up again every frame, so they can be swapped**
  (measured by the Mors Longa project, 2026-11-29, 2.2.0, multiplayer test): replacing
  `client.draw`, `client.render`, `client.update`, `client.postUpdate` or `server.tick` with
  another function takes effect the next frame, and putting the old one back works (a gun's
  HUD returned when it was picked up again; a `server.tick` came back from a `ServerCall`).
  With the note above: the engine notes at load which callbacks a script has, then calls
  whatever value they hold. The same holds for `server.update` and `server.postUpdate`
  (2026-12-10, 2.3.0, multiplayer test host: the bridge defines them at load, sets them to
  `GetTime` after its first tick and back to a Lua function from `run_lua`; the function then
  ran 13 times in 0.206 s of game time, and set to `GetTime` again it stopped, with nothing in
  the log).
- **At run time each half's Lua state holds only its own callback table** (2026-12-10, 2.3.0,
  multiplayer test host, `run_lua`): in the server half `type(server)` is `"table"` and
  `type(client)` is `"nil"`; in the client half the other way round. While the script file
  loads, both tables exist (the bridge defines `server.*` and `client.*` at load in both
  halves without an error). Code that runs later and touches the other half's table
  (`client.update = f` from a server-side function) fails with "attempt to index global
  'client' (a nil value)"; check `if client then ... end`.
- **Every per-frame callback costs a few microseconds per call, even if it returns at once**
  (same project, `profiler_ab`, 6 to 8 rounds of 3 s): about 4 to 8 µs per entry, against
  about 0.02 µs for a plain engine call (20,000 `GetTime()` a frame: +0.4 ±0.5 ms) and about
  0.36 µs for a registry read (20,000 `GetString(key)` a frame: +7.1 ±0.5 ms). A mod with 36
  gun scripts, each with `server.tick`, `client.tick`, `client.draw` and `client.render`
  running while idle: making the idle work cheaper changed nothing (+0.00 ±0.20 ms), removing
  the callbacks saved 2.3 ±0.4 ms of "Script" and 3.4 ±0.7 ms of CPU total per frame. **Define
  only the callbacks a script needs**; designs with many script instances pay per callback per
  instance.
- **Never set a defined callback to `nil` at run time:** the engine then logs a `WARNING` line
  holding only the script's path (`WARNING ... [NoTag|LocalMod] C:/.../AK74.lua`) for every
  call it would have made: thousands a second, 87,000 in a few minutes (seen for
  `server.tick`, `client.draw`, `client.render`, `client.update`). The same line is what a Lua
  runtime error logs (section 9), so read it as "error or removed callback". To switch a
  callback off, assign an engine function instead: `client.draw = GetTime` logs nothing and
  costs about as little as nothing (GetTime ignores its arguments). Pattern: an idle callback
  sets itself to `GetTime`, and whatever gives it work again (a `ServerCall` / `ClientCall`
  handler, another callback of the same script that keeps watching) puts the Lua function
  back. A callback that is the only watcher for a rare change has to stay a Lua function.
- **Order within a frame: `server.tick` first, then `server.update` and `server.postUpdate`
  for each physics step** (measured by the Mors Longa project, 2026-11-26, 2.2.0,
  single-player, about 30 FPS with 2 steps a frame; a probe recording each call:
  `T U P U P T U P U P ...`; `playground/script/probeorder.lua`). So what `update` does (a
  world shift, say) comes after every script's `tick` of that frame, and a flag `update` sets
  cannot hold back that frame's `tick` work.
- **Other callbacks `script_defs.lua` leaves out** (measured 2026-11-21, 2.2.0, multiplayer
  test host + joined client, with a probe script spawned at runtime:
  `playground/script/probecallbacks.lua`, results in the registry):
  - `client.render(dt)` runs once per frame, like `tick` and `draw` (258 calls each on the
    host in the same span; dt about 13 ms at 76 FPS). `server.render` and `server.draw` are
    never called. Many built-in level scripts use `client.render`. **It is the one callback
    that keeps running in the single-player pause menu** (section 11).
  - **`handleCommand(cmd)` gets one string**, the event name and its numbers separated by
    spaces. `Explosion(Vec(30, 0.5, 30), 0.5)` gave `"explosion 0.5 30.0 0.5 30.0"` (size,
    position) in the host's server and client halves **and on the joined client**.
    `Shoot(Vec(30, 3, 20), Vec(0, -1, 0), "bullet", 1)` hitting the ground gave
    `"shot 1.0 30.0 0.0 20.0 0.0 -1.0 0.0"` (strength, hit point, direction) in both host
    halves but **not on the joined client**. A shot into the sky (hitting nothing) and a
    `MakeHole` gave no event. In single-player, the pause menu's Quick save gave
    `"quicksave"` and its Quick load `"quickload"`, in both halves; after the quick load the
    spawned probe kept its handle and kept ticking, and the bridge answered (the scene number
    went up by one). The game's own `main.lua` and `spawn.lua` re-initialise on
    `"quickload"`. Not measured: a player's own gun shot, `resolutionchanged`.
  - `destroy()` was **not** called when another script `Delete`d the script entity (server,
    host client, joined client); the callbacks simply stopped. It **is** called, in both
    halves and on joined clients, when a **global** game mode ends; not when a content game
    mode is switched off (that reloads the level). See authoring.md section 13.
  - The spawned probe's `GetTime()` read 3.6 while the level's own time was about 11: more
    support for the per-script clock observed below.
- **Call `Constrain*` from `server.update`, never from `server.tick`:** from `tick` it crashed
  the engine on a worker thread within minutes (access violations in teardown.exe). The next
  entry is the likely reason.
- **`Constrain*` requests wait for the physics step, and a server half's request outlives its
  body** (measured 2026-12-10, 2.3.0, teardown_modtest.exe build 0x6b17ca5e, one-window
  multiplayer test, probe `playground/script/probeconstrain.lua`; the queue and its cleanup
  were first read in the engine's code by the dedicated-server project):
  - A `Constrain*` call wakes both bodies at once and queues a request in the calling script
    half, holding the bodies' memory addresses, not their handles. The physics step after every
    script's `update` applies each half's queue and empties it.
  - `Delete(body)` takes that body's requests out of client halves only. In a **server half**
    the request stays, and the step applies it to the freed body: `ConstrainVelocity(A, X)` then
    `Delete(A)` in one `server.update` still spun a sleeping body X as much as without the
    delete (6 of 6 rounds); in a client half it did not (0 of 6). A body spawned right after
    the delete reuses the freed memory and gets the request instead: pushed at 1.9 m/s
    (`ConstrainVelocity`) or 2.3 m/s (`ConstrainPosition`), spun at 5 rad/s
    (`ConstrainAngularVelocity`, `ConstrainOrientation`), in 32 of 32 server rounds; 0 of 9
    without a constraint, 0 of 24 in a client half.
  - `Delete(vehicle)` takes nothing out, in either half (4 of 4 each): the cleanup runs only for
    a body handle. A vehicle's body deleted by its own handle is cleaned like any body (client
    half). `Delete` of a body's only shape and `Explosion` on a small glass body left the body
    alive within the step: nothing freed, nothing stale.
  - A request made in `server.tick` waits for the frame's first step, so a `Delete` in that
    frame's `update` leaves it stale too (5 of 5), as would one in the next frame's `tick` when
    a frame has no step.
  - **It crashes.** 10 bodies per step spawned, constrained and deleted in `server.update`, with
    registry strings and small prefabs (two bodies, a hinge, a rope, a light) spawned and
    deleted next to them: the host died (0xC0000005) within about 20 s, 2 of 2 runs. Without
    the hinge and rope it died within about 5 s, 2 of 2 (once from a fresh level, once right
    after the control below had run in the same level). The same churn without the
    constraint: no crash in 56 s, nor the version without hinge and rope in 90 s (5,430
    steps). Bodies alone (20 per step, about 86,000 stale requests in 72 s, nothing else
    allocated): no crash. So a stale request does harm once the freed memory holds something
    else by the time of the step. No crash report exists for these (test windows never write
    one): `game_health` shows only the exit code.
  - **Single-player crashes the same way:** the same load as a small level script in the main
    game died within seconds of starting, 2 of 2, once with no other mod active (2026-12-10,
    teardown.exe build 0x6b17ca11). The stack in both crash reports is in the physics update's
    solver. Reported to the developers as
    [issue 931](https://github.com/Teardown-Issue-Tracker-Maintainers/Teardown-Issue-Tracker/issues/931).
  - So: **do not `Delete` a body, or its vehicle, in the same physics step after server code
    constrained it**, whichever script deletes. Delete in `tick` (it runs before that frame's
    `update`s, whose `Constrain*` calls then name a dead handle: see the last point) or in
    `postUpdate` (the queue is empty then), and call `Constrain*` only from `update`. A joined
    client has no server halves, so there only `Delete(vehicle)` after a client half's
    `Constrain*` can do it. The mock reports a script's own case (`constrain-deleted`);
    `check_mod` warns about `Constrain*` in `tick`.
  - Not measured: `Delete` of other parents (a script
    entity with bodies under it), breakage that frees a body, other scripts' client halves.
    A `Constrain*` on an already deleted handle still gave the other body a small push (0.02 to
    0.08 rad/s, in both halves): not understood, and not checked whether it touches freed
    memory (no crash seen).
- `GetTimeStep()` is capped at 1/30 s on both halves (it read 33 ms while the game ran at
  4 FPS); `GetFps()` follows the real frame time (0.2 to 1 during multi-second freezes). A
  script cannot time a freeze with `GetTimeStep`. The cap is the main loop's: it clamps
  the frame time to two tick steps (read in the code, 2026-12-10).
- **Callbacks are plain table assignments** (`function server.tick() end` assigns
  `server.tick`), so a metatable `__newindex` on `server` / `client`, installed by an include
  before the callbacks are defined, can wrap every callback of a script (per-callback timing
  or logging; works in single-player and multiplayer). Two such includes must chain: the
  second calls the first's `__newindex`.
- **Most API calls fail while a file loads** (top level, includes too): "Calling the <X> API
  function before init is not supported", a normal error that `pcall` catches. Measured
  2026-12-03 (2.2.0, server half; 329 functions called at the top level of a spawned script):
  these 69 work: the parameters (`GetIntParam` ...), registry (`GetInt`, `SetInt`, `HasKey`,
  `ListKeys` ...), `GetTime`, `GetTimeStep`, `GetVersion`, `HasFile`, `GetScriptId`, input reads,
  `GetEventCount`, `PostEvent`, `ServerCall`, the `GetRandom*` functions and all `Vec` / `Quat` /
  `Transform` math (`tools/probe/load_ok.txt`). Everything about entities, players, sounds,
  queries, particles and drawing is refused. (An earlier note here said every call is.)
- `#include` is resolved before Lua parses: an include inside a `--[[ ]]` comment still loads,
  and a missing file keeps the whole script from loading (section 7). An included file has no
  `#version` line of its own.
- A level script without `#version 2` is silently disabled in multiplayer (it still runs in
  single-player; section 9). Screen scripts are not level scripts: see the next point.
- `<screen script="...">` scripts run as version 1 (with `#version 2` the `client` / `server`
  tables do not exist). **Unlike level scripts, they are not disabled in multiplayer**
  (measured 2026-11-22, 2.2.0, multiplayer test, MCP Playground; probe
  `playground/screen/probescreen.lua`): a `<screen size="1.8 1.0" enabled="true">` on a
  voxbox, spawned at runtime by the server, ran its version 1 `init`, `tick`, `update` and
  `draw` and showed its UI on the host **and** on the joined client. **The script runs once,
  on the host, and joined clients are shown its picture:** a random number drawn in `init`
  (7403) and `GetLocalPlayer()` (1, name "Host") read the same in the client's view of the
  screen as in the host's, the frame counter and `GetTime()` matched, and the script wrote
  its registry counters on the host only (none in the client's registry). So a screen script
  sees the host's state directly (registry, entities), needs no synced keys, and every player
  sees the same picture. The campaign hub computer behaves that way: when the joined client
  operated it, the host's view showed the same tab, list, hover and mouse cursor (seen by the
  user, 2026-11-22). Re-checked 2026-11-28 with the same probe: both windows showed random
  6084 and "local player 1", and the counters existed in the host's registry only. Its canvas was 640 x 480; its `tick` ran about 37 times a second while
  the game ran faster. The picture appeared a moment after the spawn, not in the first frame.
  (Not measured: how a joined client's mouse and clicks reach the host's script when it
  operates a screen; the hub computer shows that they do.) (An earlier note here said
  screens are blank in multiplayer; that was inferred from the level-script rule, never
  measured, and it is wrong. The game's own campaign hub computer, `ui/terminal.lua`, a
  version 1 screen script, works in co-op too.) A `<screen>` with no script logs `Script not
  found: data` each time one spawns. A screen is deleted together with the shape it sits on.
  Screens drawn from sprites instead: "World-space sprites" (section 5).
  What a screen costs (dedicated-server project, 2026-12-04, 2.2.0, test exe, playground, one client; from the traffic, reported): its picture goes out as the change since its last UI
  commands, about 9 times a second and up to every frame, 30 to 130 bytes each.
- **`GetScriptId()`** is undocumented (not in `script_defs.lua`) and returns the calling
  script's own entity handle.
- **A script that deletes its own entity inside its own callback crashes the game** ("General
  crash", empty Lua stack, an exception on a worker thread). Deleting another script's entity
  is safe (31 at once worked). Pattern: the script puts its handle in the registry and a
  long-lived script deletes it on its next tick. This includes tools: a bridge `run_lua` that
  deletes every script entity must skip `GetScriptId()`.
- **Script entities are not linked to what they spawned:** `GetEntityChildren(script, ...)`,
  `GetEntityParent(e, "", "script")` and `GetProperty(script, "file")` return nothing, bodies
  have no parent entity (`GetEntityParent(body)` is 0), and there is no `GetScriptPath`. The
  only link is the list `Spawn` returns, which includes the script handles.
  `FindEntities("", true, "script")` lists script entities (handles only).
- **Deleting a script entity leaves the bodies it spawned; deleting the bodies leaves the
  script running** (the built-in robot: without its script the legs and head stay; without
  its body the script keeps ticking at ~0.1 ms). Delete every handle `Spawn` returned.
- `ClientCall` made by a script that is deleted in the same tick is lost.
- Cost of a script with an empty tick: about 5 µs per frame. Many small scripts add up: about
  90 client scripts at 0.1 to 0.3 ms each took 11 to 12 ms of a frame in the profiler.
- *Observed:* `GetTime()` differed between scripts in the same frame (a script spawned later
  read about 30 s less than the level's scripts), as if it counted from the script's start.
  The engine's code (build 0x6b17ca5e, read 2026-12-10) agrees: each script half keeps its
  own clocks from its own load. **It keeps two** (measured 2026-12-10, 2.3.0, multiplayer
  test host, `playground/script/probeapiopen.lua`): in `tick` and `render`, `GetTime()` is
  the sum of frame times; in `update` and `postUpdate` it is the sum of tick steps (multiples
  of 1/60). In one frame `tick` read 2.59540, then `update` and `postUpdate` 2.60000, then
  `render` 2.59540 again; the two differ by up to about one tick. `GetTimeStep()` is the
  frame time in `tick` and `render` and 1/60 in `update` and `postUpdate`. The two halves of
  one script, loaded together, read the same values. `client.draw` reads the frame clock and
  the frame time, like `render` (measured the same day with `playground/script/probedraw.lua`:
  in six frames `draw` read that frame's `tick` and `render` values). A quicksave stores both
  clocks with the script (read in the code, not verified).
- In `client.draw()` the non-UI API is callable as in `client.tick`.

## 2. Wrong-side calls

Calling a function from the half it is not meant for:

- does **not** raise a Lua error; `pcall` returns true and the call returns nothing;
- writes `<path>:<line>: <Fn> is not available in client script` (or `server script`) to the
  game's log, where a mod script's path is cut to its end like any Lua chunk name
  (`[string "...cp-playground/tmp_err/x.lua"]:2:`, measured 2026-12-03; `script_errors` finds
  the full path);
- lets the current callback finish, then **stops that half of that script until the level
  reloads**. No more `tick`, `update` or `draw` for it. The other half keeps running, and so
  do other scripts.

Measured by calling each function once per side and reading the log, then confirmed one call
at a time: the first wrong-side call was the last command that half answered.

While developing, a mod can turn its own wrong-side calls into normal Lua errors
(authoring.md section 12).

Server-only (stop the **client** half when called from client code), 39:
`AddHeat AddSnow ApplyPlayerDamage DisablePlayerDamage DriveVehicle Explosion MakeHole Paint
PaintRGBA RegisterTool ReleasePlayerGrab RemoveAabbFires SetEnvironmentProperty SetGravity
SetPlayerCrouchSpeedScale SetPlayerGroundVelocity SetPlayerHealth SetPlayerHurtSpeedScale
SetPlayerParam SetPlayerRegenerationState SetPlayerScreen SetPlayerSpawnHealth
SetPlayerSpawnTool SetPlayerSpawnTransform SetPlayerTool SetPlayerTransform
SetPlayerTransformWithPitch SetPlayerVehicle SetPlayerVelocity SetPlayerWalkingSpeed
SetTimeScale SetToolAmmo SetToolAmmoPickupAmount SetToolEnabled SetVehicleEngineHealth
SetVehicleHealth SetVehicleParam Shoot SpawnFire`

Client-only (stop the **server** half when called from server code), 32:
`AddMapMarker AttachCameraTo CopyAnimatorState CreateHaptic DisableMotionBlur
GetCameraTransform HapticIsPlaying LoadHaptic PlayHaptic PlayHapticDirectional
PlaySoundForUser RequestFirstPerson RequestThirdPerson SaveCameraOverrideTransform
SelectedMapMarker SetCameraDof SetCameraFov SetCameraOffsetTransform SetCameraTransform
SetLowHealthBlurThreshold SetPivotClipBody SetPlayerCameraOffsetTransform SetPlayerRigTags
SetSoundLoopUser SetToolAllowedZoom SetToolHandPoseLocalTransform SetToolHaptic SetToolOffset
SetToolTransform SetToolTransformOverride ShakeCamera StopHaptic`

Notes:

- The official API reference tags 75 functions SERVER ONLY (42) or CLIENT ONLY (33). Compared
  2026-11-28 (`tools/fetch_official_docs.py` prints the comparison): every function measured as
  one-sided here carries the matching tag, and no tagged function was measured as callable from
  both halves. The tagged ones this list lacks are internal or were not probed (`untested` in
  `api-index.md`), so the official tag is the answer for those. What the docs do not say is
  what a wrong-side call does (the silent stop above).
- `GetCameraTransform` is the one read function in the list: server code that wants a camera
  must use `GetPlayerCameraTransform(playerId)`.
- These came from calls with no arguments plus a second pass with valid arguments; the two
  agreed. A function whose argument check runs before the side check could be missing.
- All read functions tested (`Get*`, `Is*`, `Has*`, `Find*`, `Query*`, `List*`; 245 of them)
  worked the same in both halves.
- Effects are fine from both halves: `PlaySound`, `PlayLoop`, `SpawnParticle`, `PointLight`,
  `DrawLine`, `DebugLine`, `DebugCross`, `DebugWatch`, `DrawSprite`, `DrawBodyOutline`,
  `DrawShapeOutline` all ran without complaint on server and client. Called on the server they
  also show on joined clients, each call sent over the network (section 4, "Effects called by
  the server").

## 3. Functions that cannot be used at all

- Raise `"<Fn> function is only for internal usage"` (a normal, catchable error), 41 in all,
  among them: `IsRunningOn*` (Steam, PC, consoles), `GetUserName`, `GetClipboardText`,
  `HasInputController`, `IsControllerButtonDown`, `IsAchievementCompleted`, `IsTestingMp`,
  `GetBodyHit`, `GetBodyHitsCount`, `IsBodyHitted`, `WatchBodyHit`, `GetShapeStrength`,
  `SetShapeStrength`, `SaveShape`, `SetRopeSlack`, `DisableCrouch`, `GetPlayerToolRecoil`,
  `GetLayoutActions`, `GetActionByButton`, `GetButtonsByAction`, `GetKeyByAction`,
  `GetDisplayCount`, `GetDisplayName`, `GetDisplayResolution`, `UiGetModsList`, `UiGetModById`,
  `UiIsMenuSyncEnabled`.
- The 23 engine helpers whose names end in `CPP` (`Robot*CPP`, `TornadoBodiesSuctionCPP`,
  `FxEmitSmokeCPP`, `explosionSparksCPP`, ...) raise the same error, but only for a workshop
  (`steam-`) or local (`local-`) mod: the game's own level scripts and `builtin-` / `dlc-` mods may
  call them (read in the code of build 0x6b17ca5e, 2026-12-10; not tried). They are native ports
  of Lua functions that the game's scripts still contain, commented out, with the suffix `LUA`
  (`data/script/robot.lua`, `tornado.lua`, `winddust.lua`, `explosion.lua`): to get the same
  effect in a mod, write the equivalent with the `LUA` version as the model.
- Documented but not present: `AddAnimatorAnimations`, `EnableAnimatorPosAnim`,
  `SetAnimatorTransform2`. Also nil in both halves (2026-11-21), though older community docs
  name them: `InputLastPressedGamepadButton`, `GetPlayerRigTransform`, `SetPlayerZoom`.
- Wrong property names raise errors: `GetProperty` "Unavailable property x",
  `GetEnvironmentProperty` "Unknown environment property x", `GetPostProcessingProperty`,
  `GetPlayerParam` "Unavailable player param".

- Deprecated in the official docs (still present in 2.2.0; avoid in new code):
  `RegisterListenerTo`, `UnregisterListener`, `TriggerEvent` (use `PostEvent` /
  `GetEventCount` / `GetEvent`), `GetPlayerPos` (use `GetPlayerTransform`), and the player-rig
  functions `ClearPlayerRig`, `SetPlayerRigLocationLocalTransform`, `SetPlayerRigTransform`,
  `GetPlayerRigLocationWorldTransform`, `SetPlayerRigTags`, `GetPlayerRigHasTag`,
  `GetPlayerRigTagValue`.

`api-index.md` marks each function.

## 4. Registry, `shared`, and what reaches whom

Measured by writing on one side and reading on the others (H-server = host's server half,
H-client = host's client half, Remote = the joined client's game):

| Written by | How | H-server | H-client | Remote |
|---|---|---|---|---|
| H-server | `SetString("level.x", v)` | yes | yes | **no** |
| H-server | `SetString("level.x", v, true)` | yes | yes | yes |
| H-server | `SetString("savegame.mod.x", v)` | yes | yes | no |
| H-client | `SetString("level.x", v)` | yes | yes | no |
| H-client | `SetString("level.x", v, true)` | yes | yes | yes |
| Remote | `SetString("level.x", v)` or with `true` | **no** | no | yes (itself only) |
| H-server | `shared.x = v` (nested tables too) | yes | yes | yes |
| any client | `shared.x = v` | **no** | only that client | only that client |

So: the host's two halves share one registry (single-player testing hides every sync bug,
because there the "client" always sees the server's keys). A joined client gets only keys
written with the sync flag, and can send nothing back through the registry or `shared`; it has
to use `ServerCall`. `SetString("game.x", v)` on an unknown `game.` key works on every side
(local to that game).

`shared` is **per script**: each script file has its own table. The bridge's `shared` is not
a mod's `shared`, so a mod's shared state cannot be read from outside; mirror it to the
registry. Within a script, nested writes (`shared.t.n = shared.t.n + 1`, `shared.t.list[1] =
"x"`) take effect at once and reach host client and joined client. Every change is sent to
every client (official tutorial, part 4): keep `shared` small and change it no more often
than needed; a value that changes every frame belongs in a client computation, not in
`shared`.

**Key names are stored in lower case** (measured 2026-11-28, 2.2.0, multiplayer test server):
after `SetInt("level.mcpCaseTest", 7)`, both `GetInt("level.mcpCaseTest")` and
`GetInt("level.mcpcasetest")` gave 7, and `ListKeys("level")` listed `mcpcasetest`. Code that
compares `ListKeys` results with a mixed-case name will not find it. The official API says
node names may contain only a to z, digits, `.`, `-` and `_`, and that `options` and
`savegame` are write-protected for mods except each mod's own `savegame.mod` (not measured
here).

**Writing the same value again does nothing, the sync flag included** (measured 2026-12-10,
2.3.0, multiplayer test, playground; the engine's code, build 0x6b17ca5e, skips a write that
leaves the stored text unchanged). On the host's server half, `SetString("level.x", "v")` and
then `SetString("level.x", "v", true)` left the joined client without `level.x`, while a key
written once with `true` arrived. Changing the value with `true` (to `"w"`) then reached the
client. So the first write of a key that clients need must already pass `true`.

**Values are stored as text** (measured the same day): `GetBool` is true only for the text "1",
so `SetString("level.x", "true")` reads back as false. `SetFloat("level.x", 0.1)` stores
"0.1000000015": the float printed with 10 decimals, with the trailing zeros cut.

**`session.mod.x` is stored without the dot after the mod id** (measured the same day). The
engine adds the mod's id to a mod's `savegame.mod.*` and `session.mod.*` keys, but for
`session.mod` it cuts one character too many, so `session.mod.x` becomes `session.mod.<mod
id>x`. The bridge's `SetInt("session.mod.mcpdot", 5)` read back 5 under the same name, but
`ListKeys("session.mod.")` (the trailing dot names the mod's own `session.mod.<mod id>` node)
listed only `mcpdot2`, which had been written as `session.mod..mcpdot2`. A mod reading its own
keys by name notices nothing; listing them, or another mod or tool reading them, does. Two dots
(`session.mod..x`) give the dotted name.

**`ListKeys("session.mod")` (no trailing dot) closes the game** (measured 2026-12-13, 2.3.0,
multiplayer test host, twice): the host window exited with nothing in its log. Name the mod's own
node as `session.mod.` instead.

*Observed:* a one-frame registry pulse set in one script's `update` can be missed by another
script that reads the registry less often; such readers must latch the value.

`SetEnvironmentProperty` called by the server changes the weather on joined clients too
(checked by screenshot of the client window).

`ServerCall("server.fn", ...)` from a client and `ClientCall(playerId, "client.fn", ...)` from
the server both ran. The function must be defined in the same script file.

From the official tutorial (parts 5 and 6; not measured here): a `ServerCall` returns
nothing and does not wait; it may run on the server several frames later, but **calls from
one client run in the order they were sent**. Arguments of both calls are sent over the
network and rebuilt on the other side, so pass few and small ones.

### ServerCall, ClientCall and who is calling (measured 2026-11-22, 2.2.0, multiplayer test)

Probe: `playground/script/probenet.lua` (spawned at runtime), host = player 1, joined
client = player 2.

- **`ServerCall` carries no caller identity.** `server.f(...)` received exactly the arguments
  sent (`select("#", ...)` = 2 for two arguments), nothing appended. The pattern in
  `script_defs.lua` and the game's own scripts passes `GetLocalPlayer()` as an ordinary
  argument, and **a client can pass any id**: player 2 calling with id 1 arrived as `1 |
  spoofed`, indistinguishable from the host's own call. The engine has no function to ask
  who sent a call (none among its strings either).
- **A script can only call its own server half.** `ServerCall("server.f")` from another
  script (the bridge, on the joined client) delivered nothing: no error to Lua (`pcall`
  returned true) and nothing in either log, only red text on that client's screen:
  "Function server.f not recognized. Function name must be passed as a string literal." So
  function names are matched against the calling script's own functions, written as string
  literals. A mod's server functions are reachable only from that mod's own client code,
  whose files the multiplayer mod check compares (section 10); tampering means changing the
  game or its memory, not just a file.
- `ClientCall(id, ...)` reached only that player (`ClientCall(2, ...)`: the joined client got
  it, the host's client half did not); `ClientCall(0, ...)` reached every player, host
  included. The engine refuses `ClientCall` in `init` ("ClientCall in not allowed in script
  init", an engine string) and `ServerCall` from a `<screen>` script.
- **`IsPlayerHost(id)`** answered correctly on the server and on the joined client
  (`IsPlayerHost(1)` true, `(2)` false). On the server it checks only the id it is given, so
  `function server.f(p) if not IsPlayerHost(p) then return end ... end` trusts the caller.
  Of 39 Workshop mods (2026-11-22) that call `IsPlayerHost`, 36 server handlers do exactly
  that; the game's own Multiplayer Classics checks nothing in `server.hudPlayPressed` (starts
  the match) or `server.setTime`.
- **Ways to know the caller that hold up:**
  - **Host-only actions through the registry:** a key the host's client half writes
    (not synced) is read by its server half at once; a key written on a joined client never
    reaches the server (measured: `level.probenet.hostcmd` arrived, `level.probenet.clientcmd`
    did not). So a host's own UI can command its server half with a plain `SetString` and
    the server reads it in `server.tick`; nobody else can write that key.
  - **Per-player tokens:** the server makes a random token per player on their first tick
    (`PlayersAdded`), keeps it in a server-half table and sends it with
    `ClientCall(p, "client.setToken", token)` to that player only; the client passes it in
    every `ServerCall`, and the server compares it with its table for the claimed id. Two
    Workshop mods (an admin tool, a permissions manager) do this. Never put the tokens in
    `shared` or a synced registry key (every client sees those), seed `math.random`
    unpredictably, and do not `DebugPrint` them.
  - **Engine-attributed input:** `InputPressed(action, p)`, `GetPlayerInteractBody(p)`,
    `GetPlayerTool(p)` read on the server are the engine's own view of player p; driving an
    action from them (a terminal opened by `interact`) needs no claimed id at all. (Inferred:
    a client cannot send input for another player; not tested.)
  - Validate every request anyway: is the player alive, near the thing, allowed it.
- `shared` is visible to every client: keep per-player secrets and hidden game state in
  server-half globals and send each player only their part with a targeted `ClientCall`.

### Effects called by the server reach every client, call by call

- The server half's `SpawnParticle` (with `Particle*` settings), `PointLight` and `DrawLine`
  showed on the joined client (a green particle cloud, a light on the floor, a magenta line).
  Server-side `LoadSound`/`PlaySound` reach clients too (the bridge relies on that, section 9).
  So each such call made on the server is sent to every client.
- How many bytes that costs could not be measured: Windows' per-process I/O counters of both
  test windows stayed the same (about 63 KB/s of reads, no writes) with the server spawning 50
  particles, a light and a line every tick as without; the game's network traffic does not
  show there (probably carried by Steam's networking). What follows is reasoned from the
  replication above, not measured in bytes.
- **Measured later in the traffic** (dedicated-server project, 2026-12-04, 2.2.0, test exe, playground, one client; from the traffic, reported): drawing calls made in the server half
  (`DrawSprite`, `PointLight`, `DrawLine`, `DebugLine`, `DebugCross`, `DrawShapeOutline`,
  highlights and the like) are sent every frame for as long as they are called. Draw in the
  client half when the client knows what to draw.

### Registry switches the game reads (measured 2026-11-21, 2.2.0, multiplayer test host)

Set with `SetBool(key, true)` from the host's client half; "per frame" means the game resets
the key, so a script must set it every tick (a probe did: `playground/script/probeswitches.lua`).

Why (read in the code of build 0x6b17ca5e, 2.3.0, 2026-12-10): at the start of every frame,
before any script callback of that frame (and in every game state but the two loading ones),
the engine writes about 50 `game.*` keys on each machine, never synced. It reads
`game.disablepause` and `game.disablemap`, applies a true one for that frame and sets the key
back to false. It also sets `game.player.hit`, `game.inputreplay.active`, `game.poser.active`
and `game.disablemotionblur` to false, and rewrites among others `game.version`,
`game.paused`, `game.cursor.enabled`, `game.state`, `game.thirdperson`,
`game.network.active`, `game.levelid`, `game.levelpath`, `game.mapId`, `game.map.enabled`,
`game.map.fade`, `game.brokenvoxels`, `game.player.character`, `game.input.curdevice` and
every input binding (`game.input.<action>`, `.icon`). A script's write to one of these keys
lasts until the next frame starts.

`game.player.hit` turns true only when the engine's damage function hurts the machine's own
player by more than 0, and that function runs only on the host. So it reports hits to the host's
own player, and a server script cannot use it for other players. Use the `playerhurt` event or
compare `GetPlayerHealth` per player instead. Read in the code (2026-12-10, 2.3.0) and measured
in the multiplayer test with `playground/script/probehit.lua`: `ApplyPlayerDamage(1, 0.1)` made
the key true at once in the same server call and for the rest of that frame (two server updates,
one host client tick); `ApplyPlayerDamage(2, ...)` left the host's key false, and on the joined
client the key stayed false in 4 of 5 hits (0.05 and 0.1). In one hit, the first after a second
copy of the probe was spawned, the client's probe saw it true for one tick: not explained (the
client's hurt handler writes no registry key). Also from that code: `game.test.enabled` is true only in
the multiplayer test's executable (the normal game has no such key), and `game.workshop` is the
integer 1 in both.

| Key | Kind | Effect measured |
|---|---|---|
| `game.disablepause` | per frame | `esc` opened no pause menu (`game.paused` stayed false); without it, the menu opened |
| `game.disablemap` | per frame | the map key (`tab`) opened no map (`game.map.enabled` false); without it, the map opened |
| `hud.hide` | per frame | hides the game's own HUD (player badge, "F6: Info", tool name) and also an **open pause menu** and its blur (the game stays paused; the menu returns when the key is no longer set). Mods' own `client.draw` UI stays |
| `hud.disable` | per frame | hides the same HUD parts, but the pause menu still showed |
| `game.disableinteract` | stays set | **no effect in the multiplayer test**: with it set, `GetPlayerInteractShape` still returned an `interact`-tagged box, `game.player.caninteract` stayed 1 and the prompt showed (the game's `spawn.lua` has it commented out: "Not working in MP"). Single-player not checked |
| `hud.aimdot` | | set to true by the game's HUD every frame |
| `game.tool.<id>.ammo.max` | `SetInt` on the host | **sets every player's ammo of that tool to the value** (measured 2026-12-10, 2.3.0: writing 37 for `gun` set players 1 and 2 to 37). The engine's code treats `.ammo.max` like `.ammo` (`SetInt` on the host sets every player's ammo for both), so writing a maximum refills or empties everyone |
| `level.unlimitedammo` | set by `sandbox.lua` | not what refills ammo: with it false (synced), a host's gun set to 10 rounds was back at 9999 after two shots, as with it true. While sandbox is on, `sandbox.lua`'s `server.tick` sets **every tool's ammo to 9999 for every player each tick** (and in multiplayer enables every tool); `level.unlimitedammo` only feeds `main.lua`'s "unlock all tools" |
| `level.sandbox.disabled` | stays set | switches sandbox off **at runtime**: `sandbox.lua` checks it every server tick. Set (synced) in a running level: `level.sandbox` became false and a gun set to 10 rounds stayed at 10 |

**Any game mode switches sandbox off**, content modes included: `sandbox.lua`'s
`isGlobalGameModeEnabled()` returns the mode's `path`, which is `""` for a content mode, and
`""` is true in Lua. With the playground's content mode running, `level.sandbox` was false
though `sandbox.lua` was loaded (2026-11-21). A level that wants sandbox rules in its own
game mode has to do that work itself.

### Read from the engine's code, not verified in game

Read by the dedicated-server project from `teardown_modtest.exe` (build 0x6afda615, 2.2.0) on
2026-12-04. None of this was tried in the game: measure before relying on it.

- `SpawnLayer` takes a 6th argument, a colour (`Vec(r, g, b)`): the `.vox` loader tints the
  file's `$TINT` layer with it, and only looks for that layer when a colour is given. It is
  replicated with the spawn.
- Registry keys the engine reads or writes: `game.player.picking` (the player points at a shape
  within reach), `game.player.cangrab` (that shape can be grabbed),
  `game.tool.shotgun.spread` / `.playerDamage` / `.falloffDamage` / `.falloffStart` (read by
  `Shoot(..., "shotgun")`), `game.fire.maxcount` (clamped to 10 .. 4096), `game.fire.spread`
  (clamped to 1 .. 10).
- `SetVehicleParam` knows two parameters beyond the official ten: `smokeintensity` and
  `brokenthreshold` (order: spring, damping, topspeed, acceleration, strength, antispin,
  antiroll, difflock, steerassist, friction, smokeintensity, brokenthreshold).
  `SetVehicleEngineHealth` (undocumented) sets a separate engine health that is replicated
  with the vehicle parameters. `SetPlayerColor` is replicated with the player state.
- Property names (`GetProperty` / `SetProperty`): bodies `dynamic`, `desc`, `mass`, `transform`,
  `velocity`, `angVelocity`, `active`, `friction`, `frictionMode`, `restitution`,
  `restitutionMode`; joints `type`, `size`, `rotstrength`, `rotspring`, `collide`, `limits`,
  `iklimits`, `sound`, `autodisable`, `slack`, `strength`, `maxstretch`, `color`, `stretch`,
  `restdist`. Which of them can be set was not read.
- A fire starts with a life value of 10 and burns a hole once. Rockets from `Shoot(...,
  "rocket")` fly at 20 m/s.
- The engine's own world sounds always register their volume (what `PlaySound`'s
  `registerVolume` does for a script's sound).
- **`GetLastSound()` shows which engine sounds reach a joined client** (measured 2026-12-10,
  2.3.0, multiplayer test, `playground/script/probesound.lua` logging it every tick on each
  machine): the flashlight click of either player and the break sound of a hole made by a server
  script showed on both machines with the same volume (0.101 and 0.244), as the host sends them;
  a metal box landing showed on both with different volumes (0.105 and 0.116), because each
  machine makes its own impact sound from its own contact. The values are per machine and per
  frame: a client script reacting to a loud noise near it sees the sounds its own machine played.

### Fire (measured 2026-12-09, 2.3.0, multiplayer test host and joined client)

Measured with read-only memory reads of both windows (the fire list, the particles), and read
from the code of build 0x6b17ca5e.

- Defaults: `game.fire.maxcount` 200, `game.fire.spread` 1. A fire lives 10 s (its age grows
  1/60 a tick): a scorch mark at 3 s, a hole at 6 s (host only), new fires nearby from 5 to 7 s,
  at most 2 per fire, on wood or plastic.
- **`ParticleFlags(256)` puts fires out only for smoke particles:** call `ParticleType("smoke")`
  first. Particles of the default type go to a particle system the fire code never reads, so
  they do nothing (checked: 90 of them on a fire, no effect). With the smoke type, each tick a
  particle lies within 0.4 m plus its radius of a fire, the fire ages 0.1 s more and stops
  spreading; 20 particles of radius 0.3 put out a small cube's fires in about 0.6 s.
- **Putting a fire out is per machine and nothing is sent:** particles from a server script
  reach every client, so they act everywhere; particles from a client script act only on that
  machine; the extinguisher tool sprays on every machine for the player using it (the host runs
  a client player's tool too: same particle count, other places, up to 1.1 m apart on average),
  so copies go out at different times (up to 3.5 s apart measured). A fire the host's own checks
  remove early can keep burning on clients for its full life. New fires and holes do reach
  clients.
- **A fire goes out when its shape has no voxel within 0.5 m of it**, checked on each machine
  for its own copy. A hole that leaves the nearest voxel at about 0.5 m can put out the host's
  copy and not the client's (measured: 0.5000004 m did; the client's copy of the fire's point
  is a few 1e-5 m off). A gameplay rule that depends on a fire being gone should ask the host.
- **Fire damage is computed by the host only**, from the host's own fires, for every player:
  `min(2 - d, 1) × 0.2` health a second, d the distance from the player's position + 0.8 m up
  to the closest fire (0.2 a second within 1 m, nothing beyond 2 m; read, and 0.19 to 0.2
  measured). A fire that only a client still has never hurts anyone.

### Engine events (`GetEventCount` / `GetEvent`)

Measured 2026-11-21 (2.2.0, multiplayer test, MCP Playground) with a script that reads every
event each tick in both halves (`playground/script/probeevents.lua`, triggers in
`tools/probe/events_trigger.lua`). The engine's own list of event types (strings in
teardown.exe, next to each other): `playerhurt`, `playerhit`, `playerdied`, `explosion`,
`projectilehit`, `memberadded`, `memberremoved`, `netsessionjoinblocked`, `netsessionended`,
`connectiontimeout`, `jipavailabilitychanged`, `custom`.

| Event | Arguments of `GetEvent(name, i)` | Seen by |
|---|---|---|
| `playerhurt` | victim id, health before, health after, attacker id, hit point, impulse. From `ApplyPlayerDamage(2, 0.2, "x", 1)`: `2, 1, 0.8, 1, (0,0,0), (0,0,0)`; from a `Shoot` bullet fired as player 1 into player 2: `2, 0.8, 0.6, 1, <hit point>, (0, 0, -400)` | host server, host client **and the joined client** |
| `playerdied` | victim id, attacker id, then `2, 1` (for 2 damage at health 1: probably damage and health before), cause string, two vectors (zero here). `ApplyPlayerDamage(2, 2.0, "mcpprobe", 1)` gave `2, 1, 2, 1, "mcpprobe", (0,0,0), (0,0,0)`, after a `playerhurt` in the same tick. **`SetPlayerHealth(0, p)` posts no `playerdied`** (and no `playerhurt`) | host server, host client, joined client |
| `explosion` | position, size. `Explosion`, a broken `explosive` shape (size 1), a `bomb` (size 1), a `Shoot(..., "rocket")` hitting the ground (size 1.5) | host server and host client; **not the joined client** (whose `handleCommand` does get `explosion`, section 1) |
| custom (`PostEvent(name, ...)`) | the values passed, types kept (`7, "seven", true`) | posted by the server: host server and host client; **not the joined client** |

- The official API (Events category) documents four engine events, with an availability column
  that matches the table above: `playerhurt` and `playerdied` "Server and Client",
  `explosion` "Server only" (we saw it in the host's client half too, which runs on the
  server's machine), and `projectilehit` (shape, point, direction; "Server only"), which a
  `Shoot` bullet into a player did not trigger here.
- **`Explosion(pos, size, playerId)` credits that player:** with id 2, the host's `playerhurt`
  carried attacker 2 (measured 2026-12-03, 2.2.0: `1, 1, 0.336, 2, ...`). The `explosion`
  event itself still has only position and size, so script-health enemies that work out their
  own damage do not learn who caused it (authoring.md section 18).
- **An event can be read in the frame after it was posted, and only in that frame** (measured
  2026-12-10, 2.3.0, multiplayer test host, `playground/script/probeeventframe.lua`). The
  engine keeps two event buffers and swaps them once per frame, before the scripts run (its
  code, build 0x6b17ca5e). The probe posted `PostEvent("mcpself", 1)` in its tick 138:
  `GetEventCount` gave 0 right after, 1 in tick 139 and nothing in tick 140.
  `ApplyPlayerDamage` followed at once by `GetEventCount("playerhurt")` gave 0, and the probe
  saw that `playerhurt` in its next tick. Both halves of the host see every event (2026-11-21).
  This corrects the earlier note, "readable in the tick it happened in". A script that does not
  read events every frame misses some.
- A `Shoot` bullet hitting a player gave `playerhurt` only: no `playerhit` or `projectilehit`.
  `playerhit`, `projectilehit` and the network events were not triggered here.
- **`memberadded` / `memberremoved`** (measured 2026-12-13, 2.3.0, multiplayer test host): a
  join posted `memberadded` with one string, the member's name (`"Client1"`), before that member
  was in `GetAllPlayers`; closing the client's window posted `memberremoved` with
  `"Client1", 2, ""` (name, an integer, an empty string). Seen on the host's server half.
- The game's own scripts post more events of their own with `PostEvent` (`matchended`,
  `roundactive`, `teamsupdated`, `cashupdated`, `mapmarker_selected`): those are script
  conventions, not engine events.

## 5. Entities and handles

- Entities created by the server have the same handle number on every machine (a body spawned
  by the server was 6421 on host server, host client and the remote client). Tags set by the
  server are visible on clients.
- Client code cannot change server-created entities. `SetTag`, `SetDescription`,
  `SetBodyTransform`, `SetBodyDynamic`, `SetBodyVelocity`, `SetBodyAngularVelocity`,
  `SetBodyActive`, `ApplyBodyImpulse`, `SetShapeLocalTransform`, `SetShapeEmissiveScale`,
  `SetShapeDensity`, `SetShapeCollisionFilter`, `DrawShapeBox`, `CreateShape`,
  `SetLightEnabled`, `SetLightIntensity` all raised `invalid attempt to access server authored
  entity from client script`. This is a normal error and does not stop the script.
- **Except in `client.render`: there a client may call `SetBodyTransform` and
  `SetShapeLocalTransform` on server entities, as a drawing override** (measured 2026-12-03,
  2.2.0, multiplayer test, host and joined client; the built-in Capture the Flag holds its flags
  on their bases this way). A static server body moved every `client.render` was drawn at the
  new place in both windows, each at its own phase; `GetBodyTransform` inside `render` returned
  the new place, in `client.tick` and on the server the real one. Nothing is sent. The same
  calls from `client.tick`, `update` and `draw`, and `SetTag` from `render`, raised the error.
  (`SetShapeLocalTransform` was accepted without error; its picture was not told apart from the
  body's.) Not tested: dynamic bodies, how long an override lasts when a frame skips it, other
  setters. The way to animate server bodies smoothly without per-tick server calls.
- Client code can `Spawn`. The handles are **negative** (-593), the entity exists only on that
  machine, and that client can `Delete` it. A body spawned by the host's client half is
  findable from the host's server half (same process); one spawned on the remote client is not.
- **So the host's server half lists the host's own client-side entities** (measured by the
  Mors Longa project, 2026-11-26, 2.2.0, multiplayer test, Villa Gordon; confirmed here
  2026-11-27 in the MCP Playground): in an untouched level `FindBodies("", true)` on the
  server returned about 50 negative-handle bodies (`FindShapes` 64 shapes), the character
  models of both players (each game has its own copy of every player's model, about 25
  bodies each) and the held tool. `QueryAabbShapes` over the whole level returned none of
  them. Server code that loops over `Find*("", true)` (a world shift, a cleanup) therefore
  also moves or deletes the host's local entities: **skip handles below 0**.
- A server `SetBodyTransform` or `Delete` on a negative handle acts on the host's local
  entity only; the joined client's entity with the same number was untouched. Negative
  numbers match between machines only by chance (the same up to -516 in that test, different
  after it). A deleted player-model body crashed neither game in the next minute; a moved one
  was put back by the game's animation the next frame.
- **Non-global `Find*` calls in a `#version 2` script are scoped to the script's own
  prefab**, as in version 1 (Mors Longa project, 2026-11-26; probe
  `playground/script/probefindscope.lua`): a `<script>` spawned with two bodies, two shapes and
  a joint nested under it read `FindJoints()` 1 (level: 459), `FindBodies("")` 2 (1136),
  `FindShapes("")` 2, `FindShapes("tag")` 2 of the level's 3. A global mod's script (the
  bridge) gets 0 from the same calls. Pass `true` as the last argument to search the level.
- **`FindEntities("", true)` finds nothing.** A global search with neither a tag nor a type
  should walk every type's list, but the engine stops after as many types as there are
  entities of type 0 ("unknown"), and there are none (read in the code of build 0x6b17ca5e).
  Measured 2026-12-10 (2.3.0, multiplayer test host, playground): `FindEntities("", true)`
  returned 0 entities and `FindEntities("", true, "unknown")` 0, against 41 for `"body"`, 56
  for `"shape"` and 15 for `"script"`. With a tag (`FindEntities("mcpmerge", true)`, 1) or a
  type it works. To list everything, loop over the type names.
- `Spawn(xml, transform)` accepts an XML string as well as a prefab path and returns every
  created handle (body, shapes, scripts).
- `MakeHole` on empty air returns 0.
- **`GetBodyClosestPoint(body, origin)` ignores the query filters** (2026-11-21): it hit a
  static body after `QueryRequire("dynamic")`, after `QueryRejectShape` of its own shape and
  after `QueryRejectBody` of itself, as with no filter (`tools/probe/functions_docs.lua`).
  The Unofficial TD Docs' "respects QueryRequire" did not hold for `"dynamic"`.
- **A collision layer takes a whole class of shapes out of a query** (measured 2026-12-03,
  2.2.0): after `SetShapeCollisionFilter(shape, 4, 255)` a plain `QueryRaycast` still hit the
  shape; with `QueryCollisionMask(255 - 4)` before it, it did not (also together with
  `QueryRequire("physical")`). One call instead of a `QueryRejectBody` per corpse or prop
  before every ray. (`QueryRejectBodies(list)` takes a list, too.)
- **A query filter lasts for one query, inside one callback** (measured 2026-12-10, 2.3.0,
  multiplayer test host, `playground/script/probeapiopen.lua`): a ray down onto static
  ground missed after `QueryRequire("dynamic")`, and the next ray, with no new call, hit. A
  `QueryRequire("dynamic")` made at the end of `server.tick` did not apply to a ray in the
  following `server.update`, nor one made in `update` to a ray in `postUpdate`. The engine
  resets the filter after every query function and at the start of every callback (its code,
  build 0x6b17ca5e). So call `QueryRequire` / `QueryReject*` right before each query. A
  missed `QueryRaycast` returns `maxDist` as its distance.
- **`QueryRaycast` does not normalize its direction** (measured 2026-12-11, 2.3.0, multiplayer
  test host; the official entry asks for unit length): with a wall 5 m away and `maxDist` 10,
  `Vec(1, 0, 0)` hit at 5.00 and `Vec(2, 0, 0)` missed. `VecNormalize` the direction first.
- **`QueryPath` to a target that cannot be reached is "busy" for a long time: always pass
  `maxDist`** (measured 2026-12-11, 2.3.0, multiplayer test host, a flat level of 200 x 200 m,
  start 12 m from the middle of a sealed 4 m room, `targetRadius` 0.5): "fail" after 42 to 50
  updates with `maxDist` 20, after 1,010 to 1,122 updates (17 to 19 s) with 100. Without
  `maxDist` (default radius) one timed run took 6,649 updates (111 s). The search ends only when
  all ground it can reach is used up (read in the engine's code), so a larger level should take
  longer still (not measured). `GetPathLength()` read 0 after each of these fails, although the official entry
  says the path so far can still be read.
- `GetVehicleParams(v)` returned exactly `acceleration`, `antiroll`, `antispin`, `damping`,
  `difflock`, `friction`, `spring`, `steerassist`, `strength`, `topspeed` (2026-11-21).
- **`GetVehicleDriverPos(v)` returns two vectors**, both in the vehicle's frame (the official
  entry shows one): first the `player` location as placed, then the seat point the engine
  finds below it when the vehicle is created (short rays down onto the vehicle's own shapes,
  0.015 m or more towards the vehicle's +z). Measured 2026-12-09 (2.3.0, build 0x6b17ca5e,
  multiplayer test on villagordon): on all 24 vehicles the first value equals the `player`
  location and the second lies 0.3 to 0.9 m lower, on the seat. Use the second to put
  something where the driver sits.
- **`GetLocationTransform` does not follow the location's body** (measured 2026-12-10, 2.3.0,
  build 0x6b17ca5e, multiplayer test host, the playground buggy spawned at y 0.5): the
  `player` and `exit` locations in the buggy's body, and the `seat` location of its rig, kept
  the world positions they had at the spawn after the buggy settled 0.43 m lower and after
  `SetBodyTransform` moved it 3 m. `GetRigLocationWorldTransform(rig, "seat")` did follow
  (the seated player sat on it to 0.1 mm). For a point on a moving body, convert the location
  into the body's frame while the body is still where it was spawned or loaded, or use
  `GetVehicleDriverPos` with `GetVehicleTransform` for the player point.
- **A rig's locations are found by their tag, not by their `name` attribute** (measured
  2026-12-11, 2.3.0, multiplayer test host, spawned rigs, `GetRigLocationLocalTransform(rig,
  "p")`): nothing for `<location name="p">`, alone or in a rig inside a body or a vehicle; the
  transform for `<location tags="p">`, with or without the name. The game's own vehicles give
  their rig locations both, with the same word. Do the same.
- **The rig getters return no value, not nil, when the rig or the location is missing** (same
  test): `GetRigWorldTransform`, `GetRigLocationWorldTransform`, `GetRigLocationLocalTransform`,
  and `GetVehicleLocationWorldTransform` too. `local t = f()` gives nil, but `type(f())` raises
  "bad argument #1 to 'type' (value expected)"; `tostring(f())` and `table.insert(list, f())`
  fail as well. Store the result in a local first.
- `SetPlayerRig(rig, p)` does not read back: `GetPlayerRig(p)` was 0 right after the call and in
  a later call (same test). The game's own scripts call it every frame; how long one call lasts
  was not measured.
- **Leaving a vehicle** (`SetPlayerVehicle(0, p)` or the interact key; measured 2026-12-10,
  same test): the player goes to the vehicle's `exit` location when no shape lies within
  0.3 m of it, else to the first free spot found beside the vehicle (its -x side first, then
  +x, -z, +z, then above), then drops onto the ground below; its velocity becomes the
  vehicle's with y = 0. Both cases matched the engine's rule (read from its code) to 1.5 mm.
  Seated, the player stands exactly on the seat rig's `seat` location, the eye 1.7 m above
  it. A driver's left key (A) makes `GetVehicleSteering` positive.
- **`DriveVehicle` has to be called in every frame, from `server.tick`, not from
  `server.update`** (measured 2026-12-10, 2.3.0, build 0x6b17ca5e, multiplayer test, a spawned
  vehicle with a light: the engine start switches a vehicle's lights on and its stop off, and
  `IsLightActive` reads that state). The engine of a vehicle without a driver runs only while a
  frame has a `DriveVehicle` call; a frame without one stops it. Called only from a spawned
  script's `server.update`, the engine was on in exactly the frames that had a physics step and
  off in all the others (about half at that frame rate); each restart begins the 0.2 s start
  hold again, so the vehicle hardly moves. Also called from `server.tick`, it stayed on.

### Tags the engine reads (measured 2026-11-21, 2.2.0, multiplayer test, MCP Playground)

Each tag was set in a `Spawn` XML string and compared with an untagged copy
(`tools/probe/tags_a.lua`, `tags_b.lua`, `tags_c.lua`, `tags_interact.lua`). Meanings first
came from the Unofficial TD Docs (`unofficial-docs.md`, section 3).

| Tag | Result |
|---|---|
| `unbreakable` | On the `<body>` or on the `<voxbox>`: `MakeHole(p, 0.4, 0.4, 0.4)` removed nothing from a 1000-voxel wooden box; the untagged copy lost 158 |
| `inherittags` | A tagged dynamic post (`inherittags mcpk=1`) cut through the middle left **3 bodies with `mcpk=1`**; the untagged one (`mcpk=2`) left 1, its pieces had no tags |
| `explosive=1` | Breaking a tagged dynamic bar with `MakeHole` made an explosion at the break (event `explosion`, size 1); the untagged bar just broke |
| `bomb=2 bombstrength=1` | On a static shape: about 2 s later an explosion of size 1 at the shape's origin, and the shape was gone (handle invalid) |
| `bounded` | A dynamic box thrown at 15 m/s through the level boundary stopped at x = 99.0 (boundary at 100); the untagged one flew out to x = 128 and froze at y -20.5 (the freeze depth, "Destruction and debris") |
| `nonav` | `QueryPath` over 10 m across a 6 m wide, 3 m high wall: 9.2 m through a `nonav` wall (planned straight through it), 12.1 m around an untagged one |
| `interact=Probe` | Host facing the tagged box from 1.5 m: `GetPlayerInteractShape` / `GetPlayerInteractBody` returned it and `game.player.caninteract` was 1. Facing an untagged box: 0, 0 and 0 |
| `customhealth` | `SetVehicleHealth(v, 0.3)` changed `GetVehicleHealth` to 0.3 at once on a tagged `<vehicle>`; on an untagged one it stayed 1 |
| `nomerge` | No visible effect: two touching voxboxes in one body stayed 2 shapes (125 voxels each) with and without it, both from `Spawn` and from the level XML at load (single-player). Whether it matters for overlapping `<vox>` shapes was not checked |

Round 2 (2026-11-21, 2.2.0, single-player, MCP Playground; `tools/probe/tags2_a.lua`,
`tags2_b.lua`, with `playground/script/probedrive.lua` driving every vehicle tagged
`mcpdrive` at full throttle and `probeevents.lua` logging explosions). Vehicles were small
metal cars spawned from XML:

| Tag | Result |
|---|---|
| `passive` (vehicle) | under `DriveVehicle(v, 1, 0, false)` every tick it reached **3.2 km/h**; the untagged car 60 km/h |
| `nodrive` (vehicle) | `SetPlayerVehicle(v, 1)` did **not** seat the player (`GetPlayerVehicle` stayed 0); the same call on an untagged car did |
| `brokenthreshold=0.95` (vehicle) | the same `MakeHole` left it at health **0.78**, the untagged car at 0.98. Both fit health = (f - t) / (1 - t) with f = remaining voxel fraction (about 0.989 here) and t the threshold, if the default t is 0.5 (inferred from two numbers, not measured further) |
| `noroll` (vehicle) | **no effect seen**: spun at 9 rad/s neither car rolled over; spawned lying on its side, the tagged car fell upside down like the untagged one, also while driven |
| `impactexplode` (body, with an `explosive=1` shape) | dropped from 6 m it exploded on landing (event `explosion`, size 1); a body with only the `explosive` shape landed intact |
| `booster=5` (shape on a dynamic box) | the box moved about 5 m on its own and the tag was gone within 9 s (the site: the value rises 1 per second and the tag is removed at 10) |
| `invisible` (shape) | not drawn at all (no shadow either, screenshot), but solid: all its voxels, and raycasts hit it |
| `night` (light) | with `SetEnvironmentProperty("nightlight", false)` the tagged light was off **from the next tick** (`IsLightActive` false) while an untagged one stayed on; in the same tick it still read as active |
| `smoke` (shape) | no smoke column seen from a resting box (screenshot); the game sets it on pipe bombs, which may need to be lit or thrown |

### Spawn and prefabs

- **Only the first root element of a prefab or XML string spawns:** a `<prefab>` with three
  root groups spawned the first one only.
- **A `<group>` directly under a `<prefab>` root loses its `pos` and `rot`** when spawned (a
  prefab's group at y = 5 still lands at the transform; 2026-12-10, one with `pos="7 2 3"
  rot="0 90 0"` spawned at (5, 0.3, -6) put its body, own `pos` 0 0.5 0, at (5, 0.8, -6)
  unrotated). Put an offset or a turn on an inner group, or into the transform. **A group that
  is itself the root keeps both** (corrected 2026-12-11, 2.3.0, multiplayer test host): the
  XML string `<group pos="7 2 3" rot="0 90 0"><body pos="0 0.5 0">...` put its body 7, 2.5, 3
  from the transform, turned 90 degrees; the same group inside `<prefab>` put it at 0, 0.5, 0,
  not turned. Kept in 7 of 7 variants without `<prefab>` (static and dynamic bodies, with and
  without a name, one or two bodies).
- **Joints and ropes attach only to shapes from the same `Spawn` call**, unless the fourth
  argument (`jointExisting`) is true, which lets them attach to shapes already in the scene. A
  prefab split over several `Spawn` calls loses the attachments across the split.
- **`Spawn` makes every body dynamic unless `allowStatic` (third argument) is true**
  (measured 2026-11-22, 2.2.0, multiplayer test host): a plain `<body>`, `<body
  dynamic="false">`, a `<body>` inside a `<group>` and a bare `<voxbox>` all spawned with
  `IsBodyDynamic` true, in the air and resting on the ground; housings meant to stay put fell
  over. With `allowStatic` true a plain `<body>` stayed static.
- `Spawn("builtin-<id>:path.xml", t)` spawns a built-in mod's prefab from any mod's script; an
  inline `<instance file="builtin-...">` inside an XML string spawns nothing.
- **Other mods' prefabs in multiplayer** (measured 2026-11-28, 2.2.0, multiplayer test,
  server half): `Spawn("<id>:path.xml", t)` for a mod outside the session raises a catchable
  error, `Spawn('<path>') blocked in multiplayer: mod '<id>' is not listed in mods.available.`,
  whether the mod is installed (a Workshop mod on disk) or not. `mods.available` in a session
  holds only the built-in mods plus the mods loaded for it (authoring.md section 15). A
  built-in mod's prefab (`builtin-drivetosurvive:prefab/designer_lamp.xml`, 6 entities) spawned
  though that mod was not active. `Spawn("MOD/<missing>.xml")` raised nothing and returned an
  empty table.
- **A mod in the session spawns by its id** (Mors Longa project, 2026-11-29): from the bridge,
  `Spawn("local-mors-longa-revival:items/Loots/gun-akm.xml", t)` spawned that mod's prefab, the
  way to test another mod's prefabs with `spawn` / `run_lua`. An absolute path is refused in
  multiplayer with the same error, the drive letter taken as the mod id
  (`mod 'C' is not listed in mods.available`).
- **Level XML cannot use another mod's files by id** (measured 2026-12-03, 2.2.0, multiplayer
  test): `<vox file="<mod id>:path">` logged `File not found data/vox/<mod id>:path` and
  `<instance file="<mod id>:path">` logged `Could not find prefab: data/prefab/<mod id>:path`,
  for a built-in mod, a Workshop mod outside the session and the running local mod itself;
  `<instance file="MOD/x.xml">` worked. Not a matter of the mod being enabled: with the other
  mod loaded for the session and `mods.available.<id>.active` true, `<instance>` and `<vox>` by
  id still failed, in the level XML and in a `Spawn` XML string, while `Spawn("<id>:path.xml")`
  of the same file worked. (Enabled matters for that `Spawn`: above.) A large published co-op
  mod's developer reports that `<instance>` with an id did work for them (and `<vox>` did not),
  so a published Workshop mod may behave differently: test it there.
- **What `Spawn` costs the frame** (measured 2026-12-03, 2.2.0, multiplayer test host, the time
  between two log lines written before and after the call, four rounds):

  | Spawned | first time | later |
  |---|---|---|
  | character prefab (`player/player_sven_lagom.xml`, 55 entities) | 44 ms | 3 to 6 ms |
  | built-in robot (`robotshowcase` `mech-basic.xml`, 24 entities) | 26 ms | 1.5 to 2.7 ms |
  | `<script>` of 38 bytes | 9 ms | 1.1 to 1.7 ms |
  | `<script>` of 734 KB (8000 small functions) | 76 ms | **50 to 65 ms every time** |
  | 10³ voxbox body | 0.8 ms | 0.5 to 1 ms |

  So assets are cached after the first spawn, scripts are not: **a script's source is loaded
  again for every instance**, about 75 ms per MB. Give things that spawn often a small script,
  and put the big code in one long-lived script that manages them all. A large co-op mod
  measured 130 to 250 ms per enemy that carried its own very large script (reported by its
  developer); this is the likely reason. Spawn ahead in quiet moments (authoring.md section 18).
- `GetRopePointPosition` returns nil in the frame the rope was spawned; shape bounds work.
- **A rope from an XML string** (measured 2026-11-21, 2.2.0, multiplayer test):
  `<rope slack="..." color="r g b"><location pos="a"/><location pos="b"/></rope>`, the two
  locations in the spawn transform's space (or inside a `<body>`, in its space, as the built-in
  cranes do). Spawned with `jointExisting` true and each location just inside a shape, both
  ends attached (`GetJointShapes` gave 2) and the joint's type is `rope`. The rope replicates:
  the joined client found it with `QueryRaycastRope` under the same joint handle. `Delete` on
  the joint handle removes it.
- **Rope sag:** over 9 m, `slack="0"` still sagged 1.0 m at the middle; `slack="-0.3"` (as in
  the built-in truck prefab) 0.11 m, `-1` 0.11 m, `-3` 0.17 m. Over 12 m `slack="0.5"` sagged
  1.75 m. The rope had 32 points at slack 0.5 and fewer when pulled tight (22 at -0.3).
- **`jointExisting` lets a joint pick the wrong pair of shapes.** A hinge on the boundary
  between two bodies of the same `Spawn` joined them when spawned without `jointExisting`.
  With it, and other shapes near the joint (rock behind a static bracket, or an overlapping
  copy), a hinge joined two static shapes (bracket to bracket) and the dynamic body it was meant
  to hold had no joint and fell. Two of four such spawns in a cave lost their hinges this way.
  Pass `jointExisting` only when a joint must reach a shape outside the spawn.
- **Hinges from XML:** `<joint pos="x y z" rot="0 90 0" type="hinge" size="0.15"
  collide="false"/>` as a child of a `<body>`, at a point on the boundary between that body's
  shape and a shape of another body in the same spawn, joins the two (`GetJointOtherShape`
  returns the other one). `DetachJointFromShape(joint, shape)` for each joint lets the body go.
- **`QuatEuler(x, y, z)` applies Y, then Z, then X** (checked numerically).
- Static shapes spawned with `allowStatic = true` and no `<body>` go into the world body
  (`GetShapeBody(s) == GetWorldBody()`); `GetBodyShapes(GetWorldBody())` lists them in
  ascending handle order.
- **Spawn cost follows the shape's (cropped) box of cells, empty air included:** hidden floors
  of 4 to 8 M cells froze the game the most; halving the voxel resolution helped, hollowing a
  model did not; a 1.6 M-cell voxbox and 1600 tiny bush shapes felt instant. Multi-second
  freezes came from a single `Spawn` of a big file. (Measured by feel and `GetFps`.)
- `SetShapeLocalTransform` on a world-body shape costs about 0.28 ms; a pass over ~10 000
  shapes froze the game for 2 to 5 s.
- A changed shape local transform is synced to clients; setting the same value again is not.
- **A client's own static shapes move with the server's world body** (Mors Longa project,
  2026-11-26, multiplayer test): a joined client spawned a `<voxbox size="5 5 5"/>` with
  `allowStatic` (handle -591, body = the world body, handle 1); the server then moved the
  world body 5 cm with `SetBodyTransform(GetWorldBody(), ...)`. On the client its own box,
  the world body and a server static shape all moved by the same 0.05 m. So client-side
  static decoration follows a script that shifts the world by moving the world body.

### Deleting things

Tested on host and joined client in the multiplayer test; none of these crashed:

- deleting a shape a rope, hinge or ball joint is attached to: the joint stays and
  `GetJointShapes` loses that shape (also for a joint attached with `jointExisting`);
- deleting a body whose shape holds a joint (the joint is left with no shapes), then the joint;
- deleting a vehicle's shapes, its joints a frame later, then the vehicle, also next to the
  joined client's player;
- moving 400 bodies 200 m with `SetBodyTransform` and deleting their shapes in the same frame
  or the next; the same with 300 world-body shapes moved by `SetShapeLocalTransform`;
- deleting script entities spawned with a prefab (6 and 4 at once);
- `Delete` on an invalid or already deleted handle.

Two deletions crash: a script deleting its own entity, and deleting a body (or its vehicle) in
the same physics step after server code called `Constrain*` on it (both in section 1). The
engine frees the entity during the `Delete` call (its code, build 0x6b17ca5e), so a script
that deletes its own entity is freed while it runs.

Measured 2026-12-10 (2.3.0, multiplayer test host, `playground/script/probeapiopen.lua`):
- **`Delete` on a vehicle's body deletes the whole vehicle**: after `Delete(GetVehicleBody(v))`
  the vehicle handle was invalid in the same tick. The engine's code goes from a body up to
  the vehicle it belongs to, or else to an animator above it, and deletes that.
- After deleting one of two bodies a script had spawned, its own `FindBodies(tag)` returned 1
  at once and in the next tick, and the deleted handle was invalid at once.

### Shape editing (measured 2026-11-20, 2.2.0, local multiplayer test, host and joined client)

- **Brush edits made by the server reach joined clients.** A static body spawned from XML
  (`<voxbox size="120 40 60" material="rock"/>`), then `SetBrush("sphere", 16, 0)` and
  `DrawShapeLine(shape, x0,y0,z0, x1,y1,z1)` in the shape's voxel coordinates: the joined
  client reported the same `GetShapeVoxelCount` right after. Brush material index 0 removes
  voxels; any other index adds that palette entry, or recolours with the `paint` flag.
- Brush `size` is the diameter in voxels and 16 is the maximum: a size-16 sphere line removes a
  round section about 1.6 m across at 0.1 m voxels. Wider cuts need several lines, or
  `DrawShapeBox` with `SetBrush("cube", 1, 0)`.
- `DrawShapeLine` and `DrawShapeBox` clip to the shape: a line starting outside cut only
  inside and did not grow the shape. A brush index without a palette entry draws voxels of
  material `none` (2026-12-11, 2.3.0).
- **`TrimShape` on a shape without voxels leaves a shape of size 0 0 0** (measured 2026-12-11,
  2.3.0, multiplayer test host: all 27 voxels of a 3 x 3 x 3 voxbox erased, then trimmed): the
  handle stays valid and `GetBodyShapes` still lists it. `Delete` it yourself.
- Cost: a 256 × 128 × 256 voxel shape (8.4 M voxels) cut by 80 brush lines and 6 boxes in one
  server call gave no frame over 33 ms (but see the 33 ms dt cap in 11b), and two such shapes
  (13 M voxels) rendered at 70 FPS afterwards.
- `CreateShape(body, transform, "MOD/x.vox")` makes a 1 × 1 × 1 shape with that file's
  palette, so any of its entries can be drawn with `SetBrush`. `ResizeShape(s, 0,0,0,
  127,127,127)` then gave 128³ with a zero offset. One small "palette" .vox holding every
  material you need is enough to build multi-material shapes at runtime.
- **Brush edits never split a shape.** A block cut free on all sides with `DrawShapeBox` stayed
  part of the static shape, hanging in its slot; a `MakeHole` next to it did not split it
  either. `IsShapeDisconnected` reported true on large carved shapes, yet `SplitShape(shape,
  false)` then made only a few shapes of 1 to 12 voxels, and `SplitShape(shape, true)` removed
  such residual voxels.
- *Observed* by the skill-test session (2026-11-28, not isolated): right after `MakeHole` in
  the same server call, `GetShapeVoxelCount` of the hit shape returned 0; a later call read 24.
  Read voxel counts after holes in a later tick.
- **`ExtrudeShape` fills only cells inside the shape's grid** (dedicated-server project,
  2026-12-04, 2.2.0, test exe, server call, reported): on a full 10 x 10 x 10 box it showed no
  change; after `ResizeShape` to 10 x 16 x 10, `ExtrudeShape(shape, 5, 9, 5, 0, 1, 0, 2, "exact")`
  made voxel 5, 10, 5 wood (`"material"` did too). `"geometry"` was not settled.
- **`ExtrudeShape(..., "material")` hangs the game on voxels whose palette index has no
  entry** (measured 2026-12-13, 2.3.0, multiplayer test host on Villa Gordon, server
  `update`, two runs): a `CreateShape` shape whose reference was a wood `<voxbox>` (one
  palette entry, index 1), filled with `SetBrush("cube", 1, 200)` and `(..., 201)`, then
  `ExtrudeShape(s, 0, 0, 0, 0, 1, 0, 1, "material")`: the host window stopped responding
  for good and the joining client never got in. The same call with no mode worked (16 voxels
  became 24: only index 200's columns, so no mode selects by palette index), and
  `"material"` on a plain wood voxbox worked. Such voxels read material `none`, colour 0 and
  their index from `GetShapeMaterialAtIndex`. Draw with indices the shape's palette holds, or
  leave the mode out. `"geometry"` on them was not tried.
  Why (read in the game's code 2026-12-13, test exe build 0x6b17ca5e; not measured): the
  `"material"` selection compares only the material of each candidate cell's palette entry
  with the start voxel's. It never checks that the cell is filled or inside the shape, and a
  cell outside reads as index 0, the empty one. When the start voxel's material is `none`,
  like index 0's, every empty cell and every cell outside the shape is selected, so the fill
  spreads outward without end (and each new cell is checked against all taken ones).
  `"geometry"` and no mode both need a filled cell, so they stop at the shape.
- `MergeShape` on one of two touching boxes of a body returned the other shape's handle, as the
  official text says; without a neighbour, its own (same source). Go on with the returned handle.
- `AddSnow` (undocumented) returned false in every try (same source: rain 0, box top, ground, local,
  world and voxel points, also with the environment's snow amount set). No working call is known.

### Materials and .vox files

- **Palette index → material** in a `.vox` file (all 255 entries read back with
  `GetShapeMaterial`): 1-8 glass, 9-24 foliage, 25-40 dirt, 41-56 rock, 57-72 wood,
  **73-104 masonry, 105-120 plaster, 121-136 metal, 137-152 heavymetal, 153-168 plastic,
  169-176 hardmetal, 177-184 hardmasonry, 185-192 ice**, 193-224 none, 225-240 unphysical,
  241-253 none, 254 unphysical, 255 none. (Older tables online with masonry 73-88 and
  hardmetal 153-168 are wrong for 2.2.0.) A MATL chunk's `_emit` shows as the emissive value.
- **Emissive and glass come from MATL chunks** (measured 2026-11-28, 2.2.0, multiplayer test,
  files written by `tools/vox.py`): a palette entry with MATL `_type=_emit`, `_emit=1`,
  `_flux=1` glowed in the dark (it lit nothing around it, as the official guide says). A glass
  entry (index 1-8) was see-through only with MATL `_type=_glass` (`_trans` 0.5 and 1.0 both
  clear); the same colour with palette alpha 128 and no MATL was opaque.
- **`GetShapeMaterialAtIndex` / `GetShapeMaterialAtPosition` return the voxel's palette
  entry: material, r, g, b, a, and the palette index** (measured 2026-12-13, 2.3.0,
  multiplayer test host on Villa Gordon, a probe by the voxel-colours session; tdserver
  18b544d answers the same). A `<voxbox material="wood" color="0.5 0.25 0.75">` reads
  `wood, 0.5, 0.25, 0.75, 1, 1` for every voxel (its single entry is index 1); a voxbox with
  no material reads `none, 1, 1, 1, 1, 1`; an empty voxel reads `"", 0, 0, 0, 0, 0`. A
  `.vox` file's palette **alpha is ignored** (an entry with alpha 128 read a = 1.0); a MATL
  glass entry reads a = 0.5. `color` on a `<vox>` **multiplies** the file's colours
  (`color="0.5 1 1"` halved r: 0.471 read 0.235, g and b unchanged), the material and index
  stay. `CopyShapePalette(from, to)` keeps `to`'s indices and gives them `from`'s entries (a
  plain voxbox, index 1, then read as `from`'s index-1 glass entry). Moving a shape with
  `SetShapeBody` and cutting it with `MakeHole` keep the colours of what is left.
- **`GetShapeMaterialAtPosition` finds the nearest voxel, not the one the place is in**
  (measured 2026-12-23, 2.3.0, multiplayer test, host and client, tdserver's
  `tools/paint_probe.lua`): the voxel whose centre is within 0.1 m. So a ray's hit point can be
  passed as it is, and a place up to 5 cm in front of a face still answers. Unphysical voxels
  (snow, palette index 254) read `""` and 0 unless the third argument is true.
- **Paint keeps the material and changes the palette index** (same source). The game adds hidden
  entries to every palette: up to four steps of each own entry toward black (explosions, tyres),
  toward the spray can's yellow (0.9, 0.7, 0.1) and toward the last `PaintRGBA` colour, the last
  shared by every shape with the same palette. A painted voxel reads such an index with its
  mixed colour, `GetShapePalette` does not list them, and drawing with one of them
  (`SetBrush` with an index just above the shape's own ones) draws that mix. Entries that glow are
  not painted. `Paint` with a probability of 1 gives the same voxels every time.
- **A shape on collision layer 0 is not there for anything** (measured 2026-12-23, 2.3.0,
  multiplayer test, host and client, tdserver's `tools/shape_facts_probe.lua`): after
  `SetShapeCollisionFilter(shape, 0, 255)` rays, `QueryClosestPoint`, `QueryAabbShapes`,
  `MakeHole`, `Shoot`, falling bodies, players and wheels all pass it. A mask of 0 with a layer
  of 1 only switches contacts off; rays and shots still hit it. An argument left out counts as
  0: `SetShapeCollisionFilter(shape, 2)` sets the mask to 0. A wheel is carried only by ground
  whose layer the wheel shape's mask has.
- **What the shape and body tests really test** (same source): `IsShapeTouching` is true up to
  0.14 m between voxel centres (a gap of 4 cm between two shapes), and for a shape with itself.
  `IsShapeVisible` and `IsBodyVisible` see 36.9 degrees to each side of the view, not the 74 of
  the official text, need the middle or a corner of the shape's box to be free, and count
  invisible and `noquery` shapes and the body's other shapes as walls; glass too, unless the
  third argument is true. `GetShapeBounds` and `GetBodyBounds` are 2 cm larger than the shape on every
  side and, while the body moves, cover the way of the last step. `IsShapeDisconnected` is true
  of a shape that was loaded or made in loose pieces until its first break. A handle that is no
  shape gives `GetShapeClosestPoint` no return value at all.
- **`MergeShape` merges only shapes of the same palette** (measured 2026-12-23, tdserver's
  `tools/shape_merge_probe.lua`): touching as above, turned the same way within 2.5 degrees. Another
  colour or material is another palette. Shapes half a voxel off, overlapping by half voxels or
  with smaller voxels are merged all the same.
- `IsTriggerEmpty(trigger, true)` leaves out vehicles and moving bodies under 500 kg (same
  source); small debris counts in neither form (read in the game's code, not measured).
- `GetPlayerEyeTransform` on the server dips when a player lands (0.13 rad
  after a fall of 2 m, most after 8 updates) and kicks up 0.1 rad after a rifle or shotgun
  shot, as the view the tools aim with (measured 2026-12-23, `tools/aim_kick_probe.lua`).
- "unphysical" voxels (225-240) render normally and `GetShapeMaterial` reports them as
  `unphysical`. Whether a player can walk through them was not tested.
- `MakeHole(pos, r0, r1, r2)`: r1 ≤ r0 and r2 ≤ r1, as documented; a soft radius of 0 with a
  medium radius makes nothing. Voxels removed from a 1 m cube at radius 0.4:

  | Material | soft only | soft + medium | all three |
  |---|---|---|---|
  | dirt, plaster, wood, ice, plastic | cut | cut | cut |
  | masonry, metal | — | cut | cut |
  | hardmasonry, hardmetal | — | — | cut |
  | rock, heavymetal | — | — | — |

  `rock` and `heavymetal` are not removed by `MakeHole` at all (radius 1 tested), which makes
  them good for boundaries a player must not dig through; brush edits still cut them.
- Vox file paths: an absolute path fails (`File not found data/vox/C:/...` in the log). `MOD/`
  is the calling script's mod; `MOD/../<other mod folder>/x.vox` reaches another local mod.
- **A scaled `<vox>` makes a body static.** `<body dynamic="true"><vox file="x.vox"
  scale="0.5"/></body>` spawned with `IsBodyDynamic` false and mass 0, with or without
  `allowStatic`, and also as `<vox ... prop="true"/>`; `SetBodyDynamic(b, true)` changed
  nothing. The same file without `scale` spawned dynamic. A body holding a plain voxbox as
  well as the scaled vox was dynamic, with the voxbox's mass only. Use 0.1 m voxels for
  anything physical; scaled models are fine for static bodies (held tools, decoration,
  client-side visuals).
- **A scaled `<vox>` has no collision at all** (measured 2026-12-03, 2.2.0, multiplayer test
  host; a 40 × 40 × 4 masonry platform on a static `<body>` in the level XML, at `scale` 0.5,
  0.9 and 2, against the same file unscaled): it is drawn, but a dropped box and a
  teleported player (host on 0.5, joined client on 2) went through it to the ground; a ray
  with `QueryRequire("physical")` missed it while a plain `QueryRaycast` hit it; `MakeHole`
  removed nothing and a `Shoot` bullet left its voxel count at 6400 (unscaled: 5509 left).
  Its collision filter still reads layer 1, mask 255. So scaled voxels are scenery nobody can
  touch (a horizon ring, held tools); for anything walked on or shot, resample the model to
  0.1 m voxels.
- `.vox` axes: vox (x, y, z-up) becomes Teardown (x, y-up, -z).
- **A `<vox>` without `pos` is centred on its body origin on all three axes**, the height
  included (measured 2026-11-21, 2.2.0, files with only SIZE and XYZI chunks):
  `GetShapeLocalTransform` put the voxel corner (floor(sx / 2), floor(sy / 2), floor(sz / 2))
  of the file's SIZE at the origin (SIZE 7 × 14 × 7: y -0.3; 12 × 25 × 12: y -0.6; 10 × 16 ×
  14: y -0.7). So a model built standing on z = 0 hangs half its height below the body origin,
  and a body spawned at floor level starts half inside the floor (it wedged there, asleep, and
  constraints could not move it). `<vox pos="0 h 0">` with h = floor(sz / 2) × voxel size puts
  the model's bottom at the origin. (An earlier note here, from a vehicle porting project, said
  the origin is the bottom centre; that is wrong for these files.)
- **A named object (`<vox file=... object="x"/>`) is placed differently: bottom centre on the
  origin** (measured 2026-11-28, 2.2.0, multiplayer test host, the same 6 × 6 × 4 model twice,
  in a SIZE + XYZI file and in a file with MagicaVoxel's scene graph written by `tools/vox.py`):

  | `<vox>` | shape bottom, body at y 5 |
  |---|---|
  | plain file, no `pos` / `pos="0 0 0"` | 4.8 (centred) |
  | plain file, `pos="0 1 0"` | 5.8 |
  | scene file, `object="block"`, no `pos` / `pos="0 0 0"` | 5.0 (bottom on the origin) |
  | scene file, no `object` | 4.8 (centred) |

  x and z are centred in every case; `pos` adds to the placement, it does not replace it. The
  object's own transform in the file (`_t`) was 0 0 0 here; a non-zero `_t` was not tested.

- **A polygon `<water>` is drawn for one vertex order only** (measured 2026-12-03, 2.2.0,
  multiplayer test host): vertices (x z) in the order -4 -4, 4 -4, 4 4, -4 4 drew; the
  reverse order drew nothing, though `IsPointInWater` was true in both. Positive
  `sum(x1*z2 - x2*z1)` is the order that draws (the built-in levels use it).

### Voxscript (measured 2026-11-21, 2.2.0, multiplayer test host and joined client)

Probe: `playground/voxscript/probe.lua`, placed twice in the playground's `main.xml`, read with
`tools/lua/voxscript_probe.lua`. Definitions: `<Teardown>/data/voxscript_defs.lua`.

- A voxscript is a plain Lua file without `#version`, with `function init()`; parameters are
  read at file level (`size = GetInt("size", 10)`) and **set from the XML** with a child
  `<parameters size="12" mat="metal"/>` (that instance built a 12³ metal shell, the other the
  10³ default).
- **Each `Vox()` call makes one static shape in the world body**, carrying the `<voxscript>`
  element's `tags`. The shape's corner (voxel 0,0,0) is at the element's `pos`: not centred
  like a `<vox>`.
- **`Vox(x, y, z)` and `Box` coordinates are in voxels** (0.1 m): `Vox(30, 0, 0)` put the
  second shape 3.0 m along x.
- **`Box(x0, y0, z0, x1, y1, z1)` excludes the end:** `Box(0,0,0,10,10,10)` is 10³ voxels;
  `Material(0)` then `Box(2,2,2,8,8,8)` removed 6³ (1000 - 216 = 784 left).
- `Set(x, y, z)` adds one voxel and grows the shape to hold it (4x4x4 became 4x11x4, 65
  voxels).
- `CreateMaterial(type, r, g, b, ...)` gives the voxels that material
  (`GetShapeMaterialAtPosition` read wood, metal, rock).
- Host and joined client had the same shapes, handles and voxel counts.
- **A voxscript can be spawned at runtime:** `Spawn('<voxscript file="MOD/x.lua"
  tags="t"><parameters size="6"/></voxscript>', transform, true)` returned its two shapes at
  once (world body, 208 and 65 voxels) and the joined client had them too. `allowStatic` was
  true; without it not tried.

### Destruction and debris

- A piece cut loose from a body becomes a **new dynamic body** with **no tags** (the tagged
  original keeps the rest; the tag `inherittags` makes pieces keep them, "Tags the engine
  reads"); both report `IsBodyBroken` true. It appears on the next physics
  step, not within the call that cut it. Same handle on joined clients, and a server `Delete`
  removes it there too.
- **A static shape cut in two keeps its older part; the other part leaves as a new dynamic
  body** (measured 2026-12-13, 2.3.0, multiplayer test host, Villa Gordon): a 20 × 1 × 1 wood
  `<voxbox>` spawned with `allowStatic` (onto the world body, or in a static `<body>` of its
  own) and cut at voxel 10 by `MakeHole(pos, 0.15, 0.15, 0.15)` kept 9 voxels on its static
  body; the other 8 became a new shape (the next handle) on a new dynamic body (the handle
  after it), valid for `IsHandleValid` / `GetEntityType` the next frame. Shapes spawned onto
  the world body nearby (2 m away, not touching) kept all their voxels and stayed static.
- Shapes split when they break. The engine tries to keep the largest piece as the original
  shape (same handle) and makes the smaller pieces new shapes, with no guarantee; it removes
  small shapes and bodies by itself to save resources. Shapes and bodies that existed when the
  level started stay for the whole session unless deleted (old official tutorial, part 5; the
  "no guarantee" is theirs). So keep handles of what you placed, and treat debris handles as
  temporary. `IsShapeBroken(shape)` tells whether a shape lost voxels.
- **Handle numbers are not reused within a level** (measured 2026-12-10, 2.3.0, multiplayer
  test host, playground; this corrects a 2026-11-21 note, made on 2.2.0, that a piece broken
  off after many deletions got a lower handle than bodies made earlier). After 20 spawned
  bodies (handles 67 to 106) were deleted, the next spawns got 107 to 112; on the client half,
  whose own entities count down, -534 to -573 were followed by -574 to -579. A piece broken
  off a bar got 119 (its shape) and 120 (its body), above every earlier number. The engine's
  code agrees: a new entity takes the length of the scene's handle table and is appended, and
  deleting one only empties its slot. So within one level "handle greater than the last one"
  finds everything made since. A new level starts the count again.
- **Dynamic bodies below about y = -20 freeze.** Measured 2026-11-21 (2.2.0, multiplayer
  test, a custom level whose own geometry ends at y = -1): a body that falls or is spawned
  below about y -20.1 is put to sleep every step and hangs in mid-air. It stays
  `IsBodyDynamic` true; `SetBodyActive(b, true)` plus a velocity moves it 1 to 5 cm before it
  sleeps again. Boxes dropped from -15 stopped at -20.16 to -20.25 in a row, over a floor
  1.7 m lower that raycasts saw; boxes spawned at -21.3, -25 and -45 never moved; boxes at
  y 20 to 120 fell normally. Static geometry at y -60, in the level XML or spawned at runtime,
  did not move the limit. Bodies driven by `ConstrainVelocity` every physics step (with
  `SetBodyActive`) still moved below it. Not checked: whether built-in levels, with deeper
  terrain, have a different limit. Keep anything that must fall (debris, props, collapsing
  parts) above y -20; players have their own limit near -30 (section 6).
  (An earlier note here said a cut-free block "rested on a sliver" when it hung asleep 1.5 m
  above the floor; it was measured below y -20, so this freeze is the likelier cause.)
- **A cut-through post keeps holding.** A 0.3 m wooden post (dynamic) holding up a hinged
  slab, cut through 1 m up with `MakeHole`: the piece above the cut slid down onto the stump
  and the slab rested on it again. `MakeHole(p, 0.08, 0.05, 0)` (a rifle chip) only nicked it;
  eight hits did not cut it. To make a support fail, remove its pieces.
- `MakeHole` on a small dynamic body can split it, and **the original handle may keep the
  small piece**: a script that kept driving the handle moved a sliver while the bulk fell
  away. Do not cut holes into bodies whose handle you keep using.
- An `Explosion` can also leave **local debris in each game**: broken dynamic bodies with
  negative handles, besides the server's positive-handle pieces. Re-measured 2026-11-27
  (2.2.0, multiplayer test, MCP Playground, `tools/lua/count_local_bodies.lua`): before, 50
  negative bodies on each side, none broken, all within 4 m of a player (the character models
  and held tools, see "Entities and handles"); one size-2.5 explosion in a static masonry
  wall 6 x 4 x 0.6 m gave the server 21 new dynamic bodies and each game its own local pieces,
  broken and away from the players: 11 on the host and 9 on the joined client at once, 18 on
  each a few seconds later, and about a minute later 4 on the host (the game's debris cleanup)
  while the client still had 18. (An earlier note here gave 47 and 53 local pieces; those
  counts included the player models.) The Mors Longa project found none from five explosions
  of size 2.5 and 3 against Villa Gordon masonry, checked about 1 s later. So local debris
  exists but depends on the setup. A server-side cleanup never sees a joined client's; each
  client's own script can `Delete` its own. Negative-handle bodies near the players are their
  models and held tools: leave them alone.
- **A hole costs according to the shape's bounding box, not its voxel count** (Mors Longa
  project, 2026-11-26, 2.2.0; probe `playground/script/probeholecost.lua`, three
  `MakeHole(p, 0.3, 0.2, 0.1)` every 0.25 s for 3 s at the shape's surface, frames timed with
  `GetFps()`): a static breakable voxagon of 636 x 35 x 2000 cells (44.5M cells, 2.8M voxels,
  6 % filled) gave average frames of 214 to 254 ms and single frames up to 2.5 s (30 to 53 ms
  without holes). A 1-voxel-thick voxbox of 2000 x 1 x 816 (1.15M voxels) and a 162,785-voxel
  tile made no difference. This matches VoxTool's rule that lag when something breaks means a
  shape box is too large (authoring.md section 14): split big, mostly empty shapes.
- **A voxagon can be cut into pieces without changing it** (Mors Longa project, 2026-11-26):
  the same polygon clipped at a line of the 10 cm grid into two voxagons (same `pos`, `rot`,
  `brush`, `object`, `extrude`) gave the same voxel count (67,536) and the same colour at every
  interior voxel, also with the cut far from a multiple of the brush's repeat (the brush is
  not anchored at the polygon's corner). About 1 % of voxels along the outline and the cut
  differ by one voxel, against 0.4 % between two identical copies. A 44.5M-cell cliff cut into
  53 tiles of at most 0.2M cells kept 2,893,310 of 2,893,450 voxels.

### Bodies moved by script

- **A hinge motor set in `server.init` right after `Spawn` did not turn its body** (measured
  2026-11-22, 2.2.0, multiplayer test): `SetJointMotor(hinge, 0.4, 3000)` there left the
  dynamic body asleep (`IsBodyActive` false, angular velocity 0). `SetBodyActive(body, true)`
  followed by `SetJointMotor` again, from a later tick, turned it at 0.4 rad/s, and it kept
  turning. Which of the two calls mattered was not separated.
- **Constraint-driven bodies fall asleep.** A 545 kg body driven each physics step with
  `ConstrainVelocity` stalled against a 0.3 m ledge, went inactive, and the constraints no
  longer moved it, for many seconds. Calling `SetBodyActive(b, true)` before constraining,
  plus an upward `ConstrainVelocity` while forward speed stays low, kept it walking. A 61 kg
  body with small feet did not get stuck the same way.
- **A soft-material body pushed along the ground breaks itself apart.** A 300 kg plastic body
  driven with `ConstrainVelocity` lost a third of its voxels in 20 s of walking over a rough
  cave floor (968 to 627; no explosion, no shooting), the pieces coming off as debris, until
  almost nothing was left under its handle. The same model in hardmetal (palette 169-176,
  about 5 times the mass) walked 27 m and fought in a full crowd with no voxel lost. Make
  script-driven walkers of hard material, scale the constraint impulses with
  `GetBodyMass`, and give `MakeHole` a hard radius where it must still cut them.
- Such an upward "step-up" push must test for a real ledge: lifting whenever something blocks
  at foot height but not at step height walked bodies up gently curved cave walls. Find the
  obstacle's top (a ray down from step height just ahead) and lift only when it is lower than
  one step.
- **Carrying a player along a line:** `SetPlayerVelocity(v, p)` from `server.update` each step,
  with v = the ride speed along the line plus 10 × (target point - player position), held the
  host and a joined client 2 m under a 9 m rope while they moved along it with W/S read through
  `InputDown("up", p)` / `InputDown("down", p)` on the server. The joined client's own game put
  it within 0.1 m of the server's position. Releasing (no more velocity set) dropped them
  normally. Smoothness on the joined client was not judged by eye.
- **Let script-driven walkers pass through each other:** `SetShapeCollisionFilter(shape, 2,
  255 - 2)` on each of their shapes (server side) keeps them colliding with the level (level
  shapes read layer 1, mask 255 from `GetShapeCollisionFilter`) and with players, but not with
  each other. Call `QueryRejectBody` for each of them before `PathPlannerQuery` too, or paths
  bend around walkers that have already moved on. Measured with 14 walkers: 11 reached their
  target in 20 s with this, against 3 while they collided. Steering them apart everywhere
  (separation) brought the jam back in narrow tunnels; apply it only near the target.

- **What wakes a parked vehicle** (measured 2026-12-23, 2.3.0, multiplayer test, tdserver's
  `tools/sleeping_vehicle_probe.lua`): a hole below a wheel or the belly or half a metre beside it, and the body it
  stands on being woken (`SetBodyActive` on a plate below it): the car is awake in the next update.

### Lifts, timed charges, explosive shapes (measured 2026-11-22, 2.2.0, multiplayer test)

- **A prismatic joint lift:** a static rail body and a dynamic platform in one `Spawn` of a
  `<group>`, the platform carrying `<joint pos="..." rot="-90 0 0" type="prismatic"
  size="0.15" limits="0 5"/>` on the boundary between a tab of the platform and the rail.
  `GetJointShapes` gave 2. **With `rot="-90 0 0"` positive movement is up** (+y).
  `SetJointMotorTarget(joint, 4, 1.5, mass * 40)` (target in metres, max speed m/s, strength)
  raised a 2712 kg platform 4 m in 3 s **with the host and a joined client standing on it**;
  both rode up (feet 0.29 m above the platform body's origin all the way) and stayed on.
  `SetBodyActive(platform, true)` first: a resting platform is asleep. `GetJointMovement`
  returns the distance along the axis.
- **`bomb=<seconds> bombstrength=<size>` on a thrown shape:** a 2 x 1 x 1 voxbox with
  `bomb=2 bombstrength=1.2`, given a velocity, flew, landed and exploded about 2 s later
  (scorch mark, its `bomb` tag counting down then gone). **The body handle stays valid with no
  shapes left** (0 shapes, 0 voxels): delete it yourself.
- **`explosive=<size>` on a static shape:** a 3 x 3 x 3 masonry voxbox (static body) tagged
  `explosive=1.5` exploded as soon as `MakeHole` broke some of it, and all its voxels went.
  It hurt the host about 6 m away (health to about 0.4); one rifle shot (`MakeHole(p, 0.08,
  0.05)`) on a pocket tagged `explosive=1.6` set it off and killed a script-health bug 1.5 m
  in front of it through the mod's own explosion handling.
- `GetEvent("explosion", i)` on the host returns `pos, size` in the tick of the explosion:
  enough to damage script-health bodies in range.
- Player parameters: `GetPlayerParam("walkingSpeed")` read 7 and `"jumpSpeed"` 4 by default.
  Per `script_defs.lua` both apply for one frame only (set them every tick). Right after
  `SetPlayerWalkingSpeed(11)`, `GetPlayerWalkingSpeed` read 11 and
  `GetPlayerParam("walkingSpeed")` still 7; in a later call both read 7 (2026-12-11, 2.3.0).
- In real use (Hive Breach, 2026-11-22): a lift platform on such a joint, driven up 8 m in 4 s
  at the end of a countdown, carried the host, a joined client and a script-driven walker
  (a 600 kg body held to the ground by `ConstrainVelocity`) up a carved shaft; nobody fell off.
  Not checked by eye: `ShakeCamera` strength values, `SetPostProcessingProperty`
  `saturation` / `colorbalance` changes from client code, `SetPlayerParam("walkingSpeed")`
  set by the server for a joined client.

- **A `<body>` tagged `awake` in a level is awake when the level starts, and the tag is gone** from the first script call
  on (read in the game's code 2026-12-23; quilezsecurity's three such bodies had settled by millimetres while
  the others stood where the level puts them). Only a level's load asks for it: a spawned body keeps the tag and sleeps.
  On a prop (`<vox prop="true" tags="awake">`) the tag is the shape's and wakes nothing by itself: every level of the
  game that does so also has the game's script `awake.lua`.

### Joints measured step by step

Measured 2026-12-10, 2.3.0 (teardown_modtest build 0x6b17ca5e), multiplayer test host,
`playground/script/probejoint.lua` (state after every physics step), fixtures spawned from XML.

- **A joint never takes a shape with `collide="false"`**, however near it lies; it takes the next shape that collides
  (measured 2026-12-23, 2.3.0, vehiclepack: a tank's flaps hang on the hull although its tracks are
  nearer). A rope's end does take such a shape.
- **A rope's `strength` is how hard it can pull per metre of stretch, and it is weak:** each
  step the rope can give at most `strength × stretch × 50` of impulse (kg·m/s), and aims at
  a speed of `6 × stretch` toward its length. A 25.6 kg crate on a `strength="1"` rope
  bounced with up to 0.17 m of stretch, on `strength="2"` 0.085 m; the trace follows that
  rule to 0.0001 m/s for 60 to 80 steps. While stretched, the load also loses 0.1 % of its
  vertical and 0.5 % of its other speed per step.
- **A hanging load falls asleep mid-bounce:** a body that moves less than 0.02 m a step
  (1.2 m/s) is put to sleep about a second after it was woken, moving or not. The crates
  froze at 0.124 m and 0.056 m of stretch with 0.2 m/s and 0.1 m/s left, not at the stretch
  that balances their weight (0.085 m and 0.043 m).
- **`maxstretch` breaks a rope one step late:** with `maxstretch="0.2"` on a 1.1 m rope, an
  86.4 kg crate stretched it 0.217 m (19.8 %), then 0.245 m (22.3 %), and the rope broke
  (`IsJointBroken`) in the step after that: the test uses the length of the step before.
  The rope still pulled in the step it broke.
- **Prismatic joint:** `SetJointMotor(joint, 1.0, 20)` on a 64 kg slider added 20 / 64 =
  0.3125 m/s per step up to exactly 1.0 m/s: the motor's strength is its impulse per step.
  `limits="-0.3 0.5"` are metres along the joint's z axis; `GetJointMovement` is that
  position. From 0.02 m before the limit the speed is cut to 48 × the distance left each
  step (0.9, 0.18, 0.036 m/s...), so it stops on the limit without a bounce.
  `collide="false"` let the slider pass through the block it is jointed to.
- **Cone joint** (`limits="30 10"`, axis vertical with `rot="90 0 0"`): a hanging plank
  swung out to 30.35°, and the next step its 2.34 rad/s was -0.12: stopped dead, no bounce.
  Spun about the axis it turned back just past 10° of twist (2.86 rad/s became -0.56).
- `SetBodyAngularVelocity` on a jointed body sets the spin about its own centre of mass; the
  joint then takes its share in the next step (2 rad/s on the plank gave 0.51 about the joint).
- **A plank (plank tool) is held by weak ball joints that let go 0.8 m apart:** each end's joint
  can take away about 3,000 kg·m/s per physics step and no more (a 400 kg crate forced to 6 m/s
  was stopped, stretched 0.2 m; forced to 10 m/s it slid on at 2.4 m/s), and it lets go in the
  first step that starts with its two points more than 0.8 m apart. `IsJointBroken` is then
  true and the joint keeps its handle and its `plank` tag. A stretched plank joint does not
  spring back while friction holds the load.
- **Walking into a body:** a player (7 m/s) steps up and over a 0.6 m cube without moving it,
  is stopped in one step by a 1 m, 400 kg cube (which does not move), and pushes over a light
  tall one (a 0.2 × 1 × 1 m, 80 kg plate got 0.7 m/s within two steps).
- **Throwing a carried body sets its speed outright:** `15 × (1 - s) + 5 × s` m/s along the
  view, s = mass / 1000, with no spin and nothing kept of its old velocity: a 10.8 kg crate
  left at 14.89 m/s, a 400 kg one at 11.00. A body of 1,000 kg or more can be carried (up to
  10,000 kg) but not thrown: the fire button does nothing and it drops when grab is let go.
- **`DriveVehicle` only from `server.update` barely drives:** at about 150 frames a second
  the buggy did not move for 180 steps of full throttle; the same call from `server.tick`
  as well (every frame) drove normally (7.3 m/s after 60 steps). Call it every frame.
- **`GetJointType` returns an empty string for a cone joint** (ball, hinge, prismatic and rope
  give their names).
- **The stock van with a trailer loses its load when driven by script from rest:** the four
  ropes tying the woodchipper to the trailer broke within 2.5 s of full throttle
  (`BUILT-IN/prefab/vehicle/land/van_gardener_red_trailer.xml`).

### The built-in tools in play (measured 2026-12-10, 2.3.0 build 0x6b17ca5e, multiplayer test host)

Measured in the playground with `level.sandbox.disabled` set (so ammo stays where it is set),
the host player using each tool through `send_input`, and `tools/probe` `probetool.lua`
logging voxel counts, body velocities, `bomb`-tagged shapes and explosion events per frame
(and, for the booster and steroid, the tag and the player's speeds per frame).
The engine's rules behind these numbers are in the dedicated-server docs (`destruction.md`,
"The other tools").

- **Ammo:** `GetToolAmmo` for the sledge, spray can, extinguisher and leaf blower is always 1;
  `SetToolAmmo` on them does nothing. `SetToolAmmo(t, 2.5)` kept 2.5 for the blowtorch (its
  ammo is fuel in seconds) and stored 2 for plank, wire and rifle (whole numbers). Holding
  the blowtorch for 1.0 s used exactly 1.0 of fuel. Every rifle shot, pipe bomb, bomb and
  plank took 1.
- **Sledge:** one swing hits **0.25 s after the click** (0.251 to 0.256 s, six swings). It
  reaches a surface **3.3 m from the eye** (3.28 m hit, 3.34 m missed), farther than the
  3 m pick, since it casts a 0.3 m sphere 3 m along the view. A hit makes exactly the hole
  `MakeHole(contact point, 1.0, 0, 0)` makes (380 voxels from a 0.2 m wood wall either way):
  soft materials only, so a masonry wall lost nothing. Clicks 0.24 s and 0.28 s after a
  swing began started no new swing; 0.53 s after did (cooldown 0.3 s). Every loose body with a
  shape within 1 m of the contact point is pushed with an impulse of 200 there, from the
  player's feet toward the contact point, through the engine's push limit (speed change at
  the push point at most 5 m/s, spin at most 20 rad/s): a 216 kg cube behind the target got
  exactly 200/216 m/s, an 8 kg one and an off-centre 64 kg box much less than 200/m. The hole
  leaves loose debris, which takes the next swing's hit.
- **Rifle:** one shot goes through up to **10 surfaces**: of 12 wood plates 0.1 m thick, the
  first 10 got a hole the size of `MakeHole(p, 0.4, 0.3, 0)` (33 voxels each), the last two
  nothing, all in the frame of the click. Each hole opens before the bullet goes on, so it
  bores through soft material: 0.5 m wood plates took two hits each (five plates holed, the
  sixth not). Inside material it cannot break (heavy metal) it keeps hitting: a 324 kg cube
  lost no voxel and was pushed to 10 m/s (one hit gives 1000/m, 3.1 m/s here; the push limit
  is 10 m/s).
- **Pipe bomb:** leaves with velocity view × 20 + (0, 4, 0) (measured (0, 4.000, -20.000) for a
  level throw) and explodes **1.5 s** later (1.505, 1.511 s) with size 1.0;
  `game.tool.pipebomb.damage` (4 or 10) changed nothing.
- **Bomb:** needs a surface within the 3 m pick; explodes **3.0 s** after the click (3.010 s)
  with size `1.5 + 0.5 × clamp((game.tool.bomb.damage - 4) × 0.5, 0, 1)` (2.0 with the
  key at 6, 1.75 at 5). It threw the player 2 m away back 3.5 m and took 80 % of their health
  (size 1.75).
- **The `bomb` tag is the fuse, for any shape:** a script's `SetTag(s, "bomb", "1.0")` and
  `bombstrength` 1.0 on a plain voxbox exploded about 1.03 s later with size 1.0, and the shape
  was deleted. **The explosion is at the shape's origin**, the corner of its voxel box, not its
  centre (bombs and pipe bombs included: a placed bomb exploded 0.2 m off the aimed point).
  **A broken shape's fuse does not run:** a shape `MakeHole` had broken (`IsShapeBroken`
  true), then tagged the same, never exploded, and its tag stayed "1.0".
- **Plank:** a 1 m plank (width key 5) was two shapes of 5 × 1 × 5 voxels tagged `plank` on one
  new body, held by one ball joint tagged `plank` at the wall it started on (none at the free
  end). It points from the start point to where the view at the release reaches at the first
  pick's distance (to 0.05°, with that distance 1.2 m and 2 m). It then swings on its one
  joint (on a wide wall it later turned by 10°), so read its direction in the frame
  it appears.
- **Explosive:** its tag `explosive` is `2 + clamp((game.tool.explosive.damage - 5) / 3, 0, 1)`
  (damage 5, 6.5 and 20 gave 2.0, 2.5 and 3.0). It sticks even to an `unbreakable` body, and
  `MakeHole` breaks it there. Broken, it explodes with its tag as the size (2.5 for 2.5); that
  set off two others 1 m away in the next two steps, each with its own tag as size and at its
  shape's origin. The one broken directly exploded 0.5, 0.25 and 0.25 m from its origin
  (near its middle).
- **Steroid:** `GetPlayerParam` walking speed went 7 → 12 and jump speed 4 → 6, rising
  linearly over the first second after the click, held until `game.tool.steroid.time` (6)
  seconds after it, then falling linearly over one second.
- **Booster:** sticks to the aimed body; `interact` on it lights it (and every unlit booster
  within 8 m). Its tag `booster` then counts seconds (0 = unlit). Thrust starts when it
  reaches 1, rises linearly over one second, and falls linearly from T to T + 1, T =
  `clamp(game.tool.booster.time, 4, 6)` (6 to 7 with the key at 8). Full thrust is an
  impulse of `game.tool.booster.power` (400) per tick along the booster's -z axis, times `1 -
  clamp(v · axis / 50, 0, 1)`, v the body's whole velocity: a falling body's speed counts as
  soon as the booster tilts (measured to 1 % on a 4096 kg cube that fell while pushed and
  pitched up by 5 to 11°).
- **Leaf blower:** each tick while held, every loose body within 10 m ahead gets an impulse at
  the **centre of its voxel nearest the eye**: `50 × (n · view) × (1 - d / 10)` (`power` 50;
  n and d the direction and distance from the eye to that voxel), along `normalize(n + (0, 0.5,
  0))`, through the push limit (8 m/s by the engine's code; not reached here). In first person it blows from the eye along the
  view, not from the tool model. On a free 216 kg cube 2 m ahead (gravity set to 0) one tick
  gave Δv = (-0.0040, 0.0795, -0.1658), exactly that, and the spin matched within 1 %.
- **Wire:** always a 3 m rope: on posts 2 m apart it hung 1.02 m, the sag of a 3 m rope; one
  rope joint tagged `wire`. It needs a shape under the aim at the release.
- **Extinguisher:** its spray ages fires until they go out (fires live 10 s; two sprayed for
  1 s from 2 m were gone within 3.45 s), and it spreads: a fire 1.5 m to the side of the aim
  went out too. Five `SpawnFire` calls 0.3 to 0.4 m apart made one fire (the engine keeps
  0.5 m between new fires).
- **Gun:** one hole exactly the size of `MakeHole(p, m + 0.1, m)`, m = `0.35 + 0.2 ×
  clamp((game.tool.gun.damage - 1) / 2, 0, 1)` (0.55 at the default 3: 157 voxels of a 0.2 m
  wood wall, 109 of masonry, either way), in the frame of the click; a loose body is pushed by
  3000 / mass (9.26 m/s for 324 kg). One shot per click and at most one per 0.2 s: a click
  0.19 s after a shot is dropped, not delayed, and holding the button fires once.
- **Shotgun:** 24 pellets within `game.tool.shotgun.spread` radians, each pushing 250: a 1500 kg
  body got 4.0 m/s. Their holes merge: a shot made exactly the hole `MakeHole(p, r, r - 0.2)`
  makes, r being the first pellet's, `k + s × (0.1 - k)` with `k = 0.5 + 0.5 ×
  clamp(damage, 3, 5) / 3`, `s = 1 - (1 - d / R)²` and R the range (60 by default): 586 voxels of
  a 0.2 m wood wall from 2 m (r 1.25), 332 from 10 m (r 0.96). Close up it blows a big hole.
  With a wide spread (0.3) from 8 m the pellets stay apart: 21 and 18 holes from two shots,
  each pellet's hole smaller than the one before (pellet i: r × (1 - i / 24)), holes closer
  than 0.7 × the larger radius merged. The pattern is random per shot (the host draws one of
  256 seeds).
- **Rocket:** flies from the eye at `game.tool.rocket.speed` (30), falls with 0.2 × gravity,
  and explodes with size `1.2 + 0.6 × clamp((game.tool.rocket.damage - 3) / 2, 0, 1)` (1.8 at
  5) **one step short** of what it hits: 0.5 m before the wall at speed 30. It hits players
  too: aimed at one 10 m away it went off one step before them, for the 0.8 damage maximum.
- **Blowtorch:** from cold it holed wood after 0.36 s (and set it on fire) and metal after
  0.49 s (no fire), masonry never. A hole is small (16 voxels in a 0.2 m wall) and once the
  flame passes through it nothing more burns there.
- **Spray can:** paints the voxels whose centres lie within `r = clamp((d - 3) × 0.8 / 6, 0.15,
  0.8)` of the aimed point (d its distance), each with probability `(1 - (r - 0.15) / 0.65)²`
  per tick: 0.15 m and certain at 2 m (4 voxels), 0.4 m and 38 % a tick at 6 m (a full disc
  after 1.5 s). Past 9 m nothing, by the engine's code (not measured).
- **Tools on players** (the host shooting a joined client): the damage is
  `game.tool.<id>.playerDamage`, × 0.65 on the legs: gun 0.3 (legs 0.195), shotgun 0.8 with
  every pellet on the body, rifle 0.9, sledge 0.3, blowtorch 0.1 every 0.2 s held on them. No
  hit moved the player: after a rifle hit the client's own velocity stayed exactly 0. The
  push only goes into `playerhurt` (its last value) and `playerdied`; the game's own
  `script/playerbody.lua` uses it to throw the ragdoll of the player that hit killed, on every
  machine, each its own copy. Measured (`playground/script/proberagdoll.lua`): a `Shoot`
  bullet killing player 2 gave its ragdoll a momentum of 397 (host) and 406 (joined client)
  along the shot in its first frame, the push being 400; a kill by `ApplyPlayerDamage` (no
  push) gave about 0. A later shot at the corpse makes no event (damage stops at health 0);
  the bullet itself pushed the host's copy (2180 along the shot) and the client's did not
  move, so the copies drift apart. The ragdoll: 24 bodies, 768 kg; `GetPlayerBodies` lists
  some bodies twice, so remove repeats before adding masses. Health grows back 2 s after a
  hit (0.1 a second), so read damage right after it.
- **An explosion next to a joined client** took the same health as on the host, but the
  client's own player moved at about 0.6 of the speed the host computed for it (same
  direction); both ended with it at the same place. A client does not push its own player for
  an explosion: the player only follows the host's player states, taking half the speed
  difference each frame (read in the engine's code; the first frame's 1.167 up is half the
  host's 2.502 after one step of gravity).
- **Turbo:** on a vehicle with a driver, each tick a push of `game.tool.turbo.power` (400) ×
  the throttle along its -z axis: a 1479 kg buggy in the air gained 0.2705 m/s a tick. The
  throttle from the `up` key rose 0.05 a tick (full after 1/3 s) and fell 0.2 a tick after
  the release.
- **A joined client's gun shot** made the same hole on host and client (163 voxels on both).
- **Choosing a tool for an input test:** the number keys (group key; pressed again it cycles
  within the group, in `game.tool.<id>.index` order) were reliable. `SetPlayerTool(t, 1)` on
  the host's own player worked in fresh scenes (both halves had the new tool in the same
  frame). In one scene it did not: the server half had the new tool at once, the client half
  kept the old one, and within about 0.3 s the server half read the old tool again (three
  times; the player had not moved or respawned; cause not found).
- **Never `Delete(GetToolBody())`:** the tool body is a client-side body (negative handle);
  deleting it from the client half crashed the host window (access violation, no crash
  report), once at the next tool switch and once within 1 s.

### World-space sprites (`DrawSprite`) and UI mapped onto the world

Measured 2026-11-22 (2.2.0, multiplayer test host and joined client;
`playground/script/probesprite.lua`, `probeuiwall.lua`):

- **`DrawSprite(LoadSprite(png), transform, w, h, r, g, b, a, depthTest)`** draws a flat,
  perspective-correct quad in the world, in the transform's local x-y plane, readable from its
  +z side. It worked from `client.tick`, `client.render` and `client.draw`. From
  `client.postUpdate` it was missing in frames without a physics step (only 60 of 83 frames
  at 83 FPS drew it): it flickers. Each frame's sprites must be drawn again next frame.
- Sprites are **unlit**: full colour in daylight and in an unlit cave alike, like a backlit
  display. Tint multiplies the image (a white image tinted is a coloured rectangle; game image
  `gfx/white.png`).
- `depthTest = true`: voxels in front hide the sprite (a sprite behind a terminal was cut
  where the terminal stood). **But a sprite less than about 10 cm in front of a voxel face is
  partly hidden by that face too**: at 1 cm most of a grid of sprites was gone, at 5 cm a
  part, at 10 cm none, seen from 2 m and from 6 m alike. Give screens a housing whose back is
  15 cm or more behind the image.
- **Overlapping sprites:** they are blended without writing depth and drawn far to near by the
  distance of their centres. A dark background rectangle with text on it, 9 mm behind the
  text, covered every letter whose centre was farther from the camera than the rectangle's
  centre (from an angle, the left side and lower rows vanished). Sprites must not overlap;
  draw a background with voxels (the housing's back plate) instead.
- Cost: 1000 sprites per frame (with the Lua loop placing them) added about 0.2 ms to a
  12 ms frame; 5000 added about 5.6 ms and the game became CPU-bound. A screen of 50 to 100
  sprites is negligible.
- Paths: a mod's own image `"MOD/gfx/x.png"`; another local mod's `"MOD/../<folder>/x.png"`;
  transparent PNG pixels stay transparent. `"local-<mod id>:x.png"` and a plain relative path
  (`"../<folder>/x.png"`) did not load: `LoadSprite` still returned a handle, and the quad
  showed a grey and white checkerboard, as it does for a missing file (measured 2026-11-22,
  2.2.0, multiplayer test host, `playground/script/probesprpath.lua`).
- **No source rectangle:** `DrawSprite` draws the whole image. Four extra arguments after
  `fogAffected` (0.5, 0, 1, 0.5, as a UV rectangle would be) changed nothing. A font or icon
  atlas cannot be cut: one image per glyph (measured 2026-11-22, 2.2.0).
- Sprite text through a library that reuses one transform table per screen: 5000 characters
  (about 4100 sprites) a frame added about 1.7 ms to a 10.5 ms frame, 1000 characters nothing
  measurable (2026-11-22, 2.2.0, multiplayer test host, RTX 4070 laptop; Teardown Screens
  mod, `tests/perf.lua`). Allocation per sprite matters: compare the 5.6 ms above.
- **UI on a world rectangle:** in `client.draw`, `UiWorldToPixel` of three corners, then
  `UiTranslate(top-left)`, `UiRotate(-phi)`, `UiScale(sx, sy)`, `UiRotate(-theta)` (the
  singular value decomposition of the corner vectors; **`UiRotate(a)` turns the opposite way
  to a mathematical rotation by a in the y-down UI space**, i.e. counter-clockwise on screen)
  put UI content onto the rectangle: text, rects, bars, and `UiClipRect` clipped along the
  tilted edges. It is affine only: seen from a metre or two at an angle, the far corner was
  far off the real rectangle (no perspective), and walls never hide it. Fine for a small or
  distant panel seen nearly head-on; for displays in the world, use sprites.

### Client-side entities and animation

- **Place client-side parts that follow a moving body in `client.render`, not `client.tick`.**
  A walking body's transform read in `client.render` differed from the one read in
  `client.tick` of the same frame in 130 of 143 frames, by up to 7 cm (a bug walking about
  3 m/s, multiplayer test host, 2026-11-22). Legs placed in `tick` were drawn behind the body.
  `client.postUpdate` is no better for this: over 165 frames at 117 FPS (66 of them with no
  physics step, 100 steps in all) the transform `render` read differed from the one read in
  the last `postUpdate` in **every** frame, by up to 6.7 cm, also in the frames without a
  step. So the engine interpolates bodies between physics steps for drawing, and `render`
  sees the interpolated transform. (`postUpdate` is where the game's `playerbody.lua` drives
  its animator, `SetAnimatorTransform` and friends; that is a different system from moving
  your own bodies.)
  `client.render` also runs in the single-player pause menu: skip the work there
  (`GetBool("game.paused")`).
- **Client code can animate local copies of parts over server bodies.** It cannot move a
  server body's shapes (see above), but it can `Spawn` its own bodies (negative handles, that
  game only) and `SetBodyTransform` them every frame, scaled vox models included
  (`<body><vox file=... scale="0.5"/></body>`, static). Each client reads the server body's
  transform (`GetBodyTransform` on the shared handle) and places its parts from it. About 200
  such bodies moved per frame (14 bodies with 14 parts each) ran at 67 FPS on the host and
  73 on the joined client. Make the parts from unphysical palette entries so they do not
  collide.
- The game does this itself (official tutorial, part 10): the player character models are
  local to each client and not synchronized, and small debris is local too, so its pieces
  can lie in different places in each game (matches the local debris measured in
  "Destruction and debris").
- Client code sees server tags: `FindBodies("tag", true)` and `GetTagValue(b, "key")` on the
  joined client found server bodies and their tag values.
- Hand-animated falling parts: before the landing raycast call `QueryRequire("static")`, or
  parts come to rest on dynamic bodies and hang in the air when those move away.

### Animators and animation files (measured 2026-11-28, 2.2.0, multiplayer test, playground)

- **File format** (`<animator file="...bin">`, what VoxTool writes as `animdata.bin`): "TD_ANIM"
  version 100, a skeleton (per bone: name, parent index, T-pose position and rotation local to
  the parent) and clips (name, frames per second, per bone a track of keys: position,
  rotation, time in seconds, local like the T-pose). Worked out from the game's own files: all
  20 shipped with 2.2.0 parse to their last byte, and Merlin's re-written by
  `tools/td_anim.py` is byte-identical. The layout is in that script's docstring.
- **Every clip in the game's files has a track for every bone.** A clip without tracks for
  two of its four bones crashed both multiplayer windows (access violation in the physics
  update, no crash report) as soon as a script played it; spawning it alone did not crash.
  With tracks for all bones the same skeleton played fine. `td_anim.write` now fills them.
- **`FindAnimator(tag)` searches tags, not names.** `<animator name="armtest">` was not found
  by `FindAnimator("armtest", true)`; with `tags="armtest"` it was. (Merlin's prefab has both.)
- The layout that worked, copied from the game's character prefabs: `<animator>` holds one
  body for the root bone with no model, then nested bodies, one per bone, each named like its
  bone, `tags="bone=<name> <name> nomerge"`, `dynamic="false"`, holding
  `<vox tags="unbreakable nocull bone" ... object=...>` and `<joint tags="bone" type="ball"/>`
  (cone joints with `limits` / `iklimits` in the characters). Spawned with
  `Spawn(xml, t, false, false)`, as the main menu spawns characters. Whether the joints are
  needed was not separated from the missing-track crash (the first try had neither).
- `PlayAnimationLoop(anim, clip)` called every `server.tick` moved the bone bodies
  (`GetBoneWorldTransform` and the bodies' transforms changed between reads), and the joined
  client saw the same animator handle and the bodies moving: **bone bodies animated on the
  server replicate like other bodies**. The game's own character `player/player_sven_lagom.xml`
  spawned from a mod's script the same way (55 entities, 39 clips) and played `idle_1`.
- A bone body's transform is the bone's (`GetBodyTransform` equals `GetBoneWorldTransform`
  pos); the `<vox>` inside is placed relative to it as for any body (section 5, "Materials and
  .vox files").
- **Bodies below an animator are mostly static, `dynamic="true"` or not** (measured
  2026-12-13, 2.3.0 build 0x6b17ca5e, multiplayer test host, by the dedicated-server session:
  `IsBodyDynamic` 30 updates after the `Spawn`, the same with `allowStatic` true and false,
  every body `dynamic="true"` below one animator). Static: a body with a `<voxbox>`, with a
  plain `<vox>` (0.05 m voxels), with a `<vox tags="noproxyshape" collide="false">`, and a
  plain prop `<vox>`'s own body. Dynamic: a body with a `<vox tags="noproxyshape">` (collide
  on), and, in bjorn's own prefab, the hood's prop body (`<vox prop="true"
  tags="attachment unbreakable nocull noproxyshape" collide="false" scale="0.5">`). The same
  `dynamic="true"` boxes without the animator fell. Why, read in the game's code afterwards
  (fits all six, not measured further): every shape below an animator (`<vox>`, `<voxbox>`,
  `<voxagon>`, `<voxscript>`) becomes an animator part unless tagged `noproxyshape`, and the
  animator takes a part's collision away; `collide="false"` and scaled voxels take it away too,
  the `attachment` tag gives it back; a body none of whose shapes collides has no mass and is
  static. So a loose object meant to fall inside a character's prefab needs a shape tagged
  `noproxyshape` that collides (or is tagged `attachment`, like the hood), or to be spawned
  outside the animator. The mock models this.

### Sounds (measured 2026-11-28, 2.2.0, multiplayer test host)

- The game's sounds are `data/snd/**/*.ogg.tde` (1217 files, encrypted). Load them by their
  name without `.tde`: `LoadSound("alarm1.ogg")`, `LoadSound("snd/alarm1.ogg")` and
  `LoadSound("tools/launcher0.ogg")` all loaded. `MOD/x.ogg` is the calling script's mod.
  Names in subfolders need the folder (`vehicle/hydraulic-loop.ogg`): find a sound with
  `find "<Teardown>/data/snd" -iname "*word*"` and use its path from `snd/` on, without
  `.tde`.
- **A missing sound gives no error and a normal-looking handle** (`LoadSound` returned 199 and
  200 for two missing files). The only trace is a log line: `Couldn't find sound bank
  <resolved path>` from `LoadSound`, `Couldn't find sound loop: <resolved path>` from
  `LoadLoop` (seen by the skill-test session), with `data/snd/<name>` for bare names: check
  `read_log` with `contains: "Couldn't find sound"` or your mod's folder name
  after adding sounds.
- **Sound and loop handles are numbered per script half, from 1** (measured 2026-12-10,
  2.3.0, multiplayer test host, `playground/script/probeapiopen.lua`): in each half's `init`,
  `LoadSound(a)`, `LoadSound(a)`, `LoadSound(b)`, `LoadLoop(c)`, `LoadSound(b)`, `LoadLoop(c)`
  returned 1 1 2 3 2 3, the same in both halves. Loading a path again gives its old handle,
  and sounds and loops share one numbering (the engine keeps one resource list per half). A
  handle means nothing in another script or the other half. `PlaySound` returned 1 for a
  loaded sound and 0 for the handle 999.
- **Where asset functions look for a bare file name** (measured 2026-11-29, 2.2.0,
  multiplayer test host; a script in `<mod>/tmp_assets/` with `near.ogg` / `near.png` beside
  it, `rootonly.ogg` at the mod root):
  - **The script's own folder first:** `LoadSound("near.ogg")` loaded (no log line) and
    `LoadSprite("near.png")` drew the picture.
  - **Then the game's folder, not the mod root:** `LoadSound("rootonly.ogg")` logged
    `Couldn't find sound bank data/snd/rootonly.ogg`; the file at the mod root was not tried.
  - `MOD/` (capitals) is always the mod root: `MOD/rootonly.ogg` loaded, `MOD/near.ogg`
    failed. So for files outside the script's folder write the full `MOD/...` path.
  - **A missing sprite logs nothing:** `LoadSprite` of a missing file returned a normal handle
    and drew the grey-and-white checkerboard placeholder. Loading the same path twice returned
    the same handle.
  - Encrypted game files (`.ogg.tde`) are loaded by their name without `.tde` (old official
    tutorial, part 10; `alarm1.ogg` loaded here).
- `UiSound(path)` plays a sound that is not placed in the world (no position, no echo): for
  menus and HUD clicks. Like every `Ui*` function it exists only in `client.draw`. `PlaySound` sounds are positioned and go through the acoustics.
- Numbered series (official docs, `LoadSound` entry): load `name0.ogg` and each `PlaySound`
  picks one of `name0`, `name1`, ... at random. The game's own sounds use this
  (`bullet-hit0..2`).
- A mod replaces a game sound by putting an `.ogg` at the same path under its own `data/snd/`
  (official modding guide; not tested here).

### Light and environment

- A dark area needs a fixed exposure: `SetEnvironmentProperty("exposure", 1, 1)`. With the
  default range, auto-exposure lifted an unlit cave (ambient 0.02, no sun) to an even grey.
- **The flashlight key needs no tool in the hand** (measured 2026-12-23, 2.3.0, multiplayer test, tdserver's
  `tools/flashlight_probe.lua`): it works with empty hands and with a tool, and does nothing while the player is hidden
  (`SetPlayerHidden`) or in a vehicle; read, not measured: nor while dead or at a screen.
- **The player's flashlight** is toggled with F (input `flashlight`;
  `SetPlayerParam("flashlightallowed", false, p)` takes it away). `GetFlashlight(p)` returns a
  client-side light (negative handle; intensity 30, colour 0.85 0.85 1). Client code can switch
  it on with `SetLightEnabled(GetFlashlight(GetLocalPlayer()), true)` (host and joined client).
  A `ClientCall` doing that in the same tick as a server teleport worked for the host but not
  for the joined client; doing it from the client's own tick a moment after it saw the change
  worked on both. It is a real shadowed cone, far better than a `PointLight` at the camera. In
  one measurement the two players' flashlights cost about 15 % of the frame rate.
- **The flashlight's registry keys describe one player, not each** (measured 2026-12-10, 2.3.0,
  multiplayer test, F pressed in each window; the code read in build 0x6b17ca5e agrees). The host
  switches every player's flashlight, one player after another, and for each one it writes
  `game.flashlight.active` (that player's state) and sets `game.flashlight.enabled` back to true
  right after checking it. So on the host `active` is the last player's state (0 with only the
  host's light on, 1 with only player 2's), and a joined client has no `game.flashlight.*` keys.
  A script that sets `enabled` to false blocks only the first player: from `server.tick` or the
  host's `client.tick` every frame, the host's presses were blocked (6 of 6) while player 2's went
  through (2 of 2); set once it is undone at once; from `server.update` (not every frame) 3 of
  5 presses went through. To take the flashlight from one player, use
  `SetPlayerParam("flashlightallowed", false, p)`: it also switches a lit one off, on every
  machine. Entering a vehicle switches it off and leaving switches it back on. The light sits
  0.4 m left of and 0.4 m below the eye (`GetPlayerEyeTransform`), 0.4 m further forward for a
  player drawn in third person, turned half a turn about the eye's up axis.

## 6. Players

- Ids: host 1, first joined client 2. `GetAllPlayers()` returns `{1, 2}` on every side. A
  player who leaves and joins again gets a new id (3), so never assume ids are 1..n.
  `GetLocalPlayer()` is 1 on the host (both halves) and 2 on the client.
- A player argument of 0 or nil means the host in server code and the local player in client
  code. **Except `IsPlayerValid`:** `IsPlayerValid(0)` and `IsPlayerValid()` are false on the
  host's server half, where `IsPlayerHost(0)` is true and `GetPlayerName(0)` is "Host"
  (measured 2026-12-11, 2.3.0, multiplayer test; client half not checked). Pass the real id.
- `IsPlayerHost(id)`, `GetPlayerName(id)` work on every side for any player ("Host",
  "Client1" in the multiplayer test).
- **A late joiner gets the world as it is** (2026-11-22, 2.2.0, `mp_test_start` with
  `players: 1`, a dive started, then `mp_test_join`): 16 shapes carved at runtime with brush
  edits had the same 27,182,822 voxels in the joiner's game as on the host; bodies spawned
  earlier (with their tags), ropes and `SetEnvironmentProperty` changes were there too. But
  the joiner appears at the level's spawn point, not where the others are: a script must move
  them (wait a moment after `PlayersAdded`, then `SetPlayerTransform`; it worked 2 s after the
  join), and give them their tools. The same held for a rejoin under a new id (3).
  **Synced registry keys and `shared` written before the join arrive too** (Mors Longa
  project, 2026-11-26): with the host alone the server wrote `SetInt("level.x.synced", 42,
  true)`, `SetInt("level.x.plain", 7)` and `shared.x = 5`; in the late joiner's game synced
  was 42, plain 0 and `shared.x` 5. So writing a synced key or a `shared` value only when it
  changes is safe for players who join later.
- **`GetAddedPlayers()` / `GetRemovedPlayers()` report each join and leave once, per
  script** (2026-11-21, multiplayer test started with the host alone, then `mp_test_join`,
  `mp_test_stop` with `client_only`, `mp_test_join` again; a probe called both every tick,
  `playground/script/probeplayers.lua`):
  - A script's first tick lists everyone already present (`1` on the host, `1,2` in the
    joined client's own game); a script that had never called it before got `{1, 2}` minutes
    after the join.
  - A late join appeared exactly once, in the same tick in the host's server and client
    halves (`GetAddedPlayers` = `{2}`); the client leaving gave `GetRemovedPlayers` = `{2}`
    once, and `GetAllPlayers()` was `{1}` after it.
  - Two calls in the same tick return the same list (the include's `PlayersAdded()` /
    `PlayersRemoved()` just wrap these two, and reported the same ticks).
  - **Player ids are not reused:** the client that rejoined became player **3**.
- **`GetPlayerYaw` / `GetPlayerPitch` on the host for a joined client come in steps**
  (dedicated-server project, 2026-12-04, 2.2.0, test exe, playground, one client, one run; set on
  the host with `SetPlayerTransform` and `SetPlayerPitch`; the rule checked by calculation): yaw in
  6284 steps a turn (0.0573 degrees; set 0 / 45 / 90 / 180 / 270, read 0.000 / 45.029 / 90.000 /
  -180.000 / -90.000), pitch in steps of 0.001 rad (set 30 / -30 / 60, read 30.023 / -30.023 /
  59.989). Compare angles with a tolerance (0.1 degrees), not for equality. Not verified: a
  player turning by mouse, pitch beyond 60, the normal game.
- **What the host sends to clients** (dedicated-server project, 2026-12-04, 2.2.0, test exe,
  playground, one client; from the traffic between the two test windows while one scripted call
  at a time ran; reported, not repeated here; other levels, more clients and the normal game not
  tried):
  - **Values are rounded on the way:** player positions to 1 mm, body positions to a 0.1 mm unit
    (about 0.4 mm after float rounding), body velocities to 0.001 m/s up to 20 m/s (plain floats
    above); player health is rounded too. Do not compare host and client values for equality.
  - **Bodies:** each active body is updated about once per frame; one put to sleep gets a final
    update. So many moving bodies cost traffic, sleeping ones do not.
  - **Nothing was sent** for `SetPlayerRegenerationState`, `SetBodyGravityScale`, or
    `SetShapeBody` to body 0 or an invalid body, and no message of its own for
    `SetVehicleHealth(v, 0.75)` (one try). What the client does with them was not checked: if a
    client script needs such a value, send it yourself.
  - **`SpawnParticle` from the server reaches clients with limits:** radius and drag up to 10 (20
    became 10), stretch -10 to 10, rotation and gravity -100 to 100, emissive up to 32 (derived),
    colour, alpha, sticky and collide in 1/255 steps, lifetime in 0.01 s steps; interpolation
    constant, linear, smooth, easein or easeout.
  - **`SetVehicleParam` sends all of the vehicle's parameters on every call:** call it on a
    change, not every tick. `topspeed` is given in km/h and kept in m/s (50 became 13.89).
  - **`shared`:** changing a number sends only the number; adding a key, or removing one by
    setting it to nil, sends the table's key list again. Keep the key set fixed and change values.
  - **A vehicle made with `Spawn()` sends no state of its own:** clients build it from the same
    XML. Its first `SetVehicleParam` sends all its parameters, seats included. A
    `brokenthreshold` attribute on a spawned `<vehicle>` did not change the value sent (0.7
    without wheels, 0.5 with); what the engine does with it was not checked.
  - *Seen once:* `SetPlayerAnimator(a, 2)` with an animator from
    `Spawn("<instance file='player/player_bjorn.xml'/>", t)` about 20 m from player 2 made that
    player's position and velocity jump right after (about 40 m/s for a moment). Not repeated.
  - Not sent either: a light's angle and penumbra. `<body>` friction and restitution did not show
    in the body state that is sent.
  - **`Shoot`:** strength and range showed only in what a bullet's hit does; player 0 was sent as
    player 1 for bullet, gun, tank, bomb, shotgun and rocket; a rocket's damage is 1.5 x strength.
  - **A client sends its actions and raw key codes to the host each frame**, with pressed, held
    and released flags.
- Server code can act on any player (`SetPlayerHealth(1, 2)`, `SetPlayerTransform(t, 2)`).
  Client code cannot set player state at all: every `SetPlayer*` and tool function is
  server-only (section 2).
- **`SetPlayerCharacter(id, p)` changes that player on the calling machine only** (measured
  2026-12-03, 2.2.0, multiplayer test; client code): called on the host's client half for
  player 2, `GetPlayerCharacter(2)` read the new id in both host halves and the old one on the
  joined client; called on the joined client for itself, only the joined client read it. So
  every client has to call it for every player. (The traffic agrees: the call sent nothing of its
  own to other machines, from the host or the joined client; dedicated-server project, 2026-12-04.) `ListKeys("characters")` lists the ids (20
  here: built-in names such as `parisa`, and `builtin-merlin` style ids for mods; not looked
  into further). *Reported* by the developer of a large co-op mod: a mod's character id is
  `<mod id>.<key>`, and the mod id differs between a local copy and the Workshop copy, so send
  only the key over the network and let each machine build the id; the call sometimes does
  not take on the first try (they retry every 0.5 s, up to 6 times, checking
  `GetPlayerCharacter`); do not call it for a dead player; keep keys lower-case letters.
- `InputDown("usetool", playerId)` is callable from server and client for any player.
- A standing player's `GetPlayerTransform(p).pos` is about 1 cm below the floor (y = -0.01 on
  a floor at 0): tests against volumes that start exactly at floor level miss the player.
- The held tool's body (`GetToolBody`) has a negative handle: it is a client-side entity.
- Mouse look: 400 pixels of relative mouse movement turned the camera 46 degrees at the
  default sensitivity. `InputPressed("m")` and other plain key names work as inputs in client
  code; `InputPressed("usetool", p)` works in server code for a real click.
- **Text sizes** (2.3.0; measured 2026-12-24 with 72 texts on the game's host in windows of 1480 and 1600 lines, the
  limits read in the game's code): `UiFont` takes whole sizes from 10 to 100, and a font file that is not there leaves
  the font as it was. Letters are set in whole pixels of the window, so `UiGetTextSize` gives slightly other numbers
  in another window: do not compare a size with a constant. It returns four values: width, height, 0, and how far the
  text goes below its first line. `UiText` returns width, height and the place on the canvas after the last letter.
- `UiTextInput(text, w, h, focus)` (2026-11-17, real input): a click on the field focuses it
  (second return value `active` true), typed letters, digits and Backspace edit the text,
  Enter does **not** release focus, a click elsewhere does. Keys typed into the field still
  reach `InputPressed`: typing "mom" counted two `InputPressed("m")`, so a key binding must
  be ignored while `active` is true or typing will trigger it. The function draws no frame:
  draw one yourself at the same corner.
- *Observed* by the Mors Longa project (2026-11-29, not measured on its own): a full-screen
  `UiImageBox` drawn at alpha 0 still costs script time and GPU fill. Skip the call when the
  alpha is 0 or less.
- **`UiImageAlpha` / `UiImageOverlayAlpha`** (undocumented beyond their names; measured
  2026-11-21, 2.2.0, `playground/script/probeuialpha.lua`): the game's own menus call
  `UiImageAlpha(image, mask, x0, y0, x1, y1, mx0, my0, mx1, my1)`: a source rectangle of the
  image, then one of the mask. With it, only the given part of the image was drawn (half
  the width gave a 256 × 288 draw of a 512 × 288 image). The 2-argument form
  `UiImageAlpha(image, mask)` draws the whole image. Both, and
  `UiImageOverlayAlpha(image, mask1, mask2)`, return the drawn width and height (`512, 288`).
  A mask that is white with alpha fading out (`ui/common/hgradient-left-64.png`) did not fade
  the image, which fits the Unofficial TD Docs' "dark parts of the mask turn transparent"
  (the mask's colour, not its alpha); not checked with a dark mask. From a mod script the
  game's UI images need the `ui/` prefix (`ui/menu/...`); a missing image draws a checkerboard
  and reports 64 × 64.
- Profiler: see "The engine profiler" below.
- Input sent to the joined client's window (`window: "TD - Client1"`) moved and turned only
  that player and opened only that client's UI; a button there reached the server through
  `ServerCall` like a host click.
- `GetTime()` is per game instance: the host and the client report different values.
- `game.levelpath` is an absolute path on the host and a relative one
  (`mods/villagordon/main.xml`) on the joined client.

- **`SetPlayerParam("godMode", true)` makes the engine's player health invulnerable**
  (measured by the Mors Longa project, 2026-11-29, 2.2.0, multiplayer test host, server side):
  `ApplyPlayerDamage(1, 0.3)` left health at 1 (`GetPlayerParam("godMode")` read true); with
  `godMode` false the same call took it from 1 to 0.7. Useful for automated tests. It covers
  only the engine's health: a mod with its own health system (per-limb health in Lua, say)
  can still hurt or kill the player through its own code.
- **Depth limit:** a player below about y = -30 is put back at the spawn point with full
  health (platform at -25 held, -33 and lower reset; +70 held). A static slab at y = -101 in
  the level XML did not lower the limit. Build underground areas above -30, or move the whole
  level up. Dynamic bodies already freeze below about -20 (section 5, "Destruction and
  debris"), so anything with physics belongs above -20. The reset costs no health
  (measured 2026-12-10, 2.3.0, multiplayer test host, `playground/script/probehit.lua`: a
  player put at y = -35 was back at the spawn point before any `server.update` saw it below
  0; one put at -25 fell to -29.92, was reset, health stayed 1).
- **Falling heavy bodies hurt players; light ones do not.** The engine hurts a player for a
  contact with a dynamic body heavier than 1000 kg moving faster than 3 m/s (read in the
  code), and with any body of a vehicle that has a driver, at any speed (4 times as much, that
  driver named as the attacker). The driver rule was measured too (same day and test, the
  playground's 1440 kg buggy pushed at 2.5 m/s, below the heavy-body limit, into player 2 standing
  against a static wall): with no driver no damage; with the host in the seat (`SetPlayerVehicle`)
  player 2 went down to 0.03 health and `playerhurt` named player 1 as the attacker. On open
  ground the same pushes only shoved the player (0.5 to 1.7 m) without damage, even at 4 m/s:
  the hit has to be hard (the player pinned) to count. The 4 times factor itself was not isolated. Measured 2026-12-10 (2.3.0, multiplayer test host,
  heavymetal boxes dropped on the standing host player, top speed before the hit):
  1500 kg at 2.89 m/s no damage, at 3.25 m/s 0.87, at 3.40 m/s 0.80, at 4.9 m/s killed;
  1093 kg at 4.6 m/s killed; 768 kg at 4.4 m/s no damage. Every box pressed the player about
  0.6 m into the ground first, hurt or not. So a mod's falling crate under 1000 kg is
  harmless, and one above 1000 kg is close to deadly above 3 m/s (a fall of about 0.5 m).
- **`waterhurt` (environment property) drains health in water; `DisablePlayerDamage` does not
  stop it.** Measured 2026-12-10 (2.3.0, multiplayer test host, a `<water>` spawned with
  `Spawn('<water pos="0 2 14" size="8 8" depth="4"/>', Transform(), true)`, the host floating in
  it): `SetEnvironmentProperty("waterhurt", 2)` took 0.455 health in 4.56 s, 0.1 a second
  (value × 0.05, as read in the code), with no `playerhurt` event. With `DisablePlayerDamage(1)`
  called every server update it still took 0.807 in 8.08 s, while the same switch did stop an
  `ApplyPlayerDamage(1, 0.3)` made right after it in the same update (0 lost; 0.3 without it).
  At health 0 the host was back at the spawn point with full health a few seconds later (who
  respawned it was not checked). A player in deep water floats with the eyes above the surface
  (feet 0.75 m under a 2 m surface, eyes 0.46 m above), so plain deep water does not drown it.
- **Drowning:** held under water (a static slab just below the surface), the host lost nothing
  for 10 s, then 0.2 health a second (no damage at 9.35 s; 0.644 at 11.78 s; 0.177 at 14.11 s),
  died and was back at the spawn point with full health. Each frame's loss is its own
  `playerhurt` event with attacker 0 (about 0.00175 at a time), so a mod reacting to
  `playerhurt` gets hundreds of them per drowning (measured 2026-12-10, 2.3.0, multiplayer test
  host).
- A player teleported by the server onto geometry the server built in the same tick fell
  through on the joined client (it had not received the shapes yet), dropped below the depth
  limit and respawned. Teleporting 1.5 s after the build worked; check positions afterwards
  and teleport again if needed.
- `ApplyPlayerDamage(p, amount, cause)` (server) lowers health and shows the game's hurt
  effect. At health 0 the player stays down until a script respawns them (no automatic
  respawn in a level without `sandbox.lua`). `RespawnPlayerAtTransform(t, p)` brought a downed
  player back there with full health and their tools; their flashlight was off again.
- **A respawn turns the player to the transform's heading** (measured 2026-12-13, 2.3.0,
  multiplayer test, joined player, Villa Gordon): `RespawnPlayerAtTransform` with
  `QuatEuler(20, 90, 0)` gave an eye looking along that yaw and pitch in the same call, and the
  yaw with a level view a second later. `SetPlayerSpawnTransform` with a rotation, then
  `RespawnPlayer`, did the same with that rotation. Right after the respawn `GetPlayerPitch`
  read 0 although the eye transform still had the pitch.
- **A light given with `SetFlashlight(light, p)` is moved by the engine every frame** (measured
  2026-12-13, 2.3.0, multiplayer test host, a spawned cone light, joined player): in the call
  itself it is still where it was spawned; two updates later it sits at (-0.4, -0.4, -0.4) in the
  player's eye frame (that player is in third person on the host), its rotation turning toward
  the eye's; after a second its forward is the eye's +z (the light shines along its own -z, so it
  faces where the player looks). The server sends no transform for it: every machine places the
  light itself. Do not move it from a script; read it with `GetLightTransform`.
- **The tool a respawn gives** (measured 2026-12-10, 2.3.0, multiplayer test host, with
  `level.sandbox.disabled` set, since `sandbox.lua` enables every tool each tick in
  multiplayer): with no spawn tool (`SetPlayerSpawnTool("", p)`), `RespawnPlayer(p)` gives
  the first enabled **built-in** tool in the engine's own order: sledge, spraycan,
  extinguisher, leafblower, blowtorch, plank, wire, shotgun, gun, rifle, pipebomb, bomb,
  rocket, explosive, booster, turbo, steroid (read from the game's memory; not the
  `ListKeys("game.tool")` order). With `gun` and `spraycan` enabled it gave `spraycan`, with
  `gun` alone `gun`, already within the same call. A tool registered by a mod is never chosen:
  with only mod tools enabled the player kept the tool they had. Mod tools sit in a list of
  their own, in registration order; registering an id again moves it to the end.
- **A custom tool whose engine ammo is 0 gets no `usetool` input.** Holding the mouse button
  with a `RegisterTool` gun in group 2 never made `InputDown("usetool", p)` true on the server;
  after `SetToolAmmo(id, 100, p)` it did. A tool in group 1 worked at ammo 0. Without
  `sandbox.lua` nothing sets ammo for you; keep `SetToolAmmo` above zero (the number shows in
  the game's tool bar, so it can mirror your own ammo count).
- A held tool sits exactly at the camera unless `SetToolTransform` is called every frame, in
  every game state where the player can hold it (authoring.md, section 10).
- **The engine resets the player's walking speed every frame:** call `SetPlayerWalkingSpeed`
  in every `server.tick`.
- `DisablePlayerInput(p)` plus `SetPlayerHidden(p)` in every `server.tick` freeze and hide a
  player; that player's own client can still read `InputDown` / `InputPressed`.
- **`DisablePlayer(p)` lasts until the next rendered frame:** the engine clears it once per
  frame (with two neighbouring player flags), after every player's frame update (where held
  tools fire) and before the level scripts' `tick`. A disabled player is never hit by shots.
  Call it in every `server.tick`. A call made only in `server.update` is lost in frames with no
  physics step (above 60 frames a second), and the tools then fire at a player who is not
  disabled. (Read in teardown_modtest.exe 0x6b17ca5e, 2026-12-09: the order of the calls in the
  frame update. Not verified in a running game.)
- Players in version 2 have a visible body, also in vehicle seats: version 1 tricks that faked
  a player model now show doubles.
- `PauseMenuButton(title, true)` is the single primary mod button below "Main menu", shared by
  all mods; `"main_top"` adds above it; `"main_bottom"` is documented but never drawn.
- The old version 1 trick of finding a script's own handle through a pause-menu button (look it
  up in `game.pausemenu.items`) does not work in a version 2 server half: use `GetScriptId()`.
- Signatures that changed from version 1: `GetPlayerTransform(true)` became
  `GetPlayerTransformWithPitch()`; `SetPlayerTransform(t, true)` became
  `SetPlayerTransformWithPitch(t)` (the second argument is now a player id);
  `Shoot(origin, dir, [type], [strength], [maxDist], [playerId])`; `QueryShot(...)` returns
  `hit, dist, shape, playerId, damageFactor, normal`.
- **Grab and tools reach 3 m from the eye** (dedicated-server project, 2026-12-10, 2.3.0,
  dedicated-server test client, view turned by mouse input): `GetPlayerPickShape` was the
  target at 2.985 m from the camera and empty at 3.025 m; tools used on targets 3.15, 3.27
  and 3.39 m away did nothing, with no message. The eye was 1.70 m above
  `GetPlayerTransform().pos`. Anything nearer on the line of sight takes the pick instead (a
  cabinet edge in front of the target did).
- **`SetPlayerTransform` resets the view pitch to 0** (2026-12-10, 2.3.0, multiplayer test
  host: a view aimed 12.5 degrees down was level after a teleport with `SetPlayerTransform`
  from the server half; the dedicated-server project saw the same). Turn the view again after
  moving a player, or use `SetPlayerTransformWithPitch`.
- **One mouse pixel turns the view by 0.002 rad (0.1146 degrees)** at the default
  sensitivity, in both yaw and pitch (2026-12-10, 2.3.0, multiplayer test host and joined
  client: relative mouse moves from `send_input`, the camera read back with
  `GetPlayerCameraTransform`; 8.7266 pixels a degree for moves of 56 to 1548 pixels). Moving
  the mouse right or down turns right or down.
- **A dynamic body spawned at floor height can stick in the floor** (dedicated-server project,
  2026-12-10, 2.3.0): spawned about 1 m higher, it fell and lay free. Not verified in other
  levels.

## 7. Lua sandbox and files

- Lua 5.1 (not LuaJIT). Present: `loadstring`, `load`, `loadfile`, `dofile`, `setfenv`,
  `getfenv`, `coroutine`, `string`, `table`, `math`, `newproxy`, `_G` (wrapping API globals
  through `_G[name]` works). Absent: `io`, `os`, `debug`, `require`, `package`, `ffi`. A
  script cannot write a file and mods cannot load native code.
- Voxscripts run on the same Lua 5.1 (strings in the 2.2.0 test exe read by the
  dedicated-server project, 2026-12: 5.1's version text and error messages, `%.14g` number
  format; nothing of LuaJIT). The exe also holds Luau's type checker, but only for the editor's
  optional "Luau Analyze", which checks a script's text against `script_defs.luau` /
  `voxscript_defs.luau`; no script is run by Luau. A later check by that project found it
  unpatched stock Lua 5.1: all 263 probe lines gave what an unchanged Lua 5.1.5 gives, apart
  from the missing libraries and printed addresses (5.1.1 ruled out; 5.1.3 and 5.1.4 not told
  apart). A plain Lua 5.1.5 is a faithful stand-in for testing script logic.
- `collectgarbage("count" / "stop" / "restart" / "setpause", n)` work, per Lua state (each
  script half has its own). Many small tables per frame on a small heap mean many full
  collection cycles: a pause of 500 instead of the default 200 cut a heavy script's tick time
  by about 25 %, for a bigger heap.
- `loadfile` / `dofile` read any file on disk, live, by **absolute path**. `MOD/...` and
  relative paths fail ("No such file or directory"); `MOD/` is only understood by engine
  functions and `#include`.
- `HasFile("MOD/x")` checks the disk live. Absolute paths fail there too, and
  `Spawn('<script file="C:/...">')` loads nothing (the traffic showed why: `data/script/` is put in
  front of the absolute path; dedicated-server project, 2026-12-04). From another mod's script (the bridge's
  `run_lua` included) `MOD/` is that other mod; to make a mod spawn its own files on request,
  give it a hook such as a registry key it polls (`level.<mod>.request = "MOD/x.xml"`).
- `#include` is resolved by the engine before Lua runs, relative to the script; a missing
  include keeps the whole script from loading.
- **Include paths, measured 2026-11-22 (2.2.0, multiplayer test host and joined client;
  probes `playground/script/probeinc_*.lua` spawned into a level):**
  - **A relative path is tried in three places** (re-measured 2026-12-03 with 16 small scripts):
    the top script's folder, then the including file's folder, then the game's `data/`. So a
    library can include its own parts by paths relative to itself (the built-in `mpclassics`
    does), but a file of the same name beside the top script wins. (An earlier note here said
    only the top script's folder is searched.)
  - **`data/script/` and `data/script/include/` are not searched, nor is the mod's root:** from
    `<mod>/world/x.lua`, `#include "common.lua"` and `"player.lua"` failed (`Error loading
    include: data/common.lua`) while `"script/common.lua"` and `"script/include/player.lua"`
    loaded (measured 2026-12-03, 2.2.0, multiplayer test; scripts in the level XML, spawned, and
    inside a spawned prefab). The game's own `data/script/simplerotate.lua` and `heist.lua` use
    the bare name because `common.lua` sits beside them; **a copy of a game script put in a mod
    must have its includes rewritten** to `"script/..."`, or it silently never loads.
  - Two files are called common.lua: `script/common.lua` (defines `clamp` and `math.clamp`) and
    `script/include/common.lua` (`clamp` only, yet its `smoothstep` calls `math.clamp`, so
    `smoothstep` needs the first one).
  - **Includes run first, each file once, each as its own chunk:** a global the top script sets
    above the `#include` is still nil in the included file, and a `local` at the top of an
    included file is not visible outside it. Two `#include`s of one file ran it once. The
    quotes may be left out (`#include twice.lua`).
  - **A missing include keeps the whole script from loading**, also when it is missing from an
    included file or stands in a comment at the start of a line (log: `Error loading include:
    data/<path> from: <file>`). An indented, unquoted `#include this file ...` in a comment did
    no harm, and a large mod's indented `#include` of a file that does not exist does not
    either, so probably only lines that begin with `#include` count (not isolated).
  - `..` works and may leave the mod: `#include "../../<other mod folder>/x.lua"` from
    `<mod>/script/` loaded another local mod's file (through junctions too: the path is
    resolved as a string under `Documents/Teardown/mods`).
  - `#include "MOD/..."` and `#include "local-<mod id>:..."` do not work (the script did not
    load).
- `..` in engine paths is not sandboxed: `HasFile("MOD/../../../../../../Program Files
  (x86)/Steam/steamapps/workshop/content/1167630/<id>/info.txt")` from a local mod was true.
- `MOD/` belongs to the script that runs, not to the file: a script file of the playground mod
  spawned by the bridge's script (`Spawn('<script file="MOD/../mcp-playground/...">')`) saw the
  bridge's files under `MOD/` (measured 2026-11-22).
- **Workshop mods** load from `<Steam library>/steamapps/workshop/content/1167630/<workshop
  id>/` (log: `Loading: .../workshop/content/1167630/<id>/main.xml`; their `MOD/` paths resolve
  there, e.g. `Couldn't find sound bank .../1167630/<id>/npcs/...`); local mods from
  `Documents/Teardown/mods/<folder>`. Installed mods of one kind thus sit side by side, and a
  relative path from one mod reaches another by its folder name (a Workshop mod's is its id).
  A local mod and a Workshop mod are not side by side: to test a local mod against a
  published one, copy the published mod's folder into `Documents/Teardown/mods` named by its id.
- **A failed `#include` on one machine only stops that machine's script:** with the included
  mod's folder renamed before a client joined (measured 2026-11-22, 2.2.0, multiplayer test),
  the client still joined, but its copy of the including script did not load at all (no HUD,
  no client half); host fine. Client log: `Script not found: <path>` and `Error loading
  include: <path> from: <including file>`.
- **Timing a piece of script** (there is no `os.clock`): log lines carry the frame number and
  the session time in microseconds (`13806 00:04:12.345678 ERROR ...`), and a `LoadSound` of a
  missing file writes one at once. `LoadSound("MOD/mark_a.ogg")` before and
  `LoadSound("MOD/mark_b.ogg")` after the call, unique names per run, then subtract. Good to
  about 0.1 ms; log_0.txt is written in 4 KB blocks, so log a few hundred filler lines before
  reading it. (Used 2026-12-03 for the `Spawn` costs, section 5.)
- `LoadSound` on a missing file logs `Couldn't find sound bank <full path>` (paths of 600+
  characters survive). `LoadSound` called by the **server** half is replicated: every joined
  client loads the same sound, also players who join later.

### Engine vector and quaternion functions

Measured by the Mors Longa project (2026-11-29, 2.2.0, `run_lua` server side, engine results
compared with Lua versions over 200 to 1500 random cases):

- **They never raise on bad arguments.** A missing component counts as 0
  (`VecSub({1,2}, {0,0,0})` gives (1, 2, 0)), and a non-table counts as the zero vector
  (`VecSub({1,2,3}, nil)` gives (1, 2, 3); `VecSub(nil, ...)` and `VecSub(5, ...)` give the
  negated vector). So old mod code can pass `nil` for years without an error, and a plain-Lua
  rewrite (`v1[1] - v2[1]`) then fails at once with "attempt to perform arithmetic on a nil
  value". Before replacing engine helpers with Lua for speed, guard or fix the callers.
- `VecNormalize` of a zero vector, or of `nil`, returns (0, 0, 1), not (0, 0, 0).
- A `nil` quaternion counts as all zeros: `QuatRotateVec(nil, Vec(0, 0, -50))` gave
  (0, 0, 50); `Transform(pos, nil)` rotates like the identity.
- **`Transform()` normalizes the quaternion; `QuatRotateVec` does not.**
  `TransformToParentPoint(Transform(Vec(), q), v)` with a non-unit `q` matched "normalize, then
  rotate" to 3e-7. `QuatRotateVec({0.2, 0.4, 0.1, 2}, Vec(0, 0, -50))` returned (-82, 36, -351),
  the unnormalized rotation-matrix form. Read from the code (2026-12-10, `teardown_modtest.exe`
  build 0x6b17ca5e; not measured): the normalizing in that measurement is `Transform()`'s own.
  `TransformToParent*`, `TransformToLocal*` and `TransformCopy` use a hand-made
  `{pos = ..., rot = q}` as it is, and a missing `rot` there counts as (0, 0, 0, 0), which turns
  every vector into its negative, not the identity. `QuatSlerp`, `QuatRotateQuat` and the
  `QuatDelta*` functions return normalized quaternions; sums and hand-made ones are not: normalize
  them before rotating with them.
- The engine computes in 32-bit floats. Lua (double) versions of `VecDist`, `DirLookAt`,
  `TransformToParentPoint` / `TransformToParentVec` with unit quaternions matched within float
  precision (axes 6e-7, points 6e-5 m at 200 m, angles 0.00025°). The axes of a unit
  quaternion (x, y, z, w), as `TransformToParentVec(t, Vec(1,0,0))` etc. return them:
  x = (1-2(y²+z²), 2(xy+wz), 2(xz-wy)); y = (2(xy-wz), 1-2(x²+z²), 2(yz+wx));
  z = (2(xz+wy), 2(yz-wx), 1-2(x²+y²)). Forward (-z) is the negated z column.

## 8. Savegame

- `savegame.mod.*` keys of a local mod are stored under `<mod><local-<folder>>` in
  `%LOCALAPPDATA%\Teardown\savegame.xml`; mod id = `local-` + folder name in lower case with
  non-alphanumerics turned into `-`.
- The normal game writes the file within about 0.5 s of a change (the whole ~400 KB file).
- The game reads the file **once at startup**. An outside edit is never picked up, not on a
  level restart either, and is overwritten by the next save.
- The multiplayer test windows read the savegame at start and **never write it**.
- Because keys are per mod id, a copy of a mod in another folder starts with its own empty
  settings. To try another version of a mod with the user's settings, point the mod folder (a
  junction) at the other checkout instead of copying it.

## 9. Logs and errors

- Normal game: `%LOCALAPPDATA%\Teardown\log.txt`, written out completely only at a normal
  exit (it stayed empty during single-player play; the Teardown-PhysX project says the same).
  The live log is in the engine profiler's Log window. Multiplayer test: `log_0.txt` (host),
  `log_1.txt` (client), written in 4 KB blocks while running, so the newest lines lag.
  **On a quiet host that lag is long** (measured 2026-12-03, 2.2.0): a client's death logged at
  52.6 s of game time reached the file 39 s later, right after a bridge reply, and without the
  bridge mod the file was still empty after 70 s of running. An empty or old log does not mean
  nothing happened; the last lines of a host that died may be missing (not tested).
  `script_errors` and `read_log` after a `ping` see what came before the ping (a bridge reply
  fills a block); `script_errors` pings by itself, `read_log` does not.
- `log_sentry.txt`: the log of the last session that crashed, written by the crash handler at
  the crash (with line numbers, session time, level and tags such as `[NoTag|Network]`).
- Logged with script path and line: wrong-side calls, missing prefabs / sounds / vox files,
  disabled scripts.
- A flood of `WARNING ... <script path>` lines with no message has two causes: a Lua runtime
  error every frame (below), or a callback set to `nil` at run time (section 1). A screenshot
  tells them apart (an error shows red text).
- **Lua runtime errors: message on screen, path only in the log** (measured 2026-11-28, 2.2.0,
  multiplayer test host, a spawned script erring in `server.tick` and `client.tick`). On
  screen, red text per error: `[string ".../tmp_err.lua"]:5: attempt to index local 'missing'
  (a nil value)`. In `log_0.txt`: `WARNING ... [NoTag|LocalMod] <full script path>`, one line
  per error per tick, with no message or line number (no "attempt to" text anywhere in the
  log). The script kept running and erring every tick.
- A `#version`-less script in multiplayer is logged as `Single player script disabled`.
- **A mod script's `print()` never reaches the log**, and `DebugPrint` only shows on screen.
  The way to write text into the log is a `LoadSound` of a missing file (section 7); give each
  line a unique name (a counter) so every call is logged. Each such line costs memory until
  the level ends (Mors Longa project, 2026-11-26): 20,000 server-side calls with distinct
  missing files raised private memory by about 22 MB on the host and 19 MB on the joined
  client, about 1 KB per line on each machine.
- `log_0.txt` / `log_1.txt` are overwritten when the multiplayer test restarts: copy them first
  after a crash.
- *Observed,* client log lines in multiplayer that point at a host / client mismatch:
  `shape is null in handlePaint` (paint for a shape the client does not have, such as one just
  deleted) and `Init for unknwown script` (sic; a script init for a script the client does not
  know, such as one spawned and deleted in the same tick; a spawn and delete in one tick also
  dropped a joined client once). The Mors Longa project saw bursts of both after spawning and
  deleting shapes in the same server tick several times within two minutes; that joined
  client died (0xC0000005, no dump) about 1.5 min later, right after a prefab with scripts was
  spawned. Cause not isolated: delete test entities in a later tick.
- **Late joins to a heavy mod's host crashed the client once its world had changed** (dedicated-
  server project, 2026-12-03 / 04, 2.2.0, test exe, host idle and hidden; client and host logs
  read here). Joins to the same mod, one try each:
  - at 1 min, world as at the start (116 bodies, 9641 shapes): in play, no error;
  - at 10 min, 480 bodies, 10232 shapes: dead 1.4 s after LOADED;
  - at 55 min, about 2700 bodies, 13600 shapes: dead 3.9 s after LOADED.

  Both died in DETERMINISTIC_SYNCING with 0xC0000005 and no crash report, and both logs end in
  `shape is null in handlePaint` lines (78 and 43, most in the last two frames logged; the log is
  buffered); the join that worked had none, and the host logged none. World changes and host
  age are mixed up here (the counts began to change at about 450 s), other mods and the normal
  game were not tried, and what crashes is not known; that replayed history refers to shapes the
  joiner does not have is a guess. Memory is an unlikely cause (3.0 GB free before the 10 min
  join; the 1 min one worked with 0.85 GB).
  A join to a small world changed by script worked (2026-12-04, playground; spawned, holed, painted
  and exploded shapes, two boxes deleted; one try, reported): no `handlePaint` line, pending
  batches 2, 1, 0. So painting a shape that is deleted later was not enough to crash there.
  Test late joins after the world has been changed for minutes, not only right after the start.
- **Is a joining client keeping up?** Its log has `Time limit: ...` and `deferred messages
  handled: N ; pending batches: M ; time: T` each frame. In the join that worked M peaked at 3
  and was 0 after 1.07 s. In the 10 min join it stayed at 3 to 4 while N jumped to 600 to 1200
  just before the crash; in the 55 min join it only rose (1 to 157) and the engine raised the
  time limit with it (0.02 to 0.09 s a frame). So a pile-up is not needed for the crash.
- *Observed once, not reproduced:* a joined client crashed (0xC0000005) 5 ms after it was sent
  the session's first `SpawnExplosive` on a dynamic body, late in a long session; a fresh world
  with the same calls did not crash (dedicated-server project, 2026-12-04, playground).
- **A world can grow while nobody plays** (same run, 60 minutes, one player): bodies 112 to
  2700, shapes 9633 to 13572, private memory 3.3 to 4.5 GB, CPU 129 to 211 % of a core; the
  game clock kept 98.7 % of real time and no bridge call failed. The mod's own spawning was not
  ruled out. For long runs, count `FindBodies` / `FindShapes` over time.
- *Observed:* a sound loop started by the server reached a client as the host's absolute
  path (`Couldn't find sound loop: C:/Program Files (x86)/...` on a client whose mod was on
  another drive). Clients with the mod in another Steam library may not hear such loops.
- Windows reports a stale size for a log another process is writing; open the file to get the
  real one.

## 10. Local multiplayer test

- Two processes of `teardown_modtest.exe`, windows "TD - Host" and "TD - Client1":
  `-half_screen 1 -mod_test_host "<mod id>" "<level xml>" "<layers>" "<game mode id>"
  "<global mod ids, space-separated, as one argument>" -logfile <appdata>/log_0.txt` (the two
  slots are empty without a game mode; each window's log starts with an `Args:` line that
  joins the arguments with spaces, so it does not show the quoting; separate global-mod
  arguments make the host drop all but the first, authoring.md section 13) and `-half_screen 2 -mod_test_client -logfile <appdata>/log_1.txt`.
  Several tests can run at once, but every client connects to the PC's first address at port 8000 (an address on its
  command line is ignored) and every host listens on port 8000 of all addresses: of several hosts
  the one that has listened longest gets all connections (seen with two listening sockets that share the port as the
  hosts do, 2026-12-24; two hosts listening without an error: 2026-12-03). The MCP server's broker works around it.
  They start without the main game running. The MCP server sets `SteamAppId=1167630` in their
  environment; whether that is required was not checked.
- **Test window gone about 1.4 s after the start with exit code 0x35 (53): check that Steam is
  running** (dedicated-server project, 2026-12-04, 2.2.0: 6 starts of 6 with Steam closed; the
  same start worked after Steam was started). Steam's `logs/bootstrap_log.txt` shows Steam launched
  49 s after its shutdown with `steam://run/1167630//` and the test host's own arguments, so the
  exe probably asks Steam to start it again. `SteamAppId` is set by that project's starter
  too (read in its source), so it does not replace a running Steam.
  Seen again 2026-12-08 (another session, through `mp_test_start`): with Steam closed the host
  reached PLAYING in its log and then the process was gone ("closed after 2 s"); Steam came up
  and, at the next `mp_test_start`, started the **normal game** (`teardown.exe`, main menu)
  in the same second as the new test host. Cause not verified. Since then `mp_test_start` and
  `mp_test_join` refuse to start without a `steam.exe` process, and say so when a
  `teardown.exe` process appeared during the call.
- **More than one client** (2026-12-09, game 2.3.0; first by hand in another session, then through
  `mp_test_start players: 3` and `mp_test_join`): starting `teardown_modtest.exe` again with the
  client's arguments (`-half_screen 2 -mod_test_client -logfile <own log file>`) joins the same
  host as the next player (ids 2, 3; a client started after one left got 4). Every client is
  named "Client1" and every client window is titled "TD - Client1", so only the process id tells
  the windows apart; `GetLocalPlayer()` in each client's game gives its own id. Input sent to
  one client window moved only that player. A late client's `GetTime()` counts from its own
  join (3.5 s while the host's was at 19.7 s). With host and two clients on one laptop,
  `server.tick` and each game's `client.tick` all ran about 41 times a second (bridge `record`,
  interval 0), not 60.
- The host hashes each mod's folder and compares with the client ("Calculated hash for mod").
  A file that changes in a mod folder during start-up gets the client kicked: host log
  `Detected mod mismatch, will kick player`.
- **Only loaded mods are hashed** (measured 2026-11-22, 2.2.0): the level's mod and the global
  mods (log lines `Calculated hash for mod: Hive Breach`, `... MCP Bridge`), not a mod whose
  files another mod only `#include`s. A client whose copy of such an included mod differed (a
  file changed between the host's start and the client's late join) was not kicked and ran the
  changed code while the host ran the original. Whether real Steam sessions check or fetch
  required Workshop items for joining players was not tested.
- **A mod the test exe cannot resolve starts without an error** (dedicated-server project,
  2026-12-03 / 04, 2.2.0, reported; seen with Workshop ids, two levels): the level loads by its
  path with no mod, `MOD/` becomes `/` (in one, `Could not find prefab: /levels/...` and a level
  with 25 bodies), and the host still reaches PLAYING. The sign in the host log is the missing
  line `Loading level from mod: <name> (<id>)`: it was in all 8 saved host logs of starts with a
  known mod (local and built-in). A local copy of the same mod worked. A later change to one of
  the game's own levels (`Loading: data/bin/hub10.bin`) has no such line either, so look at the
  first load only.
- **An endless Lua loop on the host** (same source, one run, playground): Windows reported the
  hidden window as hung (the time was not measured), and the host was killed. Whether the engine
  ever stops such a script by itself was not tried.
- **A test client closes by itself when its host process is killed** (same source, one run):
  within 2 s.
- **Three test windows** (a host and two clients) were not shown to work: the one try, with
  563 MB of memory free and the second client started by hand and minimized, ended with that
  client's access violation after 5 s and an empty log; cause not told apart.
- **Host and client talk over local TCP** (port 8000, on one of the PC's own addresses; seen
  with `netstat`, 2026-12-03), not Steam's networking: no latency, no bandwidth limit. So the
  test cannot show a network backlog (joiner ping of seconds, described in authoring.md
  section 18); only a real session can. Bytes are not measurable without administrator rights
  (process I/O counters do not count them; TCP segments per second rose from about 255 to 375
  with any change per tick, one shared field or 210 moved bodies alike). Through a local relay
  (dedicated-server project, 2026-12-04, 2.2.0, one run of 109 s, playground, host and one
  client, reported): 2.3 to 3.1 KB/s each way idle, 9.3 KB to the client in the join's busiest
  second, and one `Explosion` took host to client from about 2.5 to 4 to 5.7 KB/s for about
  10 s. The client takes the first of the PC's addresses (there the WSL adapter's); an address
  after `-mod_test_client` is ignored. The engine has
  a network statistics display ("Msg: %f kB/s", "Rep: %f kB/s", "Body: ...", "Packets",
  "Roundtrip latency" among its strings); how to open it is not known. F9 is reported to show
  ping in a normal session; in the test windows it showed nothing, on the host and on the
  client (tried twice, 2026-12-03).
- **The test host listens on every network interface** (0.0.0.0:8000, measured 2026-12-03, 2.2.0),
  not only on this PC. If Windows Firewall allows `teardown_modtest.exe` inbound on the current
  network type (the first start asks), other PCs on that network may be able to reach a running
  test; not tried. The test itself needs no inbound rule from other PCs, so the rule can be off
  (not tested with it off).
- **Run one test host at a time:** two started together both listened on port 8000 without an
  error (measured 2026-12-03; which one a client reaches was not tested), and 16 GB of RAM fell
  to 0.9 GB free.
- **A hidden or minimized host window keeps running** (measured 2026-12-03, 2.2.0, Villa Gordon,
  hidden with `ShowWindow` from outside): ticks, bridge commands, a client's join, the client
  being killed and a rejoin all worked. It saves little: GPU use stayed about the same and CPU
  fell somewhat (the frame rate moved with the laptop's power state, so no finer numbers). One
  host took about 2.2 GB of working set, 5.5 GB private and 2.9 GB of video memory.
- **What rendering costs a host, and smaller windows** (measured 2026-12-03, 2.2.0, test exe,
  Villa Gordon, idle host alone, RTX 4070 laptop): `-quarter_screen 1` opens a 1280x745 window,
  2.1 to 2.5 ms of GPU per frame against 5.6 to 7.3 ms (one sample 3.5) at 2560x1600, with 0.6 GB less memory and 0.6 GB
  less video memory. `-gfxapi opengl` works; an unknown name logs `Unsupported graphics API` and
  goes on with D3D12. `-gpuadapteridx` picks the adapter (there, 1 was the integrated GPU: 18
  FPS at 2560x1600). Writing `options.gfx.renderscale` from a client script did not take (read
  back 100). What caps the frame rate is not known.
- **The profiler's CPU total is not the process's CPU:** in the same setting the process used
  114 % of a core, most of it outside the profiler's total (what it is, is not known). Of the
  total, Rendering was 16 to 17 %, Screen 11 to 12 %, the two script rows 37 to 40 % (two 8 s
  readings whose totals differed 1.8 times).
- **Do not compare runs on FPS alone:** the same kind of start of a hidden or idle host gave 54
  to 129 FPS at 2560x1600 and 140 to 162 at quarter size. Windows' per-process GPU counter once read 3.8 % while nvidia-smi showed 40 %.
- **A killed client stays in the host's player list for a moment:** a ping sent at once after
  `mp_test_stop` `client_only` still listed it as ready; in another run it was gone 0.7 s after
  the kill (measured 2026-12-03, two runs). The host's TCP connections on port 8000
  (`GetExtendedTcpTable`, no administrator rights) showed the client gone after 0.6 s.
- A host killed while hidden and started again was back in play after 17 s, and a client joined
  it (measured 2026-12-03, Villa Gordon).
- While the map (Tab) is open, `InputPressed` sees nothing (dedicated-server project, 2026-12-04,
  one try in the playground): close it before testing keys.
- Keys of the test windows (their F6 "Info" list): F7 moves the keyboard and mouse to the next
  client, F8 switches which client is audible, **F4 closes all clients**.
- Client join states in the host log: CONNECTING, CONNECTED, MODS_SYNCING, MODS_SYNCED,
  LOADING, LOADED, DETERMINISTIC_SYNCING, INITED, REPLICATION_CAUGHT_UP, PLAYING.
- Villa Gordon: host in play after ~15 s, client in after ~25 s. A heavy mod: minutes.
- The windows can stay open while a script changes (official tutorial, part 8): **F5 or
  Restart in the host's pause menu** reloads the level and reconnects the clients. The
  bridge's `reload_scene` does the same from a script (`Restart()`, section 11).
- Started on a level other than the mod's `main.xml`, `game.levelid` is empty.
- The windows run `teardown_modtest.exe`, not `teardown.exe` (process watchers must look for
  that name), and **write no crash report when they die**: the window closes and the log stops.
- Two windows of a heavy mod used 10 to 12 GB of RAM together, often leaving 100 to 500 MB free;
  some test-window deaths may come from that setup rather than the mod.
- *Observed* (Mors Longa project, 2026-11-26): **a heavy streaming mod crashed only in the
  multiplayer test.** The same debug auto-travel (spawning road pieces, deleting up to 120
  shapes a frame, moving the whole world 200 m every ~5 s) ran 20 km and 99 world shifts in
  single-player (teardown.exe) without a crash, while 7 of 7 multiplayer-test runs, the host
  alone (`players: 1`) included, died with 0xC0000005 within 31 s to 6 min, whichever mod
  feature was switched off. Earlier dumps put the crash in the physics step
  (`PhysicsUpdate` > ... > `ShapeInterpTransform`, reading freed memory). This points at the
  multiplayer path, which replicates even with no client joined, under heavy spawn and
  delete churn. Not isolated further.
- In the multiplayer test's pause menu, a `send_input` click on Continue needed a 300 ms press;
  a 120 ms one was missed (Mors Longa project). `SetPaused(false)` from `side: client` closed
  the menu here (2026-11-27, MCP Playground: `game.paused` true, then false, no menu in the
  screenshot); the Mors Longa project once saw it not close. If it stays open, click Continue
  with `hold_ms: 300` or send `esc`.

## 11. Level loading, pause, menus

- `Restart()` works from server code and from the host's client code. Scripts are reloaded
  from disk. `level.*` registry keys and spawned entities are gone afterwards; `savegame.*`
  keys stay.
- **`Restart()` and `StartLevel()` with a client in the multiplayer test**: the client went
  through the whole mod sync and loading again, as at a join, and both players kept their
  numbers (dedicated-server project, 2026-12-04, 2.2.0, test exe, playground, one client; from the traffic, reported).
- **`StartLevel` with an absolute path loads an empty level:** `StartLevel("id", "C:/.../main.xml",
  "layerb", true)` was sent as `data/level/C:/...` (same source). `MOD/` paths were not tried.
- **Do not call `Menu()` in the multiplayer test:** on the host both windows went black and
  stayed so, both players went back to "connected" and the host kept sending menu state (same
  source; probably because the test exe has no menu to go to, a guess). Restart the test.
- A client that quits through its own pause menu sends nothing first: the host only sees it
  leave (same source).
- A quicksave in the multiplayer test wrote `quicksavesession1.bin` and `quicksavesession3.bin`
  next to the savegame (the numbers matched player ids, a guess) and left `quicksave.bin` as it
  was; after a restart of the test they were gone, by what was not checked (same source).
- Single-player: no script callback runs in the pause menu or the main menu (not `draw`
  either), and `GetTime()` does not advance while paused, so nothing can be done from a script
  to leave them. **Except `client.render`** (measured 2026-11-21, 2.2.0, MCP Playground): over
  about 5.5 s in the pause menu a probe's `client.render` ran 1214 times with no `tick` in
  between, while `tick`, `update`, `postUpdate` and `draw` stopped (`draw` had no call without
  a tick). A real click on Continue (or a second `esc`) through `send_input` resumed the
  game and the bridge answered again (2026-11-17, 2.2.0).
- **Scripts can work in the single-player pause menu through `client.render`** (measured
  2026-11-21, 2.2.0, the bridge in MCP Playground): registry writes made there, including
  `savegame.mod.*`, reach `savegame.xml` while paused (the bridge's replies got out), and
  **`SetPaused(false)` called from `client.render` resumed the game** (the menu faded out,
  `game.paused` went false, server code ran again). `game.paused` is true while the menu is
  open. The bridge now polls from `client.render` once 30 renders pass without a tick, runs
  `side: client` commands there and answers every other side at once with a "paused" error.
- Multiplayer test, pause menu open on the host: `game.paused` is true, but `tick` keeps
  running, so the bridge's render poll never starts there (all four sides answered normally,
  2026-11-21).
- Multiplayer test: the pause menu (Esc on the host) does **not** stop anything. The bridge
  kept answering on server and client sides and `GetTime()` kept running; the menu has a
  player list with Kick buttons instead. Continue or a second `esc` closed it.
- Playing a mod from the mod manager asks "Number of Players" (local split-screen: one, two
  or four) before loading. The bridge must be enabled in the mod manager for single-player
  (the multiplayer test loads it by itself).
- `StartLevel(mission, path)`: `data/level/hub.xml` was loaded as
  `data/level/data/level/hub.xml` and failed; the next load dropped to the main menu.
- **`StartLevel(mission, file, layers)` with the file name alone works**, also in the
  multiplayer test (2026-11-22, 2.2.0): `StartLevel("hub10", "hub.xml", "part1 v10")` from the
  host's client half (bridge `run_lua` `side: client`, started from the MCP Playground) loaded
  the campaign hub (`game.levelid` `hub10`, path `data/level/hub.xml`) on the host within a
  second, and the joined client followed by itself (back in the player list as player 2,
  ready, about 5 s later). The bridge kept answering on every side, since it is a global mod.
  The hub showed the host machine's campaign progress (score, rank, cash) and its computer
  screen (`data/ui/terminal.lua`) worked. The game starts it the same way: `startHub()` in
  `data/game.lua` calls `StartLevel("hub" .. v, "hub.xml", "part1 v" .. v)` (v < 20), `"part2
  v" .. v` (20 to 29) or `StartLevel("hub" .. v, "hub_carib.xml", "v" .. v)` (30 to 38), v
  being the campaign's progress; built-in levels are compiled in `data/bin/` (`hub0.bin` to
  `hub33.bin`), not shipped as XML. Mission levels: `gMissions[id].file` / `.layers` in
  `data/missions.lua`.

### The engine profiler

Explored 2026-11-18, Teardown 2.2.0, single-player (full-size) and the multiplayer test host,
driven with `send_input`.

- Shift+Alt+F3 opens it, F3 closes it. It is a panel down the left side of the window.
- Its own help text: "profiling mode" runs one update per frame and caps the frame rate at
  60 FPS, so the frame rate may differ from normal play but the timings are correct.
- The panel shows, live: CPU total (ms); counts of bodies, simulated bodies, shapes, visible
  shapes, visible lights by type, particles; CPU ms per engine system (Destruction, Particle,
  Path planning, Physics, Rendering, Screen, Script (server), Script, Water); and the top ten
  Lua scripts by CPU ms. "..." under that list opens every running script by full path
  (mods' scripts and the game's own `data/script/*.lua`, e.g. playerbody, sandbox,
  creativemode, achievements, characters, spawn).
- Selecting a script shows its path, mod name, instance count, memory use of the client and
  server halves, and last / average / peak ms graphs for each callback: Tick, Update and Post
  physics update for the server, then Tick, Update, Post physics update, Render and Draw for
  the client. This is the way to see what a mod's script costs and in which callback.
- The MCP Bridge itself: about 0.02 ms average per tick, with regular peaks of about 0.35 to
  0.4 ms in the ticks where it polls the command file; around 250 to 320 kB per half.
- Log and Registry buttons open windows over the game:
  - Log: the game log with auto-scroll, a tail line count, a level filter (debug and up), a
    text filter and per-tag toggles (Init, Render, Window, Loading, Script, VoxScript,
    LocalMod, StateSwitch, Saving, Network, MatchMaking, SplitServer, SplitClient, ModParity,
    Presence).
  - Registry: the whole registry as a tree (characters, game, hud, level, loading, mods,
    options, promo, promo_mp, savegame, spawn); each key shows its value and full name. It
    updates live (a key written through the bridge appeared), but values are **read-only**:
    a click, Ctrl+A, typing and Enter did not change one.
  - With the Registry window open the frame rate fell from 60 to about 12 FPS.
- The mouse reaches the panel and its windows **only while the pause menu is open**; while
  playing, a click on a tab did nothing. A window is closed by its x (while paused).
- **Input:** with only the panel open, game input works (walking, mouse look, a mod's key
  binding). With a Log or Registry window open, game input is blocked: `w` for 1 s and a
  mouse turn did nothing, and worked again once the windows were closed. Not verified:
  whether those windows stay open when the profiler is closed and reopened.
- At 12 FPS a 60 ms click is shorter than a frame and was missed; a 200 ms press worked.
- The bridge kept answering with the profiler and its windows open.
- The full script list ("...") scrolls further than it looks; selecting a script and reading
  "Instances N" is the only way to see how many copies of a script are loaded.

Reading the panel (measured 2026-11-28, 2.2.0, the multiplayer test host at 2560 × 1600, Mors
Longa level with gore NPCs; `profiler_read` / `profiler_ab`):

- It is a Dear ImGui window at the top left, 466 px wide, title bar blue (41, 74, 122). The text
  is a pixel font drawn 1:1: pure white, 7 px per character, 12 px cells (9 above the baseline,
  3 below), labels from x = 8 and the number column from x = 315. Every character looks the same
  wherever it is, so `profiler_read` matches 7 × 12 cells exactly (`server/src/profiler_glyphs.txt`,
  61 characters learned from the panel's own text). The font is the same size in a 1280 px
  window (2026-11-29); not verified: UI scales.
- **A narrow or short window changes the panel** (measured 2026-11-29, the 2-player test host,
  1280 × 1520): the panel is 233 px wide instead of 466, and its height stops at about 718 px,
  with a scrollbar.
  - The name column shows 8 characters ("Script (", "inventor"), the last one partly drawn,
    and the numbers start 4 px after it (x = 68 instead of 315). `profiler_read` splits each
    row at the x of the header's "Count" / "CPU (ms)" and drops the half-drawn letter.
  - Engine and Stat rows are always in the same order, so a cut name is matched to its full
    name by position ("Script (" -> "Script (server)", the five "Visible" rows). Script names
    stay cut and end in "…" (`names_cut` says so); `rows` matches them by prefix. A name ending
    in ".lua" is whole.
  - The content is taller than the panel: scrolled to the top, the list ends near the 9th
    script (its descenders cut by the edge; that row is skipped); scrolled to the bottom, the
    "CPU total" line is under the title bar (`cpu_total_missing`). In between there is room:
    with the content about 44 px down (CPU total line just under the title bar) everything
    from "CPU total" to "..." is in view (the user's capture, 2026-11-29). The mouse wheel
    jumps too far; dragging the scrollbar thumb works (with the game paused, Esc).
    `scroll: true` does that: it locates the CPU total line and the "..." line (from the table
    headers when off screen: CPU total → Stat / Engine / Lua headers 57 / 268 / 471 px,
    Lua header → bottom of "..." 207 px, the same at 2560 and 1280 px), drags the thumb by
    shift × thumb length / view height, checks, and corrects. Live test (2026-11-29, the
    2-player host, Mors Longa level, panel freshly opened with `open: true`): one drag put
    "CPU total" under the title bar and all ten scripts plus "..." in view; the game was
    running again afterwards (times changing, no pause menu). Called again with everything
    in view it pressed nothing.
  - With the pause menu open on the multiplayer test host, every time on the panel stayed the
    same for minutes (CPU total 17.17 in 30 readings over several calls) while Bodies and
    Simulated bodies kept changing: the panel stops updating its timings. `timings_frozen`
    flags this. Not verified: whether closing the menu alone restarts them.
  - Below the panel's bottom edge the game's own UI is not read (the edge is where the
    panel's left border column ends).
  The panel is found by its blue title bar ("Profiler" in it) or its "CPU total" line, else
  by its right border; ImGui draws an unfocused window's title bar dark (not verified for this
  panel, e.g. with its Log window focused).
- Windows' own OCR (Windows.Media.Ocr) misreads this font: "5.7B" for 5.78, "1.1B" for 1.18,
  numbers dropped. Do not use it for the panel.
- The numbers are the current frame's, not an average: at captures 100 ms apart no two
  readings in a row were equal, and neighbouring readings barely correlated (lag-1
  autocorrelation 0.25 over 50 readings). Frame to frame they swing a lot: CPU total sd 4 to
  6 ms on a mean of 21 to 28 ms, goreai_main.lua sd 1.0 on a mean of 2.0 ms. One screenshot says
  little; 40 readings (4 s) give a mean to about ±15 % (two standard errors).
- The top-ten list is not sorted by the shown ms (2.95 above 1.26, 0.97, 0.88, 0.10, 0.35...);
  what it is sorted by is not verified.
  Scripts come and go from it within seconds: in 4 s, 7 scripts stayed and 5 were in it part
  of the time.
- Capturing does not slow the game measurably: CPU total averaged 21.6 ms with captures every
  100 ms and 22.5 ms with one a second (4 interleaved windows each; the scene itself moved
  between 19.8 and 25.1). A capture (PrintWindow) takes 50 to 75 ms, mostly waiting for the
  game's next frame; reading it takes about 6 ms.
- Between windows of a few seconds the scene drifts (NPCs move, particles): the same setting
  read 13.2 and 14.6 ms CPU total in two 3 s windows. Alternate A and B and repeat;
  `profiler_ab` does this. Null test (a key nothing reads, 2 rounds of 3 s each): CPU total
  b - a = +0.50 ms, goreai_main.lua +0.13 ms. A second one (2026-11-29, compact output):
  CPU total -0.43 ±2.39, goreai_main.lua +0.28 ±0.65, every row inside its ±; the per-round
  CPU totals of one value differed by up to 5.4 ms (17.7 and 23.1 under b), and Simulated
  bodies averaged 108 under a and 117 under b with nothing changed: NPC activity alone moves
  these numbers that much over a few seconds.
- Output size: a full `profiler_ab` answer is about 8k tokens (every row twice, with min / max);
  `compact: true` with four `rows` was under 1 kB. `profiler_read` `compact: true`: 1 kB
  instead of about 6.
- **A script's own row understates its cost; read "Script (server)" (or "Script") with it**
  (Mors Longa project, 2026-11-29, 10 gore NPCs): switching off one script's `server.update`
  work cut "Script (server)" by 4.6 ms but that script's row by only 1.6 ms.
- Engine work a script asks for is billed to that script: 100 extra raycasts per tick raised
  its row by +0.60 ±0.27 ms ("Script (server)" +0.55 ±0.42). One short `QueryRaycast` (2 m,
  radius 0.1, `QueryRequire("physical large")`, about 150 rejected bodies) costs about 6 µs.
- **A/B method** (same project):
  - A switch that turns a feature off measures everything the game stops doing because of it
    (NPCs that cannot stand stop fighting and shooting), not the feature's own cost; such
    per-part numbers did not add up.
  - Cleaner probes: add N extra copies of the work (N extra raycasts) for a per-call cost, or
    run the work at a lower rate while keeping its effects (half-rate updates that replayed
    recorded constraints in between saved nothing measurable, so that Lua was below the noise).
  - Fight scenes degrade fast: 8 of 10 NPCs died within 30 s, and a level fought in for 15
    minutes went from 507 to 1670 bodies, with physics rising. Respawn fresh actors for each
    A/B and restart the level when bodies pile up. CPU totals in fights varied 10 to 28 ms
    between rounds, so ±1 ms differences need 4 to 6 alternated rounds.

## 11b. Crashes, hangs, performance (measured 2026-11-20, 2.2.0)

- **A multiplayer test window that dies with 0xC0000005 leaves no address anywhere, and a debugger
  attached to it does not see the fault** (measured 2026-12-12, 2.3.0 build 0x6b17ca5e, test client
  under a dedicated host, 4 runs of which 2 died). Windows logs no Application Error or WER event for
  it, writes nothing to `%LOCALAPPDATA%\CrashDumps`, and the game writes no crash report. A debugger
  attached to the running window (attach only, listening) works, the window runs on as before, but
  in a dying run it gets no exception event: every thread simply exits with the code. The window's
  first thread, the one that becomes the game's main thread, has Windows' hide-from-debugger flag
  set (read with `NtQueryInformationThread`, class 0x11; one thread of about 73), and exceptions on
  such a thread are not reported to a debugger. So "the debugger saw nothing" points at the main
  thread; the other threads (jobs, network) would have been reported. Clearing that flag is working
  around the game's protection: do not. What is left is reading state from outside before the exit
  (`dump_game`, memory reads) and reasoning from the code.
- **The game writes its own crash report** to `%LOCALAPPDATA%\Teardown\crash\<date-time>_Steam_LOCAL-BUILD\`:
  `error.yaml` (JSON despite the name: `message`, `callstack_lua`, `version`, `memory` with
  registry size and entry count, video memory, audio, shadow volume and voxel memory by source
  (scene XML / destruction / spawned), GPU capabilities, `active_mods`), `callstack.txt` (native
  stack, innermost first; bare hex numbers are offsets in teardown.exe), `minidump.dmp`,
  `dxdiag.txt`, a copy of the `teardown.exe` that crashed, and `crashData.zip` with the log up
  to the crash. `crash_report` reads all of it.
- The crash folder keeps only the newest 5 reports (a sixth drops the oldest).
- Five reports on this machine (Nov 17 to 19; each held a copy of `teardown.exe`, so they came
  from the normal game, not the multiplayer test, whose windows write none) all said "General
  crash" with an empty Lua stack. Three had the same stack, inside physics: GameTick >
  SceneUpdate > PhysicsUpdate > two unnamed functions > ShapeInterpTransform > crash (names
  from the Teardown-PhysX table, see below). `active_mods` listed no mod as active even with a
  workshop mod's level running: it describes globally enabled mods, not the level's own.
- The game was updated between Nov 17 and Nov 19 without the version string changing ("2.2.0"):
  teardown.exe's PE timestamp went from 0x6ae468bd to 0x6afda5ed and the crash offsets moved.
  Compare stacks only within one build (`exe_build_stamp` in `crash_report`), or by function
  name: names come from a table made for exactly that build (`server/names/`), ported to new
  builds with `tools/port_names.py`. Ported to 0x6afda5ed, the Nov 19 crash has the same chain
  as the Nov 17 ones (GameTick > SceneUpdate > PhysicsUpdate > ... > ShapeInterpTransform): the
  same crash, still there after the update.
- With the larger tables of 2026-12-05 (README "Function names"; found by reading the saved
  code, not at run time) the Nov 19 and Nov 20 stacks (0x6afda5ed) read: PhysicsUpdate >
  VehiclesPhysicsUpdate > VehiclePhysicsUpdate > ShapeInterpTransform > TransformMul > QuatMul,
  which faults reading the first quaternion. TransformMul and QuatMul are read from their code;
  the two vehicle names are *guessed* (they sit among the Vehicle and Wheel methods, read the
  vehicle properties `passive` and `customhealth`, and are called once per physics update). So
  the shape whose transform was freed was being moved by a vehicle's update.
- `teardown_modtest.exe` (the multiplayer test) is a separate build of its own (0x6afda615 next
  to teardown.exe's 0x6afda5ed) and has its own table.
- *Observed* in a large mod port, single-player and multiplayer: the same class of crash,
  an access violation inside the physics step (host: `PhysicsUpdate` > two functions >
  `ShapeInterpTransform` > ...; client: another path in `PhysicsUpdate`), with registers holding
  text from reused memory: a freed object read during physics. No single deletion or move
  pattern reproduced it (see "Deleting things"); in a long two-window run with constant
  spawning, a cleanup deleting up to 120 objects per frame and a 200 m world shift every few
  seconds, a window died at random after 30 s to 25 min whatever was switched off. One run per
  variant cannot tell a cause from luck: repeat runs for A/B tests of rare crashes.
- Reading a minidump's exception record by hand: stream type 6 holds the code, address and
  parameters, then the thread CONTEXT (RAX..R15 from offset 0x78, RIP at 0xF8); about 40 lines
  of Python. 0xC0000005 with parameter 0 is a read violation. Register values that decode as
  ASCII text mean the engine dereferenced freed memory that had been reused.
- Exit codes (`game_health` remembers each game process it has seen): 1 after the multiplayer
  test's stop (a forced kill); a native crash would show 0xC0000005 or similar.
- `dump_game` on the multiplayer test host: the main thread was in the NVIDIA driver
  (rendering); worker threads wait in `WaitForSingleObjectEx`. A 0.9 MB dump took 0.5 s.
- `perf_sample` in the playground (64 bodies): host 88 FPS (frame p50 10 ms, p99 27 ms), the
  joined client 74 FPS, on this laptop with both windows open. Game seconds matched wall
  seconds. `FindBodies("", true)` and the other `Find*("", true)` return every entity.
- **Frame dt as `client.tick` sees it is capped at 1/30 s (33.33 ms):** frames that took longer
  report exactly 33.33, so hitches longer than that are invisible in dt (and
  `frames_over_50ms` from `perf_sample` is always 0). Count the frames at the cap instead.
  Below 30 FPS every frame reads 33.33 ms, so `perf_sample`'s frame times say nothing there:
  use frames per wall-clock second (`perf_sample` reports it as `frame_ms_wall` / `fps_wall`
  since 2026-11-28), or a spawned probe that reads `GetFps()` each tick to time single frames
  (Mors Longa project, 2026-11-26).
- Within one `batch` of bridge actions everything runs in the same game tick: waiting
  between them with `run_lua` does not let physics or timers move (bridge.md).

### Lua cost: allocation and the garbage collector

Measured by the Mors Longa project (2026-11-29, 2.2.0, multiplayer test host, gore NPC AI):

- **Every engine call that returns a vector, quaternion or transform makes new Lua tables.**
  `GetBodyTransform` makes 3 (transform, pos, rot; about 360 bytes), `Vec`, `VecAdd` and
  `QuatLookAt` one each (100 to 120 bytes). The collector's work for them is the cost: an NPC
  manager allocating about 16 MB/s (40 kB per NPC per tick, 10 NPCs) spent 1.2 ms of server
  script time in the collector (profiler A/B, collector stopped vs running). After allocation
  was cut by 58 %, the same A/B read -0.1 ±0.4 ms, which is noise.
- **What allocated most in that AI code:**
  - helper libraries that chain engine calls (TDSU-style `QuatAngle`, about 12 tables a
    call; `VecDist` as `VecLength(VecSub())`; `DirLookAt`; `QuatDiff`);
  - the same body's transform read several times in one callback;
  - constant vectors built inline (`Vec(0, 1, 0)` on every call);
  - loops over NPC pairs that build vectors per pair;
  - a 150-slot projectile pool scanned per NPC per tick;
  - `util.structured_table` fields (UMF / compatibility layers) read in hot code: each read is
    `HasKey` plus `Get` on the registry. A per-frame copy removes it.
- **Fixes that worked:** reuse tables; write the arithmetic out instead of building temporary
  vectors; read each body's transform once per callback; build constant vectors once.
  Relied on, not measured on its own: engine calls do not modify their table arguments, so
  shared constants are safe, and bodies do not move while one callback runs, so a
  per-callback transform cache changed nothing in behaviour.
- **Measuring allocation per function** (scripts have no clock):
  1. `collectgarbage("stop")`.
  2. Wrap each global function so it adds `collectgarbage("count")` after minus before to a
     per-name total. Engine functions can be wrapped the same way.
  3. Read the totals after 1 s, then restart the collector.
  This gives exact inclusive kB/s per function. A wrapper must keep trailing `nil` results:
  `local r = { f(...) }; return unpack(r)` drops them (it broke a recursive copy function).
  Use `local function pack(...) return { n = select("#", ...), ... } end`, then
  `local r = pack(f(...))` and `return unpack(r, 1, r.n)`.

### Physics cost of constraint-held ragdolls

Measured by the Mors Longa project (2026-11-29, profiler):

- 10 standing gore NPCs (about 12 awake dynamic bodies and 15 hinges each, held up by
  `Constrain*` every physics step): Physics 0.9 to 1.2 ms against 0.3 ms with them deleted,
  about 0.08 ms per standing ragdoll.
- Setting the collision mask to 0 on all 280 of their shapes changed physics by nothing
  measurable: they are held by constraints, not contacts. Shape count and collisions are not
  what to cut for such characters.
- The 2 to 5 ms of physics during fights came from impacts, debris, small dynamic bodies (a few
  hundred 2-voxel "blood drops" kept alive) and explosions, not from the ragdolls.

### From the Teardown-PhysX project (not verified here)

[Teardown-PhysX](https://github.com/slopkhayzo/Teardown-PhysX) is an MIT-licensed native
plugin that hooks the engine; its notes are from reverse engineering, mostly AI-generated by
its own account. Facts it relies on that matter for mod work:

- Game states: NONE, SPLASH, MENU, UI, LOADING, MENU_LOADING, PLAY, EDIT, QUIT. The log has
  "State switch: MENU -> LOADING" lines (seen in the profiler's Log window).
- The scene updates in 60 Hz ticks (several per frame when frames are slow).
- The game's debris cleanup deletes small loose pieces at rest unless they are within 5 m of
  the player, or within 30 m and in view. Small debris does not collide with other debris.
- Lua `math.random` uses the C runtime's `rand()`; the game seeds it from the clock.
- Starting a level natively takes mission, path, layers and mod: built-in levels by file name
  resolved under `data/level/` (mission `lee_sandbox`, file `lee.xml`, layers `sandbox`);
  mod levels as `<mod folder>/<file>` with the mod id, which is what `Command("mods.play", ...)`
  does. That fits our failed `StartLevel(..., "data/level/hub.xml")`, which was loaded as
  `data/level/data/level/hub.xml`: the file name alone is probably the right form.
- teardown.exe's code is encrypted on disk (SteamStub) and decrypted at start.
- A normal exit saves mod lists and options; killing the process does not.

- **A debugger cannot be attached to the multiplayer test exe; reading its memory from outside works**
  (measured 2026-12-08, 2.2.0, `teardown_modtest.exe` build 6afda615, host window, twice). After
  `DebugActiveProcess` and one hardware execution breakpoint set in every thread's debug registers
  (nothing written into the process), the game was gone 0.2 s later with exit code `0x80000004`
  (single step); no exception event reached the debugger. That fits threads hidden from debuggers,
  not verified which mechanism. Not worked around. `OpenProcess` with read access and
  `ReadProcessMemory` are not blocked: polling a vehicle's objects 25,000 times a second for 10 s
  left the game running, and a state that stays unchanged for 2 ms or more is a state between two
  physics steps (a step's intermediate states last under 1 ms), which gives one consistent sample
  per step without stopping the game.

## 12. Not verified

- Why a `Shoot` in the first second after a level load does nothing (seen twice; an
  `Explosion` 1.5 s after a load did work).
- Gamepad input: `send_input` sends keyboard and mouse only; a virtual pad would need a
  driver such as ViGEm.

- A working `StartLevel` path form for mod levels (built-in levels: the file name alone,
  section 11).
- More than one joined client; a real online session.
- `Restart`, `SetPaused` (except `SetPaused(false)` from `client.render` while paused, which
  works, section 11), `Command`, `Menu`, `StartLevel`, `Delete`, `ClearKey`, session and
  achievement functions, `SetPlayerHidden`, `DisablePlayer*`, `RespawnPlayer*` were left out
  of the side probe (marked `untested` in the index).
- Whether a wrong-side call inside a script's `init` behaves like one in `tick`.
- *Observed* by the Mors Longa project in an animated-NPC prototype (2026-11-29, not isolated;
  probe before relying on them):
  - Shapes tagged `invisible` that were moved onto a visible bone body with `SetShapeBody`
    were drawn. Separate invisible bodies that followed the bones stayed invisible.
  - Two copies of the same voxel model spawned overlapping did not share a voxel grid: holes
    copied between them by grid index landed in the wrong place; copying by position in the
    bone's local frame worked.
  - `invisible` shapes still carry other bodies: NPCs climbed each other's invisible hit
    bodies (one reached 208 m) until their ground raycasts rejected those bodies.

- *Reported* by the developer of a large co-op mod (notes received 2026-12-03, not measured here):
  a quicksave keeps bodies a script spawned while the script's Lua state starts fresh, so they
  tag everything they spawn with a generation number and delete what does not match after a
  load. Our own quick load (section 1) saw a spawned script keep its handle and keep ticking,
  which does not settle whether its variables survive.

## 13. Extending this knowledge

When the references do not answer a question about the engine, measure it:

1. Start a light level: `mp_test_start` with `mod: builtin-villagordon`.
2. Write a Lua file that performs the call inside `pcall` and returns what it observed; run it
   with `run_lua` (`file`, and the `side` in question). For anything about propagation, run a
   reader on the other sides afterwards (`client`, `remote`).
3. Read `log_0.txt` / `log_1.txt` for lines the call produced; a wrong-side call shows only
   there.
4. Write the result into this file with the date and game version, and say how it was
   measured. If it changes a side classification, add the name to the lists in the bridge
   mod (`CLIENT_ONLY` / `SERVER_ONLY` in `mod/main.lua`) and regenerate `api-index.md`.

A probe that calls an untested function can stop a script half or crash the game; that is
what the sandbox level is for. Restart the test with `mp_test_start` and `restart: true`.
