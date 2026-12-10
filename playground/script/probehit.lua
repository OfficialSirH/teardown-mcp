#version 2
-- Probe (2026-12-10): player damage (teardown_modtest.exe build 0x6b17ca5e).
-- Not part of the playground level. Spawn it from the bridge (run_lua, server side):
--   Spawn('<script file="MOD/../mcp-playground/script/probehit.lua"/>', Transform())
-- Results (registry_get "level.mcphit"):
--   server side: srv      server updates that saw game.player.hit true
--                vmax     highest speed of the body named by level.mcphit.body (set it from run_lua)
--                hmin<p>  lowest health of player p seen in server.update
--                ymin<p>  lowest y of player p seen in server.update
--   client side (host: side client; joined client: side remote):
--                cli      client ticks that saw game.player.hit true on that machine
--                alive    true once the probe's client half has started there
-- Clear level.mcphit (server) before each run; the client counters are per machine.

local function bump(k)
	SetInt(k, GetInt(k) + 1)
end

local function lower(k, v)
	if not HasKey(k) or v < GetFloat(k) then
		SetFloat(k, v)
	end
end

function server.update(dt)
	if GetBool("game.player.hit") then
		bump("level.mcphit.srv")
	end
	local b = GetInt("level.mcphit.body")
	if b ~= 0 and IsHandleValid(b) then
		local s = VecLength(GetBodyVelocity(b))
		if s > GetFloat("level.mcphit.vmax") then
			SetFloat("level.mcphit.vmax", s)
		end
	end
	for _, p in ipairs(GetAllPlayers()) do
		lower("level.mcphit.hmin" .. p, GetPlayerHealth(p))
		lower("level.mcphit.ymin" .. p, GetPlayerTransform(p).pos[2])
	end
end

function client.init()
	SetBool("level.mcphit.alive", true)
end

function client.tick(dt)
	if GetBool("game.player.hit") then
		bump("level.mcphit.cli")
	end
end
