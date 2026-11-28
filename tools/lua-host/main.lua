-- tuff Lua host sample (main entry).
-- Split logic across files/folders and load them with require("name").
-- Hot reload: edit any .lua file, then `/tuff plugin reload lua-host`.

local util = require("util")

tuff.log("info", "hello from lua")

tuff.on("chat", function(ctx)
    tuff.log("info", util.chat_line(ctx))
    -- ctx is a player object: use its methods.
    ctx:tell_minimessage("<gray>" .. ctx.message .. "</gray>")
end)

tuff.on("join", function(ctx)
    ctx:tell_minimessage("<green>Welcome, " .. ctx.name .. "!")
    ctx:show_title("Welcome", "<gray>Enjoy your stay</gray>", 10, 70, 20)
end)

tuff.on("leave", function(ctx)
    tuff.log("info", ctx.name .. " left")
end)

-- Look up any online player by name and act on them.
local target = tuff.player_by_name("Steve")
if target then
    target:tell("hello from lua")
    target:give("minecraft:stone", 64)
    target:heal(20, 20)
    target:set_game_mode("survival")
    target:teleport("minecraft:overworld", 0, 64, 0)
end

-- Timers run in server ticks (20 per second).
tuff.after(100, function()
    tuff.log("info", "five seconds later")
end)

tuff.every(1200, function()
    tuff.broadcast("<aqua>a minute has passed")
end)