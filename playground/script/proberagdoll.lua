#version 2
-- Probe (2026-12-10): a player's ragdoll on each machine (teardown_modtest.exe build 0x6b17ca5e).
-- Not part of the playground level. Spawn it from the bridge (run_lua, server side):
--   Spawn('<script file="MOD/../mcp-playground/script/proberagdoll.lua"/>', Transform())
-- Set level.mcpragdoll.player (synced) to the player to watch, then level.mcpragdoll.on (synced) to log.
-- Each frame while on, the client half of every machine logs that player's character bodies (each body once:
-- GetPlayerBodies lists some twice), in that machine's own registry (read with side client / remote):
--   level.mcpragdoll.cn, level.mcpragdoll.c<k> = "time bodies mass px py pz cx cy cz health"
--     (total mass, momentum, mass-weighted centre)
-- and the host's server half: level.mcpragdoll.sn, level.mcpragdoll.s<k> = "time health vx vy vz" of that player.
-- At most 900 lines each; set the counters to 0 to start again (on each machine).

local function add(prefix, s)
	local key = "level.mcpragdoll." .. prefix
	local n = GetInt(key .. "n") + 1
	if n > 900 then return end
	SetInt(key .. "n", n)
	SetString(key .. n, s)
end

function server.tick()
	local p = GetInt("level.mcpragdoll.player")
	if p > 0 and GetBool("level.mcpragdoll.on") then
		local v = GetPlayerVelocity(p)
		add("s", string.format("%.3f %.4f %.3f %.3f %.3f", GetTime(), GetPlayerHealth(p), v[1], v[2], v[3]))
	end
end

function client.tick()
	local p = GetInt("level.mcpragdoll.player")
	if p > 0 and GetBool("level.mcpragdoll.on") then
		local seen, bs = {}, {}
		for _, b in ipairs(GetPlayerBodies(p)) do
			if not seen[b] then
				seen[b] = true
				bs[#bs + 1] = b
			end
		end
		local m, px, py, pz, cx, cy, cz = 0, 0, 0, 0, 0, 0, 0
		for i = 1, #bs do
			local b = bs[i]
			local bm = GetBodyMass(b)
			local v = GetBodyVelocity(b)
			local c = TransformToParentPoint(GetBodyTransform(b), GetBodyCenterOfMass(b))
			m = m + bm
			px, py, pz = px + bm * v[1], py + bm * v[2], pz + bm * v[3]
			cx, cy, cz = cx + bm * c[1], cy + bm * c[2], cz + bm * c[3]
		end
		if m > 0 then cx, cy, cz = cx / m, cy / m, cz / m end
		add("c", string.format("%.3f %d %.2f %.2f %.2f %.2f %.3f %.3f %.3f %.4f", GetTime(), #bs, m, px, py, pz,
			cx, cy, cz, GetPlayerHealth(p)))
	end
end
