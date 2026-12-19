-- Per-team base glow and hologram displays. Every base gets a glowing
-- block display of its bed and a text display showing "Team Base N" and
-- the base's remaining health.
--
-- Visibility: outside a war only the owning team sees the displays.
-- During a war the glow is visible to everyone, while the hologram stays
-- visible to the owning team. The owning team is carried on the display
-- entities as `TuffViewerTeams` in their SNBT, which the server filters
-- per viewer when tracking entities.

local bases = require("bases")
local util = require("util")

local M = {}

local KEY = "base:displays"
local GLOW_KIND = "minecraft:block_display"
local HOLO_KIND = "minecraft:text_display"
local GLOW_COLOR = 16711680

-- base key ("team|dim,x,y,z") -> { glow = uuid, holo = uuid, index = n }
local displays = {}

local function base_key(team, entry)
    return team .. "|" .. entry
end

local function snbt_quote(text)
    local out = '"'
    local n = string.len(text)
    for i = 1, n do
        local ch = string.sub(text, i, i)
        if ch == "\\" or ch == '"' then
            out = out .. "\\" .. ch
        else
            out = out .. ch
        end
    end
    return out .. '"'
end

local function snbt_list(list)
    local parts = {}
    for i = 1, #list do
        parts[i] = snbt_quote(list[i])
    end
    return "[" .. util.join(parts, ",") .. "]"
end

local function save_ids()
    local ids = {}
    for _, pair in pairs(displays) do
        if pair.glow ~= nil then
            ids[#ids + 1] = pair.glow
        end
        if pair.holo ~= nil then
            ids[#ids + 1] = pair.holo
        end
    end
    if #ids == 0 then
        util.set(KEY, nil)
    else
        util.set(KEY, util.join(ids, ";"))
    end
end

local BAR_LENGTH = 10
local BAR_BLOCK = "█"

local function bar_component(text, color)
    if text == "" then
        return nil
    end
    return '{text:' .. snbt_quote(text) .. ',color:"' .. color .. '"}'
end

-- An NBT text component list: the base name, a newline, then a green/gray
-- health bar of ten full-block characters.
local function label_component(index, entry)
    local hp = bases.hp_get(entry)
    local max = bases.max_hp()
    local filled = math.floor(hp * BAR_LENGTH / max)
    if hp > 0 and filled < 1 then
        filled = 1
    end
    if filled > BAR_LENGTH then
        filled = BAR_LENGTH
    end
    local full = ""
    for _ = 1, filled do
        full = full .. BAR_BLOCK
    end
    local empty = ""
    for _ = 1, BAR_LENGTH - filled do
        empty = empty .. BAR_BLOCK
    end
    local parts = { snbt_quote("Team Base " .. index), snbt_quote("\n") }
    local full_part = bar_component(full, "green")
    if full_part ~= nil then
        parts[#parts + 1] = full_part
    end
    local empty_part = bar_component(empty, "gray")
    if empty_part ~= nil then
        parts[#parts + 1] = empty_part
    end
    return "[" .. util.join(parts, ",") .. "]"
end

local function spawn_base(team, entry, index, war_active)
    local dim, x, y, z = bases.parse(entry)
    if dim == nil then
        return
    end
    local state = tuff.block_get({ dimension = dim, x = x, y = y, z = z })
    if state == nil or not util.contains(state, "_bed[") then
        return
    end
    local block_name = util.split(state, "[")[1]
    if block_name == nil or block_name == "" then
        block_name = "minecraft:white_bed"
    end
    -- Outside a war only the owning team sees the glow; during a war the
    -- glow is visible to everyone.
    local glow_audience = ""
    if not war_active then
        glow_audience = ",TuffViewerTeams:" .. snbt_list({ team })
    end
    local glow_snbt = "{Glowing:1b,glow_color_override:" .. GLOW_COLOR
        .. ',block_state:{Name:"' .. block_name .. '"}' .. glow_audience .. "}"
    local glow = tuff.spawn_entity(dim, GLOW_KIND, x + 0.5, y + 0.05, z + 0.5, glow_snbt)

    local holo_snbt = '{billboard:"center",alignment:"center",background:0,'
        .. 'shadow:1b,see_through:1b,line_width:200,'
        .. "TuffViewerTeams:" .. snbt_list({ team }) .. ","
        .. "text:" .. label_component(index, entry) .. "}"
    local holo = tuff.spawn_entity(dim, HOLO_KIND, x + 0.5, y + 1.35, z + 0.5, holo_snbt)

    if glow ~= nil or holo ~= nil then
        displays[base_key(team, entry)] = { glow = glow, holo = holo, index = index }
    end
end

-- Rebuilds every base's displays. `war1`/`war2` are the current war's
-- teams, or nil when no war is running.
function M.refresh(war1, war2)
    M.cleanup()
    local war_active = war1 ~= nil and war2 ~= nil
    local teams = tuff.teams.all()
    for ti = 1, #teams do
        local team = teams[ti].name
        local entries = bases.entries(team)
        for i = 1, #entries do
            spawn_base(team, entries[i], i, war_active)
        end
    end
    save_ids()
end

-- Updates the hologram text of one base, e.g. after it took damage.
function M.update_hp(team, entry)
    local pair = displays[base_key(team, entry)]
    if pair == nil or pair.holo == nil then
        return
    end
    local patch = "{text:" .. label_component(pair.index, entry) .. "}"
    tuff.merge_entity(pair.holo, patch)
end

-- Removes every display this script knows about and any stored from a
-- previous run.
function M.cleanup()
    local ids = {}
    for _, pair in pairs(displays) do
        if pair.glow ~= nil then
            ids[pair.glow] = true
        end
        if pair.holo ~= nil then
            ids[pair.holo] = true
        end
    end
    local stored = util.split(util.get(KEY), ";")
    for i = 1, #stored do
        if stored[i] ~= "" then
            ids[stored[i]] = true
        end
    end
    -- Older versions stored war displays under `war:displays`.
    local legacy = util.split(util.get("war:displays"), ";")
    for i = 1, #legacy do
        if legacy[i] ~= "" then
            ids[legacy[i]] = true
        end
    end
    displays = {}
    util.set(KEY, nil)
    util.set("war:displays", nil)
    for id, _ in pairs(ids) do
        tuff.remove_entity(id)
    end
end

return M
