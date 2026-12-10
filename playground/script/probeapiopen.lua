#version 2
-- Probe (2026-12-10): open points of the script API read in teardown_modtest.exe build 0x6b17ca5e.
-- Not part of the playground level. Spawn it from the bridge (run_lua, server side):
--   Spawn('<script file="MOD/../mcp-playground/script/probeapiopen.lua"/>', Transform())
-- then SetInt("level.mcpx.mark", 1). Results in level.mcpx.*:
--   snd.s / snd.c   handles from LoadSound / LoadLoop in each half's init (same path twice, a new path, a loop)
--   play            PlaySound's return for a loaded handle and for handle 999
--   clk.s.<i>, clk.c.<i>  each callback after the mark: letter (T tick, U update, P postUpdate, R render),
--                   GetTime(), GetTimeStep(); 90 lines per half
--   q               raycasts down from above the player: plain, after QueryRequire("dynamic"), plain again,
--                   and after a QueryRequire("dynamic") made in tick, in the next update and postUpdate
--   own             FindBodies("mcpown") (the script's own list) after spawning two bodies, after deleting one
--                   (same tick), and one tick later; whether the deleted handle is still valid
--   veh             the buggy's vehicle handle valid after Delete of its body (same tick, one tick later)
--   tool            the player's tool after RespawnPlayer with only mcpta and mcptb enabled, before and after
--                   registering mcpta again; game.tool.mcpta.gamemode

local function put(k, v) SetString("level.mcpx." .. k, v) end
local function add(k, v) local old = GetString("level.mcpx." .. k) put(k, old == "" and v or (old .. " | " .. v)) end

local function sounds(half)
	local h = {
		LoadSound("tool_pickup.ogg"), LoadSound("tool_pickup.ogg"), LoadSound("valuable.ogg"),
		LoadLoop("alarm2-loop.ogg"), LoadSound("valuable.ogg"), LoadLoop("alarm2-loop.ogg"),
	}
	put("snd." .. half, table.concat(h, " "))
	return h
end

-- clocks
local function clock(half, letter)
	if GetInt("level.mcpx.mark") ~= 1 then return end
	local k = "clk." .. half
	local n = GetInt("level.mcpx." .. k .. ".n")
	if n >= 90 then return end
	n = n + 1
	SetInt("level.mcpx." .. k .. ".n", n)
	put(k .. "." .. n, string.format("%s %.5f %.5f", letter, GetTime(), GetTimeStep()))
end

-- server
local sh
local step = 0
local rays = {}
local own = {}
local veh = 0
local requireInUpdate = false

local function ray(tag)
	local p = GetPlayerTransform(1).pos
	local o = Vec(p[1], p[2] + 1.0, p[3])
	local hit, dist, normal, shape = QueryRaycast(o, Vec(0, -1, 0), 10)
	local dyn = shape ~= 0 and IsBodyDynamic(GetShapeBody(shape)) or false
	add("q", string.format("%s hit=%s d=%.2f dyn=%s", tag, tostring(hit), dist, tostring(dyn)))
end

local function respawnTool(tag)
	SetPlayerSpawnTool("", 1)
	RespawnPlayer(1)
	add("tool", tag .. " " .. GetPlayerTool(1))
end

function server.init()
	sh = sounds("s")
	RegisterTool("mcpta", "Probe A", "MOD/prefab/blaster.xml", 6)
	RegisterTool("mcptb", "Probe B", "MOD/prefab/blaster.xml", 6)
end

function server.tick()
	clock("s", "T")
	if GetInt("level.mcpx.mark") ~= 1 then return end
	step = step + 1
	if step == 1 then
		put("play", PlaySound(sh[1]) .. " " .. PlaySound(999))
		ray("plain")
		QueryRequire("dynamic")
		ray("require")
		ray("again")
		QueryRequire("dynamic")
		requireInUpdate = true
	elseif step == 2 then
		local p = GetPlayerTransform(1).pos
		local list = Spawn('<group><body tags="mcpown"><voxbox size="2 2 2"/></body>'
			.. '<body tags="mcpown"><voxbox pos="0.5 0 0" size="2 2 2"/></body></group>',
			Transform(Vec(p[1] + 4, p[2] + 6, p[3])))
		local b = FindBodies("mcpown")
		own.del = b[1]
		add("own", "spawned=" .. #list .. " find=" .. #b .. " global=" .. #FindBodies("mcpown", true))
		Delete(own.del)
		add("own", "after delete find=" .. #FindBodies("mcpown") .. " valid=" .. tostring(IsHandleValid(own.del)))
		local v = FindVehicle("", true)
		veh = v
		if v ~= 0 then
			Delete(GetVehicleBody(v))
			put("veh", "vehicle " .. v .. " same tick valid=" .. tostring(IsHandleValid(v)))
		else
			put("veh", "no vehicle")
		end
	elseif step == 3 then
		add("own", "next tick find=" .. #FindBodies("mcpown") .. " valid=" .. tostring(IsHandleValid(own.del)))
		if veh ~= 0 then add("veh", "next tick valid=" .. tostring(IsHandleValid(veh))) end
		for _, id in ipairs(ListKeys("game.tool")) do
			SetToolEnabled(id, id == "mcpta" or id == "mcptb", 1)
		end
		respawnTool("first")
	elseif step == 4 then
		RegisterTool("mcpta", "Probe A", "MOD/prefab/blaster.xml", 6)
		SetToolEnabled("mcpta", true, 1)
		SetToolEnabled("mcptb", true, 1)
		respawnTool("reregistered")
		add("tool", "gamemode=" .. tostring(GetBool("game.tool.mcpta.gamemode")))
	end
end

function server.update()
	clock("s", "U")
	if requireInUpdate then
		requireInUpdate = false
		ray("update after tick require")
		QueryRequire("dynamic")
		put("qpost", "1")
	end
end

function server.postUpdate()
	clock("s", "P")
	if GetString("level.mcpx.qpost") == "1" then
		put("qpost", "2")
		ray("postUpdate after update require")
	end
end

-- client
function client.init() sounds("c") end
function client.tick() clock("c", "T") end
function client.update() clock("c", "U") end
function client.postUpdate() clock("c", "P") end
function client.render() clock("c", "R") end
