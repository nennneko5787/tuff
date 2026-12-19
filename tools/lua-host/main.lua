-- tuff lua-host team base & war game mode.
--
-- Teams are vanilla scoreboard teams (`/team create|join|leave|list` and
-- `/team modify`). `player.team` gives a player's Team object.
--
-- Crafting: eight diamonds around a white bed makes a Team Base. Placing it
-- as a team member records the bed as a base and makes it that team's
-- respawn point. Ordinary beds do not become respawn points. Outside a war
-- a base can be broken to recover the Team Base and place it again.
--
-- Respawning: one minute of invisibility and invulnerability and 1/10
-- outgoing damage are granted; attacking removes the invisibility and
-- invulnerability. The player also picks a team base from a menu and is
-- teleported there.
--
-- War: `/war <team1> <team2>` (or `/war start <team1> <team2>`, OP only)
-- starts a war. Enemy bases glow with block display entities, new bases
-- cannot be placed, friendly bases cannot be broken, and destroying all of
-- the opponent's bases wins. `/war stop` ends a war early; `/war status`
-- shows it.

local util = require("util")
local bases = require("bases")
local war = require("war")

local BASE_MENU = "team-base-respawn"
local BASE_MARKER = "lua_host_team_base"
local WAR_NODE = "lua-host.war"
local RESPAWN_TICKS = 1200
local RESPAWN_OUTGOING = 0.1
local WAR_START_COLOR = 0xE67E22
local WAR_VICTORY_COLOR = 0x57F287
local WAR_END_COLOR = 0x747F8D
local WAR_BASE_COLOR = 0xED4245

-- uuid -> timer token while the respawn protection is active.
local buffs = {}
local buff_token = 0
-- uuid -> true after a right click with the Team Base item, consumed by the
-- following block_place event.
local pending_base = {}
-- uuid -> array of base entries shown in their open respawn menu.
local respawn_menus = {}

local function mm(text)
    return { text = text, minimessage = true }
end

local function tell(player, text)
    if player ~= nil then
        player:tell(mm(text))
    end
end

local function reply_player_or_log(player, text)
    if player ~= nil then
        tell(player, text)
    else
        tuff.log("info", text)
    end
end

local function broadcast(text)
    tuff.broadcast(mm(text))
end

local function notify_discord(title, message, color)
    if tuff.discord ~= nil then
        tuff.discord.notify(title, message, color)
    end
end

local function is_base_item(snbt)
    if snbt == nil then
        return false
    end
    return util.contains(snbt, BASE_MARKER)
end

local function is_bed_state(state)
    return state ~= nil and util.contains(state, "_bed[")
end

-- The position of the other half of the bed at (x, y, z), from its state.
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

local function other_team(current, team)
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

local function latest_base_location(team_name)
    if team_name == nil then
        return nil
    end
    local entry = bases.latest(team_name)
    if entry == nil then
        return nil
    end
    local dim, x, y, z = bases.parse(entry)
    if dim == nil then
        return nil
    end
    return { dimension = dim, x = x, y = y, z = z }
end

-- Sets every online member of `team_name` to respawn at its latest base,
-- or clears their respawn point when the team has no bases.
local function sync_team_spawn(team_name)
    if team_name == nil then
        return
    end
    local team = tuff.teams.by_name(team_name)
    if team == nil then
        return
    end
    local players = team:players()
    local location = latest_base_location(team_name)
    if location == nil then
        for i = 1, #players do
            players[i]:clear_respawn_point()
        end
        return
    end
    for i = 1, #players do
        players[i]:set_respawn_point(location)
    end
end

local function reset_buff(player)
    if player == nil then
        return
    end
    buffs[player.uuid] = nil
    player:clear_effects("minecraft:invisibility")
    player:set_outgoing_damage_scale(1.0)
    player:set_incoming_damage_scale(1.0)
end

