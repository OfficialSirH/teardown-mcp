#version 2
#include "script/include/player.lua"
local state = { items = {} }
local function drawHud() UiText(tostring(shared.n or 0)) end
local function onHit(x, y, z) PlaySound(snd, Vec(x, y, z)) end
local ops = { heal = function(p) SetPlayerHealth(1, p) end }
function client.hit(x, y, z) onHit(x, y, z) end
function server.init() shared.n = 0 end
function server.tick(dt)
	for p in Players() do
		if InputPressed("interact", p) then
			shared.n = shared.n + 1
			ops.heal(p)
			ClientCall(0, "client.hit", 1, 2, 3)
		end
	end
	SetInt("level.good.n", shared.n, true)
end
function server.ask(p) ops.heal(p) end
function client.init() snd = LoadSound("clickdown.ogg") end
function client.tick(dt)
	if InputPressed("h") then ServerCall("server.ask", GetLocalPlayer()) end
	n = GetInt("level.good.n")
end
function client.draw() drawHud() end
