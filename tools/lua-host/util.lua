-- A module loaded with require("util").
local M = {}

function M.chat_line(ctx)
    return ctx.name .. ": " .. ctx.message
end

return M