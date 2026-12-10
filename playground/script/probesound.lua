#version 2
-- Probe (2026-12-10, teardown_modtest.exe build 0x6b17ca5e): the loudest sound of each frame on this machine (GetLastSound), logged per machine
-- level.mcpsnd.n and level.mcpsnd.<i> = "time volume x y z"; level.mcpsnd.reset (set it) starts the list again
-- Spawn: Spawn('<script file="MOD/../mcp-playground/script/probesound.lua"/>', Transform()); read with side client
-- (host) and side remote (joined client). The times are the probe's own GetTime(), which differs from the bridge's.
local n = 0
function client.init() SetBool("level.mcpsnd.alive", true) end
function client.tick(dt)
	if GetBool("level.mcpsnd.reset") then
		SetBool("level.mcpsnd.reset", false)
		n = 0
		SetInt("level.mcpsnd.n", 0)
	end
	local v, p = GetLastSound()
	if v and v > 0 and n < 300 then
		n = n + 1
		SetInt("level.mcpsnd.n", n)
		SetString("level.mcpsnd." .. n, string.format("%.3f %.3f %.2f %.2f %.2f", GetTime(), v, p[1], p[2], p[3]))
	end
end
