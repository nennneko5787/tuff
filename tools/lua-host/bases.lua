-- Per-team team-base registry, keyed by the vanilla scoreboard team name.
-- A base is stored as "dim,x,y,z" (the foot of the placed base bed) under
-- team:<name>:bases. A reverse index base:<dim>:<x>:<y>:<z> -> team lets
-- a break or bed interaction find the owning team from either bed half.

local util = require("util")

-- Base health in hits; a base is destroyed when it reaches zero.
local MAX_HP = 100

local M = {}

local function key(name)
    return "team:" .. name .. ":bases"
end

local function owner_key(dim, x, y, z)
    return "base:" .. dim .. ":" .. x .. ":" .. y .. ":" .. z
end

local function hp_key(dim, x, y, z)
    return "base:hp:" .. dim .. ":" .. x .. ":" .. y .. ":" .. z
end

local function bed_key(dim, x, y, z)
    return "base:bed:" .. dim .. ":" .. x .. ":" .. y .. ":" .. z
end

function M.max_hp()
    return MAX_HP
end

-- The raw "dim,x,y,z" entries for a team.
function M.entries(name)
    local raw = util.split(util.get(key(name)), ";")
    local out = {}
    for i = 1, #raw do
        if raw[i] ~= "" then
            out[#out + 1] = raw[i]
        end
    end
    return out
end

function M.count(name)
    return #M.entries(name)
end

local function entry(dim, x, y, z)
    return dim .. "," .. x .. "," .. y .. "," .. z
end

-- Adds (or refreshes) a base and records its owning team at that position.
function M.add(name, dim, x, y, z)
    local want = entry(dim, x, y, z)
    local entries = M.entries(name)
    local kept = {}
    for i = 1, #entries do
        if entries[i] ~= want then
            kept[#kept + 1] = entries[i]
        end
    end
    kept[#kept + 1] = want
    util.set(key(name), util.join(kept, ";"))
    util.set(owner_key(dim, x, y, z), name)
    util.set(hp_key(dim, x, y, z), nil)
end

-- Parses one entry into dim, x, y, z, or nil when malformed.
function M.parse(item)
    local parts = util.split(item, ",")
    if #parts ~= 4 then
        return nil
    end
    return parts[1], parts[2] + 0, parts[3] + 0, parts[4] + 0
end

-- The last base added for a team, as a raw entry, or nil.
function M.latest(name)
    local entries = M.entries(name)
    if #entries == 0 then
        return nil
    end
    return entries[#entries]
end

local function offsets()
    return {
        { 0, 0, 0 }, { 1, 0, 0 }, { -1, 0, 0 },
        { 0, 1, 0 }, { 0, -1, 0 }, { 0, 0, 1 }, { 0, 0, -1 },
    }
end

-- The team owning a bed half at (dim, x, y, z), or nil.
function M.owner_at(dim, x, y, z)
    local list = offsets()
    for i = 1, #list do
        local o = list[i]
        local owner = util.get(owner_key(dim, x + o[1], y + o[2], z + o[3]))
        if owner ~= "" then
            return owner
        end
    end
    return nil
end

local function find_entry(name, dim, x, y, z)
    local entries = M.entries(name)
    for i = 1, #entries do
        local e = entries[i]
        local edim, bx, by, bz = M.parse(e)
        if edim ~= nil and edim == dim
            and math.abs(bx - x) <= 1 and math.abs(by - y) <= 1 and math.abs(bz - z) <= 1 then
            return e
        end
    end
    return nil
end

local function remove_from(name, dim, x, y, z)
    local entries = M.entries(name)
    local kept = {}
    local removed = nil
    for i = 1, #entries do
        local e = entries[i]
        local edim, bx, by, bz = M.parse(e)
        local keep = true
        if edim ~= nil and edim == dim then
            if math.abs(bx - x) <= 1 and math.abs(by - y) <= 1 and math.abs(bz - z) <= 1 then
                keep = false
                removed = e
                util.set(owner_key(edim, bx, by, bz), nil)
                util.set(hp_key(edim, bx, by, bz), nil)
                util.set(bed_key(edim, bx, by, bz), nil)
            end
        end
        if keep then
            kept[#kept + 1] = e
        end
    end
    if #kept == 0 then
        util.set(key(name), nil)
    else
        util.set(key(name), util.join(kept, ";"))
    end
    return removed
end

-- Remaining health of a base entry; a newly placed base has full health.
function M.hp_get(entry)
    local dim, x, y, z = M.parse(entry)
    if dim == nil then
        return MAX_HP
    end
    local value = util.get(hp_key(dim, x, y, z))
    if value == "" then
        return MAX_HP
    end
    return value + 0
end

function M.hp_set(entry, hp)
    local dim, x, y, z = M.parse(entry)
    if dim == nil then
        return
    end
    if hp >= MAX_HP then
        util.set(hp_key(dim, x, y, z), nil)
    else
        util.set(hp_key(dim, x, y, z), "" .. hp)
    end
end

-- The team and raw entry of the base touched at (dim, x, y, z), or nil.
function M.entry_at(dim, x, y, z)
    local owner = M.owner_at(dim, x, y, z)
    if owner == nil then
        return nil, nil
    end
    local found = find_entry(owner, dim, x, y, z)
    if found == nil then
        return nil, nil
    end
    return owner, found
end

-- Reduces the health of the base touched at (dim, x, y, z) by `amount`.
-- Returns owner, entry and remaining health (0 when destroyed), or nil.
function M.hit_at(dim, x, y, z, amount)
    local owner, entry = M.entry_at(dim, x, y, z)
    if owner == nil then
        return nil
    end
    local hp = M.hp_get(entry) - (amount or 1)
    if hp < 0 then
        hp = 0
    end
    M.hp_set(entry, hp)
    return owner, entry, hp
end

-- Remembers the bed item id (its color) of a base, so recovery and menus
-- return the same colored bed that was crafted.
function M.bed_set(dim, x, y, z, item)
    util.set(bed_key(dim, x, y, z), item)
end

function M.bed_get(entry)
    local dim, x, y, z = M.parse(entry)
    if dim == nil then
        return "minecraft:white_bed"
    end
    local value = util.get(bed_key(dim, x, y, z))
    if value == "" then
        return "minecraft:white_bed"
    end
    return value
end

-- Restores health to the base touched at (dim, x, y, z), capped at the
-- maximum. Returns owner, entry, health and whether health increased.
function M.repair_at(dim, x, y, z, amount)
    local owner = M.owner_at(dim, x, y, z)
    if owner == nil then
        return nil
    end
    local entry = find_entry(owner, dim, x, y, z)
    if entry == nil then
        return nil
    end
    local before = M.hp_get(entry)
    if before >= MAX_HP then
        return owner, entry, before, false
    end
    local hp = before + (amount or 5)
    if hp > MAX_HP then
        hp = MAX_HP
    end
    M.hp_set(entry, hp)
    return owner, entry, hp, true
end

-- Removes a base touched at (dim, x, y, z), looking up the owning team from
-- the reverse index. Returns owner, removed_entry (both nil when none).
function M.remove_at(dim, x, y, z)
    local owner = M.owner_at(dim, x, y, z)
    if owner == nil then
        return nil, nil
    end
    local removed = remove_from(owner, dim, x, y, z)
    return owner, removed
end

return M
