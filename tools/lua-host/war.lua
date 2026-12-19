-- War state and the glowing display entities over both sides' bases.
--
-- State is stored under `war:team1` and `war:team2` so it survives script
-- reloads and server restarts. The spawned display UUIDs are tracked under
-- `war:displays` so they can be removed on unload or cleaned up if a reload
-- crashed before its unload handler ran.

local bases = require("bases")
local util = require("util")

local M = {}

local KEY_TEAM1 = "war:team1"
local KEY_TEAM2 = "war:team2"
local KEY_DISPLAYS = "war:displays"

local DISPLAY_KIND = "minecraft:block_display"
-- A block display of a white bed with the glowing outline in red.
local DISPLAY_SNBT =
    '{Glowing:1b,glow_color_override:16711680,block_state:{Name:"minecraft:white_bed"}}'

local displays = {}

local function base_key(team, entry)
    return team .. "|" .. entry
end

local function save_displays()
    local ids = {}
    for _, id in pairs(displays) do
        ids[#ids + 1] = id
    end
    if #ids == 0 then
        util.set(KEY_DISPLAYS, nil)
    else
        util.set(KEY_DISPLAYS, util.join(ids, ";"))
    end
end

local function remove_stored_displays()
    local ids = util.split(util.get(KEY_DISPLAYS), ";")
    for i = 1, #ids do
        if ids[i] ~= "" then
            tuff.remove_entity(ids[i])
        end
    end
    util.set(KEY_DISPLAYS, nil)
end

local function spawn_for(team, entry)
    local key = base_key(team, entry)
    if displays[key] ~= nil then
        return false
    end
    local dim, x, y, z = bases.parse(entry)
    if dim == nil then
        return false
    end
    local id = tuff.spawn_entity(dim, DISPLAY_KIND, x + 0.5, y + 0.1, z + 0.5, DISPLAY_SNBT)
    if id ~= nil then
        displays[key] = id
        return true
    end
    return false
end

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

-- Removes every glow display this script knows about from memory.
function M.cleanup_displays()
    for _, id in pairs(displays) do
        tuff.remove_entity(id)
    end
    displays = {}
    util.set(KEY_DISPLAYS, nil)
end

-- Removes the display for one destroyed base.
function M.remove_display(team, entry)
    if entry == nil then
        return
    end
    local key = base_key(team, entry)
    local id = displays[key]
    if id ~= nil then
        tuff.remove_entity(id)
        displays[key] = nil
        save_displays()
    end
end

-- Makes sure every base of the warring teams has a glow display.
function M.spawn_missing()
    local current = M.current()
    if current == nil then
        return
    end
    local teams = { current.team1, current.team2 }
    local changed = false
    for i = 1, #teams do
        local entries = bases.entries(teams[i])
        for j = 1, #entries do
            if spawn_for(teams[i], entries[j]) then
                changed = true
            end
        end
    end
    if changed then
        save_displays()
    end
end

-- Starts a war between two teams, replacing any previous glow displays.
function M.start(team1, team2)
    M.cleanup_displays()
    util.set(KEY_TEAM1, team1)
    util.set(KEY_TEAM2, team2)
    M.spawn_missing()
end

-- Ends the war and removes its glow displays.
function M.stop()
    util.set(KEY_TEAM1, nil)
    util.set(KEY_TEAM2, nil)
    M.cleanup_displays()
end

-- Called on plugin enable: clears displays a previous run left behind, then
-- recreates them for a still-running war.
function M.resume()
    remove_stored_displays()
    displays = {}
    M.spawn_missing()
end

return M
