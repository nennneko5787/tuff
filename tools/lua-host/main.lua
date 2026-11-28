-- tuff Lua host sample.
-- Hot reload: edit this file, then run `/tuff plugin reload lua-host`.

tuff.log("info", "hello from lua")

function on_chat(ctx)
    tuff.log("info", ctx.name .. ": " .. ctx.message)
end

function on_join(ctx)
    tuff.log("info", ctx.name .. " joined")
end

function on_leave(ctx)
    tuff.log("info", ctx.name .. " left")
end