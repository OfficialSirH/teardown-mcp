#version 2
#include "script/include/player.lua"
#include "lib/helpers.lua"
#include "lib/nothere.lua"
-- want above: missing-include (line 4)
local start = FindBody("x")                                  -- want: toplevel-api
local M = {}
function M.step() ShakeCamera(1) end                        -- want: wrong-side
function M:aim(p) return GetPlayerTransform().pos end       -- want: host-player

function tick(dt) end                                       -- want: v1-callback

function server.init()
	shared.list = {}
	ClientCall(0, "client.hello")                           -- want: clientcall-in-init
	client.hello()                                          -- want: cross-half
end
function server.tick(dt)
	M.step()
	M:aim(1)
	if InputPressed("x") then Explode() end                 -- want: host-player, undefined-call
	if InputPressed("y", 1) then HandleMaybe() end          -- want: undefined-call
	if Optional then Optional() end
	local me = GetLocalPlayer()                             -- want: local-player-on-server
	shared.list = { 1, 2 }                                  -- want: shared-replace
	PointLight(Vec(), 1, 1, 1)                              -- want: per-tick-effect
	ConstrainVelocity(1, 2, Vec(), Vec(), 1)                -- want: constrain-in-tick
	SetInt("level.bad.score", 3)
	SetInt("level.bad.synced", 3, true)
	if GetBool("level.bad.cmd") then Delete(GetScriptId()) end  -- want: client-key, delete-self
	server.update = nil                                     -- want: callback-nil
	GetUserName()                                           -- want: internal-function
	FindEntities("", true)                                  -- want: find-all-empty
	FindEntities("", true, "body")
	FindEntities("loot", true)
	SetPlayerHealth(1)                                      -- want: host-player
	SetPlayerHealth(1) -- check: ignore host-player
	ClientCall(0, "client.nope")                            -- want: call-missing, per-tick-effect
	ClientCall(0, "hello")                                  -- want: call-name, per-tick-effect
	local fn = "client.hello"
	ClientCall(0, fn)                                       -- want: call-variable, per-tick-effect
	if client then SetCameraFov(90) end
	for p in Players() do GetPlayerTransform(p) end
end
function server.update(dt) ConstrainPosition(1, 2, Vec(), Vec(), 1) end
function server.request(p) SetPlayerHealth(1, p) end
function client.hello() PushAll() end
function client.tick(dt)
	Replaced()
	shared.mine = 1                                         -- want: shared-write-client
	HudText()
	local a = GetInt("level.bad.score")                     -- want: unsynced-key
	local b = GetInt("level.bad.synced")
	SetBool("level.bad.cmd", true)
	ServerCall("server.request", GetLocalPlayer())
	function client.render(dt) end                          -- want: callback-late
	if server then MakeHole(Vec(), 1) end
	StepShell({ doWorld = false })
	local hole = shared.doWorld and FlagDig or GetTime
	hole()
	Dig()
	if Spectating then SetPlayerHealth(1, 1) end            -- nothing ever sets Spectating
	if hit then SetPlayerHealth(1, 1) end                   -- want: wrong-side
end
hit = 1
Spectating = Spectating
function StepShell(shell)
	local doWorld = shell.doWorld ~= false
	if doWorld then Explosion(Vec(), 1) end                 -- want: wrong-side-flag
	if not doWorld then return end
	Dig()
end
function FlagDig() MakeHole(Vec(), 2) end                   -- want: wrong-side-flag
function Dig() MakeHole(Vec(), 1) end                       -- want: wrong-side
function Replaced() return 1 end                            -- bad.lua loads last: this one runs, not helpers.lua's
function client.draw() HudText() end
