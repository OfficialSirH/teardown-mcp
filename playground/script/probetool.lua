#version 2
-- Probe (2026-12-10, teardown_modtest.exe build 0x6b17ca5e): what the built-in tools do when the host uses them.
-- Spawn: Spawn('<script file="MOD/../mcp-playground/script/probetool.lua"/>', Transform()); use the tool with
-- send_input; read level.mcptool with registry_get. ClearKey("level.mcptool") between runs (the watch list too).
-- Watch list (set it): level.mcptool.n and level.mcptool.shape<i> (shapes), level.mcptool.body (one body).
-- Client half of the host, times from this half's GetTime():
--   pressn, press<k> / reln, rel<k>: times usetool was pressed / released
--   hit<i>, lost<i>, vox<i>: first time shape i lost voxels, how many it had lost then, its count now
--   dropn, drop<k>: "time i lost" for every frame in which watched shape i lost voxels
--   bvt, bv0, bv1: first time the watched body's speed changed by more than 0.05 m/s, speed before and after;
--   bvv, bav: its velocity and angular velocity then; bcom: its centre of mass in the world the frame before
--   bombn, bomb<k>: "time first seen, time gone, speed when first seen, vx vy vz" of shapes tagged bomb
-- Both halves: tooln, tool<k> = "time half tool" when player 1's tool changes (each half's own clock).
-- Server half: expln, expl<k> = "time x y z size" of explosion events (its own clock).
local base = {}
local last = {}
local seen = {}
local prevV = nil
local prevC = nil
local function add(list, v)
	local k = GetInt("level.mcptool." .. list .. "n") + 1
	SetInt("level.mcptool." .. list .. "n", k)
	SetString("level.mcptool." .. list .. k, v)
end

local lastToolC, lastToolS = "", ""
function client.tick(dt)
	local t = GetTime()
	local tc = GetPlayerTool()
	if tc ~= lastToolC then add("tool", string.format("%.3f client %s", t, tc)) lastToolC = tc end
	if InputPressed("usetool") then add("press", string.format("%.3f", t)) end
	if InputReleased("usetool") then add("rel", string.format("%.3f", t)) end
	for i = 1, GetInt("level.mcptool.n") do
		local s = GetInt("level.mcptool.shape" .. i)
		local c = 0
		if s ~= 0 and IsHandleValid(s) then c = GetShapeVoxelCount(s) end
		if base[s] == nil then base[s] = c end
		if last[s] and c < last[s] then add("drop", string.format("%.3f %d %d", t, i, last[s] - c)) end
		last[s] = c
		if c < base[s] and not HasKey("level.mcptool.hit" .. i) then
			SetString("level.mcptool.hit" .. i, string.format("%.3f", t))
			SetInt("level.mcptool.lost" .. i, base[s] - c)
		end
		SetInt("level.mcptool.vox" .. i, c)
	end
	local b = GetInt("level.mcptool.body")
	if b ~= 0 and IsHandleValid(b) then
		local v = VecLength(GetBodyVelocity(b))
		if prevV and math.abs(v - prevV) > 0.05 and not HasKey("level.mcptool.bvt") then
			SetString("level.mcptool.bvt", string.format("%.3f", t))
			SetFloat("level.mcptool.bv0", prevV)
			SetFloat("level.mcptool.bv1", v)
			local vv, av = GetBodyVelocity(b), GetBodyAngularVelocity(b)
			SetString("level.mcptool.bvv", string.format("%.4f %.4f %.4f", vv[1], vv[2], vv[3]))
			SetString("level.mcptool.bav", string.format("%.4f %.4f %.4f", av[1], av[2], av[3]))
			SetString("level.mcptool.bcom", string.format("%.4f %.4f %.4f", prevC[1], prevC[2], prevC[3]))
		end
		prevV = v
		prevC = TransformToParentPoint(GetBodyTransform(b), GetBodyCenterOfMass(b))
	else
		prevV = nil
	end
	local now = {}
	for _, s in ipairs(FindShapes("bomb", true)) do
		now[s] = true
		if not seen[s] then
			local vel = GetBodyVelocity(GetShapeBody(s))
			seen[s] = { t = t, v = vel }
		end
	end
	for s, r in pairs(seen) do
		if not now[s] and not r.done then
			r.done = true
			add("bomb", string.format("%.3f %.3f %.3f %.3f %.3f %.3f", r.t, t, VecLength(r.v), r.v[1], r.v[2], r.v[3]))
		end
	end
end

function server.tick(dt)
	local ts = GetPlayerTool(1)
	if ts ~= lastToolS then add("tool", string.format("%.3f server %s", GetTime(), ts)) lastToolS = ts end
	for i = 1, GetEventCount("explosion") do
		local pos, size = GetEvent("explosion", i)
		add("expl", string.format("%.3f %.2f %.2f %.2f %.2f", GetTime(), pos[1], pos[2], pos[3], size))
	end
end
