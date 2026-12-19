-- Shared helpers for the lua-host scripts.
-- piccolo's standard library is small: no string.find, string.format,
-- table.concat or tonumber, so the few things the team-bed example needs
-- are built here from string.sub and arithmetic coercion.

local M = {}

function M.chat_line(ctx)
    return ctx.name .. ": " .. ctx.message
end

-- Splits `s` on every occurrence of the one-character `sep`.
function M.split(s, sep)
    local out = {}
    if s == nil or s == "" then
        return out
    end
    local n = string.len(s)
    local buf = ""
    for i = 1, n do
        local ch = string.sub(s, i, i)
        if ch == sep then
            out[#out + 1] = buf
            buf = ""
        else
            buf = buf .. ch
        end
    end
    out[#out + 1] = buf
    return out
end

-- Joins `list` with `sep`.
function M.join(list, sep)
    local out = ""
    for i = 1, #list do
        if i > 1 then
            out = out .. sep
        end
        out = out .. list[i]
    end
    return out
end

-- Whether `needle` occurs anywhere in `s`.
function M.contains(s, needle)
    local n = string.len(s)
    local m = string.len(needle)
    if m == 0 then
        return true
    end
    for i = 1, n - m + 1 do
        if string.sub(s, i, i + m - 1) == needle then
            return true
        end
    end
    return false
end

function M.starts_with(s, prefix)
    return string.sub(s, 1, string.len(prefix)) == prefix
end

-- Removes leading and trailing spaces.
function M.trim(s)
    local n = string.len(s)
    local a, b = 1, n
    while a <= n and string.sub(s, a, a) == " " do
        a = a + 1
    end
    while b >= a and string.sub(s, b, b) == " " do
        b = b - 1
    end
    if a > b then
        return ""
    end
    return string.sub(s, a, b)
end

-- Splits `s` on runs of spaces or tabs, dropping empty words.
function M.words(s)
    local out = {}
    if s == nil then
        return out
    end
    local n = string.len(s)
    local buf = ""
    for i = 1, n do
        local ch = string.sub(s, i, i)
        if ch == " " or ch == "\t" then
            if buf ~= "" then
                out[#out + 1] = buf
                buf = ""
            end
        else
            buf = buf .. ch
        end
    end
    if buf ~= "" then
        out[#out + 1] = buf
    end
    return out
end

-- Persistent store wrappers: a missing key reads as "".
function M.get(key)
    local value = tuff.store.get(key)
    if value == nil then
        return ""
    end
    return value
end

-- Pass nil as `value` to remove the key.
function M.set(key, value)
    return tuff.store.set(key, value)
end

return M