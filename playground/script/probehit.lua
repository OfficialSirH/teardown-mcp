#version 2
-- Probe (2026-12-10): player damage (teardown_modtest.exe build 0x6b17ca5e).
-- Not part of the playground level. Spawn it from the bridge (run_lua, server side):
--   Spawn('<script file="MOD/../mcp-playground/script/probehit.lua"/>', Transform())
-- Results (registry_get "level.mcphit"):
--   server side: srv      server updates that saw game.player.hit true
--                vmax     highest speed of the body named by level.mcphit.body (set it from run_lua)
--                vhit     that body's speed in the server update before a player's health first dropped,
--                vnow     and in the update that saw the drop
--                vcon     that body's speed in the update before its first sudden slowdown (its first contact)
--                hmin<p>  lowest health of player p seen in server.update
--                ymin<p>  lowest y of player p seen in server.update
--                evn, ev<i>  playerhurt events seen by server.update: "victim,before,after,attacker"
--   client side (host: side client; joined client: side remote):
--                cli      client ticks that saw game.player.hit true on that machine
--                alive    true once the probe's client half has started there
--   level.mcphit.nodmg (set it): DisablePlayerDamage(1) every server update while it is true
--   level.mcphit.selfhit (set it): once, ApplyPlayerDamage(1, 0.3) right after that; the health lost
--                in that call goes to level.mcphit.selfhitloss
-- Clear level.mcphit (server) before each run; the client counters are per machine.

local function bump(k)
	SetInt(k, GetInt(k) + 1)
end

local prevH = {}
local prevV = 0

local function lower(k, v)
	if not HasKey(k) or v < GetFloat(k) then
		SetFloat(k, v)
	end
end

function server.update(dt)
	if GetBool("level.mcphit.nodmg") then
		DisablePlayerDamage(1)
	end
	if GetBool("level.mcphit.selfhit") then
		SetBool("level.mcphit.selfhit", false)
		local before = GetPlayerHealth(1)
		ApplyPlayerDamage(1, 0.3)
		SetFloat("level.mcphit.selfhitloss", before - GetPlayerHealth(1))
	end
	if GetBool("game.player.hit") then
		bump("level.mcphit.srv")
	end
	local b = GetInt("level.mcphit.body")
	local s = 0
	if b ~= 0 and IsHandleValid(b) then
		s = VecLength(GetBodyVelocity(b))
		if prevV > 0.5 and s < prevV - 0.3 and not HasKey("level.mcphit.vcon") then
			SetFloat("level.mcphit.vcon", prevV)
		end
		if s > GetFloat("level.mcphit.vmax") then
			SetFloat("level.mcphit.vmax", s)
		end
	end
	for _, p in ipairs(GetAllPlayers()) do
		local h = GetPlayerHealth(p)
		if prevH[p] and h < prevH[p] - 0.001 and not HasKey("level.mcphit.vhit") then
			SetFloat("level.mcphit.vhit", prevV)
			SetFloat("level.mcphit.vnow", s)
		end
		prevH[p] = h
		lower("level.mcphit.hmin" .. p, h)
		lower("level.mcphit.ymin" .. p, GetPlayerTransform(p).pos[2])
	end
	prevV = s
	for i = 1, GetEventCount("playerhurt") do
		local v, before, after, attacker = GetEvent("playerhurt", i)
		local k = GetInt("level.mcphit.evn") + 1
		SetInt("level.mcphit.evn", k)
		SetString("level.mcphit.ev" .. k, tostring(v) .. "," .. tostring(before) .. "," .. tostring(after) .. "," .. tostring(attacker))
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
