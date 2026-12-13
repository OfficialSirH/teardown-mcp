-- A mock of Teardown's script engine for plain Lua 5.1: runs a #version 2 script as a host and any
-- number of joined clients, with the engine's rules about halves, the registry, shared, ServerCall /
-- ClientCall and server-owned entities, and reports what would go wrong in multiplayer.
--
--   local Mock = dofile("C:/Projects/Teardown-MCP/tools/mock/teardown_mock.lua")
--   local s = Mock.session{ script = "C:/mods/my mod/main.lua", mod = "C:/mods/my mod", joiners = 2 }
--   s:run(2)                                  -- seconds; callbacks of every machine
--   s:press(2, "interact")                    -- player 2 presses a key for one frame
--   s:run(0.5)
--   assert(s.host.server.env.shared.score == 1)
--   assert(s.joiners[1].client.env.shared.score == 1)
--   s:leave(2); s:join()
--   for _, f in ipairs(s:findings()) do print(f.kind, f.where, f.message, f.count) end
--
-- Mock.load / Mock.includes (also the global MockEngine) load one script into one environment with
-- every API function stubbed and recorded: the mock engine of the Mors Longa project, whose tests
-- run on it unchanged.
--
-- What it does not do: physics, rendering, destruction, sounds. Bodies stay where they are put, rays
-- hit a ground plane at y = 0 and the boxes of entities, everything else returns the default value
-- from script_defs.lua. Details and the engine facts behind it: README.md, quirks.md.

local Mock = {}

local SRC = debug.getinfo(1, "S").source
local HERE = SRC:sub(2):gsub("\\", "/"):match("^(.*)/[^/]*$") or "."

-- ------------------------------------------------------------------ the API table

