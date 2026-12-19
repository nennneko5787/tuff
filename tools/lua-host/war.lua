-- War state: any number of concurrent wars, each between two teams, stored
-- under `war:list` as `team1|team2;team1|team2;...` so they survive script
-- reloads and server restarts. Visuals live in displays.lua.

local util = require("util")

local M = {}

local KEY_LIST = "war:list"
local KEY_LEGACY_TEAM1 = "war:team1"
local KEY_LEGACY_TEAM2 = "war:team2"

local function encode(war)
    return war.team1 .. "|" .. war.team2
end

local function decode(text)
    local parts = util.split(text, "|")
    if #parts ~= 2 or parts[1] == "" or parts[2] == "" then
        return nil
    end
    return { team1 = parts[1], team2 = parts[2] }
end

local function migrate()
    if util.get(KEY_LIST) ~= "" then
        return
    end
    local team1 = util.get(KEY_LEGACY_TEAM1)
    local team2 = util.get(KEY_LEGACY_TEAM2)
    if team1 ~= "" and team2 ~= "" then
        util.set(KEY_LIST, team1 .. "|" .. team2)
    end
    if team1 ~= "" or team2 ~= "" then
        util.set(KEY_LEGACY_TEAM1, nil)
        util.set(KEY_LEGACY_TEAM2, nil)
    end
end

local function save(wars)
    if #wars == 0 then
        util.set(KEY_LIST, nil)
        return
    end
    local parts = {}
    for i = 1, #wars do
        parts[#parts + 1] = encode(wars[i])
    end
    util.set(KEY_LIST, util.join(parts, ";"))
end

-- Every active war as { team1, team2 }.
function M.all()
    migrate()
    local raw = util.split(util.get(KEY_LIST), ";")
    local out = {}
    for i = 1, #raw do
        if raw[i] ~= "" then
            local war = decode(raw[i])
            if war ~= nil then
                out[#out + 1] = war
            end
        end
    end
    return out
end

function M.is_active()
    return #M.all() > 0
end

-- Whether `team` is fighting in any active war.
function M.involves(team)
    local wars = M.all()
    for i = 1, #wars do
        if wars[i].team1 == team or wars[i].team2 == team then
            return true
        end
    end
    return false
end

local function same_pair(war, team1, team2)
    return (war.team1 == team1 and war.team2 == team2)
        or (war.team1 == team2 and war.team2 == team1)
end

-- Whether a war between the two teams is already running.
function M.has(team1, team2)
    local wars = M.all()
    for i = 1, #wars do
        if same_pair(wars[i], team1, team2) then
            return true
        end
    end
    return false
end

-- Starts a war between two teams. Returns false when that pair already has
-- a war; the same team may still be at war with other teams.
function M.start(team1, team2)
    if M.has(team1, team2) then
        return false
    end
    local wars = M.all()
    wars[#wars + 1] = { team1 = team1, team2 = team2 }
    save(wars)
    return true
end

-- Ends the war between two teams. Returns true when it existed.
function M.stop(team1, team2)
    local wars = M.all()
    local kept = {}
    local removed = false
    for i = 1, #wars do
        if same_pair(wars[i], team1, team2) then
            removed = true
        else
            kept[#kept + 1] = wars[i]
        end
    end
    if removed then
        save(kept)
    end
    return removed
end

-- Ends every war involving `team`; returns how many were ended.
function M.stop_team(team)
    local wars = M.all()
    local kept = {}
    local removed = 0
    for i = 1, #wars do
        if wars[i].team1 == team or wars[i].team2 == team then
            removed = removed + 1
        else
            kept[#kept + 1] = wars[i]
        end
    end
    if removed > 0 then
        save(kept)
    end
    return removed
end

-- Ends every war; returns how many were active.
function M.stop_all()
    local count = #M.all()
    util.set(KEY_LIST, nil)
    return count
end

return M
