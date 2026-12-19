-- War state, stored under `war:team1` and `war:team2` so it survives
-- script reloads and server restarts. Visuals live in displays.lua.

local util = require("util")

local M = {}

local KEY_TEAM1 = "war:team1"
local KEY_TEAM2 = "war:team2"

-- The current war as { team1, team2 }, or nil when no war is running.
function M.current()
    local team1 = util.get(KEY_TEAM1)
    local team2 = util.get(KEY_TEAM2)
    if team1 ~= "" and team2 ~= "" then
        return { team1 = team1, team2 = team2 }
    end
    return nil
end

function M.is_active()
    return M.current() ~= nil
end

-- The opposing team in the current war, or nil when `team` is not at war.
function M.other(team)
    local current = M.current()
    if current == nil then
        return nil
    end
    if team == current.team1 then
        return current.team2
    elseif team == current.team2 then
        return current.team1
    end
    return nil
end

-- Starts a war between two teams.
function M.start(team1, team2)
    util.set(KEY_TEAM1, team1)
    util.set(KEY_TEAM2, team2)
end

-- Ends the war.
function M.stop()
    util.set(KEY_TEAM1, nil)
    util.set(KEY_TEAM2, nil)
end

return M