local API, API_LIST = {}, {}
for line in io.lines(HERE .. "/api.tsv") do
	if line:sub(1, 1) ~= "#" then
		local f = {}
		for part in (line .. "\t"):gmatch("([^\t]*)\t") do f[#f + 1] = part end
		local params = {}
		for p in f[3]:gmatch("[^,]+") do params[#params + 1] = p end
		API[f[1]] = { side = f[2], params = params, player = tonumber(f[4]), ret = f[5], load = f[6] == "load" }
		API_LIST[#API_LIST + 1] = f[1]
	end
end
Mock.API = API

local SERVER_CB = { "init", "tick", "update", "postUpdate" }
local CLIENT_CB = { "init", "tick", "update", "postUpdate", "render", "draw" }

-- ------------------------------------------------------------------ vector math

local M = {}
Mock.math = M
local function n(x) return type(x) == "number" and x or 0 end
local function v3(v)   -- the engine counts missing components and non-tables as 0
	if type(v) ~= "table" then return 0, 0, 0 end
	return n(v[1]), n(v[2]), n(v[3])
end
local function q4(q)
	if type(q) ~= "table" then return 0, 0, 0, 0 end
	return n(q[1]), n(q[2]), n(q[3]), n(q[4])
end
local function unit(q)
	local x, y, z, w = q4(q)
	local l = math.sqrt(x * x + y * y + z * z + w * w)
	if l < 1e-12 then return { 0, 0, 0, 1 } end
	return { x / l, y / l, z / l, w / l }
end
function M.Vec(x, y, z) return { n(x), n(y), n(z) } end
function M.VecCopy(v) return { v3(v) } end
function M.VecAdd(a, b) local x, y, z = v3(a) local u, v, w = v3(b) return { x + u, y + v, z + w } end
function M.VecSub(a, b) local x, y, z = v3(a) local u, v, w = v3(b) return { x - u, y - v, z - w } end
function M.VecScale(a, s) local x, y, z = v3(a) s = n(s) return { x * s, y * s, z * s } end
function M.VecDot(a, b) local x, y, z = v3(a) local u, v, w = v3(b) return x * u + y * v + z * w end
function M.VecLength(a) return math.sqrt(M.VecDot(a, a)) end
function M.VecNormalize(a)
	local l = M.VecLength(a)
	if l < 1e-12 then return { 0, 0, 1 } end
	return M.VecScale(a, 1 / l)
end
function M.VecCross(a, b)
	local x, y, z = v3(a) local u, v, w = v3(b)
	return { y * w - z * v, z * u - x * w, x * v - y * u }
end
function M.VecLerp(a, b, t)
	local x, y, z = v3(a) local u, v, w = v3(b) t = n(t)
	return { x + (u - x) * t, y + (v - y) * t, z + (w - z) * t }
end
function M.VecStr(v) return string.format("%.2f %.2f %.2f", v3(v)) end
function M.Quat(x, y, z, w) if x == nil then return { 0, 0, 0, 1 } end return { n(x), n(y), n(z), n(w) } end
function M.QuatCopy(q) return { q4(q) } end
function M.QuatStr(q) return string.format("%.2f %.2f %.2f %.2f", q4(q)) end
function M.QuatAxisAngle(axis, deg)
	local a = M.VecNormalize(axis)
	local h = math.rad(n(deg)) / 2
	local s = math.sin(h)
	return { a[1] * s, a[2] * s, a[3] * s, math.cos(h) }
end
function M.QuatRotateQuat(a, b)
	local ax, ay, az, aw = q4(a) local bx, by, bz, bw = q4(b)
	return { aw * bx + ax * bw + ay * bz - az * by, aw * by - ax * bz + ay * bw + az * bx,
		aw * bz + ax * by - ay * bx + az * bw, aw * bw - ax * bx - ay * by - az * bz }
end
function M.QuatEuler(x, y, z)   -- Y, then Z, then X
	local qx = M.QuatAxisAngle({ 1, 0, 0 }, x)
	local qy = M.QuatAxisAngle({ 0, 1, 0 }, y)
	local qz = M.QuatAxisAngle({ 0, 0, 1 }, z)
	return M.QuatRotateQuat(M.QuatRotateQuat(qy, qz), qx)
end
-- the rotation matrix of a quaternion as the engine builds it (not normalized)
local function mat(q)
	local x, y, z, w = q4(q)
	return 2 * (w * w + x * x) - 1, 2 * (x * y - w * z), 2 * (x * z + w * y),
		2 * (x * y + w * z), 2 * (w * w + y * y) - 1, 2 * (y * z - w * x),
		2 * (x * z - w * y), 2 * (y * z + w * x), 2 * (w * w + z * z) - 1
end
function M.QuatRotateVec(q, v)
	local a, b, c, d, e, f, g, h, i = mat(q)
	local x, y, z = v3(v)
	return { a * x + b * y + c * z, d * x + e * y + f * z, g * x + h * y + i * z }
end
function M.GetQuatEuler(q)
	local a, b, c, d, e, f, g = mat(unit(q))
	return math.deg(math.atan2(-f, e)), math.deg(math.atan2(-g, a)), math.deg(math.asin(math.max(-1, math.min(1, d))))
end
local function from_axes(X, Y, Z)
	local t = X[1] + Y[2] + Z[3]
	if t > 0 then
		local s = math.sqrt(t + 1) * 2
		return { (Y[3] - Z[2]) / s, (Z[1] - X[3]) / s, (X[2] - Y[1]) / s, s / 4 }
	elseif X[1] > Y[2] and X[1] > Z[3] then
		local s = math.sqrt(1 + X[1] - Y[2] - Z[3]) * 2
		return { s / 4, (X[2] + Y[1]) / s, (Z[1] + X[3]) / s, (Y[3] - Z[2]) / s }
	elseif Y[2] > Z[3] then
		local s = math.sqrt(1 + Y[2] - X[1] - Z[3]) * 2
		return { (X[2] + Y[1]) / s, s / 4, (Y[3] + Z[2]) / s, (Z[1] - X[3]) / s }
	end
	local s = math.sqrt(1 + Z[3] - X[1] - Y[2]) * 2
	return { (Z[1] + X[3]) / s, (Y[3] + Z[2]) / s, s / 4, (X[2] - Y[1]) / s }
end
function M.QuatLookAt(eye, target)   -- -z looks at the target
	local Z = M.VecNormalize(M.VecSub(eye, target))
	local X = M.VecCross({ 0, 1, 0 }, Z)
	if M.VecLength(X) < 1e-6 then X = { 1, 0, 0 } end
	X = M.VecNormalize(X)
	return from_axes(X, M.VecCross(Z, X), Z)
end
function M.QuatAlignXZ(x, z)
	local X = M.VecNormalize(x)
	local Y = M.VecNormalize(M.VecCross(z, X))
	return from_axes(X, Y, M.VecCross(X, Y))
end
function M.QuatDeltaNormals(a, b)
	a, b = M.VecNormalize(a), M.VecNormalize(b)
	local d = M.VecDot(a, b)
	if d > 0.999999 then return { 0, 0, 0, 1 } end
	if d < -0.999999 then
		local c = M.VecCross(a, math.abs(a[1]) < 0.9 and { 1, 0, 0 } or { 0, 1, 0 })
		return M.QuatAxisAngle(c, 180)
	end
	local c = M.VecCross(a, b)
	return unit({ c[1], c[2], c[3], 1 + d })
end
M.QuatDeltaVectors = M.QuatDeltaNormals
function M.QuatSlerp(a, b, t)
	local x, y, z, w = q4(a) local u, v, s, r = q4(b) t = n(t)
	local d = x * u + y * v + z * s + w * r
	if d < 0 then u, v, s, r, d = -u, -v, -s, -r, -d end
	local ka, kb = 1 - t, t
	if d < 0.9995 then
		local th = math.acos(d)
		ka, kb = math.sin((1 - t) * th) / math.sin(th), math.sin(t * th) / math.sin(th)
	end
	return unit({ x * ka + u * kb, y * ka + v * kb, z * ka + s * kb, w * ka + r * kb })
end
function M.Transform(pos, rot) return { pos = pos or { 0, 0, 0 }, rot = rot or { 0, 0, 0, 1 } } end
local function tf(t) if type(t) ~= "table" then return { 0, 0, 0 }, { 0, 0, 0, 1 } end return t.pos, unit(t.rot) end
function M.TransformCopy(t) local p, r = tf(t) return { pos = M.VecCopy(p), rot = M.QuatCopy(type(t) == "table" and t.rot or r) } end
function M.TransformStr(t) local p, r = tf(t) return M.VecStr(p) .. " " .. M.QuatStr(r) end
local function conj(q) return { -q[1], -q[2], -q[3], q[4] } end
function M.TransformToParentVec(t, v) local _, r = tf(t) return M.QuatRotateVec(r, v) end
function M.TransformToLocalVec(t, v) local _, r = tf(t) return M.QuatRotateVec(conj(r), v) end
function M.TransformToParentPoint(t, p) local o, r = tf(t) return M.VecAdd(o, M.QuatRotateVec(r, p)) end
function M.TransformToLocalPoint(t, p) local o, r = tf(t) return M.QuatRotateVec(conj(r), M.VecSub(p, o)) end
function M.TransformToParentTransform(t, l)
	local _, r = tf(t) local lp, lr = tf(l)
	return { pos = M.TransformToParentPoint(t, lp), rot = M.QuatRotateQuat(r, lr) }
end
function M.TransformToLocalTransform(t, w)
	local _, r = tf(t) local wp, wr = tf(w)
	return { pos = M.TransformToLocalPoint(t, wp), rot = M.QuatRotateQuat(conj(r), wr) }
end

-- default return values ("false, 0, Vec()") -> function returning fresh ones
local DEFAULTS = {}
local function default_of(ret)
	if DEFAULTS[ret] then return DEFAULTS[ret] end
	local f = assert(loadstring("local Vec, Quat, Transform = ... return function() return " ..
		(ret:gsub("%s+$", "")) .. " end"))(M.Vec, M.Quat, function() return M.Transform(M.Vec(), M.Quat()) end)
	DEFAULTS[ret] = f
	return f
end

-- ------------------------------------------------------------------ files and #include

local function read(path)
	local f = io.open(path, "rb")
	if not f then return nil end
	local s = f:read("*a")
	f:close()
	if s == nil then return nil end
	return (s:gsub("^\239\187\191", ""):gsub("\r\n", "\n"):gsub("\r", "\n"))
end
local function norm(p)
	local parts, abs = {}, p:match("^/") and "/" or ""
	for seg in p:gsub("\\", "/"):gmatch("[^/]+") do
		if seg == ".." and #parts > 0 and parts[#parts] ~= ".." then table.remove(parts)
		elseif seg ~= "." then parts[#parts + 1] = seg end
	end
	return abs .. table.concat(parts, "/")
end
local function dir(p) return p:gsub("\\", "/"):match("^(.*)/[^/]*$") or "." end
-- Directive lines become empty lines, so line numbers stay right.
local function strip(src)
	return (("\n" .. src):gsub("\n[ \t]*#include[^\n]*", "\n"):gsub("\n[ \t]*#version[^\n]*", "\n"):sub(2))
end

local DEFAULT_GAME = os.getenv("TEARDOWN_DIR") or "C:/Program Files (x86)/Steam/steamapps/common/Teardown"

--- The files a script loads, in load order: { {path, source}, ... }, and the includes that are missing.
--- Measured rules: an include is looked for in the entry script's folder, then the including file's,
--- then the game's data folder; each file once, before the code of the file that includes it; as its
--- own chunk (locals are not shared); also when the line sits inside a comment.
function Mock.load_order(entry, game)
	local order, missing, seen = {}, {}, {}
	local top = dir(entry)
	local function visit(path)
		path = norm(path)
		if seen[path:lower()] then return end
		seen[path:lower()] = true
		local src = read(path)
		if not src then missing[#missing + 1] = path return end
		for indent, inc in ("\n" .. src):gmatch('\n([ \t]*)#include[ \t]+"([^"\n]+)"') do
			local found
			for _, base in ipairs({ top, dir(path), (game or DEFAULT_GAME) .. "/data" }) do
				local p = norm(base .. "/" .. inc)
				local f = io.open(p, "rb")
				if f then f:close() found = p break end
			end
			if found then visit(found)
			elseif indent == "" and inc ~= "script/include/player.lua" then
				missing[#missing + 1] = inc .. " (from " .. path .. ")"
			end
		end
		order[#order + 1] = { path = path, src = src }
	end
	visit(entry)
	return order, missing
end

local PLAYER_LUA = [[
function Players() local l, i = GetAllPlayers(), 0 return function() i = i + 1 return l[i] end end
function PlayersAdded() local l, i = GetAddedPlayers(), 0 return function() i = i + 1 return l[i] end end
function PlayersRemoved() local l, i = GetRemovedPlayers(), 0 return function() i = i + 1 return l[i] end end
]]

-- ------------------------------------------------------------------ helpers

local function copy(v, bad, path)
	if type(v) ~= "table" then
		if type(v) == "function" or type(v) == "userdata" or type(v) == "thread" then
			if bad then bad(path or "?", type(v)) end
			return nil
		end
		return v
	end
	local out = {}
	for k, x in pairs(v) do out[k] = copy(x, bad, (path and path .. "." or "") .. tostring(k)) end
	return out
end

-- The first line of mod code on the stack: "file:line".
local function where(session)
	for level = 3, 40 do
		local i = debug.getinfo(level, "Sl")
		if not i then break end
		if i.source ~= SRC and i.source:sub(1, 1) == "@" and i.currentline > 0 then
			return session:short(i.source:sub(2)) .. ":" .. i.currentline
		end
	end
	return "?"
end

local MUTATES = {}
for _, name in ipairs(API_LIST) do
	local p1 = API[name].params[1]
	if (name:match("^Set[BSLJTVA]") and (name:match("^SetBody") or name:match("^SetShape") or name:match("^SetLight") or
		name:match("^SetJoint") or name:match("^SetTrigger") or name:match("^SetVehicle") or name:match("^SetAnimator") or
		name == "SetTag")) or name == "SetDescription" or name == "RemoveTag" or name == "Delete" or
		name:match("^ApplyBody") or name:match("^Constrain") or name:match("^DrawShape") or name == "ResizeShape" or
		name == "DetachJointFromShape" or name == "ClearShape" then
		MUTATES[name] = p1 ~= nil
	end
end
-- what client.render may do to server entities (a drawing override)
local RENDER_OVERRIDE = { SetBodyTransform = true, SetShapeLocalTransform = true }
local REPLICATED = {}
for w in ("SpawnParticle PointLight DrawLine PlaySound PlayLoop SetBodyTransform SetBodyVelocity SetShapeLocalTransform " ..
	"SetEnvironmentProperty SetPostProcessingProperty SetTag RemoveTag Spawn Delete MakeHole Paint PaintRGBA SetLightEnabled " ..
	"SetLightIntensity SetLightColor SetShapeEmissiveScale"):gmatch("%S+") do REPLICATED[w] = true end

-- ------------------------------------------------------------------ a session

local Session = {}
Session.__index = Session

--- opts: script (path), mod (folder; default: the script's), joiners (default 2), fps (60), latency
--- (frames a ServerCall / ClientCall takes, default 1), game (Teardown's folder), xml (a level or
--- prefab whose element for this script is spawned), params (script parameters), seed, api (table of
--- functions (half, ...) overriding API functions), setup (function(session) before any init),
--- limit (Lua instructions one callback may use, default 2e8).
function Mock.session(opts)
	local s = setmetatable({}, Session)
	s.opts = opts
	s.script = norm(opts.script)
	s.mod = norm(opts.mod or dir(opts.script))
	s.game = norm(opts.game or DEFAULT_GAME)
	s.fps, s.latency = opts.fps or 60, opts.latency or 1
	s.frame, s.time, s.acc = 0, 0, 0
	s.reports, s.report_order = {}, {}
	s.entities, s.next_handle, s.next_local = {}, 2, -1
	s.players, s.order, s.next_id = {}, {}, 1
	s.queue, s.events, s.events_next, s.explosions = {}, {}, {}, {}
	s.traffic = { server_call = {}, client_call = {}, replicated = {}, synced = {}, shared_changed = 0, shared_resent = 0,
		shared_keys = {} }
	s.params = opts.params or {}
	s.limit = opts.limit or 2e8
	math.randomseed(opts.seed or 1)
	s.entities[1] = { handle = 1, type = "body", tags = {}, t = M.Transform(M.Vec(), M.Quat()), world = true, shapes = {} }
	s.files, s.missing = Mock.load_order(s.script, s.game)
	for _, m in ipairs(s.missing) do s:report("missing-include", m, "include not found: the script would not load") end
	if opts.xml then s:spawn_for_script(opts.xml) end
	s.machines = {}
	s.joiners = {}
	s.host = s:add_machine(true)
	for _ = 1, opts.joiners or 2 do s:join(true) end
	if opts.setup then opts.setup(s) end
	for _, m in ipairs(s.machines) do s:start(m) end
	return s
end

function Session:short(path)
	path = norm(path)
	if path:sub(1, #self.mod + 1):lower() == (self.mod .. "/"):lower() then return path:sub(#self.mod + 2) end
	if path:sub(1, #self.game + 1):lower() == (self.game .. "/"):lower() then return "data:" .. path:sub(#self.game + 7) end
	return path
end

function Session:report(kind, at, message, half)
	local key = kind .. "|" .. at .. "|" .. message
	local r = self.reports[key]
	if not r then
		r = { kind = kind, where = at, message = message, count = 0, who = half and half.label, first = self.time }
		self.reports[key] = r
		self.report_order[#self.report_order + 1] = r
	end
	r.count = r.count + 1
end

--- Everything noticed so far, in order of first appearance.
function Session:findings(kind)
	local out = {}
	for _, r in ipairs(self.report_order) do if not kind or r.kind == kind then out[#out + 1] = r end end
	return out
end

-- ---------------------------------------------------------------- machines, halves

function Session:add_machine(host)
	local id = self.next_id
	self.next_id = id + 1
	local m = { id = id, host = host, reg = {}, clock = host and 120 or 0, name = host and "Host" or ("Client" .. (id - 1)) }
	self.players[id] = { id = id, pos = { (id - 1) * 5, 0, 0 }, rot = { 0, 0, 0, 1 }, pitch = 0, vel = { 0, 0, 0 }, health = 1,
		vehicle = 0, tool = "", name = m.name, down = {}, pressed = {}, released = {}, params = {}, tools = {}, ammo = {},
		character = "james_thorvaldsson" }
	self.order[#self.order + 1] = id
	self.machines[#self.machines + 1] = m
	if host then
		m.server = self:new_half(m, "server")
	else
		self.joiners[#self.joiners + 1] = m
		for k, w in pairs(self.machines[1].reg) do if w.synced then m.reg[k] = { v = w.v, synced = true } end end
	end
	m.client = self:new_half(m, "client")
	return m
end

--- A player joins (also in the middle of a session). Returns the machine.
function Session:join(no_start)
	local m = self:add_machine(false)
	if not no_start then self:start(m) end
	return m
end

--- A player leaves; their id is not used again.
function Session:leave(id)
	for i, m in ipairs(self.machines) do if m.id == id then table.remove(self.machines, i) break end end
	for i, m in ipairs(self.joiners) do if m.id == id then table.remove(self.joiners, i) break end end
	for i, p in ipairs(self.order) do if p == id then table.remove(self.order, i) break end end
	self.players[id] = nil
end

function Session:press(id, input)
	local p = self.players[id]
	p.down[input], p.pressed[input] = true, true
	p.let_go = p.let_go or {}
	p.let_go[input] = true
end
function Session:hold(id, input) local p = self.players[id] if not p.down[input] then p.pressed[input] = true end p.down[input] = true end
function Session:release(id, input) local p = self.players[id] if p.down[input] then p.released[input] = true end p.down[input] = nil end

local STD = { "assert", "collectgarbage", "error", "getmetatable", "ipairs", "next", "pairs", "pcall", "rawequal", "rawget",
	"rawset", "select", "setmetatable", "tonumber", "tostring", "type", "unpack", "xpcall", "coroutine", "newproxy", "_VERSION" }

function Session:new_half(machine, side)
	local s = self
	local half = { session = s, machine = machine, side = side, label = machine.name .. " " .. side, phase = "load", cb = {},
		seen = {}, client = side == "client", ui = {} }
	local env = {}
	half.env = env
	for _, k in ipairs(STD) do env[k] = _G[k] end
	local function lib(t) local c = {} for k, v in pairs(t) do c[k] = v end return c end
	env.string, env.table, env.math = lib(string), lib(table), lib(math)
	env._G = env
	env.print = function(...) if s.opts.print then s.opts.print(half, ...) end end
	env.loadstring = function(src, name) local f, e = loadstring(src, name) if f then setfenv(f, env) end return f, e end
	env.load = function(fn, name) local f, e = load(fn, name) if f then setfenv(f, env) end return f, e end
	env.loadfile = function(p) local f, e = loadfile(p) if f then setfenv(f, env) end return f, e end
	env.dofile = function(p) local f = assert(loadfile(p)) setfenv(f, env) return f() end
	env.setfenv = setfenv
	env.getfenv = function(f) if f == nil or f == 0 or f == 1 then return env end return getfenv(f) end
	for _, name in ipairs(API_LIST) do
		local info = API[name]
		if name:find(".", 1, true) or info.side == "missing" then
			-- TSharedUserdata.create and documented functions the game lacks
		elseif info.side == "draw" then
			half.ui[name] = s:make(half, name, info)
		else
			env[name] = s:make(half, name, info)
		end
	end
	env.server, env.client, env.shared = {}, {}, {}
	half.shared = env.shared
	return half
end

local IMPL = {}
Mock.IMPL = IMPL

function Session:make(half, name, info)
	local s = self
	local impl = (s.opts.api and s.opts.api[name]) or M[name] and function(_, ...) return M[name](...) end or IMPL[name]
	local default = default_of(info.ret)
	local wrong = (info.side == "server" and half.client) or (info.side == "client" and not half.client)
	return function(...)
		if half.phase == "load" and not info.load then
			s:report("toplevel-api", where(s), name .. " called while the file loads", half)
			error("Error: Calling the " .. name .. " API function before init is not supported", 2)
		end
		if info.side == "internal" then
			error("Error: " .. name .. " function is only for internal usage", 2)
		end
		if wrong then
			s:report("wrong-side", where(s), name .. " is not available in " .. half.side .. " script; that half stops", half)
			half.dying = true
			return
		end
		if info.player > 0 and not half.client and #s.order > 1 then
			local p = (select(info.player, ...))
			if p == nil or p == 0 then
				s:report("host-player", where(s), name .. ": no player id in server code means the host", half)
			end
		end
		if MUTATES[name] and half.client then
			local h = (...)
			local e = type(h) == "number" and s.entities[h]
			if e and h > 0 and half.callback == "render" and RENDER_OVERRIDE[name] then
				-- allowed, for this frame's drawing on this machine only (measured)
				half.overrides = half.overrides or {}
				half.overrides[#half.overrides + 1] = { e = e, t = e.t, shapes = {} }
				for _, x in ipairs(e.shapes) do
					local sh = s.entities[x]
					if sh then half.overrides[#half.overrides].shapes[sh] = sh.t end
				end
			elseif e and h > 0 then
				s:report("server-entity", where(s), name .. " on a server entity in client code", half)
				error("Error: " .. name .. ": invalid attempt to access server authored entity from client script", 2)
			end
		end
		if REPLICATED[name] and not half.client then
			local t = s.traffic.replicated
			t[name] = (t[name] or 0) + 1
		end
		if impl then return impl(half, ...) end
		return default()
	end
end

-- Load the files into a half, then drop the other half's table.
function Session:load_half(half)
	for _, f in ipairs(self.files) do
		local chunk, err = loadstring(strip(f.src), "@" .. f.path)
		if not chunk then
			self:report("syntax", self:short(f.path), err, half)
			half.dead = true
			return
		end
		setfenv(chunk, half.env)
		if f.path:match("script/include/player%.lua$") then
			local c = loadstring(PLAYER_LUA, "=player.lua")
			setfenv(c, half.env)
			c()
		else
			self:protected(half, "load " .. self:short(f.path), chunk)
		end
	end
	if not half.env.Players then
		for _, f in ipairs(self.files) do
			if f.src:find("script/include/player.lua", 1, true) then
				local c = loadstring(PLAYER_LUA, "=player.lua")
				setfenv(c, half.env)
				c()
				break
			end
		end
	end
	if half.client then half.env.server = nil else half.env.client = nil end
	half.table = half.env[half.side]
	for _, name in ipairs(half.client and CLIENT_CB or SERVER_CB) do
		if type(half.table) == "table" and half.table[name] ~= nil then half.cb[name] = true end
	end
	half.phase = "run"
end

function Session:start(m)
	if m.server then
		self:load_half(m.server)
	end
	self:load_half(m.client)
	if m.server then
		self:call(m.server, "init")
		self:sync_shared(true)
	end
	if not m.host then
		for k in pairs(m.client.shared) do m.client.shared[k] = nil end
		for k, v in pairs(copy(self.wire or {})) do m.client.shared[k] = v end
	end
	m.client.env.shared = m.client.shared
	self:call(m.client, "init")
	m.started = true
end

function Session:protected(half, what, fn, ...)
	local args, nargs = { ... }, select("#", ...)
	local left = self.limit
	local function over() error("the mock stopped it: this callback ran too long (endless loop?)", 2) end
	debug.sethook(over, "", left)
	local ok, err = xpcall(function() return fn(unpack(args, 1, nargs)) end, function(e)
		local at = "?"
		for level = 2, 40 do
			local i = debug.getinfo(level, "Sl")
			if not i then break end
			if i.source ~= SRC and i.source:sub(1, 1) == "@" and i.currentline > 0 then
				at = self:short(i.source:sub(2)) .. ":" .. i.currentline
				break
			end
		end
		return { at = at, msg = tostring(e) }
	end)
	debug.sethook()
	if not ok then
		local msg = err.msg:gsub("^.-:%d+: ", "")
		self:report("lua-error", err.at, msg .. "  [" .. what .. "]", half)
	end
	if half.dying then half.dead, half.dying = true, nil end
	return ok
end

-- Each script half keeps two clocks (measured 2026-12-10, quirks.md section 1): tick adds the frame time to one and
-- update the tick step to the other, also when the callback is missing; GetTime() in tick and render reads the first,
-- in update and postUpdate the second. A host's halves start at 120 here, a joiner's at 0, as if the host had loaded
-- first; in the game every half starts at 0 at its own load.
local CLOCKED = { tick = true, update = true, postUpdate = true, render = true, draw = true }
local function advance_clocks(half, name, step)
	if not CLOCKED[name] then return end
	step = type(step) == "number" and step or 0
	if not half.tclock then
		local base = half.machine and half.machine.host and 120 or 0
		half.tclock, half.uclock = base, base
	end
	if name == "tick" then half.tclock = half.tclock + step half.time = half.tclock
	elseif name == "update" then half.uclock = half.uclock + step half.time = half.uclock
	elseif name == "postUpdate" then half.time = half.uclock
	else half.time = half.tclock end
	half.step = step
end
function Session:call(half, name, ...)
	if half.dead or type(half.table) ~= "table" then return end
	advance_clocks(half, name, (...))
	if not half.cb[name] then
		if half.table[name] ~= nil and not half.late then
			half.late = true
			self:report("callback-late", half.label, half.side .. "." .. name .. " was first set after loading: never called", half)
		end
		return
	end
	local fn = half.table[name]
	if fn == nil then
		self:report("callback-nil", half.label, half.side .. "." .. name .. " is nil: the game logs a warning every call", half)
		return
	end
	self.now = { half = half, name = name }
	half.callback = name
	half.qfilter = nil
	if name == "draw" then for k, f in pairs(half.ui) do half.env[k] = f end end
	self:protected(half, half.side .. "." .. name, fn, ...)
	if name == "draw" then for k in pairs(half.ui) do half.env[k] = nil end end
	if half.overrides then
		for i = #half.overrides, 1, -1 do
			local o = half.overrides[i]
			o.e.t = o.t
			for sh, t in pairs(o.shapes) do sh.t = t end
		end
		half.overrides = nil
	end
	half.callback = nil
end

-- ---------------------------------------------------------------- shared

local function flatten(t, out, path, refs)
	for k, v in pairs(t) do
		local p = path == "" and tostring(k) or path .. "." .. tostring(k)
		if type(v) == "table" then
			refs[p] = v
			flatten(v, out, p, refs)
		else
			out[p] = v
		end
	end
	return out
end

-- Server shared -> every client: changed values, and tables that were replaced as a whole.
function Session:sync_shared(first)
	local server = self.host.server
	local now = server.env.shared
	if type(now) ~= "table" then return end
	local refs, flat = {}, {}
	flatten(now, flat, "", refs)
	local tr = self.traffic
	if not first and self.wire_flat then
		local counted = {}
		for p, v in pairs(flat) do
			if self.wire_flat[p] ~= v then
				tr.shared_changed = tr.shared_changed + 1
				local key = p:match("^[^.]+")
				tr.shared_keys[key] = (tr.shared_keys[key] or 0) + 1
				counted[p] = true
			end
		end
		for p, v in pairs(self.wire_flat) do if flat[p] == nil then tr.shared_changed = tr.shared_changed + 1 end end
		for p, ref in pairs(refs) do
			if self.wire_refs[p] and self.wire_refs[p] ~= ref then
				for q in pairs(flat) do
					if q:sub(1, #p + 1) == p .. "." and not counted[q] then
						counted[q] = true
						tr.shared_resent = tr.shared_resent + 1
					end
				end
			end
		end
	end
	local changed = first
	if not changed then
		for p, v in pairs(flat) do if self.wire_flat[p] ~= v then changed = true break end end
		for p in pairs(self.wire_flat) do if flat[p] == nil then changed = true break end end
	end
	self.wire_flat, self.wire_refs = flat, refs
	local wire = copy(now, function(path, kind)
		self:report("shared-value", "shared." .. path, "a " .. kind .. " cannot be sent", server)
	end)
	for _, m in ipairs(self.machines) do
		local c = m.client
		if c and c.shared then
			if c.shared_wire then
				local a, b = flatten(c.shared, {}, "", {}), c.shared_wire
				for p, v in pairs(a) do
					if b[p] ~= v then
						self:report("shared-write-client", c.label, "client code changed shared." .. p .. "; nobody else sees it", c)
					end
				end
			end
			if changed then
				for k in pairs(c.shared) do if wire == nil or wire[k] == nil then c.shared[k] = nil end end
				for k, v in pairs(copy(wire or {})) do c.shared[k] = v end
			end
			c.shared_wire = flatten(c.shared, {}, "", {})
		end
	end
	self.wire = wire
end

-- ---------------------------------------------------------------- running

function Session:deliver()
	local q = self.queue
	self.queue = {}
	for _, msg in ipairs(q) do
		if msg.at <= self.frame then
			local half = msg.half
			if not half.dead and half.machine.started and self.players[half.machine.id] then
				local fn = half.table and half.table[msg.fn:match("%.(.+)$") or ""]
				if type(fn) ~= "function" then
					self:report("call-missing", msg.where, "Function " .. msg.fn .. " not recognized (not defined in this script)", half)
				else
					half.callback = msg.fn
					self:protected(half, msg.fn, fn, unpack(msg.args, 1, msg.nargs))
					half.callback = nil
				end
			end
		else
			self.queue[#self.queue + 1] = msg
		end
	end
end

--- Run every machine for a number of seconds (default one frame).
function Session:run(seconds)
	local dt = 1 / self.fps
	local frames = seconds and math.max(1, math.floor(seconds * self.fps + 0.5)) or 1
	for _ = 1, frames do
		self.frame = self.frame + 1
		self.time = self.time + dt
		for _, m in ipairs(self.machines) do m.clock = m.clock + dt end
		self:deliver()
		self.acc = self.acc + dt
		local steps = 0
		while self.acc >= 1 / 60 - 1e-9 and steps < 2 do self.acc = self.acc - 1 / 60 steps = steps + 1 end
		local cdt = math.min(dt, 1 / 30)
		local sv = self.host.server
		self:call(sv, "tick", cdt)
		for _ = 1, steps do
			self:call(sv, "update", 1 / 60)
			sv.pending = nil   -- the physics step applies the Constrain* requests and empties the queue
			self:call(sv, "postUpdate", 1 / 60)
		end
		self:sync_shared()
		for _, m in ipairs(self.machines) do
			local c = m.client
			self:call(c, "tick", cdt)
			for _ = 1, steps do
				self:call(c, "update", 1 / 60)
				c.pending = nil
				self:call(c, "postUpdate", 1 / 60)
			end
			self:call(c, "render", cdt)
			self:call(c, "draw", cdt)
		end
		self.events, self.events_next, self.explosions = self.events_next, {}, {}
		for _, p in pairs(self.players) do
			p.pressed, p.released = {}, {}
			for k in pairs(p.let_go or {}) do p.down[k] = nil p.released[k] = true end
			p.let_go = nil
		end
	end
end

--- Traffic per second since the start: { lines }. Values, not bytes.
function Session:traffic_report(min_rate)
	local t, out = math.max(self.time, 1e-6), {}
	local min = min_rate or 0
	local function list(label, tab)
		local names = {}
		for k in pairs(tab) do names[#names + 1] = k end
		table.sort(names, function(a, b) return tab[a] > tab[b] end)
		for _, k in ipairs(names) do
			if tab[k] / t >= min then out[#out + 1] = string.format("%s %s: %.0f a second", label, k, tab[k] / t) end
		end
	end
	list("ServerCall", self.traffic.server_call)
	list("ClientCall", self.traffic.client_call)
	list("server effect", self.traffic.replicated)
	list("synced key", self.traffic.synced)
	if self.traffic.shared_changed / t >= min and self.traffic.shared_changed > 0 then
		local names = {}
		for k in pairs(self.traffic.shared_keys) do names[#names + 1] = k end
		table.sort(names, function(a, b) return self.traffic.shared_keys[a] > self.traffic.shared_keys[b] end)
		out[#out + 1] = string.format("shared: %.0f changed values a second (most: %s)", self.traffic.shared_changed / t,
			table.concat(names, ", ", 1, math.min(3, #names)))
	end
	if self.traffic.shared_resent / t >= math.max(min, 1) then
		out[#out + 1] = string.format("shared: %.0f unchanged values a second sit in tables that were replaced as a whole",
			self.traffic.shared_resent / t)
	end
	return out
end

-- ---------------------------------------------------------------- API: registry

local function rkey(k) return tostring(k):lower() end
local TYPES = { Int = 0, Float = 0, Bool = false, String = "" }
-- The registry stores text, as the engine does (quirks.md section 4, measured 2026-12-10):
-- SetInt prints "%d", SetFloat the 32-bit float with 10 decimals and the trailing zeros cut,
-- SetBool "1" / "0"; GetInt and GetFloat read a leading number (0 when there is none) and
-- GetBool is true only for the text "1".
local function f32(x)
	if x == 0 or x ~= x or x == math.huge or x == -math.huge then return x end
	local m, e = math.frexp(x)
	m = m * 16777216
	local r = math.floor(m + 0.5)
	if r - m == 0.5 and r % 2 == 1 then r = r - 1 end
	return math.ldexp(r, e - 24)
end
local function float_text(x)
	local t = string.format("%.10f", f32(x))
	if t:find("%.") then t = t:gsub("0+$", "") if t:sub(-1) == "." then t = t .. "0" end end
	return t
end
local function to_text(t, v)
	if t == "Int" then
		local x = tonumber(v) or 0
		return string.format("%d", x >= 0 and math.floor(x) or math.ceil(x))
	end
	if t == "Float" then return float_text(tonumber(v) or 0) end
	if t == "Bool" then return (v == true or (type(v) == "number" and v ~= 0) or v == "1" or v == "true") and "1" or "0" end
	if v == true then return "1" elseif v == false then return "0" end
	return tostring(v)
end
local function leading_number(text, pattern)
	local x = tonumber(text:match(pattern) or "")
	if not x or x ~= x or x == math.huge or x == -math.huge then return 0 end
	return x
end
local function from_text(t, text)
	if t == "Bool" then return text == "1" end
	if t == "Int" then return leading_number(text, "^%s*([-+]?%d+)") end
	if t == "Float" then return f32(leading_number(text, "^%s*([-+]?%d*%.?%d+[eE]?[-+]?%d*)")) end
	return text
end
for t, default in pairs(TYPES) do
	IMPL["Set" .. t] = function(half, key, value, sync)
		local s, k = half.session, rkey(key)
		local text = to_text(t, value)
		local old = half.machine.reg[k]
		-- A write that leaves the text unchanged does nothing, the sync flag included.
		if old and old.v == text then return end
		local sync_on = sync and true or false
		half.machine.reg[k] = { v = text, t = t, synced = sync_on, side = half.side, where = not sync_on and where(s) or nil }
		if sync_on and half.machine.host then
			s.traffic.synced[k] = (s.traffic.synced[k] or 0) + 1
			for _, m in ipairs(s.machines) do if not m.host then m.reg[k] = { v = text, t = t, synced = true, side = half.side } end end
		end
	end
	IMPL["Get" .. t] = function(half, key)
		local s, k = half.session, rkey(key)
		local w = half.machine.reg[k]
		if not w then
			if not half.machine.host then
				local hw = s.host.reg[k]
				if hw and not hw.synced and hw.side == "server" and k:match("^level%.") then
					s:report("unsynced-key", where(s), "joined client reads " .. k .. ", which the server wrote without sync (" ..
						tostring(hw.where) .. ")", half)
				end
			end
			return default
		end
		return from_text(t, w.v)
	end
end
function IMPL.HasKey(half, key)
	local k = rkey(key)
	if half.machine.reg[k] then return true end
	for x in pairs(half.machine.reg) do if x:sub(1, #k + 1) == k .. "." then return true end end
	return false
end
function IMPL.ListKeys(half, key)
	local k, seen, out = rkey(key), {}, {}
	for x in pairs(half.machine.reg) do
		if x:sub(1, #k + 1) == k .. "." then
			local c = x:sub(#k + 2):match("^[^.]+")
			if c and not seen[c] then seen[c] = true out[#out + 1] = c end
		end
	end
	table.sort(out)
	return out
end
function IMPL.ClearKey(half, key)
	local k = rkey(key)
	for x in pairs(half.machine.reg) do if x == k or x:sub(1, #k + 1) == k .. "." then half.machine.reg[x] = nil end end
end

-- ---------------------------------------------------------------- API: network

local function send(half, target, fn, at, ...)
	local s = half.session
	local args, nargs = {}, select("#", ...)
	for i = 1, nargs do
		args[i] = copy((select(i, ...)), function(path, kind)
			s:report("call-value", at, "argument " .. i .. " of " .. fn .. " holds a " .. kind .. ", which cannot be sent", half)
		end)
	end
	s.queue[#s.queue + 1] = { at = s.frame + s.latency, half = target, fn = fn, args = args, nargs = nargs, where = at }
end
function IMPL.ServerCall(half, fn, ...)
	local s, at = half.session, where(half.session)
	if type(fn) ~= "string" or not fn:match("^server%.") then
		s:report("call-name", at, 'ServerCall needs "server.<name>", got ' .. tostring(fn), half)
		return
	end
	s.traffic.server_call[fn] = (s.traffic.server_call[fn] or 0) + 1
	send(half, s.host.server, fn, at, ...)
end
function IMPL.ClientCall(half, player, fn, ...)
	local s, at = half.session, where(half.session)
	if half.client then
		s:report("call-name", at, "ClientCall from client code", half)
		return
	end
	if type(fn) ~= "string" or not fn:match("^client%.") then
		s:report("call-name", at, 'ClientCall needs "client.<name>", got ' .. tostring(fn), half)
		return
	end
	if half.callback == "init" then
		s:report("clientcall-in-init", at, "ClientCall in not allowed in script init", half)
		return
	end
	s.traffic.client_call[fn] = (s.traffic.client_call[fn] or 0) + 1
	for _, m in ipairs(s.machines) do
		if player == 0 or player == nil or m.id == player then send(half, m.client, fn, at, ...) end
	end
end

-- ---------------------------------------------------------------- API: time, random, files

function IMPL.GetTime(half) return half.time or (half.machine.host and 120 or 0) end
function IMPL.GetTimeStep(half) return half.step or math.min(1 / half.session.fps, 1 / 30) end
function IMPL.GetFps(half) return half.session.fps end
function IMPL.GetVersion() return "2.2.0" end
function IMPL.HasVersion() return true end
function IMPL.GetRandomInt(_, a, b) return math.random(math.floor(n(a)), math.max(math.floor(n(a)), math.floor(n(b)))) end
function IMPL.GetRandomFloat(_, a, b) return n(a) + (n(b) - n(a)) * math.random() end
function IMPL.GetRandomBool() return math.random() < 0.5 end
function IMPL.GetRandomDirection(_, l)
	return M.VecScale(M.VecNormalize({ math.random() - 0.5, math.random() - 0.5, math.random() - 0.5 }), type(l) == "number" and l or 1)
end
function IMPL.HasFile(half, path)
	local p = tostring(path):gsub("^MOD/", half.session.mod .. "/")
	local f = io.open(p, "rb")
	if f then f:close() end
	return f ~= nil
end
local function param(kind)
	return function(half, name, default)
		local v = half.session.params[tostring(name):lower()]
		if v == nil then
			if default == nil then return kind == "s" and "" or kind == "b" and false or 0 end
			return default
		end
		if kind == "n" then return tonumber(v) or default end
		if kind == "i" then return math.floor(tonumber(v) or default or 0) end
		if kind == "b" then return v == "true" or v == "1" or v == true end
		return tostring(v)
	end
end
IMPL.GetIntParam, IMPL.GetFloatParam, IMPL.GetBoolParam, IMPL.GetStringParam = param("i"), param("n"), param("b"), param("s")
local function loader(half, path)
	local s = half.session
	s.assets = s.assets or {}
	s.assets_n = s.assets_n or 0
	if not s.assets[path or ""] then s.assets_n = s.assets_n + 1 s.assets[path or ""] = s.assets_n end
	return s.assets[path or ""]
end
-- Sounds and loops: one list per script half, numbered from 1 in loading order; the same kind and path give the
-- same handle, and sounds and loops share the numbering (measured 2026-12-10, quirks.md "Sounds").
local function sound_loader(kind)
	return function(half, path)
		half.sounds = half.sounds or { n = 0 }
		local key = kind .. "|" .. tostring(path or "")
		if not half.sounds[key] then half.sounds.n = half.sounds.n + 1 half.sounds[key] = half.sounds.n end
		return half.sounds[key]
	end
end
IMPL.LoadSound, IMPL.LoadLoop, IMPL.LoadSprite = sound_loader("sound"), sound_loader("loop"), loader
function IMPL.GetScriptId(half) return half.session.script_handle or 999999 end
function IMPL.IsMultiplayer() return true end

-- ---------------------------------------------------------------- API: players

local function pid(half, p)
	if p == nil or p == 0 or type(p) ~= "number" then return half.client and half.machine.id or 1 end
	return p
end
local function pl(half, p) return half.session.players[pid(half, p)] end
function IMPL.GetAllPlayers(half) local o = {} for i, p in ipairs(half.session.order) do o[i] = p end return o end
function IMPL.GetPlayerCount(half) return #half.session.order end
function IMPL.GetMaxPlayers() return 8 end
IMPL.GetSessionPlayerCount = IMPL.GetPlayerCount
-- Each half sees every join and leave once; its first frame lists everyone.
local function changes(half)
	local s = half.session
	if half.roster_frame ~= s.frame then
		local now, added, removed = {}, {}, {}
		for _, p in ipairs(s.order) do
			now[p] = true
			if not (half.roster or {})[p] then added[#added + 1] = p end
		end
		for p in pairs(half.roster or {}) do if not now[p] then removed[#removed + 1] = p end end
		half.roster, half.roster_frame, half.added, half.removed = now, s.frame, added, removed
	end
	return half
end
function IMPL.GetAddedPlayers(half) return copy(changes(half).added) end
function IMPL.GetRemovedPlayers(half) return copy(changes(half).removed) end
function IMPL.GetLocalPlayer(half)
	if not half.client and #half.session.order > 1 then
		half.session:report("local-player-on-server", where(half.session), "GetLocalPlayer in server code is the host", half)
	end
	return half.client and half.machine.id or 1
end
function IMPL.IsPlayerLocal(half, p) return pid(half, p) == (half.client and half.machine.id or 1) end
function IMPL.IsPlayerHost(half, p) return pid(half, p) == 1 end
function IMPL.IsPlayerValid(half, p) return half.session.players[p] ~= nil end
function IMPL.GetPlayerName(half, p) local x = pl(half, p) return x and x.name or "" end
function IMPL.GetPlayerCharacter(half, p) local x = pl(half, p) return x and x.character or "" end
function IMPL.GetPlayerTransform(half, p) local x = pl(half, p) return x and M.Transform(M.VecCopy(x.pos), M.QuatCopy(x.rot)) or M.Transform() end
function IMPL.GetPlayerPos(half, p) local x = pl(half, p) return x and M.VecCopy(x.pos) or M.Vec() end
function IMPL.GetPlayerEyeTransform(half, p)
	local x = pl(half, p)
	if not x then return M.Transform() end
	-- Standing eye 1.7 m over the feet; health exactly 0 halves it (PlayerPostStepUpdate, read 2026-12-13).
	-- Not modelled: crouch blend (0.85 m crouched), ceiling cast, the y smoothing.
	local h = (x.health == 0) and 0.85 or 1.7
	return M.Transform(M.VecAdd(x.pos, { 0, h, 0 }), M.QuatRotateQuat(x.rot, M.QuatEuler(x.pitch, 0, 0)))
end
IMPL.GetPlayerCameraTransform = IMPL.GetPlayerEyeTransform
IMPL.GetPlayerTransformWithPitch = IMPL.GetPlayerEyeTransform
function IMPL.GetCameraTransform(half) return IMPL.GetPlayerEyeTransform(half) end
function IMPL.SetPlayerTransform(half, t, p) local x = pl(half, p) if x and type(t) == "table" then x.pos, x.rot = M.VecCopy(t.pos), M.QuatCopy(t.rot) end end
IMPL.SetPlayerTransformWithPitch = IMPL.SetPlayerTransform
IMPL.RespawnPlayerAtTransform = function(half, t, p) IMPL.SetPlayerTransform(half, t, p) local x = pl(half, p) if x then x.health = 1 end end
IMPL.RespawnPlayer = function(half, p) local x = pl(half, p) if x then x.health = 1 end end
function IMPL.GetPlayerVelocity(half, p) local x = pl(half, p) return x and M.VecCopy(x.vel) or M.Vec() end
function IMPL.SetPlayerVelocity(half, v, p) local x = pl(half, p) if x then x.vel = M.VecCopy(v) end end
function IMPL.GetPlayerHealth(half, p) local x = pl(half, p) return x and x.health or 0 end
function IMPL.SetPlayerHealth(half, h, p) local x = pl(half, p) if x then x.health = math.max(0, math.min(1, n(h))) end end
-- Events go into the next frame's list: the engine swaps two buffers once a frame, so an event
-- can be read in the frame after it was posted and only then (quirks.md, "Engine events").
local function post(s, name, server_only, ...)
	s.events_next[#s.events_next + 1] = { name = name, args = { ... }, nargs = select("#", ...), server_only = server_only }
end
function IMPL.ApplyPlayerDamage(half, p, damage, cause, by)
	local x = half.session.players[p]
	if not x or x.params.godmode then return end
	local before = x.health
	x.health = math.max(0, before - n(damage))
	post(half.session, "playerhurt", false, p, before, x.health, by or 0, M.Vec(), M.Vec())
	if x.health == 0 and before > 0 then post(half.session, "playerdied", false, p, by or 0, n(damage), before, cause or "", M.Vec(), M.Vec()) end
end
function IMPL.IsPlayerGrounded(half, p) local x = pl(half, p) return x ~= nil and x.pos[2] <= 0.1 end
function IMPL.GetPlayerVehicle(half, p) local x = pl(half, p) return x and x.vehicle or 0 end
function IMPL.SetPlayerVehicle(half, v, p) local x = pl(half, p) if x then x.vehicle = v or 0 end end
function IMPL.GetPlayerTool(half, p) local x = pl(half, p) return x and x.tool or "" end
function IMPL.SetPlayerTool(half, t, p) local x = pl(half, p) if x then x.tool = t end end
function IMPL.GetPlayerCanUseTool(half, p) local x = pl(half, p) return x ~= nil and x.vehicle == 0 and x.health > 0 end
function IMPL.SetToolEnabled(half, tool, on, p) local x = pl(half, p) if x then x.tools[tool] = on and true or nil end end
function IMPL.IsToolEnabled(half, tool, p) local x = pl(half, p) return x ~= nil and x.tools[tool] == true end
-- Tool ammo (quirks.md, "The built-in tools in play"): the sledge, spray can, extinguisher and leaf blower always
-- read 1 and ignore SetToolAmmo; the blowtorch keeps a fraction (fuel in seconds); other tools store whole numbers.
local AMMO_ONE = { sledge = true, spraycan = true, extinguisher = true, leafblower = true }
function IMPL.SetToolAmmo(half, tool, ammo, p)
	local x = pl(half, p)
	tool = tostring(tool):lower()
	if not x or AMMO_ONE[tool] then return end
	ammo = n(ammo)
	if tool ~= "blowtorch" then ammo = math.floor(ammo) end
	x.ammo[tool] = ammo
end
function IMPL.GetToolAmmo(half, tool, p)
	local x = pl(half, p)
	tool = tostring(tool):lower()
	if AMMO_ONE[tool] then return 1 end
	return x and x.ammo[tool] or 0
end
function IMPL.GetPlayerParam(half, name, p) local x = pl(half, p) return x and x.params[tostring(name):lower()] or 0 end
function IMPL.SetPlayerParam(half, name, value, p) local x = pl(half, p) if x then x.params[tostring(name):lower()] = value end end
function IMPL.InputDown(half, k, p) local x = pl(half, p) return x ~= nil and x.down[k] == true end
function IMPL.InputPressed(half, k, p) local x = pl(half, p) return x ~= nil and x.pressed[k] == true end
function IMPL.InputReleased(half, k, p) local x = pl(half, p) return x ~= nil and x.released[k] == true end
function IMPL.InputValue(half, k, p) local x = pl(half, p) return x and x.down[k] and 1 or 0 end

-- ---------------------------------------------------------------- API: events

local function visible(half, e) return half.machine.host or not e.server_only end
function IMPL.PostEvent(half, name, ...) post(half.session, name, true, ...) end
function IMPL.GetEventCount(half, name)
	local c = 0
	for _, e in ipairs(half.session.events) do if e.name == name and visible(half, e) then c = c + 1 end end
	return c
end
function IMPL.GetEvent(half, name, index)
	local c = 0
	for _, e in ipairs(half.session.events) do
		if e.name == name and visible(half, e) then
			c = c + 1
			if c == index then return unpack(e.args, 1, e.nargs) end
		end
	end
end
function IMPL.Explosion(half, pos, size, p) post(half.session, "explosion", true, M.VecCopy(pos), n(size)) end

-- ---------------------------------------------------------------- API: entities

local function add_entity(s, half, type_, parent, t)
	local h
	if half and half.client then h = s.next_local s.next_local = h - 1 else h = s.next_handle s.next_handle = h + 1 end
	local e = { handle = h, type = type_, tags = {}, parent = parent, t = t or M.Transform(M.Vec(), M.Quat()), shapes = {},
		vel = { 0, 0, 0 }, ang = { 0, 0, 0 }, machine = half and half.client and half.machine or nil }
	s.entities[h] = e
	return e
end
local ELEMENTS = {}
for w in ("body vox voxbox voxagon light joint rope location trigger script vehicle wheel screen water animator rig compound"):gmatch("%S+") do
	ELEMENTS[w] = true
end
local SHAPE = { vox = true, voxbox = true, voxagon = true, compound = true }
local function vec_attr(a, d)
	local x, y, z = tostring(a or ""):match("^%s*(%S+)%s+(%S+)%s+(%S+)")
	if not x then return d or { 0, 0, 0 } end
	return { tonumber(x) or 0, tonumber(y) or 0, tonumber(z) or 0 }
end
-- A minimal XML reader: { tag, attrs, children }
local function xml_parse(text)
	local root = { tag = "", attrs = {}, children = {} }
	local stack = { root }
	text = text:gsub("<!%-%-.-%-%->", ""):gsub("<%?.-%?>", "")
	for close, tag, attrs, empty in text:gmatch("<(/?)([%w_:]+)(.-)(/?)>") do
		if close == "/" then
			if #stack > 1 then table.remove(stack) end
		else
			local e = { tag = tag, attrs = {}, children = {} }
			for k, v in attrs:gmatch('([%w_%-]+)%s*=%s*"([^"]*)"') do e.attrs[k] = v end
			for k, v in attrs:gmatch("([%w_%-]+)%s*=%s*'([^']*)'") do e.attrs[k] = v end
			local top = stack[#stack]
			top.children[#top.children + 1] = e
			if empty ~= "/" then stack[#stack + 1] = e end
		end
	end
	return root
end
Mock.xml_parse = xml_parse
local function resolve_file(s, path)
	path = tostring(path)
	if path:match("^MOD/") then return s.mod .. "/" .. path:sub(5) end
	local id, rest = path:match("^([%w%-]+):(.+)$")
	if id then
		local b = id:match("^builtin%-(.+)$")
		if b then return s.game .. "/mods/" .. b .. "/" .. rest end
		return nil
	end
	return s.game .. "/data/prefab/" .. path
end
-- anim: the nearest <animator> above the element (nil outside one).
local function build(s, half, node, parent_t, body, out, dynamic_default, depth, anim)
	if depth > 12 or #out > 4000 then return end
	local a = node.attrs
	local t = parent_t
	if a.pos or a.rot then
		local r = vec_attr(a.rot)
		t = M.TransformToParentTransform(parent_t, M.Transform(vec_attr(a.pos), M.QuatEuler(r[1], r[2], r[3])))
	end
	local e
	if node.tag == "instance" and a.file then
		local p = not a.file:find(":", 1, true) and resolve_file(s, a.file)
		local text = p and read(p)
		if text then
			for _, c in ipairs(xml_parse(text).children) do build(s, half, c, t, body, out, dynamic_default, depth + 1, anim) end
		end
		return
	end
	if ELEMENTS[node.tag] then
		if SHAPE[node.tag] then
			if not body then
				body = add_entity(s, half, "body", nil, t)
				body.dynamic = dynamic_default or a.prop == "true"
				body.anim = anim
				out[#out + 1] = body.handle
			end
			e = add_entity(s, half, "shape", body, t)
			e.body = body
			local size = vec_attr(a.size, { 10, 10, 10 })
			e.size, e.voxels, e.material = size, size[1] * size[2] * size[3], a.material or "wood"
			e.scale = tonumber(a.scale) or 1
			e.collide = a.collide ~= "false"
			e.compound = node.tag == "compound"
			body.shapes[#body.shapes + 1] = e.handle
		else
			e = add_entity(s, half, node.tag == "rope" and "joint" or node.tag, body, t)
			if node.tag == "body" then
				e.dynamic = a.dynamic == "true" or dynamic_default or false
				e.anim = anim
				body = e
			elseif node.tag == "light" then e.on = true
			elseif node.tag == "joint" or node.tag == "rope" then e.joint = a.type or (node.tag == "rope" and "rope") or "ball"
			elseif node.tag == "vehicle" then e.body = nil
			elseif node.tag == "trigger" then e.size = vec_attr(a.size, { 1, 1, 1 })
			elseif node.tag == "script" then e.file = a.file end
		end
		for tag in tostring(a.tags or ""):gmatch("%S+") do
			local k, v = tag:match("^([^=]+)=(.*)$")
			e.tags[k or tag] = v or ""
		end
		out[#out + 1] = e.handle
	end
	local below = node.tag == "animator" and e or anim
	for _, c in ipairs(node.children) do
		build(s, half, c, t, body, out, dynamic_default, depth + 1, below)
		if e and e.type == "vehicle" and not e.body then
			for _, h in ipairs(out) do if s.entities[h].type == "body" then e.body = s.entities[h] break end end
		end
	end
end
-- Bodies below an animator, as measured (2026-12-13, 2.3.0, multiplayer test host, by the dedicated-server
-- session; IsBodyDynamic 30 updates after the Spawn, allowStatic true or false, every body dynamic="true"):
-- static with a <voxbox>, a plain <vox>, a <vox tags="noproxyshape" collide="false">, or a plain prop <vox>;
-- dynamic with a <vox tags="noproxyshape"> (collide on), and bjorn's hood (a prop <vox> tagged attachment and
-- noproxyshape, collide="false", scale 0.5). The rule below is the one read in the game's code that fits all six:
-- every shape below an animator but a <compound> is an animator part unless tagged noproxyshape (and not bone),
-- and the animator's setup takes a part's collision away; collide="false" or a scale other than 1 takes it away
-- at load, the attachment tag gives it back; a body whose shapes have no collision has no mass and is static.
-- Bone bodies are static (read, not measured here).
local function animator_settle(s, out)
	for _, h in ipairs(out) do
		local e = s.entities[h]
		if e and e.type == "body" and e.anim then
			local keep = false
			if not e.tags.bone then
				for _, sh in ipairs(e.shapes) do
					local x = s.entities[sh]
					local kept = x and (x.compound or (x.tags.noproxyshape and not x.tags.bone))
					if kept and (x.tags.attachment or (x.collide and x.scale == 1)) then keep = true end
				end
			end
			e.dynamic = keep
		end
	end
end
function IMPL.Spawn(half, what, t, allow_static)
	local s = half.session
	local text = tostring(what)
	if not text:find("<", 1, true) then
		local p = resolve_file(s, text)
		text = p and read(p) or (p and read(p .. ".xml"))
		if not text then
			if tostring(what):match("^MOD/") then s:report("missing-file", where(s), "Spawn: " .. tostring(what) .. " not found", half) end
			return {}
		end
	end
	local root = xml_parse(text)
	local top = root.children[1]
	if top and (top.tag == "prefab" or top.tag == "scene") then top = top.children[1] end
	local out = {}
	if top then
		top.attrs.pos, top.attrs.rot = not ELEMENTS[top.tag] and nil or top.attrs.pos, not ELEMENTS[top.tag] and nil or top.attrs.rot
		build(s, half, top, M.TransformCopy(t), nil, out, not allow_static, 0)
		animator_settle(s, out)
	end
	return out
end
-- Spawn the element of this script in a level or prefab: its children, or everything around it.
function Session:spawn_for_script(xml)
	local text = read(xml)
	if not text then return end
	local name = self:short(self.script):lower()
	local found
	local function look(node, parent)
		if found then return end
		if node.tag == "script" and tostring(node.attrs.file):lower():gsub("^mod/", "") == name then
			found = { node = node, parent = parent }
			return
		end
		for _, c in ipairs(node.children) do look(c, node) end
	end
	local root = xml_parse(text)
	look(root, nil)
	if not found then return end
	for k, v in pairs(found.node.attrs) do self.params[k:lower()] = self.params[k:lower()] or v end
	for i = 0, 3 do   -- param0="name=value" as the editor writes them
		local p = found.node.attrs["param" .. i]
		local k, v = tostring(p or ""):match("^([^=]+)=(.*)$")
		if k then self.params[k:lower()] = v end
	end
	local from = #found.node.children > 0 and found.node or found.parent
	local out = {}
	if from then
		for _, c in ipairs(from.children) do
			if #out < 600 then build(self, nil, c, M.Transform(M.Vec(), M.Quat()), nil, out, false, 0) end
		end
		animator_settle(self, out)
	end
end

local function ent(half, h) return type(h) == "number" and half.session.entities[h] or nil end
local function sees(half, e) return e.machine == nil or e.machine == half.machine end
local function find_all(type_)
	return function(half, tag)
		local out = {}
		for h, e in pairs(half.session.entities) do
			if not e.world and e.type == type_ and sees(half, e) and (tag == nil or tag == "" or e.tags[tag] ~= nil) then out[#out + 1] = h end
		end
		table.sort(out)
		return out
	end
end
for name, type_ in pairs({ Body = "body", Shape = "shape", Light = "light", Joint = "joint", Location = "location",
	Trigger = "trigger", Vehicle = "vehicle", Screen = "screen", Animator = "animator", Rig = "rig" }) do
	local all = find_all(type_)
	IMPL["Find" .. name] = function(half, tag) return all(half, tag)[1] or 0 end
	IMPL["Find" .. (name == "Body" and "Bodies" or name .. "s")] = all
end
function IMPL.FindEntities(half, tag, global, type_)
	local out = {}
	-- A global search with neither tag nor type walks the per-type lists only up to the count of type 0 ("unknown"),
	-- which no entity has, so it finds nothing (measured 2026-12-10, quirks.md section 5).
	if global and (tag == nil or tag == "") and (type_ == nil or type_ == "" or string.lower(type_) == "unknown") then
		return out
	end
	if type_ ~= nil then type_ = string.lower(type_) end
	for h, e in pairs(half.session.entities) do
		if not e.world and sees(half, e) and (type_ == nil or e.type == type_) and (tag == nil or tag == "" or e.tags[tag] ~= nil) then
			out[#out + 1] = h
		end
	end
	table.sort(out)
	return out
end
function IMPL.IsHandleValid(half, h) local e = ent(half, h) return e ~= nil and sees(half, e) end
function IMPL.GetEntityType(half, h) local e = ent(half, h) return e and e.type or "" end
function IMPL.GetWorldBody() return 1 end
function IMPL.SetTag(half, h, tag, value) local e = ent(half, h) if e then e.tags[tag] = value == nil and "" or tostring(value) end end
function IMPL.RemoveTag(half, h, tag) local e = ent(half, h) if e then e.tags[tag] = nil end end
function IMPL.HasTag(half, h, tag) local e = ent(half, h) return e ~= nil and e.tags[tag] ~= nil end
function IMPL.GetTagValue(half, h, tag) local e = ent(half, h) return e and e.tags[tag] or "" end
function IMPL.ListTags(half, h) local e, o = ent(half, h), {} for k in pairs(e and e.tags or {}) do o[#o + 1] = k end table.sort(o) return o end
-- A Constrain* call queues a request in the calling half, holding the bodies' memory, until the next physics step
-- (the step runs after update). Delete(body) takes the body's requests out of client halves only; Delete(vehicle)
-- out of neither. The step then applies what is left to the freed memory: wrong bodies pushed, and crashes
-- (quirks.md section 1, measured 2026-12-10). half.pending: body handle -> where it was constrained.
local function constrain(half, a, b)
	local s = half.session
	for _, h in ipairs({ a, b }) do
		local e = ent(half, h)
		if e and e.type == "body" then
			half.pending = half.pending or {}
			half.pending[h] = half.pending[h] or where(s)
		end
	end
end
for _, name in ipairs({ "ConstrainVelocity", "ConstrainAngularVelocity", "ConstrainPosition", "ConstrainOrientation" }) do
	IMPL[name] = function(half, a, b) constrain(half, a, b) end
end
local function stale_requests(half, cleaned, gone)
	local s, m = half.session, half.machine
	for _, other in ipairs({ m and m.server, m and m.client }) do
		if other and other.pending then
			for x in pairs(gone) do
				local b = x.handle
				local at = x.type == "body" and other.pending[b]
				if at and (not other.client or b ~= cleaned) then
					s:report("constrain-deleted", where(s), "Delete frees body " .. b .. ", constrained in " .. other.side ..
						" code at " .. at .. " in the same physics step: the request stays queued and the step applies it" ..
						" to the freed memory (crashes; delete in tick or postUpdate instead)", half)
				end
				other.pending[b] = nil
			end
		end
	end
end
function IMPL.Delete(half, h)
	local s, e = half.session, ent(half, h)
	if h == IMPL.GetScriptId(half) then
		s:report("delete-self", where(s), "a script deleting its own entity crashes the game", half)
	end
	if not e then return end
	-- A body inside a vehicle deletes the vehicle (measured 2026-12-10; the engine climbs to an animator the same way,
	-- not modelled here). The entity goes with everything below it, at once.
	local cleaned = e.type == "body" and h or nil   -- client halves drop this body's Constrain* requests
	if e.type == "body" then
		for vh, v in pairs(s.entities) do
			if v.type == "vehicle" and v.body == e and sees(half, v) then e, h = v, vh break end
		end
	end
	local gone = { [e] = true }
	if e.type == "vehicle" and e.body then gone[e.body] = true end
	local more = true
	while more do
		more = false
		for _, x in pairs(s.entities) do
			if not gone[x] and x.parent and gone[x.parent] then gone[x] = true more = true end
		end
	end
	stale_requests(half, cleaned, gone)
	for x in pairs(gone) do
		s.entities[x.handle] = nil
		for _, sh in ipairs(x.shapes or {}) do s.entities[sh] = nil end
	end
	if e.type == "shape" and e.body and e.body.shapes then
		for i, x in ipairs(e.body.shapes) do if x == h then table.remove(e.body.shapes, i) break end end
	end
end
function IMPL.GetBodyTransform(half, h) local e = ent(half, h) return M.TransformCopy(e and e.t) end
function IMPL.SetBodyTransform(half, h, t)
	local e = ent(half, h)
	if not e or type(t) ~= "table" then return end
	local old = e.t
	e.t = M.TransformCopy(t)
	for _, x in ipairs(e.shapes) do
		local sh = half.session.entities[x]
		if sh then sh.t = M.TransformToParentTransform(e.t, M.TransformToLocalTransform(old, sh.t)) end
	end
end
function IMPL.GetBodyVelocity(half, h) local e = ent(half, h) return M.VecCopy(e and e.vel) end
function IMPL.SetBodyVelocity(half, h, v) local e = ent(half, h) if e then e.vel = M.VecCopy(v) end end
function IMPL.GetBodyAngularVelocity(half, h) local e = ent(half, h) return M.VecCopy(e and e.ang) end
function IMPL.SetBodyAngularVelocity(half, h, v) local e = ent(half, h) if e then e.ang = M.VecCopy(v) end end
function IMPL.IsBodyDynamic(half, h) local e = ent(half, h) return e ~= nil and e.dynamic == true end
function IMPL.SetBodyDynamic(half, h, on) local e = ent(half, h) if e then e.dynamic = on and true or false end end
function IMPL.IsBodyActive(half, h) local e = ent(half, h) return e ~= nil and e.dynamic == true end
function IMPL.GetBodyMass(half, h) local e = ent(half, h) return e and e.dynamic and 100 or 0 end
function IMPL.GetBodyCenterOfMass() return M.Vec() end
function IMPL.GetBodyShapes(half, h) local e = ent(half, h) return copy(e and e.shapes or {}) end
function IMPL.GetShapeBody(half, h) local e = ent(half, h) return e and e.body and e.body.handle or 0 end
function IMPL.GetShapeWorldTransform(half, h) local e = ent(half, h) return M.TransformCopy(e and e.t) end
function IMPL.GetShapeLocalTransform(half, h)
	local e = ent(half, h)
	if not e or not e.body then return M.Transform(M.Vec(), M.Quat()) end
	return M.TransformToLocalTransform(e.body.t, e.t)
end
function IMPL.SetShapeLocalTransform(half, h, t) local e = ent(half, h) if e and e.body then e.t = M.TransformToParentTransform(e.body.t, t) end end
local function bounds(e)
	local p = e and e.t.pos or { 0, 0, 0 }
	local sz = e and e.size or { 10, 10, 10 }
	local k = 0.05 * (e and e.scale or 1)
	return { p[1] - sz[1] * k, p[2], p[3] - sz[3] * k }, { p[1] + sz[1] * k, p[2] + sz[2] * k * 2, p[3] + sz[3] * k }
end
function IMPL.GetShapeBounds(half, h) return bounds(ent(half, h)) end
function IMPL.GetBodyBounds(half, h)
	local e = ent(half, h)
	return bounds(e and half.session.entities[e.shapes[1] or 0] or e)
end
function IMPL.GetShapeSize(half, h) local e = ent(half, h) local z = e and e.size or { 0, 0, 0 } return z[1], z[2], z[3], 0.1 * (e and e.scale or 1) end
function IMPL.GetShapeVoxelCount(half, h) local e = ent(half, h) return e and e.voxels or 0 end
function IMPL.GetShapeMaterialAtPosition(half, h) local e = ent(half, h) return e and e.material or "", 1, 1, 1, 1 end
function IMPL.GetLocationTransform(half, h) local e = ent(half, h) return M.TransformCopy(e and e.t) end
IMPL.GetTriggerTransform, IMPL.GetLightTransform, IMPL.GetVehicleTransform = IMPL.GetLocationTransform, IMPL.GetLocationTransform, IMPL.GetLocationTransform
function IMPL.GetVehicleBody(half, h) local e = ent(half, h) return e and e.body and e.body.handle or 0 end
function IMPL.IsPointInTrigger(half, h, p)
	local e = ent(half, h)
	if not e then return false end
	local l = M.TransformToLocalPoint(e.t, p)
	return math.abs(l[1]) <= e.size[1] / 2 and l[2] >= 0 and l[2] <= e.size[2] and math.abs(l[3]) <= e.size[3] / 2
end
function IMPL.SetLightEnabled(half, h, on) local e = ent(half, h) if e then e.on = on and true or false end end
function IMPL.IsLightActive(half, h) local e = ent(half, h) return e ~= nil and e.on == true end
function IMPL.GetJointType(half, h) local e = ent(half, h) return e and e.joint or "" end
function IMPL.IsPointInBoundaries() return true, 100 end
function IMPL.GetBoundaryBounds() return M.Vec(-100, -100, -100), M.Vec(100, 100, 100) end
function IMPL.GetBoundaryArea() return 40000 end
function IMPL.GetEnvironmentProperty() return 0, 0, 0, 0, 0 end
function IMPL.GetPostProcessingProperty() return 0, 0, 0 end
function IMPL.GetPlayerBodies() return {} end
function IMPL.GetVehicleParams() return {} end
function IMPL.GetJointedBodies() return {} end
function IMPL.GetShapePalette() return {} end
function IMPL.GetJointShapes() return {} end
function IMPL.GetProperty() return 0 end
function IMPL.GetScreenPlayer() return 0 end
function IMPL.IsPlayerDisabled() return false end
function IMPL.GetPlayerOrientation() return M.Quat() end
function IMPL.MakeHole(half, pos, r) return math.floor(n(r) * 100) end

-- The query filter: one per script half, used by the next query and then reset; also reset at the start of every
-- callback (measured 2026-12-10, quirks.md section 5). Modelled: QueryRequire "dynamic" / "static" and the reject lists.
local function qfilter(half)
	half.qfilter = half.qfilter or { require = {}, bodies = {}, shapes = {} }
	return half.qfilter
end
function IMPL.QueryRequire(half, layers)
	local f = qfilter(half)
	for w in tostring(layers or ""):gmatch("%S+") do f.require[w] = true end
end
function IMPL.QueryRejectBody(half, h) qfilter(half).bodies[h] = true end
function IMPL.QueryRejectShape(half, h) qfilter(half).shapes[h] = true end
function IMPL.QueryRejectBodies(half, list)
	for _, h in ipairs(type(list) == "table" and list or {}) do qfilter(half).bodies[h] = true end
end
function IMPL.QueryRejectShapes(half, list)
	for _, h in ipairs(type(list) == "table" and list or {}) do qfilter(half).shapes[h] = true end
end
local function query_takes(half, shape, body, dynamic)
	local f = half.qfilter
	if not f then return true end
	if f.shapes[shape] or f.bodies[body] then return false end
	if f.require.dynamic and not dynamic then return false end
	if f.require.static and dynamic then return false end
	return true
end
-- a ray against the ground plane y = 0 and the boxes of shapes
function IMPL.QueryRaycast(half, o, d, max)
	local ox, oy, oz = v3(o)
	local dx, dy, dz = v3(d)
	max = type(max) == "number" and max or 100
	local best, shape, normal = max, 0, { 0, 1, 0 }
	if dy < -1e-9 and oy >= 0 and oy / -dy < best and query_takes(half, half.session.ground or 0, 1, false) then
		best, shape = oy / -dy, half.session.ground or 0
	end
	for h, e in pairs(half.session.entities) do
		if e.type == "shape" and sees(half, e) and e.scale == 1
			and query_takes(half, h, e.body and e.body.handle or 0, e.body ~= nil and e.body.dynamic == true) then
			local lo, hi = bounds(e)
			local t0, t1, axis = 0, best, nil
			local O, D = { ox, oy, oz }, { dx, dy, dz }
			local hit = true
			for i = 1, 3 do
				if math.abs(D[i]) < 1e-9 then
					if O[i] < lo[i] or O[i] > hi[i] then hit = false break end
				else
					local a, b = (lo[i] - O[i]) / D[i], (hi[i] - O[i]) / D[i]
					if a > b then a, b = b, a end
					if a > t0 then t0, axis = a, i end
					if b < t1 then t1 = b end
					if t0 > t1 then hit = false break end
				end
			end
			if hit and axis and t0 < best then
				best, shape, normal = t0, h, { 0, 0, 0 }
				normal[axis] = D[axis] > 0 and -1 or 1
			end
		end
	end
	half.qfilter = nil
	if best >= max then return false, max, M.Vec(), 0 end
	return true, best, normal, shape
end
local function in_box(type_)
	return function(half, lo, hi)
		half.qfilter = nil
		local out = {}
		for h, e in pairs(half.session.entities) do
			if e.type == type_ and not e.world and sees(half, e) then
				local p = e.t.pos
				if p[1] >= lo[1] and p[1] <= hi[1] and p[2] >= lo[2] and p[2] <= hi[2] and p[3] >= lo[3] and p[3] <= hi[3] then out[#out + 1] = h end
			end
		end
		table.sort(out)
		return out
	end
end
IMPL.QueryAabbBodies, IMPL.QueryAabbShapes = in_box("body"), in_box("shape")

-- ---------------------------------------------------------------- API: UI (only inside client.draw)

function IMPL.UiWidth() return 1920 end
function IMPL.UiHeight() return 1080 end
function IMPL.UiCenter() return 960 end
function IMPL.UiMiddle() return 540 end
function IMPL.UiText(_, t) return #tostring(t) * 10, 20 end
function IMPL.UiGetTextSize(_, t) return #tostring(t) * 10, 20, 0, 0 end
function IMPL.UiGetMousePos() return 0, 0 end
function IMPL.UiGetRelativePos() return 0, 0 end
function IMPL.UiGetCursorPos() return 0, 0 end
function IMPL.UiCanvasSize() return { x0 = 0, y0 = 0, x1 = 1920, y1 = 1080, w = 1920, h = 1080 } end
function IMPL.UiRichTextSplitByWords(_, t) return { t } end
function IMPL.UiWorldToPixel() return 960, 540, 10 end
function IMPL.UiTextButton() return false end
function IMPL.UiBlankButton() return false end
function IMPL.UiImageButton() return false end
function IMPL.UiSlider(_, _, _, current) return n(current), true end
function IMPL.UiGetImageSize() return 64, 64 end
function IMPL.UiImage() return 64, 64 end
function IMPL.UiIsMouseInRect() return false end
function IMPL.UiTextInput(_, t) return t or "", false end

-- ------------------------------------------------------------------ one script, one environment
-- The mock engine of the Mors Longa project (tools/porting/tests/mockengine.lua), same interface:
-- stubs that record calls; env.side switches the side; env.violations collects wrong-side calls.

function Mock.load(path, opts)
	opts = opts or {}
	local env = setmetatable({}, { __index = _G })
	env.calls, env.violations, env.side = {}, {}, "server"
	env._G = env
	local function record(name)
		env.calls[name] = (env.calls[name] or 0) + 1
		local side = API[name] and API[name].side
		if env.side == "server" and side == "client" then env.violations[name] = true end
		if env.side == "client" and side == "server" then env.violations[name] = true end
	end
	for _, name in ipairs(API_LIST) do
		local list = name:match("s$") and (name:match("^Find") or name:match("^Get")) and not name:match("Pos$")
		local tr = name:match("^Get") and name:match("Transform$")
		local vec = name:match("^Get") and (name:match("Velocity$") or name:match("Pos$") or name:match("CenterOfMass$"))
		local bnd = name:match("^Get") and name:match("Bounds$")
		env[name] = function()
			record(name)
			if bnd then return env.Vec(), env.Vec() end
			if tr then return env.Transform() end
			if vec then return env.Vec() end
			if list then return {} end
			return 0
		end
	end
	function env.def(name, fn) env[name] = function(...) record(name) return fn(...) end end

	env.Vec = function(x, y, z) return { x or 0, y or 0, z or 0 } end
	env.VecCopy = function(v) return { v[1], v[2], v[3] } end
	env.VecAdd = function(a, b) return { a[1] + b[1], a[2] + b[2], a[3] + b[3] } end
	env.VecSub = function(a, b) return { a[1] - b[1], a[2] - b[2], a[3] - b[3] } end
	env.VecScale = function(a, s) return { a[1] * s, a[2] * s, a[3] * s } end
	env.VecLength = function(a) return math.sqrt(a[1] ^ 2 + a[2] ^ 2 + a[3] ^ 2) end
	env.VecNormalize = function(a) local l = env.VecLength(a) return l > 0 and env.VecScale(a, 1 / l) or a end
	env.Quat = function() return { 0, 0, 0, 1 } end
	env.QuatLookAt = env.Quat
	env.QuatEuler = env.Quat
	env.Transform = function(p, r) return { pos = p or env.Vec(), rot = r or env.Quat() } end
	-- rotation ignored (identity): enough for smoke tests; sessions have real quaternions
	env.TransformToParentPoint = function(t, p) return env.VecAdd(t.pos, p) end
	env.TransformToParentVec = function(_, v) return env.VecCopy(v) end
	env.TransformToLocalVec = function(_, v) return env.VecCopy(v) end
	env.TransformToLocalPoint = function(t, p) return env.VecSub(p, t.pos) end
	env.TransformToParentTransform = function(t, l) return env.Transform(env.VecAdd(t.pos, l.pos), l.rot) end
	env.TransformToLocalTransform = function(t, w) return env.Transform(env.VecSub(w.pos, t.pos), w.rot) end
	env.VecLerp = function(a, b, f) return { a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f, a[3] + (b[3] - a[3]) * f } end
	env.VecCross = function(a, b) return { a[2] * b[3] - a[3] * b[2], a[3] * b[1] - a[1] * b[3], a[1] * b[2] - a[2] * b[1] } end
	env.VecDot = function(a, b) return a[1] * b[1] + a[2] * b[2] + a[3] * b[3] end
	env.T = 0
	env.GetTime = function() return env.T end
	env.GetTimeStep = function() return 1 / 60 end

	env.PLAYERS = { [1] = { pos = { 0, 0, 0 }, health = 1 } }
	env.ORDER = { 1 }
	env.LOCAL = 1
	env.Players = function() local i = 0 return function() i = i + 1 return env.ORDER[i] end end
	env.ADDED, env.REMOVED = {}, {}
	env.PlayersAdded = function() local i = 0 return function() i = i + 1 return env.ADDED[i] end end
	env.PlayersRemoved = function() local i = 0 return function() i = i + 1 return env.REMOVED[i] end end
	env.def("Spawn", function() return {} end)
	env.def("UiWorldToPixel", function() return 0, 0, 10 end)
	env.def("UiGetTextSize", function() return 10, 10 end)
	env.def("UiText", function() return 10, 10 end)
	env.def("GetPlayerTransform", function(p) p = (p and p ~= 0) and p or env.LOCAL return env.Transform(env.VecCopy(env.PLAYERS[p].pos)) end)
	env.def("GetPlayerCameraTransform", function(p) return env.GetPlayerTransform(p) end)
	env.def("GetPlayerHealth", function(p) p = (p and p ~= 0) and p or env.LOCAL return env.PLAYERS[p].health end)
	env.def("GetPlayerVelocity", function() return env.Vec() end)
	env.def("GetPlayerVehicle", function() return 0 end)
	env.def("GetLocalPlayer", function() return env.LOCAL end)
	env.def("IsPlayerHost", function(p) return p == 1 end)
	env.def("IsMultiplayer", function() return #env.ORDER > 1 end)

	env.R = {}
	for _, t in ipairs({ "Int", "Float", "String", "Bool" }) do
		local default = 0
		if t == "String" then default = "" elseif t == "Bool" then default = false end
		env["Get" .. t] = function(k) local v = env.R[k] if v == nil then return default end return v end
		env["Set" .. t] = function(k, v) env.R[k] = v end
	end

	env.sent = {}
	env.ClientCall = function(p, fn, ...) env.sent[#env.sent + 1] = { to = p, fn = fn, args = { ... } } end
	env.ServerCall = function(fn, ...) env.sent[#env.sent + 1] = { to = "server", fn = fn, args = { ... } } end
	env.server, env.client, env.shared = {}, {}, {}

	for k, v in pairs(opts.overrides or {}) do env[k] = v end

	local function run(src, name)
		local chunk = assert(loadstring(src:gsub("\r", ""):gsub("([^\n]*)", function(l) if l:match("^%s*#") then return "" end return l end), name))
		setfenv(chunk, env)
		chunk()
	end
	for _, lib in ipairs(opts.preload or {}) do run(io.open(lib, "rb"):read("*a"), lib) end
	local src = io.open(path, "rb"):read("*a"):gsub("\r", "")
	for _, rel in ipairs(opts.inline or {}) do
		src = src:gsub('#include "' .. rel:gsub("%p", "%%%0") .. '"', function()
			return (io.open(opts.inlineDir .. rel, "rb"):read("*a"):gsub("\r", ""))
		end)
	end
	run(src, path)
	return env
end

--- Files a script includes, in load order (engine includes such as script/include/player.lua are left out).
function Mock.includes(entry)
	local out = {}
	local order = Mock.load_order(entry, "")
	for i = 1, #order - 1 do out[i] = order[i].path end
	return out
end

MockEngine = Mock
return Mock
