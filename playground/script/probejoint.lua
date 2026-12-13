#version 2
-- Probe (2026-12-10): bodies and joints after every physics step (teardown_modtest.exe build 0x6b17ca5e).
-- Not part of the playground level. Spawn it from the bridge (run_lua, server side):
--   Spawn('<script file="MOD/../mcp-playground/script/probejoint.lua"/>', Transform())
-- Watch list: level.mcpjoint.bn, level.mcpjoint.b<i> (body handles), level.mcpjoint.jn, level.mcpjoint.j<i> (joints).
-- While level.mcpjoint.on is set, server.postUpdate (once per physics step, after it) appends a line
--   level.mcpjoint.n, level.mcpjoint.l<k> = "step | x y z vx vy vz wx wy wz qx qy qz qw | ... | broken movement | ..."
-- (one group per body, then one per joint), at most level.mcpjoint.max lines (default 600). Set n to 0 to start again.
-- With level.mcpjoint.player set to a player id, a group "P x y z vx vy vz grounded" follows the joints.
-- With level.mcpjoint.full set, every number is written with 9 significant digits (%.9g), enough to give the exact
-- float back; otherwise 5 decimals (6 for rotations).
-- With level.mcpjoint.pull set to a body, server.update gives it the velocity level.mcpjoint.pullx/y/z and no spin before every step.
-- Driving: with level.mcpjoint.vehicle set, server.tick and server.update call DriveVehicle for the coming step (line n + 1) from
-- level.mcpjoint.plan = "from to drive steer handbrake;..." (line numbers, handbrake 0 or 1; no entry: no input),
-- and each line ends with " | drive steer handbrake".
local step = 0
local planText, plan = nil, {}
local input = { 0, 0, 0 }

local function drive()
	local veh = GetInt("level.mcpjoint.vehicle")
	if veh == 0 or not GetBool("level.mcpjoint.on") then return end
	local text = GetString("level.mcpjoint.plan")
	if text ~= planText then
		planText, plan = text, {}
		for a, b, d, s, h in string.gmatch(text, "(%S+) (%S+) (%S+) (%S+) (%S+);") do
			plan[#plan + 1] = { tonumber(a), tonumber(b), tonumber(d), tonumber(s), tonumber(h) }
		end
	end
	local k = GetInt("level.mcpjoint.n") + 1
	input = { 0, 0, 0 }
	for _, p in ipairs(plan) do
		if k >= p[1] and k <= p[2] then input = { p[3], p[4], p[5] } end
	end
	DriveVehicle(veh, input[1], input[2], input[3] == 1)
end

-- Every frame and every step: an input given only in update is dropped in the frames that have no step.
function server.tick() drive() end
function server.update()
	drive()
	local b = GetInt("level.mcpjoint.pull")
	if b ~= 0 and GetBool("level.mcpjoint.on") then
		SetBodyVelocity(b, Vec(GetFloat("level.mcpjoint.pullx"), GetFloat("level.mcpjoint.pully"), GetFloat("level.mcpjoint.pullz")))
		SetBodyAngularVelocity(b, Vec(0, 0, 0))
	end
end
function server.postUpdate()
	step = step + 1
	if not GetBool("level.mcpjoint.on") then return end
	local n = GetInt("level.mcpjoint.n") + 1
	local max = GetInt("level.mcpjoint.max")
	if max == 0 then max = 600 end
	if n > max then return end
	local out = { tostring(step) }
	for i = 1, GetInt("level.mcpjoint.bn") do
		local b = GetInt("level.mcpjoint.b" .. i)
		local t, v, w = GetBodyTransform(b), GetBodyVelocity(b), GetBodyAngularVelocity(b)
		local fmt = GetBool("level.mcpjoint.full") and (string.rep("%.9g ", 12) .. "%.9g")
			or "%.5f %.5f %.5f %.5f %.5f %.5f %.5f %.5f %.5f %.6f %.6f %.6f %.6f"
		out[#out + 1] = string.format(fmt, t.pos[1], t.pos[2], t.pos[3], v[1], v[2], v[3], w[1], w[2], w[3], t.rot[1],
			t.rot[2], t.rot[3], t.rot[4])
	end
	for i = 1, GetInt("level.mcpjoint.jn") do
		local j = GetInt("level.mcpjoint.j" .. i)
		out[#out + 1] = string.format(GetBool("level.mcpjoint.full") and "%d %.9g" or "%d %.5f", IsJointBroken(j) and 1 or 0,
			GetJointMovement(j))
	end
	local pl = GetInt("level.mcpjoint.player")
	if pl ~= 0 then
		local t, v = GetPlayerTransform(pl), GetPlayerVelocity(pl)
		out[#out + 1] = string.format("P %.5f %.5f %.5f %.5f %.5f %.5f %d", t.pos[1], t.pos[2], t.pos[3], v[1], v[2], v[3],
			IsPlayerGrounded(pl) and 1 or 0)
	end
	if GetInt("level.mcpjoint.vehicle") ~= 0 then
		out[#out + 1] = string.format("%g %g %d", input[1], input[2], input[3])
	end
	SetInt("level.mcpjoint.n", n)
	SetString("level.mcpjoint.l" .. n, table.concat(out, " | "))
end
