#version 2
-- Probe: in which tick a posted event can be read, counted in the probe's own server ticks.
-- Not part of the playground level. Spawn it from the bridge (run_lua, server side):
--   Spawn('<script file="MOD/../mcp-playground/script/probeeventframe.lua"/>', Transform())
-- Each server tick it writes level.mcpevf.frame = its tick number. In the first tick that sees
-- level.mcpevf.mark = 1 it posts "mcpself" itself and notes "<tick> posted <count right after>".
-- For every tick in which GetEventCount("mcpself"), ("mcpevf") or ("playerhurt") is above 0 it
-- appends "<tick> <name> <count>". Lines: level.mcpevf.<i>, their count in level.mcpevf.n.
-- (GetTime() is per script, so ticks are counted here instead.)

local f = 0
local posted = false

local function line(s)
	local n = GetInt("level.mcpevf.n") + 1
	SetInt("level.mcpevf.n", n)
	if n <= 100 then SetString("level.mcpevf." .. n, s) end
end

local function note(name)
	local c = GetEventCount(name)
	if c > 0 then line(f .. " " .. name .. " " .. c) end
end

function server.tick()
	f = f + 1
	SetInt("level.mcpevf.frame", f)
	note("mcpself")
	note("mcpevf")
	note("playerhurt")
	if not posted and GetInt("level.mcpevf.mark") == 1 then
		posted = true
		PostEvent("mcpself", 1)
		line(f .. " posted " .. GetEventCount("mcpself"))
	end
end
