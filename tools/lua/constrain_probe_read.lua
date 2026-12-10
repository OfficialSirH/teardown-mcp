-- Summary of playground/script/probeconstrain.lua's results on the half it runs on (run_lua `file`, side server or
-- client): per case the rounds, the hits and each round's witness spin / speed / B value / whether A survived.
-- Each half's Lua state holds only its own callback table (quirks.md section 1), which tells the half.
local half = (client ~= nil and server == nil) and "client" or "server"
local SHOWH = false
local P = "level.probecq." .. half .. "."
local by, order = {}, {}
for i = 1, GetInt(P .. "n") do
	local s = GetString(P .. "res." .. i)
	local m, aw, v, w, va, bvx, ha, hb = s:match("^([^|]*)|([^|]*)|([^|]*)|([^|]*)|([^|]*)|([^|]*)|?([^|]*)|?([^|]*)$")
	if m then
		local e = by[m]
		if not e then e = { n = 0, w = {}, v = {}, bvx = {}, valid = {}, h = {} } by[m] = e order[#order + 1] = m end
		e.n = e.n + 1
		e.w[#e.w + 1] = w e.v[#e.v + 1] = v e.bvx[#e.bvx + 1] = bvx e.valid[#e.valid + 1] = va e.h[#e.h + 1] = (ha or "") .. ">" .. (hb or "")
	end
end
local out = {}
for _, m in ipairs(order) do
	local e = by[m]
	out[#out + 1] = string.format("%s n=%d hits=%d spin=%s speed=%s Bvx=%s Avalid=%s%s", m, e.n, GetInt(P .. "hits." .. m),
		table.concat(e.w, ","), table.concat(e.v, ","), table.concat(e.bvx, ","), table.concat(e.valid, ","), SHOWH and (" AB=" .. table.concat(e.h, ",")) or "")
end
out[#out + 1] = "rounds=" .. GetInt(P .. "rounds") .. " mode=" .. GetString(P .. "mode") .. " queue=" .. GetString(P .. "queue") ..
	" steps=" .. GetInt(P .. "steps") .. " err=" .. GetString(P .. "err")
return table.concat(out, "\n")
