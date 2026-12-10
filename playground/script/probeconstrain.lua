#version 2
-- Probe: is a Constrain* request still applied when its body is deleted or destroyed between the call and the
-- physics step? (quirks.md section 1, "Constrain* and deleted bodies"). Not part of the playground level. Spawn it
-- from the bridge (run_lua, server side):
--   Spawn('<script file="MOD/../mcp-playground/script/probeconstrain.lua"/>', Transform())
-- Each half (half = "server" or "client") runs its own cases with its own bodies (the client half's are client-made,
-- negative handles); set its keys with run_lua on that side:
--   level.probecq.<half>.mode     the case (below)
--   level.probecq.<half>.rounds   rounds to run; counts down to 0
--   level.probecq.<half>.queue    further cases to run after that, "mode:rounds,mode:rounds,..." (taken one by one)
--   level.probecq.<half>.stress   K > 0: every physics step spawn K small bodies, constrain each (unless
--                                 level.probecq.<half>.stressmode is "nocon") and delete it; 0 = off.
--                                 stressmode "mix" also allocates other things after each delete (see stress())
-- Results: level.probecq.<half>.n (rounds done), .hits.<mode> (rounds where the request was applied: the witness
--   moved faster than 0.01 m/s or spun faster than 0.05 rad/s), .res.<i> = "mode|witness awake|witness speed|
--   witness spin|A valid after the step|B x speed|A handle|B handle", .steps (stress steps run), .err (last Lua
--   error).
-- Witness X: a 1 m wooden box, put to sleep and left asleep for 5 steps before each round. A: a second 1 m box 15 m
-- away (nothing touches X). One round = one physics step: update does the case, postUpdate reads X.
-- A Constrain* call wakes both of its bodies at once (measured: IsBodyActive(X) true right after the call), so
-- "awake" alone is no hit: a woken witness that got no impulse spins at about 0.006 rad/s.
--   keep        ConstrainVelocity(A, X) and nothing else (positive control: X must wake and move)
--   nocon       Delete(A) without a constraint (negative control: X must stay asleep)
--   delete      ConstrainVelocity(A, X), then Delete(A)
--   deletefirst Delete(A), then ConstrainVelocity(A, X) (a dead handle)
--   angvel      ConstrainAngularVelocity(A, X), then Delete(A)   (angvelkeep: without the Delete, control)
--   position    ConstrainPosition(A, X), then Delete(A)          (positionkeep: control)
--   orient      ConstrainOrientation(A, X), then Delete(A)       (orientkeep: control)
--   vehicle     A is the body of a <vehicle>: ConstrainVelocity(A, X), then Delete(vehicle)
--   vehbody     A is the body of a <vehicle>: ConstrainVelocity(A, X), then Delete(A) (the body handle)
--   shape       ConstrainVelocity(A, X), then Delete(A's only shape)
--   explode     A is a small glass box: ConstrainVelocity(A, X), then Explosion at A
--   explodenc   the same explosion without the constraint (control)
--   tick        ConstrainVelocity(A, X) in tick, Delete(A) in the next update (same frame, before its step)
--   reuse       ConstrainVelocity(A, world, +x, 5 m/s), Delete(A), then spawn B 15 m away: is B pushed along +x?
--   reusenc     the same without the constraint (control)
--   reuseang / reusepos / reuserot   reuse with ConstrainAngularVelocity / ConstrainPosition / ConstrainOrientation of A
--               against the world; "B x speed" is then B's spin for ang and rot, its x speed for pos
-- Leftover: the first one or two rounds right after a round whose constraint acted (keep, angvelkeep, ...) can show
-- motion on both halves alike (spin 0.4 to 0.56, then 0.16 or 0.06); later rounds of the same case do not. Read
-- the later rounds.

local BOX = '<body dynamic="true"><voxbox size="10 10 10" material="wood"/></body>'
local SMALL = '<body dynamic="true"><voxbox size="3 3 3" material="glass"/></body>'
local VEH = '<vehicle><body dynamic="true"><voxbox size="10 10 10" material="metal"/></body></vehicle>'
local TINY = '<body dynamic="true"><voxbox size="2 2 2" material="wood"/></body>'

local function spawnFind(xml, pos)
	local hs = Spawn(xml, Transform(pos), true)
	local body, veh
	for i = 1, #hs do
		local t = GetEntityType(hs[i])
		if t == "body" and not body then body = hs[i] end
		if t == "vehicle" then veh = hs[i] end
	end
	return body, veh
end

local function vlen(v) return math.sqrt(v[1] * v[1] + v[2] * v[2] + v[3] * v[3]) end

local function runner(half)
	local P = "level.probecq." .. half .. "."
	local home = half == "server" and Vec(50, 0, 50) or Vec(50, 0, 90)
	local X, A, Av, B
	local state, mode, quiet, steps = "idle", "", 0, 0
	local r = {}

	local function resetX()
		if not X or not IsHandleValid(X) then X = spawnFind(BOX, home) end
		SetBodyTransform(X, Transform(home))
		SetBodyVelocity(X, Vec(0, 0, 0))
		SetBodyAngularVelocity(X, Vec(0, 0, 0))
		SetBodyActive(X, false)
	end

	local function newA()
		local p = VecAdd(home, Vec(0, 0, 15))
		Av = nil
		if mode == "vehicle" or mode == "vehbody" then
			A, Av = spawnFind(VEH, p)
		elseif mode == "explode" or mode == "explodenc" then
			A = spawnFind(SMALL, VecAdd(p, Vec(0, 0.3, 0)))
		else
			A = spawnFind(BOX, p)
		end
	end

	local function conVel(other)
		ConstrainVelocity(A, other, GetBodyTransform(A).pos, Vec(1, 0, 0), 5)
	end

	local function fire()
		local ta = GetBodyTransform(A)
		if mode == "keep" then
			conVel(X)
		elseif mode == "nocon" then
			Delete(A)
		elseif mode == "delete" or mode == "vehbody" then
			conVel(X)
			Delete(A)
		elseif mode == "deletefirst" then
			Delete(A)
			conVel(X)
		elseif mode == "angvel" or mode == "angvelkeep" then
			ConstrainAngularVelocity(A, X, Vec(0, 1, 0), 5)
			if mode == "angvel" then Delete(A) end
		elseif mode == "position" or mode == "positionkeep" then
			ConstrainPosition(A, X, ta.pos, VecAdd(ta.pos, Vec(3, 0, 0)), 5)
			if mode == "position" then Delete(A) end
		elseif mode == "orient" or mode == "orientkeep" then
			ConstrainOrientation(A, X, ta.rot, QuatEuler(0, 90, 0), 5)
			if mode == "orient" then Delete(A) end
		elseif mode == "vehicle" then
			conVel(X)
			Delete(Av)
		elseif mode == "shape" then
			conVel(X)
			Delete(GetBodyShapes(A)[1])
		elseif mode == "explode" then
			conVel(X)
			Explosion(ta.pos, 1)
		elseif mode == "explodenc" then
			Explosion(ta.pos, 1)
		elseif mode == "reuse" or mode == "reusenc" or mode == "reuseang" or mode == "reusepos" or mode == "reuserot" then
			if mode == "reuse" then conVel(0)
			elseif mode == "reuseang" then ConstrainAngularVelocity(A, 0, Vec(0, 1, 0), 5)
			elseif mode == "reusepos" then ConstrainPosition(A, 0, ta.pos, VecAdd(ta.pos, Vec(3, 0, 0)), 5)
			elseif mode == "reuserot" then ConstrainOrientation(A, 0, ta.rot, QuatEuler(0, 90, 0), 5) end
			Delete(A)
			B = spawnFind(BOX, VecAdd(home, Vec(15, 0, 0)))
		else
			error("unknown mode " .. tostring(mode))
		end
	end

	-- stressmode "mix": after each delete, also allocate other things (registry strings of many lengths, a prefab
	-- with bodies, a hinge, a rope and a light), so the freed body memory is taken by something that is not a body.
	-- "mixlite": the same without the hinge and the rope. "mixnc" / "mixlitenc": the same without the constraint
	-- (controls). The previous step's prefabs are deleted at the start of the next, last spawned first (joints
	-- before their shapes). postUpdate then reads every string back: .corrupt counts strings changed by the physics
	-- step, .sample is the first changed one's length and first changed byte.
	local mixEnts, junkLen = {}, {}
	local MIX = '<group><body dynamic="true"><voxbox size="2 2 2"/><voxbox pos="0.3 0 0" size="2 2 2"/></body>' ..
		'<body dynamic="true" pos="0 0.5 0"><voxbox size="2 2 2"/><joint type="hinge"/></body>' ..
		'<rope><location pos="0 0 0"/><location pos="0 1 0"/></rope><light pos="0 0.5 0"/></group>'
	local MIXLITE = '<group><body dynamic="true"><voxbox size="2 2 2"/><voxbox pos="0.3 0 0" size="2 2 2"/></body>' ..
		'<body dynamic="true" pos="0 0.5 0"><voxbox size="2 2 2"/></body><light pos="0 0.5 0"/></group>'
	local function stress()
		local k = GetInt(P .. "stress")
		if k <= 0 then return end
		local sm = GetString(P .. "stressmode")
		local con = sm ~= "nocon" and sm ~= "mixnc" and sm ~= "mixlitenc"
		local mix = sm:sub(1, 3) == "mix"
		local mixXml = sm:sub(1, 7) == "mixlite" and MIXLITE or MIX
		if mix then
			for i = #mixEnts, 1, -1 do if IsHandleValid(mixEnts[i]) then Delete(mixEnts[i]) end end
			mixEnts = {}
		end
		for i = 1, k do
			local p = VecAdd(home, Vec(30 + (i % 10), 3 + math.floor(i / 10), 0))
			local a = spawnFind(TINY, p)
			if a then
				if con then ConstrainVelocity(a, 0, p, Vec(0, 1, 0), 1) end
				Delete(a)
			end
			if mix then
				local n = 64 + ((steps * k + i) % 120) * 16
				junkLen[i] = n
				SetString(P .. "junk." .. i, string.rep("x", n))
				local hs = Spawn(mixXml, Transform(VecAdd(p, Vec(0, 10, 0))), true)
				for j = 1, #hs do mixEnts[#mixEnts + 1] = hs[j] end
			end
		end
		steps = steps + 1
		if steps % 30 == 0 then SetInt(P .. "steps", steps) end
	end

	local function checkJunk()
		if GetInt(P .. "stress") <= 0 or GetString(P .. "stressmode"):sub(1, 3) ~= "mix" then return end
		for i, n in pairs(junkLen) do
			local s = GetString(P .. "junk." .. i)
			if s ~= string.rep("x", n) then
				SetInt(P .. "corrupt", GetInt(P .. "corrupt") + 1)
				if GetString(P .. "sample") == "" then
					local at = 1
					while at <= #s and s:sub(at, at) == "x" do at = at + 1 end
					SetString(P .. "sample", string.format("len %d (want %d), first change at %d: byte %d", #s, n, at,
						s:byte(at) or -1))
				end
			end
		end
	end

	function r.tick()
		if state == "fire" and mode == "tick" then
			conVel(X)
			state = "tickarmed"
		end
	end

	function r.update()
		stress()
		if state == "idle" then
			local q = GetString(P .. "queue")
			if GetInt(P .. "rounds") <= 0 and q ~= "" then
				local first, rest = q:match("^([^,]*),?(.*)$")
				local m, k = first:match("^([%w]+):(%d+)$")
				SetString(P .. "queue", rest)
				if m then
					SetString(P .. "mode", m)
					SetInt(P .. "rounds", tonumber(k))
				end
			end
			if GetInt(P .. "rounds") > 0 then
				mode = GetString(P .. "mode")
				resetX()
				newA()
				quiet = 0
				state = "settle"
			end
		elseif state == "fire" and mode ~= "tick" then
			fire()
			state = "check"
		elseif state == "tickarmed" then
			Delete(A)
			state = "check"
		elseif state == "cleanup" then
			if Av and IsHandleValid(Av) then Delete(Av) end
			if A and IsHandleValid(A) then Delete(A) end
			if B and IsHandleValid(B) then Delete(B) end
			A, Av, B = nil, nil, nil
			state = "idle"
		end
	end

	function r.postUpdate()
		checkJunk()
		if state == "settle" then
			if IsBodyActive(X) then
				quiet = 0
				resetX()
			else
				quiet = quiet + 1
				if quiet >= 5 then state = "fire" end
			end
		elseif state == "check" then
			local awake = IsBodyActive(X)
			local v, w = vlen(GetBodyVelocity(X)), vlen(GetBodyAngularVelocity(X))
			local bvx = 0
			if B and IsHandleValid(B) then
				if mode == "reuseang" or mode == "reuserot" then bvx = vlen(GetBodyAngularVelocity(B))
				else bvx = GetBodyVelocity(B)[1] end
			end
			local hit
			if mode:sub(1, 5) == "reuse" then hit = math.abs(bvx) > 0.5 else hit = v > 0.01 or w > 0.05 end
			local n = GetInt(P .. "n") + 1
			SetInt(P .. "n", n)
			if hit then SetInt(P .. "hits." .. mode, GetInt(P .. "hits." .. mode) + 1) end
			SetString(P .. "res." .. n, string.format("%s|%s|%.3f|%.3f|%s|%.3f|%s|%s", mode, tostring(awake), v, w,
				tostring(A ~= nil and IsHandleValid(A)), bvx, tostring(A), tostring(B)))
			SetInt(P .. "rounds", GetInt(P .. "rounds") - 1)
			state = "cleanup"
		end
	end

	local function guard(fn)
		return function(...)
			local ok, e = pcall(fn, ...)
			if not ok then
				SetString(P .. "err", tostring(e))
				state = "cleanup"
				SetInt(P .. "rounds", 0)
			end
		end
	end
	return guard(r.tick), guard(r.update), guard(r.postUpdate)
end

server.tick, server.update, server.postUpdate = runner("server")
client.tick, client.update, client.postUpdate = runner("client")