local function apply_respawn_buff(player)
    if player == nil then
        return
    end
    local uuid = player.uuid
    buff_token = buff_token + 1
    local token = buff_token
    buffs[uuid] = token
    player:add_effect("minecraft:invisibility", RESPAWN_TICKS, 0, false)
    player:set_outgoing_damage_scale(RESPAWN_OUTGOING)
    player:set_incoming_damage_scale(0.0)
    tell(player, "<aqua>1分間の透明化と無敵が付与されました。攻撃すると解除されます。")
    tuff.after(RESPAWN_TICKS, function()
        if buffs[uuid] ~= token then
            return
        end
        buffs[uuid] = nil
        local online = tuff.players.by_uuid(uuid)
        if online ~= nil then
            online:clear_effects("minecraft:invisibility")
            online:set_outgoing_damage_scale(1.0)
            online:set_incoming_damage_scale(1.0)
            tell(online, "<gray>透明化と無敵の効果が切れました。")
        end
    end)
end

local function open_base_menu(player, entries)
    local choices = {}
    local items = {}
    for i = 1, #entries do
        local dim, x, y, z = bases.parse(entries[i])
        if dim ~= nil then
            local slot = #items
            choices[#choices + 1] = entries[i]
            items[#items + 1] = {
                item = "minecraft:white_bed",
                count = 1,
                name = "Team Base " .. #items,
                lore = { dim, "x=" .. x .. " y=" .. y .. " z=" .. z },
                slot = slot,
            }
        end
    end
    if #items == 0 then
        respawn_menus[player.uuid] = nil
        tell(player, "<gray>チームに基地がありません。")
        return
    end
    local rows = math.ceil(#items / 9)
    if rows > 6 then
        rows = 6
    end
    local capped = {}
    for i = 1, #items do
        if i <= rows * 9 then
            capped[#capped + 1] = items[i]
        end
    end
    respawn_menus[player.uuid] = choices
    player:open_menu(BASE_MENU, rows, "リスポーン基地を選択", capped)
end

local function finish_war(winner)
    local current = war.current()
    local loser = nil
    if winner ~= nil and current ~= nil then
        loser = other_team(current, winner)
    end
    war.stop()
    if winner ~= nil then
        if loser ~= nil then
            broadcast("<gold>戦争終了！ チーム <bold>" .. winner .. "</bold> の勝利！ チーム <white>"
                .. loser .. "</white> は敗北しました。")
            notify_discord(
                "戦争終了",
                "勝利: チーム " .. winner .. " / 敗北: チーム " .. loser,
                WAR_VICTORY_COLOR
            )
        else
            broadcast("<gold>戦争終了！ チーム <bold>" .. winner .. "</bold> の勝利です！")
            notify_discord(
                "戦争終了",
                "チーム " .. winner .. " が勝利しました！",
                WAR_VICTORY_COLOR
            )
        end
    else
        broadcast("<gray>戦争が終了しました。")
        notify_discord("戦争終了", "戦争が終了しました。", WAR_END_COLOR)
    end
end

-- Join / leave messages and spawn points.
tuff.on("join", function(ctx)
    ctx:set_message(mm("<gray>[<green>+<gray>] " .. ctx.name))
    local player = ctx.player
    if player ~= nil and player.team ~= nil then
        sync_team_spawn(player.team.name)
    end
end)

tuff.on("leave", function(ctx)
    ctx:set_message(mm("<gray>[<red>-<gray>] " .. ctx.name))
    local player = ctx.player
    if player ~= nil then
        pending_base[player.uuid] = nil
        respawn_menus[player.uuid] = nil
        buffs[player.uuid] = nil
        player:set_outgoing_damage_scale(1.0)
        player:set_incoming_damage_scale(1.0)
    end
end)

tuff.on("death", function(ctx)
    local player = ctx.player
    if player ~= nil then
        reset_buff(player)
    end
end)

-- Respawn: clear any old protection, grant the one-minute respawn buff and
-- let the player choose a team base.
tuff.on("respawn", function(ctx)
    local player = ctx.player
    if player == nil then
        return
    end
    reset_buff(player)
    apply_respawn_buff(player)
    local team = player.team
    if team == nil then
        tell(player, "<gray>チームに所属していません。")
        return
    end
    local entries = bases.entries(team.name)
    if #entries == 0 then
        tell(player, "<gray>チームに基地がありません。")
        return
    end
    open_base_menu(player, entries)
end)

tuff.on("menu_click", function(ctx)
    if ctx.menu ~= BASE_MENU then
        return
    end
    local player = ctx.player
    if player == nil then
        return
    end
    local choices = respawn_menus[player.uuid]
    local entry = nil
    if choices ~= nil then
        entry = choices[ctx.slot + 1]
    end
    if entry == nil then
        return
    end
    local dim, x, y, z = bases.parse(entry)
    if dim == nil then
        return
    end
    local state = tuff.block_get({ dimension = dim, x = x, y = y, z = z })
    if state == nil or not is_bed_state(state) then
        bases.remove_at(dim, x, y, z)
        player:close_menu()
        respawn_menus[player.uuid] = nil
        tell(player, "<red>その基地はもう存在しません。")
        return
    end
    player:close_menu()
    respawn_menus[player.uuid] = nil
    player:set_respawn_point({ dimension = dim, x = x, y = y, z = z })
    player:teleport({ dimension = dim, x = x + 0.5, y = y + 1.0, z = z + 0.5 })
    tell(player, "<green>基地へリスポーンしました。")
end)

tuff.on("menu_close", function(ctx)
    if ctx.menu == BASE_MENU and ctx.player ~= nil then
        respawn_menus[ctx.player.uuid] = nil
    end
end)

-- Attacking removes the respawn invisibility and invulnerability. The
-- outgoing 1/10 scale is restored next tick so the triggering hit still
-- counts as an attack made while protected.
tuff.on("player_attack", function(ctx)
    local player = ctx.player
    if player == nil then
        return
    end
    local uuid = player.uuid
    if buffs[uuid] == nil then
        return
    end
    buffs[uuid] = nil
    player:clear_effects("minecraft:invisibility")
    player:set_incoming_damage_scale(1.0)
    tuff.after(1, function()
        if buffs[uuid] ~= nil then
            return
        end
        local online = tuff.players.by_uuid(uuid)
        if online ~= nil then
            online:set_outgoing_damage_scale(1.0)
        end
    end)
    tell(player, "<gray>攻撃したため透明化と無敵が解除されました。")
end)

-- Base placement: the right-click pre-event checks the held item before the
-- bed is placed; the following block_place records its foot.
tuff.on("block_place_pre", function(ctx)
    local player = ctx.player
    if player == nil then
        return
    end
    pending_base[player.uuid] = nil
    local held = player:held_item()
    if not is_base_item(held) then
        return
    end
    if player.team == nil then
        ctx:cancel()
        tell(player, "<red>チームに所属してから基地を設置してください。")
        return
    end
    if war.is_active() then
        ctx:cancel()
        tell(player, "<red>戦争中は新しい基地を設置できません。")
        return
    end
    pending_base[player.uuid] = true
end)

tuff.on("block_place", function(ctx)
    local player = ctx.player
    if player == nil then
        return
    end
    local pending = pending_base[player.uuid]
    pending_base[player.uuid] = nil
    if not pending then
        return
    end
    if not is_bed_state(ctx.state) or not util.contains(ctx.state, "part=foot") then
        return
    end
    local team = player.team
    if team == nil then
        return
    end
    local loc = ctx.location
    bases.add(team.name, loc.dimension, loc.x, loc.y, loc.z)
    tell(player, "<green>チーム基地を設置しました。")
    sync_team_spawn(team.name)
end)

-- Base breaking: friendly bases are protected during war; any broken base
-- is removed and may end a war.
tuff.on("block_break_pre", function(ctx)
    local player = ctx.player
    if player == nil then
        return
    end
    if not is_bed_state(ctx.state) then
        return
    end
    local loc = ctx.location
    local owner = bases.owner_at(loc.dimension, loc.x, loc.y, loc.z)
    if owner == nil then
        return
    end
    if war.is_active() then
        if player.team ~= nil and player.team.name == owner then
            ctx:cancel()
            tell(player, "<red>戦争中は味方の基地を破壊できません。")
        end
        return
    end
    -- Outside a war a base can be picked up and placed again: cancel the
    -- ordinary break, remove both bed halves next tick and return a Team Base.
    ctx:cancel()
    local dim = loc.dimension
    local x = loc.x
    local y = loc.y
    local z = loc.z
    local ox, oy, oz = other_bed_half(ctx.state, x, y, z)
    local uuid = player.uuid
    tuff.after(1, function()
        local state = tuff.block_get({ dimension = dim, x = x, y = y, z = z })
        if state == nil or not is_bed_state(state) then
            return
        end
        local base_owner, entry = bases.remove_at(dim, x, y, z)
        if base_owner == nil then
            return
        end
        tuff.block_set({ dimension = dim, x = x, y = y, z = z }, "minecraft:air")
        if ox ~= nil then
            tuff.block_set({ dimension = dim, x = ox, y = oy, z = oz }, "minecraft:air")
        end
        war.remove_display(base_owner, entry)
        sync_team_spawn(base_owner)
        local online = tuff.players.by_uuid(uuid)
        if online ~= nil then
            online:give_tagged(
                "minecraft:white_bed",
                1,
                "{lua_host_team_base:1b}",
                "Team Base"
            )
            tell(online, "<green>基地を回収しました。もう一度設置できます。")
        end
        broadcast("<red>チーム <white>" .. base_owner .. "</white> の基地が破壊されました。")
    end)
end)

tuff.on("block_break", function(ctx)
    if not is_bed_state(ctx.state) then
        return
    end
    local loc = ctx.location
    local owner, entry = bases.remove_at(loc.dimension, loc.x, loc.y, loc.z)
    if owner == nil then
        return
    end
    war.remove_display(owner, entry)
    sync_team_spawn(owner)
    local breaker_team = nil
    if ctx.player ~= nil and ctx.player.team ~= nil then
        breaker_team = ctx.player.team.name
    end
    local message = "チーム " .. owner .. " の基地が破壊されました。"
    if breaker_team ~= nil and breaker_team ~= owner then
        message = "チーム " .. breaker_team .. " がチーム " .. owner .. " の基地を破壊しました。"
    end
    broadcast("<red>" .. message)
    local current = war.current()
    if current ~= nil then
        notify_discord("基地破壊", message, WAR_BASE_COLOR)
        if other_team(current, owner) ~= nil and bases.count(owner) == 0 then
            finish_war(other_team(current, owner))
        end
    end
end)

-- Normal beds (and other teams' base beds) must not become spawn points.
tuff.on("bed_sleep", function(ctx)
    local player = ctx.player
    if player == nil then
        return
    end
    local loc = ctx.location
    local owner = bases.owner_at(loc.dimension, loc.x, loc.y, loc.z)
    if owner == nil then
        local team = player.team
        local fallback = nil
        if team ~= nil then
            fallback = latest_base_location(team.name)
        end
        if fallback ~= nil then
            player:set_respawn_point(fallback)
        else
            player:clear_respawn_point()
        end
        tell(player, "<gray>通常のベッドはリスポーン地点になりません。")
    elseif player.team == nil or player.team.name ~= owner then
        local team = player.team
        local fallback = nil
        if team ~= nil then
            fallback = latest_base_location(team.name)
        end
        if fallback ~= nil then
            player:set_respawn_point(fallback)
        else
            player:clear_respawn_point()
        end
        tell(player, "<red>他チームの基地ではリスポーンできません。")
    end
end)

-- Lifecycle: remove stale glow displays on unload and restore them on enable.
tuff.on("enable", function(ctx)
    war.resume()
end)

tuff.on("unload", function(ctx)
    war.cleanup_displays()
end)

-- War upkeep: an explosion or other non-player change can remove a bed
-- without a player block_break event, so check the registered bases once a
-- second and recreate missing displays.
tuff.every(20, function()
    local current = war.current()
    if current == nil then
        return
    end
    local removed_any = false
    local teams = { current.team1, current.team2 }
    for ti = 1, #teams do
        local team_name = teams[ti]
        local entries = bases.entries(team_name)
        for i = 1, #entries do
            local dim, x, y, z = bases.parse(entries[i])
            if dim ~= nil then
                local state = tuff.block_get({ dimension = dim, x = x, y = y, z = z })
                if state == nil or not is_bed_state(state) then
                    local owner, removed = bases.remove_at(dim, x, y, z)
                    if removed ~= nil then
                        war.remove_display(owner, removed)
                        sync_team_spawn(owner)
                        local message = "チーム " .. owner .. " の基地が破壊されました。"
                        broadcast("<red>" .. message)
                        notify_discord("基地破壊", message, WAR_BASE_COLOR)
                        removed_any = true
                    end
                end
            end
        end
    end
    local after = war.current()
    if after == nil then
        return
    end
    if removed_any then
        local a = bases.count(after.team1)
        local b = bases.count(after.team2)
        if a == 0 and b > 0 then
            finish_war(after.team2)
            return
        elseif b == 0 and a > 0 then
            finish_war(after.team1)
            return
        elseif a == 0 and b == 0 then
            finish_war(nil)
            return
        end
    end
    war.spawn_missing()
end)

-- Commands.
tuff.command("bases", function(ctx)
    local player = ctx.player
    if player == nil then
        return
    end
    local team = player.team
    if team == nil then
        tell(player, "<red>チームに所属していません。")
        return
    end
    local entries = bases.entries(team.name)
    if #entries == 0 then
        tell(player, "<gray>チームに基地はありません。")
        return
    end
    for i = 1, #entries do
        local dim, x, y, z = bases.parse(entries[i])
        if dim ~= nil then
            tell(player, "<gray>" .. i .. ". <white>" .. dim .. " " .. x .. " " .. y .. " " .. z)
        end
    end
end)

tuff.command("war", function(ctx)
    local player = ctx.player
    if player ~= nil and not player:has_permission(WAR_NODE) then
        tell(player, "<red>このコマンドはOP専用です。")
        return
    end
    local function reply(text)
        reply_player_or_log(player, text)
    end
    local words = util.words(ctx.args)
    if #words == 0 then
        reply("<gray>使い方: /war <team1> <team2> | /war status | /war stop")
        return
    end
    local first = words[1]
    if first == "stop" then
        if war.current() == nil then
            reply("<gray>戦争は行われていません。")
        else
            finish_war(nil)
        end
        return
    end
    if first == "status" then
        local current = war.current()
        if current == nil then
            reply("<gray>戦争は行われていません。")
        else
            reply("<gold>戦争中: <white>" .. current.team1 .. "</white> vs <white>" .. current.team2 .. "</white>")
            reply("<gray>基地数: " .. current.team1 .. "=" .. bases.count(current.team1)
                .. ", " .. current.team2 .. "=" .. bases.count(current.team2))
        end
        return
    end
    local team1 = nil
    local team2 = nil
    if first == "start" then
        team1 = words[2]
        team2 = words[3]
    else
        team1 = words[1]
        team2 = words[2]
    end
    if team1 == nil or team2 == nil then
        reply("<gray>使い方: /war <team1> <team2> | /war status | /war stop")
        return
    end
    if team1 == team2 then
        reply("<red>同じチーム同士では戦争できません。")
        return
    end
    if tuff.teams.by_name(team1) == nil then
        reply("<red>チーム <white>" .. team1 .. "</white> は存在しません。")
        return
    end
    if tuff.teams.by_name(team2) == nil then
        reply("<red>チーム <white>" .. team2 .. "</white> は存在しません。")
        return
    end
    if war.current() ~= nil then
        reply("<red>すでに戦争中です。先に /war stop で終了してください。")
        return
    end
    war.start(team1, team2)
    broadcast("<gold>戦争開始！ <white>" .. team1 .. "</white> vs <white>" .. team2 .. "</white>")
    notify_discord(
        "戦争開始",
        "チーム " .. team1 .. " vs チーム " .. team2 .. " の戦争が開始されました。",
        WAR_START_COLOR
    )
    reply("<gray>相手の基地が赤く光ります。相手の基地をすべて破壊すると勝利です。")
end)

tuff.log("info", "lua-host team base & war game mode loaded")
