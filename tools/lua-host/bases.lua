-- Per-team team-base registry, keyed by the vanilla scoreboard team name.
-- A base is stored as "dim,x,y,z" (the foot of the placed base bed) under
-- team:<name>:bases. A reverse index base:<dim>:<x>:<y>:<z> -> team lets
-- a break or bed interaction find the owning team from either bed half.

local util = require("util")

local M = {}

local function key(name)
    return "team:" .. name .. ":bases"
end

local function owner_key(dim, x, y, z)
    return "base:" .. dim .. ":" .. x .. ":" .. y .. ":" .. z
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
