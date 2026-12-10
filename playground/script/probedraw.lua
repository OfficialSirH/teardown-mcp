#version 2
-- Probe (2026-12-10): which clock GetTime() gives in client.draw (teardown_modtest.exe build 0x6b17ca5e).
-- Not part of the playground level. Spawn it from the bridge (run_lua, server side):
--   Spawn('<script file="MOD/../mcp-playground/script/probedraw.lua"/>', Transform())
-- then SetInt("level.mcpd.mark", 1). Results on the host's client half (registry_get, side client):
--   level.mcpd.<i>  each client callback after the mark: letter (T tick, R render, D draw), GetTime(), GetTimeStep();
--                   90 lines

local n = 0

local function log(letter)
	if n >= 90 or GetInt("level.mcpd.mark") ~= 1 then return end
	n = n + 1
	SetString("level.mcpd." .. n, string.format("%s %.5f %.5f", letter, GetTime(), GetTimeStep()))
end

function client.tick() log("T") end
function client.render() log("R") end
function client.draw() log("D") end
