-- included by bad.lua; the expected findings are named in the comments ("want: <check>")
local function push(p)
	SetPlayerVelocity(Vec(0, 5, 0), p)                  -- want: wrong-side
end
function PushAll() for p in Players() do push(p) end end
function HudText() UiText("x") end                          -- want: ui-outside-draw
function Dup() return 1 end
function Dup() return 2 end                                 -- want: redefined
Handlers = { hit = function(x) PlaySound(snd, x) end }
function Replaced() SetPlayerHealth(1, 1) end
