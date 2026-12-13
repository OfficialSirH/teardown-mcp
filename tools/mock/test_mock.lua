-- Tests for teardown_mock.lua:  lua5.1 tools/mock/test_mock.lua
-- Each check states an engine fact from quirks.md (measured in the game) that the mock must follow.

local here = debug.getinfo(1, "S").source:sub(2):gsub("\\", "/"):match("^(.*)/[^/]*$") or "."
local Mock = dofile(here .. "/teardown_mock.lua")
local tmp = (os.getenv("TEMP") or os.getenv("TMPDIR") or "/tmp"):gsub("\\", "/") .. "/teardown_mock_test"
local made = {}
local function file(name, text)
	local p = tmp .. "_" .. name
	local f = assert(io.open(p, "wb"))
	f:write(text)
	f:close()
	made[#made + 1] = p
	return p
end
local failed, passed = 0, 0
local function check(ok, what)
	if ok then passed = passed + 1 else failed = failed + 1 print("FAIL " .. what) end
end
local function near(a, b, eps) return math.abs(a - b) < (eps or 1e-3) end
local function has(s, kind, text)
	for _, f in ipairs(s:findings(kind)) do if not text or (f.where .. " " .. f.message):find(text, 1, true) then return f end end
end
local count = 0
local function session(src, opts)
	count = count + 1
	opts = opts or {}
	opts.script = file("s" .. count .. ".lua", "#version 2\n" .. src)
	return Mock.session(opts)
end

-- math: values measured in the game (quirks.md section 7)
local M = Mock.math
local v = M.QuatRotateVec({ 0.2, 0.4, 0.1, 2 }, M.Vec(0, 0, -50))
check(near(v[1], -82, 1) and near(v[2], 36, 1) and near(v[3], -351, 1), "QuatRotateVec does not normalize")
check(near(M.VecNormalize(M.Vec())[3], 1), "VecNormalize of zero is (0, 0, 1)")
v = M.VecSub({ 1, 2 }, { 0, 0, 0 })
check(v[1] == 1 and v[2] == 2 and v[3] == 0, "short vectors count as zeros")
v = M.VecSub(nil, { 1, 2, 3 })
check(v[1] == -1, "nil counts as the zero vector")
local q = M.QuatEuler(20, 30, 40)
local ex, ey, ez = M.GetQuatEuler(q)
check(near(ex, 20) and near(ey, 30) and near(ez, 40), "GetQuatEuler undoes QuatEuler")
v = M.QuatRotateVec(M.QuatLookAt(M.Vec(0, 0, 0), M.Vec(0, 0, 5)), M.Vec(0, 0, -1))
check(near(v[3], 1), "QuatLookAt points -z at the target")
local t = M.Transform(M.Vec(1, 2, 3), q)
v = M.TransformToLocalPoint(t, M.TransformToParentPoint(t, M.Vec(4, 5, 6)))
check(near(v[1], 4) and near(v[2], 5) and near(v[3], 6), "to parent and back")

-- halves
local s = session([[
g = "both"
function server.init() onlyServer = 1 shared.a = { n = 1 } end
function client.init() got = shared.a and shared.a.n end
function server.tick() serverSees = client end
function client.tick() clientSees = server; ui = UiText end
function client.draw() drawUi = UiText end
]])
s:run(0.1)
check(s.host.server.env.g == "both" and s.host.client.env.g == "both", "top-level code runs in both halves")
check(s.host.client.env.onlyServer == nil, "globals are not shared between halves")
check(s.host.server.env.serverSees == nil and s.host.client.env.clientSees == nil, "the other half's table is dropped")
check(s.joiners[1].client.env.got == 1, "shared is there in client.init")
check(s.host.client.env.ui == nil and s.host.client.env.drawUi ~= nil, "Ui functions exist only in client.draw")

-- tool ammo (quirks.md, "The built-in tools in play")
s = session([[
function server.tick()
	for _, t in ipairs({ "sledge", "leafblower", "blowtorch", "plank", "rifle" }) do SetToolAmmo(t, 2.5, 1) end
	ammo = { GetToolAmmo("sledge", 1), GetToolAmmo("leafblower", 1), GetToolAmmo("blowtorch", 1), GetToolAmmo("plank", 1), GetToolAmmo("rifle", 1) }
end
]])
s:run(0.1)
local am = s.host.server.env.ammo
check(am[1] == 1 and am[2] == 1, "sledge and leaf blower ammo is always 1")
check(am[3] == 2.5 and am[4] == 2 and am[5] == 2, "blowtorch ammo keeps a fraction, plank and rifle store whole numbers")

-- wrong side: that half stops after the callback, the other goes on
s = session([[
function client.tick() n = (n or 0) + 1 if n == 3 then SetPlayerVelocity(Vec(0, 1, 0)) after = true end end
function server.tick() n = (n or 0) + 1 end
]])
s:run(0.5)
check(s.host.client.env.n == 3 and s.host.client.env.after, "a wrong-side call stops the half after its callback")
check(s.host.server.env.n == 30, "the other half keeps running")
check(has(s, "wrong-side", "SetPlayerVelocity"), "wrong-side is reported")

-- registry
s = session([[
function server.init()
	SetInt("level.t.plain", 7) SetInt("level.t.Synced", 8, true) SetString("level.t.s", true, true)
end
function client.tick() a, b, c = GetInt("level.t.plain"), GetInt("level.t.synced"), ListKeys("level.t") end
function client.init() if GetLocalPlayer() == 2 then SetInt("level.t.mine", 1, true) end end
function server.tick() mine = GetInt("level.t.mine") end
]], { joiners = 1 })
s:run(0.1)
check(s.host.client.env.a == 7, "the host's client sees unsynced keys")
check(s.joiners[1].client.env.a == 0 and s.joiners[1].client.env.b == 8, "joined clients get synced keys only")
check(s.host.server.env.mine == 0, "a joined client's writes never reach the server")
check(has(s, "unsynced-key", "level.t.plain"), "an unsynced read is reported")
check(table.concat(s.host.client.env.c, " ") == "plain s synced", "keys are lower case")
s = session([[
function server.init()
	SetString("level.u.same", "v") SetString("level.u.same", "v", true)
	SetString("level.u.t", "true") SetFloat("level.u.f", 0.1)
end
function server.tick() tb, ft = GetBool("level.u.t"), GetString("level.u.f") end
function client.tick() same = GetString("level.u.same") end
]], { joiners = 1 })
s:run(0.1)
check(s.joiners[1].client.env.same == "", "writing the same value again with sync sends nothing")
check(s.host.server.env.tb == false, "GetBool is true only for the text 1")
check(s.host.server.env.ft == "0.1000000015", "SetFloat stores the 32-bit float's text")

-- events: read in the frame after the post, and only in that frame (quirks.md, "Engine events")
s = session([[
f = 0
function server.tick()
	f = f + 1
	if f == 2 then PostEvent("x", 1) now = GetEventCount("x") end
	if f == 3 then nextf = GetEventCount("x") end
	if f == 4 then after = GetEventCount("x") end
end
]], { joiners = 0 })
s:run(0.2)
local ev = s.host.server.env
check(ev.now == 0 and ev.nextf == 1 and ev.after == 0, "an event is read in the next frame only")

-- sounds: handles per script half, from 1; the same kind and path give the same handle (quirks.md "Sounds")
s = session([[
function server.init() h = { LoadSound("a.ogg"), LoadSound("a.ogg"), LoadSound("b.ogg"), LoadLoop("c.ogg"), LoadLoop("c.ogg") } end
function client.init() h = { LoadSound("b.ogg") } end
]], { joiners = 0 })
s:run(0.1)
check(table.concat(s.host.server.env.h, " ") == "1 1 2 3 3" and s.host.client.env.h[1] == 1,
	"sound handles are numbered per script half")

-- queries: the filter is used by one query and reset at the start of each callback (quirks.md section 5)
s = session([[
f = 0
local function ray() local hit, d = QueryRaycast(Vec(0, 1, 0), Vec(0, -1, 0), 10) return hit, d end
function server.tick()
	f = f + 1
	if f == 2 then
		QueryRequire("dynamic")
		req, reqd = ray()
		again = ray()
		QueryRequire("dynamic")
		pending = true
	end
end
function server.update() if pending then pending = false upd = ray() end end
]], { joiners = 0 })
s:run(0.2)
local q = s.host.server.env
check(q.req == false and q.reqd == 10 and q.again == true and q.upd == true,
	"the query filter lasts for one query and one callback; a miss returns the full distance")

-- Delete on a vehicle's body deletes the vehicle (quirks.md "Deleting things")
s = session([[
function server.tick()
	if done then return end
	done = true
	for _, h in ipairs(Spawn('<vehicle><body><voxbox size="4 2 8"/></body></vehicle>', Transform(Vec(0, 5, 0)))) do
		if GetEntityType(h) == "vehicle" then v = h end
	end
	Delete(GetVehicleBody(v))
	valid = IsHandleValid(v)
end
]], { joiners = 0 })
s:run(0.1)
check(s.host.server.env.v ~= nil and s.host.server.env.valid == false, "deleting a vehicle's body deletes the vehicle")

-- clocks: tick and render count frame times, update and postUpdate tick steps (quirks.md section 1)
s = session([[
function server.tick() tt, ts = GetTime(), GetTimeStep() end
function server.update() ut, us = GetTime(), GetTimeStep() end
function server.postUpdate() pt = GetTime() end
function client.tick() ct = GetTime() end
function client.render() rt = GetTime() end
]], { joiners = 0, fps = 45 })
s:run(10 / 45)
local sv, cl = s.host.server.env, s.host.client.env
check(near(sv.ts, 1 / 45) and near(sv.us, 1 / 60) and near(sv.pt, sv.ut) and near(cl.rt, cl.ct) and math.abs(sv.ut - sv.tt) > 1e-4,
	"GetTime has a frame clock (tick, render) and a tick-step clock (update, postUpdate)")

-- FindEntities without tag and type finds nothing when global (quirks.md section 5)
s = session([[
function server.init()
	local b = Spawn('<body><voxbox size="2 2 2"/></body>', Transform())
	any, typed, tagged = #FindEntities("", true), #FindEntities("", true, "Body"), #FindEntities("nosuchtag", true)
end
]], { joiners = 0 })
s:run(0.1)
local e = s.host.server.env
check(e.any == 0 and e.typed >= 1 and e.tagged == 0, "FindEntities(\"\", true) finds nothing; with a type it does")

-- Bodies below an animator: the cases the dedicated-server session measured (2026-12-13)
s = session([[
function server.init()
	local hs = Spawn('<animator><body dynamic="true"><voxbox size="2 2 2"/></body><body dynamic="true"><vox/></body>'
		.. '<body dynamic="true"><vox tags="noproxyshape"/></body><body dynamic="true"><vox tags="noproxyshape" collide="false"/></body>'
		.. '<vox prop="true"/><vox prop="true" tags="attachment noproxyshape" collide="false" scale="0.5"/></animator>', Transform())
	dyn = {}
	for _, h in ipairs(hs) do if GetEntityType(h) == "body" then dyn[#dyn + 1] = IsBodyDynamic(h) end end
	free = IsBodyDynamic(Spawn('<body dynamic="true"><vox/></body>', Transform())[1])
end
]], { joiners = 0 })
s:run(0.1)
e = s.host.server.env
check(e.dyn and #e.dyn == 6 and not e.dyn[1] and not e.dyn[2] and e.dyn[3] and not e.dyn[4] and not e.dyn[5] and e.dyn[6]
	and e.free == true, "below an animator: voxbox, vox, non-colliding noproxyshape vox and prop vox static; noproxyshape vox and the hood dynamic")

-- shared
s = session([[
function server.init() shared.list = { { x = 1 }, { x = 2 }, { x = 3 } } shared.n = 0 end
function server.tick() shared.n = shared.n + 1 if MODE == "replace" then shared.list = { { x = 1 }, { x = 2 }, { x = 3 } } end end
function client.tick() if WRITE then shared.mine = 5 end n = shared.n x = shared.list[2].x end
]], { joiners = 1 })
s:run(1)
check(s.joiners[1].client.env.n == 60 and s.joiners[1].client.env.x == 2, "shared reaches a joined client")
check(s.traffic.shared_changed == 60 and s.traffic.shared_resent == 0, "only changed values are counted")
s.host.server.env.MODE = "replace"
s:run(1)
check(s.traffic.shared_resent == 180, "replaced tables count as resent values")
s.joiners[1].client.env.WRITE = true
s:run(0.1)
check(has(s, "shared-write-client", "shared.mine") and s.host.server.env.shared.mine == nil, "a client's write to shared stays local")

-- calls
s = session([[
function server.ask(p, t) who, val = p, t.v end
function client.hello(x) hello = (hello or 0) + x end
function client.init() if GetLocalPlayer() == 2 then ServerCall("server.ask", 1, { v = 3 }) end end
function server.tick() k = (k or 0) + 1 if k == 5 then ClientCall(0, "client.hello", 1) ClientCall(3, "client.hello", 10) ClientCall(0, "client.nope") end end
]])
s:run(0.3)
check(s.host.server.env.who == 1 and s.host.server.env.val == 3, "ServerCall brings the arguments, not the caller")
check(s.host.client.env.hello == 1 and s.joiners[2].client.env.hello == 11, "ClientCall to all and to one player")
check(has(s, "call-missing", "client.nope"), "an unknown function is reported")
s = session([[function server.init() ClientCall(0, "client.x") end function client.x() end]])
check(has(s, "clientcall-in-init"), "ClientCall is refused in init")

-- entities
s = session([[
function server.init() b = Spawn('<body dynamic="true" tags="crate kind=2"><voxbox size="10 10 10"/></body>', Transform(Vec(1, 2, 3)))[1] end
function client.init()
	f = FindBody("crate", true) kind = GetTagValue(f, "kind")
	ok, err = pcall(SetBodyTransform, f, Transform())
	own = Spawn('<body><voxbox size="2 2 2"/></body>', Transform())[1]
	ok2 = pcall(SetBodyTransform, own, Transform(Vec(9, 9, 9)))
end
function server.tick() SetBodyTransform(b, Transform(Vec(5, 0, 0))) end
function client.tick() x = GetBodyTransform(f).pos[1] end
function client.render() rok = pcall(SetBodyTransform, f, Transform(Vec(8, 0, 0))) rx = GetBodyTransform(f).pos[1] rt = pcall(SetTag, f, "y") end
]])
s:run(0.1)
local c = s.joiners[1].client.env
check(c.f == s.host.server.env.b and c.f > 0 and c.kind == "2" and c.x == 5, "server entities have the same handle everywhere")
check(c.ok == false and tostring(c.err):find("server authored"), "a client cannot change a server entity")
check(c.rok and c.rx == 8 and c.rt == false, "client.render may move a server body for drawing, and only move it")
check(c.own < 0 and c.ok2, "a client's own entities have negative handles")
check(s.joiners[2].client.env.own ~= nil and s.entities[c.own], "each client spawns its own")

-- Constrain* requests wait for the physics step: deleting their body before it leaves a stale request
-- (server halves always; client halves only for a vehicle, whose Delete takes no body's request out)
s = session([[
BOX = '<body dynamic="true"><voxbox size="10 10 10"/></body>'
local function body(xml) for _, h in ipairs(Spawn(xml, Transform())) do if GetEntityType(h) == "body" then return h end end end
function server.update()
	n = (n or 0) + 1
	if n == 1 then a = body(BOX) ConstrainVelocity(a, 0, Vec(), Vec(0, 1, 0), 1) Delete(a) end   -- want: reported
	if n == 2 then b = body(BOX) ConstrainPosition(b, 0, Vec(), Vec(), 1) end
	if n == 3 then Delete(b) end                                                                   -- next step: fine
	if n == 4 then c = body(BOX) Delete(c) ConstrainOrientation(c, 0, Quat(), Quat(), 1) end      -- dead handle: fine
end
function server.postUpdate() if n == 5 then d = body(BOX) ConstrainVelocity(d, 0, Vec(), Vec(), 1) Delete(d) end end
function client.update()
	k = (k or 0) + 1
	if k == 1 then e = body(BOX) ConstrainVelocity(e, 0, Vec(), Vec(), 1) Delete(e) end   -- body handle: cleaned
	if k == 2 then
		local hs = Spawn('<vehicle><body dynamic="true"><voxbox size="10 10 10"/></body></vehicle>', Transform())
		for _, h in ipairs(hs) do if GetEntityType(h) == "body" then f = h elseif GetEntityType(h) == "vehicle" then v = h end end
		ConstrainVelocity(f, 0, Vec(), Vec(), 1) Delete(v)                                   -- want: reported
	end
end
]], { joiners = 0 })
s:run(0.2)
local cd = s:findings("constrain-deleted")
local function cd_has(pat) for _, f in ipairs(cd) do if f.message:find(pat) then return true end end end
check(#cd == 3, "three stale Constrain* requests reported (" .. #cd .. ")")
check(cd_has("constrained in server code") and cd_has("constrained in client code"), "server constrain + delete, client vehicle delete")
s = session([[
#include "script/include/player.lua"
joined, left = {}, {}
function server.tick()
	for p in PlayersAdded() do joined[#joined + 1] = p end
	for p in PlayersRemoved() do left[#left + 1] = p end
	for p in Players() do if InputPressed("interact", p) then shared.last = p end end
	if InputPressed("x") then end
end
function server.init() shared.start = 1 SetInt("level.j", 4, true) end
function client.init() start, j = shared.start, GetInt("level.j") end
]])
s:run(0.1)
s:press(3, "interact")
s:run(0.05)
check(s.joiners[1].client.env.shared.last == 3, "input of a given player")
check(has(s, "host-player", "InputPressed"), "a player call without an id is reported on the server")
s:leave(2)
s:run(0.05)
local late = s:join()
s:run(0.05)
local e = s.host.server.env
check(table.concat(e.joined, " ") == "1 2 3 4" and table.concat(e.left, " ") == "2", "joins and leaves are reported once; ids are not reused")
check(late.client.env.start == 1 and late.client.env.j == 4, "a late joiner gets shared and synced keys")

-- clocks, errors, callbacks
s = session([[
function client.init() t = GetTime() end
function server.init() t = GetTime() end
function client.tick() local x = nothing.field end
function server.tick() server.update = nil function server.postUpdate() late = true end end
function server.update() end
]], { joiners = 1 })
s:run(0.2)
check(s.host.server.env.t ~= s.joiners[1].client.env.t, "GetTime differs between machines")
check(has(s, "lua-error", "nothing") and has(s, "lua-error", "nothing").count > 5, "a Lua error does not stop the script")
check(has(s, "callback-nil"), "a callback set to nil is reported")
check(s.host.server.env.late == nil and has(s, "callback-late"), "a callback set after loading is never called")

-- loading: API calls at the top level, includes
s = session([[
A = GetInt("level.x") ok, err = pcall(FindBody, "x")
]])
check(s.host.server.env.A == 0, "registry reads work while the file loads")
check(s.host.server.env.ok == false and tostring(s.host.server.env.err):find("before init"), "FindBody does not")
file("inc_a.lua", "local hidden = 1 A = 'from include' seen = EARLY")
s = session([[
EARLY = 1
--[=[
#include "teardown_mock_test_inc_a.lua"
]=]
B = A
C = hidden
]])
e = s.host.server.env
check(e.B == "from include", "an include inside a comment is loaded")
check(e.seen == nil and e.C == nil, "includes run first, as their own chunk")
s = session('#include "not_there.lua"\n')
check(has(s, "missing-include"), "a missing include is reported")

-- endless loops are stopped
s = session("function server.tick() while true do end end", { limit = 1e6, joiners = 0 })
s:run()
check(has(s, "lua-error", "too long"), "an endless loop is stopped")

-- the single-environment interface
local env = Mock.load(file("legacy.lua", "#version 2\nfunction server.tick() ShakeCamera(1) SetPlayerHealth(1, 1) end"))
env.server.tick()
check(env.violations.ShakeCamera and not env.violations.SetPlayerHealth and env.calls.SetPlayerHealth == 1, "Mock.load records calls")

for _, p in ipairs(made) do os.remove(p) end
print(failed == 0 and ("ok (" .. passed .. " checks)") or (failed .. " of " .. passed + failed .. " failed"))
os.exit(failed == 0 and 0 or 1)
