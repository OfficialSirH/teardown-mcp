-- Run one script in the mock with players who walk about and press the usual inputs; print what went
-- wrong, one line per finding. Used by tools/check_mod.py --run.
--
--   lua5.1 tools/mock/run.lua <script> <mod folder> [joiners] [seconds] [Teardown folder] [xml]

local here = debug.getinfo(1, "S").source:sub(2):gsub("\\", "/"):match("^(.*)/[^/]*$") or "."
local Mock = dofile(here .. "/teardown_mock.lua")

local joiners, seconds = tonumber(arg[3]) or 2, tonumber(arg[4]) or 3
local xml = arg[6] ~= "" and arg[6] or nil
local ok, err = xpcall(function()
	local s = Mock.session({ script = arg[1], mod = arg[2], joiners = joiners, game = arg[5] ~= "" and arg[5] or nil, xml = xml })
	local inputs = { "usetool", "interact", "grab", "jump", "up", "down", "left", "right", "crouch", "flashlight" }
	local steps = math.max(1, math.floor(seconds / 0.1))
	for i = 1, steps do
		for _, id in ipairs(s.order) do
			local p = s.players[id]
			p.pos = { p.pos[1] + (math.random() - 0.5) * 2, 0, p.pos[3] + (math.random() - 0.5) * 2 }
			p.rot = Mock.math.QuatEuler(0, math.random() * 360, 0)
			if math.random() < 0.5 then s:press(id, inputs[math.random(#inputs)]) end
		end
		s:run(0.1)
		if i == math.floor(steps * 0.6) and joiners > 0 then s:leave(s.joiners[1].id) end
		if i == math.floor(steps * 0.7) and joiners > 0 then s:join() end
	end
	for _, f in ipairs(s:findings()) do
		print(string.format("%s  %s  %s%s%s", f.kind, f.where, f.message, f.who and ("  (" .. f.who .. ")") or "",
			f.count > 1 and ("  x" .. f.count) or ""))
	end
	for _, l in ipairs(s:traffic_report(30)) do print("traffic  " .. l) end
end, debug.traceback)
if not ok then print("mock failure: " .. tostring(err)) end
