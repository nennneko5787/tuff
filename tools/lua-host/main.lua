-- tuff lua-host sample: teams with shared beds.
--
-- Teams are the vanilla scoreboard teams: use `/team create|join|leave|list`
-- (and `/team modify`) in game. This script reads a player's team with
-- `ctx.player.team` and records beds per team.
--
--   /beds    list your team's beds
--
-- Placing a white "Team Bed" while on a team records it; sleeping in a bed
-- records it too. On respawn the player picks one of the team's beds.
--
-- `tell`/`broadcast` take a plain string, or a table `{ text = ..., minimessage = true }`.
-- `tuff.command(name, fn)` registers a slash command; `fn` gets `{ name, args, player }`.
--
-- `join`/`leave` run before the vanilla yellow announcement. Calling
-- `ctx:set_message(value)` replaces that announcement directly (pass
-- `nil` to suppress it). Hot reload: edit any .lua file, then
-- `/tuff plugin reload lua-host`.

local util = require("util")
local beds = require("beds")

local BED_MENU = "team-beds"

local function mm(text)
    return { text = text, minimessage = true }
end

tuff.log("info", "lua-host team beds loaded")

tuff.on("join", function(ctx)
    ctx:set_message(mm("<yellow>" .. ctx.name .. "がワールドに参加しました"))
    ctx.player:show_title("Welcome", "Enjoy your stay", 10, 70, 20)
    local team = ctx.player.team
    if team ~= nil then
        ctx.player:tell(mm("<gray>You are on team <white>" .. team.name .. "</white>."))
    end
end)

tuff.on("leave", function(ctx)
    ctx:set_message(mm("<yellow>" .. ctx.name .. "がワールドから退出しました"))
end)

tuff.command("beds", function(ctx)
    if ctx.player == nil then
        tuff.broadcast("The /beds command is for players.")
        return
    end
    local team = ctx.player.team
    if team == nil then
        ctx.player:tell(mm("<red>You are not on a team."))
        return
    end
    local entries = beds.entries(team.name)
    if #entries == 0 then
        ctx.player:tell(mm("<gray>Your team has no beds yet."))
    else
        for i = 1, #entries do
            ctx.player:tell(mm("<gray>" .. i .. ". <white>" .. entries[i]))
        end
    end
end)

-- A bed placed by a player on a team is recorded at once.
tuff.on("block_place", function(ctx)
    if ctx.player == nil then
        return
    end
    if not util.contains(ctx.state, "_bed[") or not util.contains(ctx.state, "part=foot") then
        return
    end
    local team = ctx.player.team
    if team ~= nil then
        local loc = ctx.location
        beds.add(team.name, loc.dimension, loc.x, loc.y, loc.z)
    end
end)

-- Sleeping in a bed records it for the sleeper's team.
tuff.on("bed_sleep", function(ctx)
    local team = ctx.player.team
    if team == nil then
        return
    end
    local loc = ctx.location
    beds.add(team.name, loc.dimension, loc.x, loc.y, loc.z)
    ctx.player:tell(mm("<gray>Team bed recorded for <white>" .. team.name .. "</white>."))
end)

-- Breaking either half of a bed drops it from its team's list.
tuff.on("block_break", function(ctx)
    if not util.contains(ctx.state, "_bed[") then
        return
    end
    local loc = ctx.location
    beds.remove_near(loc.dimension, loc.x, loc.y, loc.z)
end)

-- After a respawn, offer the team's beds.
tuff.on("respawn", function(ctx)
    local team = ctx.player.team
    if team == nil then
        return
    end
    local entries = beds.entries(team.name)
    if #entries == 0 then
        ctx.player:tell(mm("<gray>No team beds yet. Sleep in one to record it."))
        return
    end
    local rows = math.ceil(#entries / 9)
    if rows > 6 then
        rows = 6
    end
    local items = {}
    for i = 1, #entries do
        local dim, x, y, z = beds.parse(entries[i])
        if dim ~= nil then
            items[#items + 1] = {
                item = "minecraft:white_bed",
                count = 1,
                name = "Team bed " .. i,
                lore = { dim .. " " .. x .. " " .. y .. " " .. z },
                slot = i - 1,
            }
        end
    end
    ctx.player:open_menu(BED_MENU, rows, "Choose a team bed", items)
end)

tuff.on("menu_click", function(ctx)
    if ctx.menu ~= BED_MENU then
        return
    end
    local team = ctx.player.team
    if team == nil then
        ctx.player:close_menu()
        return
    end
    local entries = beds.entries(team.name)
    local index = ctx.slot
    local item = entries[index + 1]
    if item == nil then
        return
    end
    local dim, x, y, z = beds.parse(item)
    if dim == nil then
        return
    end
    ctx.player:close_menu()
    ctx.player:set_respawn_point({ dimension = dim, x = x, y = y, z = z })
    ctx.player:teleport({ dimension = dim, x = x + 0.5, y = y, z = z + 0.5 })
    ctx.player:tell(mm("<green>Respawning at your team bed."))
end)

-- Timers run in server ticks (20 per second).
tuff.after(100, function()
    tuff.log("info", "five seconds later")
end)

tuff.every(1200, function()
    tuff.broadcast("a minute has passed")
end)