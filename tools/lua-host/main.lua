-- tuff Lua host sample (main entry).
-- Split logic across files/folders and load them with require("name").
-- Hot reload: edit any .lua file, then `/tuff plugin reload lua-host`.

local util = require("util")

tuff.log("info", "hello from lua")

tuff.on("chat", function(ctx)
    tuff.log("info", util.chat_line(ctx))
end)

tuff.on("join", function(ctx)
    tuff.log("info", ctx.name .. " joined")
end)

tuff.on("leave", function(ctx)
    tuff.log("info", ctx.name .. " left")
end)