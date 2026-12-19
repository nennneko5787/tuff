-- Per-team base glow and hologram displays. Every base gets a glowing
-- block display of its bed and a text display showing "Team Base N" and
-- the base's remaining health.
--
-- Visibility: outside a war only the owning team sees both the glow and
-- the hologram. During a war every player sees both. The owning team is
-- carried on the display entities as `TuffViewerTeams` in their SNBT outside
-- a war, which the server filters per viewer when tracking entities.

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
        if pair.glows ~= nil then
            for i = 1, #pair.glows do
                ids[#ids + 1] = pair.glows[i]
            end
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

local function block_state_snbt(state)
    local parts = util.split(state, "[")
    local name = parts[1] or ""
    if #parts < 2 then
        return "{Name:" .. snbt_quote(name) .. "}"
    end
    local inner = util.split(parts[2], "]")[1] or ""
    local props = {}
    local entries = util.split(inner, ",")
    for i = 1, #entries do
        local kv = util.split(entries[i], "=")
        if #kv == 2 and kv[1] ~= "" then
            props[#props + 1] = snbt_quote(kv[1]) .. ":" .. snbt_quote(kv[2])
        end
    end
    if #props == 0 then
        return "{Name:" .. snbt_quote(name) .. "}"
    end
    return "{Name:" .. snbt_quote(name) .. ",Properties:{" .. util.join(props, ",") .. "}}"
end

local function other_bed_half(state, x, y, z)
    local dx, dz = 0, 0
    if util.contains(state, "facing=north") then
        dz = -1
    elseif util.contains(state, "facing=south") then
        dz = 1
    elseif util.contains(state, "facing=east") then
        dx = 1
    elseif util.contains(state, "facing=west") then
        dx = -1
    else
        return nil
    end
    if util.contains(state, "part=foot") then
        return x + dx, y, z + dz
    elseif util.contains(state, "part=head") then
        return x - dx, y, z - dz
    end
    return nil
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
    -- Outside a war only the owning team sees the displays; during a war
    -- both the glow and the hologram are visible to everyone.
    local glow_audience = ""
    local holo_audience = ""
    if not war_active then
        local audience = snbt_list({ team })
        glow_audience = ",TuffViewerTeams:" .. audience
        holo_audience = "TuffViewerTeams:" .. audience .. ","
    end
    -- One block display at each bed half, at its block corner with the
    -- same block state as the real bed, so the glow outline matches.
    local halves = { { x, y, z, state } }
    local ox, oy, oz = other_bed_half(state, x, y, z)
    if ox ~= nil then
        local other_state = tuff.block_get({ dimension = dim, x = ox, y = oy, z = oz })
        if other_state ~= nil and util.contains(other_state, "_bed[") then
            halves[#halves + 1] = { ox, oy, oz, other_state }
        end
    end
    local glows = {}
    for i = 1, #halves do
        local h = halves[i]
        local glow_snbt = "{Glowing:1b,glow_color_override:" .. GLOW_COLOR
            .. ",block_state:" .. block_state_snbt(h[4]) .. glow_audience .. "}"
        local glow = tuff.spawn_entity(dim, GLOW_KIND, h[1], h[2], h[3], glow_snbt)
        if glow ~= nil then
            glows[#glows + 1] = glow
        end
    end

    local holo_snbt = '{billboard:"center",alignment:"center",background:0,'
        .. 'shadow:1b,see_through:1b,line_width:200,'
        .. holo_audience
        .. "text:" .. label_component(index, entry) .. "}"
    local holo = tuff.spawn_entity(dim, HOLO_KIND, x + 0.5, y + 1.35, z + 0.5, holo_snbt)

    if #glows > 0 or holo ~= nil then
        displays[base_key(team, entry)] = { glows = glows, holo = holo, index = index }
    end
end

-- Rebuilds every base's displays. `war_active` tells whether any war is
-- currently running.
function M.refresh(war_active)
    M.cleanup()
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

-- Removes the displays of one base, e.g. once its bed is destroyed.
function M.remove_base(team, entry)
    local key = base_key(team, entry)
    local pair = displays[key]
    if pair == nil then
        return
    end
    displays[key] = nil
    if pair.glows ~= nil then
        for i = 1, #pair.glows do
            tuff.remove_entity(pair.glows[i])
        end
    end
    if pair.holo ~= nil then
        tuff.remove_entity(pair.holo)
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
        if pair.glows ~= nil then
            for i = 1, #pair.glows do
                ids[pair.glows[i]] = true
            end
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
