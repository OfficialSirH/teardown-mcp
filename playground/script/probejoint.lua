#version 2
-- Probe (2026-12-10): bodies and joints after every physics step (teardown_modtest.exe build 0x6b17ca5e).
-- Not part of the playground level. Spawn it from the bridge (run_lua, server side):
--   Spawn('<script file="MOD/../mcp-playground/script/probejoint.lua"/>', Transform())
-- Watch list: level.mcpjoint.bn, level.mcpjoint.b<i> (body handles), level.mcpjoint.jn, level.mcpjoint.j<i> (joints).
-- While level.mcpjoint.on is set, server.postUpdate (once per physics step, after it) appends a line
--   level.mcpjoint.n, level.mcpjoint.l<k> = "step | x y z vx vy vz wx wy wz qx qy qz qw | ... | broken movement | ..."
-- (one group per body, then one per joint), at most level.mcpjoint.max lines (default 600). Set n to 0 to start again.
local step = 0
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
		out[#out + 1] = string.format("%.5f %.5f %.5f %.5f %.5f %.5f %.5f %.5f %.5f %.6f %.6f %.6f %.6f", t.pos[1], t.pos[2],
			t.pos[3], v[1], v[2], v[3], w[1], w[2], w[3], t.rot[1], t.rot[2], t.rot[3], t.rot[4])
	end
	for i = 1, GetInt("level.mcpjoint.jn") do
		local j = GetInt("level.mcpjoint.j" .. i)
		out[#out + 1] = string.format("%d %.5f", IsJointBroken(j) and 1 or 0, GetJointMovement(j))
	end
	SetInt("level.mcpjoint.n", n)
	SetString("level.mcpjoint.l" .. n, table.concat(out, " | "))
end
