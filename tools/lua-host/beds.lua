-- Per-team bed registry, keyed by the vanilla scoreboard team name.
-- A bed is stored as "dim,x,y,z" (the foot of a placed bed, or the position
-- a player slept at) under team:<name>:beds. A reverse index
-- bed:<dim>:<x>:<y>:<z> -> team lets a break clean up the right team.

local util = require("util")

local M = {}

local function key(name)
    return "team:" .. name .. ":beds"
end

local function owner_key(dim, x, y, z)
    return "bed:" .. dim .. ":" .. x .. ":" .. y .. ":" .. z
end

-- The raw "dim,x,y,z" entries for a team.
function M.entries(name)
    return util.split(util.get(key(name)), ";")
end

function M.count(name)
    return #M.entries(name)
end

local function entry(dim, x, y, z)
    return dim .. "," .. x .. "," .. y .. "," .. z
end

-- Adds (or moves) a bed and records its owning team at that position.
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
end

local function remove_from(name, dim, x, y, z)
    local entries = M.entries(name)
    local kept = {}
    for i = 1, #entries do
        local parts = util.split(entries[i], ",")
        local keep = true
        if #parts == 4 and parts[1] == dim then
            local bx = parts[2] + 0
            local by = parts[3] + 0
            local bz = parts[4] + 0
            if math.abs(bx - x) <= 1 and math.abs(by - y) <= 1 and math.abs(bz - z) <= 1 then
                keep = false
            end
        end
        if keep then
            kept[#kept + 1] = entries[i]
        end
    end
    util.set(key(name), util.join(kept, ";"))
end

-- Removes beds in the same dimension within one block of `x,y,z`, looking up
-- the owning team from the reverse index (so any breaker cleans it up).
function M.remove_near(dim, x, y, z)
    local offsets = {
        { 0, 0, 0 }, { 1, 0, 0 }, { -1, 0, 0 },
        { 0, 1, 0 }, { 0, -1, 0 }, { 0, 0, 1 }, { 0, 0, -1 },
    }
    local owners = {}
    for i = 1, #offsets do
        local o = offsets[i]
        local owner = util.get(owner_key(dim, x + o[1], y + o[2], z + o[3]))
        if owner ~= "" then
            owners[#owners + 1] = owner
            util.set(owner_key(dim, x + o[1], y + o[2], z + o[3]), nil)
        end
    end
    for i = 1, #owners do
        remove_from(owners[i], dim, x, y, z)
    end
end

-- Parses one entry into dim, x, y, z, or nil when malformed.
function M.parse(item)
    local parts = util.split(item, ",")
    if #parts ~= 4 then
        return nil
    end
    return parts[1], parts[2] + 0, parts[3] + 0, parts[4] + 0
end

return M