-- tuff lua-host team base & war game mode.
--
-- Teams are vanilla scoreboard teams (`/team create|join|leave|list` and
-- `/team modify`). `player.team` gives a player's Team object.
--
-- Crafting: eight diamonds around any bed make a Team Base. Placing it
-- as a team member records the bed as a base and makes it that team's
-- respawn point. No bed sets a respawn point and Team Base beds cannot be
-- slept in. Every base has 100 HP and team-visible glow and hologram
-- displays; breaking a base yields only the Team Base item.
--
-- Base breaking completes only when the server would actually remove the
-- bed (`block_break_finish`): outside war only the owning team may break its
-- own base immediately; during war the owning team is protected and every
-- other player deals one HP per completed break. All base breaks are
-- cancelled so the bed never drops and the colored Team Base item returns.
--
-- Respawning: one minute of invisibility and invulnerability and 1/10
-- outgoing damage are granted; attacking removes the invisibility and
-- invulnerability. The player also picks a team base from a paginated menu
-- and is teleported there. `/base` offers a paginated base teleport menu
-- and `/base tp <n>` starts a 3-second warmup, cancelled by moving or
-- attacking.
--
-- War: `/war <team1> <team2>` (or `/war start <team1> <team2>`, OP only)
-- starts a war. Base glow and holograms are visible to everyone during war,
-- new bases cannot be placed, a team cannot break its own base while everyone
-- else can damage bases, and destroying all of the opponent's bases wins.
-- Hits between teammates deal 0 damage but still knock back.
-- `/war stop` ends a war early; `/war status` shows it.

local util = require("util")
local bases = require("bases")
local war = require("war")
local displays = require("displays")

-- Beds never set the player's respawn point; Team Base respawn points are
-- managed by this script instead.
tuff.intercept_state("bed_spawn")

-- Skript-style damage event: hits between teammates deal 0 damage but still
-- knock back (set_damage(0) keeps the hurt animation and knockback).
tuff.on("damage_pre", function(ctx)
    local victim = ctx.player
    local attacker = ctx.attacker
    if victim == nil or attacker == nil or victim.uuid == attacker.uuid then
        return
    end
    local victim_team = victim.team
    local attacker_team = attacker.team
    if victim_team ~= nil and attacker_team ~= nil
        and victim_team.name == attacker_team.name then
        ctx:set_damage(0)
    end
end)

local BASE_MENU = "team-base-respawn"
local BASE_TP_MENU = "team-base-teleport"
local BASE_PAGE_SIZE = 45
local NAV_PREV = 45
local NAV_INFO = 49
local NAV_NEXT = 53
local BASE_MARKER = "lua_host_team_base"
local WAR_NODE = "lua-host.war"
local RESPAWN_TICKS = 1200
local RESPAWN_OUTGOING = 0.1
local BASE_TP_TICKS = 60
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
-- uuid -> paginated base menu state (menu, choices, page, pages, action).
local menu_states = {}
-- uuid -> pending delayed base teleport.
local pending_teleports = {}
local teleport_token = 0
-- One-shot poll chain for `pending_teleports`; it only runs while a
-- teleport is actually waiting, so idle servers do no Lua timer work.
local poll_scheduled = false
local schedule_pending_poll
-- One-shot poll chain for stale war base cleanup; it only runs while a war
-- is active.
local war_check_scheduled = false
local schedule_war_check
-- "team|entry" -> true while a destroyed base is waiting for its blocks to
-- be cleared next tick.
local destroying = {}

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

-- Items that repair a Team Base on right-click: item id, HP restored, and
-- a Japanese label for feedback.
local REPAIR_ITEMS = {
    { id = "minecraft:diamond", amount = 5, label = "ダイヤモンド" },
    { id = "minecraft:emerald", amount = 10, label = "エメラルド" },
    { id = "minecraft:gold_ingot", amount = 1, label = "金インゴット" },
}

local function repair_item(snbt)
    if snbt == nil then
        return nil
    end
    for i = 1, #REPAIR_ITEMS do
        local candidate = REPAIR_ITEMS[i]
        if util.contains(snbt, 'id:"' .. candidate.id .. '"') then
            return candidate
        end
    end
    return nil
end

local function is_bed_state(state)
    return state ~= nil and util.contains(state, "_bed[")
end

-- The item id of a bed block state; bed blocks and items share their id.
local function bed_item_from_state(state)
    if state == nil then
        return "minecraft:white_bed"
    end
    local name = util.split(state, "[")[1]
    if name == nil or name == "" then
        return "minecraft:white_bed"
    end
    return name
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

local function parse_positive_index(text)
    if text == nil or text == "" then
        return nil
    end
    local value = 0
    for i = 1, string.len(text) do
        local ch = string.sub(text, i, i)
        if ch < "0" or ch > "9" then
            return nil
        end
        local digit = nil
        for d = 1, 10 do
            if ch == string.sub("0123456789", d, d) then
                digit = d - 1
                break
            end
        end
        if digit == nil then
            return nil
        end
        value = value * 10 + digit
    end
    if value < 1 then
        return nil
    end
    return value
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

local function open_base_page(player, state, page)
    local choices = state.choices
    local pages = math.ceil(#choices / BASE_PAGE_SIZE)
    if pages < 1 then
        pages = 1
    end
    if page < 1 then
        page = 1
    elseif page > pages then
        page = pages
    end
    state.page = page
    state.pages = pages
    local first = (page - 1) * BASE_PAGE_SIZE + 1
    local last = first + BASE_PAGE_SIZE - 1
    if last > #choices then
        last = #choices
    end
    local items = {}
    for i = first, last do
        local entry = choices[i]
        local dim, x, y, z = bases.parse(entry)
        if dim ~= nil then
            local slot = i - first
            local hp = bases.hp_get(entry)
            items[#items + 1] = {
                item = bases.bed_get(entry),
                count = 1,
                name = "Team Base " .. i,
                lore = {
                    dim,
                    "x=" .. x .. " y=" .. y .. " z=" .. z,
                    "HP: " .. hp .. "/" .. bases.max_hp(),
                },
                slot = slot,
            }
        end
    end
    local rows = math.ceil((last - first + 1) / 9)
    if rows < 1 then
        rows = 1
    end
    if pages > 1 then
        rows = 6
        items[#items + 1] = {
            item = "minecraft:arrow",
            count = 1,
            name = "前のページ",
            lore = { "Page " .. page .. "/" .. pages },
            slot = NAV_PREV,
        }
        items[#items + 1] = {
            item = "minecraft:paper",
            count = 1,
            name = "Page " .. page .. "/" .. pages,
            slot = NAV_INFO,
        }
        items[#items + 1] = {
            item = "minecraft:arrow",
            count = 1,
            name = "次のページ",
            lore = { "Page " .. page .. "/" .. pages },
            slot = NAV_NEXT,
        }
    end
    menu_states[player.uuid] = state
    local title = state.title
    if pages > 1 then
        title = title .. " (" .. page .. "/" .. pages .. ")"
    end
    player:open_menu(state.menu, rows, title, items)
end

local function open_base_menu(player, entries, menu_id, title, action)
    local valid = {}
    for i = 1, #entries do
        local dim = bases.parse(entries[i])
        if dim ~= nil then
            valid[#valid + 1] = entries[i]
        end
    end
    if #valid == 0 then
        menu_states[player.uuid] = nil
        tell(player, "<gray>チームに基地がありません。")
        return
    end
    local state = {
        menu = menu_id,
        title = title,
        action = action,
        choices = valid,
        page = 1,
        pages = 1,
    }
    open_base_page(player, state, 1)
end

local function refresh_displays()
    local war_active = war.is_active()
    displays.refresh(war_active)
    if war_active then
        schedule_war_check()
    end
end

local function end_war(finished, winner)
    war.stop(finished.team1, finished.team2)
    if winner ~= nil then
        local loser = other_team(finished, winner)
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
        broadcast("<gray>チーム <white>" .. finished.team1 .. "</white> vs チーム <white>"
            .. finished.team2 .. "</white> の戦争が終了しました。")
        notify_discord(
            "戦争終了",
            "チーム " .. finished.team1 .. " vs チーム " .. finished.team2 .. " の戦争が終了しました。",
            WAR_END_COLOR
        )
    end
end

local function cancel_pending_teleport(uuid, message)
    if pending_teleports[uuid] == nil then
        return false
    end
    pending_teleports[uuid] = nil
    if message ~= nil then
        local online = tuff.players.by_uuid(uuid)
        if online ~= nil then
            tell(online, message)
        end
    end
    return true
end

local function start_base_teleport(player, entry)
    local dim, x, y, z = bases.parse(entry)
    if dim == nil then
        return
    end
    local loc = player:get_location()
    if loc == nil then
        tell(player, "<red>現在位置を取得できませんでした。")
        return
    end
    teleport_token = teleport_token + 1
    local token = teleport_token
    local uuid = player.uuid
    pending_teleports[uuid] = {
        token = token,
        entry = entry,
        dimension = dim,
        x = x,
        y = y,
        z = z,
        start_dimension = loc.dimension,
        start_x = loc.x,
        start_y = loc.y,
        start_z = loc.z,
    }
    schedule_pending_poll()
    tell(player, "<yellow>3秒後に基地へ移動します。移動または攻撃するとキャンセルされます。")
    tuff.after(BASE_TP_TICKS, function()
        local pending = pending_teleports[uuid]
        if pending == nil or pending.token ~= token then
            return
        end
        pending_teleports[uuid] = nil
        local online = tuff.players.by_uuid(uuid)
        if online == nil then
            return
        end
        local state = tuff.block_get({ dimension = dim, x = x, y = y, z = z })
        if state == nil or not is_bed_state(state) then
            bases.remove_at(dim, x, y, z)
            refresh_displays()
            tell(online, "<red>その基地はもう存在しません。")
            return
        end
        online:teleport({ dimension = dim, x = x + 0.5, y = y + 1.0, z = z + 0.5 })
        tell(online, "<green>基地へ移動しました。")
    end)
end

local function check_pending_teleports()
    local cancelled = {}
    for uuid, pending in pairs(pending_teleports) do
        local online = tuff.players.by_uuid(uuid)
        if online == nil then
            cancelled[#cancelled + 1] = uuid
        else
            local loc = online:get_location()
            local moved = loc == nil or loc.dimension ~= pending.start_dimension
                or math.abs(loc.x - pending.start_x) > 0.15
                or math.abs(loc.y - pending.start_y) > 0.15
                or math.abs(loc.z - pending.start_z) > 0.15
            if moved then
                cancelled[#cancelled + 1] = uuid
                tell(online, "<red>移動したため基地への移動をキャンセルしました。")
            end
        end
    end
    for i = 1, #cancelled do
        pending_teleports[cancelled[i]] = nil
    end
end

schedule_pending_poll = function()
    if poll_scheduled then
        return
    end
    poll_scheduled = true
    tuff.after(2, function()
        poll_scheduled = false
        check_pending_teleports()
        if next(pending_teleports) ~= nil then
            schedule_pending_poll()
        end
    end)
end

local function broadcast_base_destroyed(owner, breaker_team)
    local message = "チーム " .. owner .. " の基地が破壊されました。"
    if breaker_team ~= nil and breaker_team ~= owner then
        message = "チーム " .. breaker_team .. " がチーム " .. owner .. " の基地を破壊しました。"
    end
    broadcast("<red>" .. message)
    if war.involves(owner) then
        notify_discord("基地破壊", message, WAR_BASE_COLOR)
    end
    if bases.count(owner) == 0 then
        local wars = war.all()
        for i = 1, #wars do
            local w = wars[i]
            if w.team1 == owner or w.team2 == owner then
                end_war(w, other_team(w, owner))
            end
        end
    end
    refresh_displays()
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
        local uuid = player.uuid
        pending_base[uuid] = nil
        menu_states[uuid] = nil
        pending_teleports[uuid] = nil
        buffs[uuid] = nil
        player:set_outgoing_damage_scale(1.0)
        player:set_incoming_damage_scale(1.0)
    end
end)

tuff.on("death", function(ctx)
    local player = ctx.player
    if player ~= nil then
        pending_teleports[player.uuid] = nil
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
    open_base_menu(player, entries, BASE_MENU, "リスポーン基地を選択", "respawn")
end)

tuff.on("menu_click", function(ctx)
    local player = ctx.player
    if player == nil then
        return
    end
    local state = menu_states[player.uuid]
    if state == nil or ctx.menu ~= state.menu then
        return
    end
    local slot = ctx.slot
    if state.pages > 1 then
        if slot == NAV_PREV then
            if state.page > 1 then
                open_base_page(player, state, state.page - 1)
            end
            return
        elseif slot == NAV_NEXT then
            if state.page < state.pages then
                open_base_page(player, state, state.page + 1)
            end
            return
        elseif slot == NAV_INFO then
            return
        end
    end
    local index = (state.page - 1) * BASE_PAGE_SIZE + slot + 1
    local entry = state.choices[index]
    if entry == nil then
        return
    end
    local dim, x, y, z = bases.parse(entry)
    if dim == nil then
        return
    end
    local block = tuff.block_get({ dimension = dim, x = x, y = y, z = z })
    if block == nil or not is_bed_state(block) then
        bases.remove_at(dim, x, y, z)
        player:close_menu()
        menu_states[player.uuid] = nil
        refresh_displays()
        tell(player, "<red>その基地はもう存在しません。")
        return
    end
    player:close_menu()
    menu_states[player.uuid] = nil
    if state.action == "respawn" then
        player:set_respawn_point({ dimension = dim, x = x, y = y, z = z })
        player:teleport({ dimension = dim, x = x + 0.5, y = y + 1.0, z = z + 0.5 })
        tell(player, "<green>基地へリスポーンしました。")
    else
        start_base_teleport(player, entry)
    end
end)

tuff.on("menu_close", function(ctx)
    if ctx.player == nil then
        return
    end
    local state = menu_states[ctx.player.uuid]
    if state ~= nil and state.menu == ctx.menu then
        menu_states[ctx.player.uuid] = nil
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
    cancel_pending_teleport(uuid, "<red>攻撃したため基地への移動をキャンセルしました。")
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
    if is_bed_state(ctx.state) then
        local loc = ctx.location
        if loc ~= nil then
            local owner = bases.owner_at(loc.dimension, loc.x, loc.y, loc.z)
            if owner ~= nil then
                ctx:cancel()
                if player.team ~= nil and player.team.name == owner then
                    local held = player:held_item()
                    local repair = repair_item(held)
                    if repair ~= nil then
                        local repaired_owner, entry, hp, changed = bases.repair_at(
                            loc.dimension, loc.x, loc.y, loc.z, repair.amount
                        )
                        if repaired_owner ~= nil then
                            if not changed then
                                player:action_bar(mm("<gray>基地のHPは満タンです。"))
                                return
                            end
                            player:take(repair.id, 1, false)
                            displays.update_hp(repaired_owner, entry)
                            player:action_bar(mm("<green>" .. repair.label .. "で基地のHPを"
                                .. repair.amount .. "回復しました。 <white>" .. hp .. "/"
                                .. bases.max_hp() .. "</white>"))
                            return
                        end
                    end
                    tell(player, "<red>チーム基地では眠れません。<gray>ダイヤ5・エメラルド10・金1でHP回復できます。")
                else
                    tell(player, "<red>チーム基地では眠れません。")
                end
                return
            end
        end
    end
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
    bases.bed_set(loc.dimension, loc.x, loc.y, loc.z, bed_item_from_state(ctx.state))
    tell(player, "<green>チーム基地を設置しました。")
    sync_team_spawn(team.name)
    refresh_displays()
end)

-- Removes a destroyed base: clears both bed halves, returns the colored
-- Team Base item to the breaker and announces the destruction.
local function destroy_base(breaker, owner, entry, dim, x, y, z, state)
    local key = owner .. "|" .. entry
    if destroying[key] then
        return
    end
    destroying[key] = true
    displays.remove_base(owner, entry)
    local ox, oy, oz = other_bed_half(state, x, y, z)
    local bed_item = bases.bed_get(entry)
    local breaker_uuid = nil
    local breaker_team = nil
    if breaker ~= nil then
        breaker_uuid = breaker.uuid
        if breaker.team ~= nil then
            breaker_team = breaker.team.name
        end
    end
    tuff.after(1, function()
        destroying[key] = nil
        local base_owner = bases.remove_at(dim, x, y, z)
        if base_owner == nil then
            return
        end
        -- `updates = false` avoids shape updates breaking the other bed half
        -- with drops; both halves are cleared explicitly below.
        tuff.block_set({ dimension = dim, x = x, y = y, z = z }, "minecraft:air", false)
        if ox ~= nil then
            tuff.block_set({ dimension = dim, x = ox, y = oy, z = oz }, "minecraft:air", false)
        end
        sync_team_spawn(base_owner)
        if breaker_uuid ~= nil then
            local online = tuff.players.by_uuid(breaker_uuid)
            if online ~= nil then
                online:give_tagged(
                    bed_item,
                    1,
                    "{lua_host_team_base:1b}",
                    "Team Base"
                )
                tell(online, "<green>基地を回収しました。もう一度設置できます。")
            end
        end
        broadcast_base_destroyed(base_owner, breaker_team)
    end)
end

-- Base breaking finishes only when the server would actually remove the
-- bed. Outside war, only the owning team may break its own base, taking it
-- down and recovering the Team Base item immediately; during war the owning
-- team is protected and everyone else takes one HP per completed break.
-- Every base break is cancelled here so the bed never drops and the world
-- change is handled explicitly (including at zero HP).
tuff.on("block_break_finish", function(ctx)
    local player = ctx.player
    if player == nil then
        return
    end
    if not is_bed_state(ctx.state) then
        return
    end
    local loc = ctx.location
    if loc == nil then
        return
    end
    local dim = loc.dimension
    local x = loc.x
    local y = loc.y
    local z = loc.z
    local owner, entry = bases.entry_at(dim, x, y, z)
    if owner == nil or entry == nil then
        return
    end
    local mine = player.team ~= nil and player.team.name == owner
    local war_active = war.is_active()
    ctx:cancel()
    if destroying[owner .. "|" .. entry] then
        return
    end
    if not war_active then
        if not mine then
            tell(player, "<red>戦争中でないため、他チームの基地は破壊できません。")
            return
        end
        destroy_base(player, owner, entry, dim, x, y, z, ctx.state)
        return
    end
    if mine then
        tell(player, "<red>戦争中は味方の基地を破壊できません。")
        return
    end
    local hit_owner, hit_entry, hp = bases.hit_at(dim, x, y, z, 1)
    if hit_owner == nil then
        return
    end
    if hp > 0 then
        displays.update_hp(hit_owner, hit_entry)
        player:action_bar(mm("<yellow>チーム <white>" .. hit_owner .. "</white> の基地 HP: <white>"
            .. hp .. "/" .. bases.max_hp() .. "</white>"))
        return
    end
    displays.update_hp(hit_owner, hit_entry)
    tell(player, "<yellow>チーム <white>" .. hit_owner .. "</white> の基地を破壊しました。")
    destroy_base(player, hit_owner, hit_entry, dim, x, y, z, ctx.state)
end)

tuff.on("block_break", function(ctx)
    if not is_bed_state(ctx.state) then
        return
    end
    local loc = ctx.location
    local owner = bases.remove_at(loc.dimension, loc.x, loc.y, loc.z)
    if owner == nil then
        return
    end
    sync_team_spawn(owner)
    local breaker_team = nil
    if ctx.player ~= nil and ctx.player.team ~= nil then
        breaker_team = ctx.player.team.name
    end
    broadcast_base_destroyed(owner, breaker_team)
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
    refresh_displays()
end)

tuff.on("unload", function(ctx)
    displays.cleanup()
end)

-- Upkeep: an explosion or other non-player change can remove a war base's
-- bed without a player break event, so check every warring team's bases once
-- a second while a war is active and remove stale entries.
schedule_war_check = function()
    if war_check_scheduled then
        return
    end
    war_check_scheduled = true
    tuff.after(20, function()
        war_check_scheduled = false
        local wars = war.all()
        if #wars == 0 then
            return
        end
        local checked = {}
        local removed = {}
        for i = 1, #wars do
            local teams = { wars[i].team1, wars[i].team2 }
            for j = 1, 2 do
                local team_name = teams[j]
                if not checked[team_name] then
                    checked[team_name] = true
                    local entries = bases.entries(team_name)
                    for k = 1, #entries do
                        local dim, x, y, z = bases.parse(entries[k])
                        if dim ~= nil then
                            local state = tuff.block_get({ dimension = dim, x = x, y = y, z = z })
                            if state == nil or not is_bed_state(state) then
                                local owner = bases.remove_at(dim, x, y, z)
                                if owner ~= nil then
                                    sync_team_spawn(owner)
                                    removed[#removed + 1] = owner
                                end
                            end
                        end
                    end
                end
            end
        end
        if #removed > 0 then
            local reported = {}
            for i = 1, #removed do
                local owner = removed[i]
                if not reported[owner] then
                    reported[owner] = true
                    broadcast_base_destroyed(owner, nil)
                end
            end
        end
        if war.is_active() then
            schedule_war_check()
        end
    end)
end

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
            tell(player, "<gray>" .. i .. ". <white>" .. dim .. " " .. x .. " " .. y .. " " .. z
                .. " <gray>HP: " .. bases.hp_get(entries[i]) .. "/" .. bases.max_hp())
        end
    end
end)

-- `/base` opens a paginated base selection menu and `/base tp <n>` starts
-- the three-second teleport warmup directly. Moving or attacking during
-- the warmup cancels it.
tuff.command("base", function(ctx)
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
    local words = util.words(ctx.args)
    if #words == 0 then
        open_base_menu(player, entries, BASE_TP_MENU, "移動する基地を選択", "teleport")
        return
    end
    local first = words[1]
    if first == "cancel" then
        if not cancel_pending_teleport(player.uuid, "<gray>基地への移動をキャンセルしました。") then
            tell(player, "<gray>移動待ちの基地はありません。")
        end
        return
    end
    if first == "list" then
        for i = 1, #entries do
            local dim, x, y, z = bases.parse(entries[i])
            if dim ~= nil then
                tell(player, "<gray>" .. i .. ". <white>" .. dim .. " " .. x .. " " .. y .. " " .. z
                    .. " <gray>HP: " .. bases.hp_get(entries[i]) .. "/" .. bases.max_hp())
            end
        end
        return
    end
    local index = nil
    if first == "tp" or first == "go" then
        index = parse_positive_index(words[2])
    else
        index = parse_positive_index(first)
    end
    if index == nil or index > #entries then
        tell(player, "<gray>使い方: /base | /base tp <番号> | /base list | /base cancel")
        return
    end
    start_base_teleport(player, entries[index])
end)

-- Tab-completion for `/war`: subcommands, then team names for start/stop.
local WAR_SUBCOMMANDS = { "start", "stop", "status" }

local function team_names(exclude)
    local out = {}
    local teams = tuff.teams.all()
    for i = 1, #teams do
        local name = teams[i].name
        if name ~= exclude then
            out[#out + 1] = name
        end
    end
    return out
end

local function war_suggest(ctx)
    local words = util.words(ctx.line)
    local completed = #words
    if ctx.partial ~= nil and ctx.partial ~= "" then
        completed = completed - 1
    end
    if completed < 1 then
        return WAR_SUBCOMMANDS
    end
    if completed == 1 then
        return WAR_SUBCOMMANDS
    end
    local sub = words[2]
    if sub == "start" then
        if completed == 2 then
            return team_names(nil)
        elseif completed == 3 then
            return team_names(words[3])
        end
    elseif sub == "stop" then
        if completed == 2 then
            return team_names(nil)
        elseif completed == 3 then
            return team_names(nil)
        end
    end
    return {}
end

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
    local usage = "<gray>使い方: /war start <team1> <team2> | /war stop [team1] [team2] | /war status"
    if #words == 0 then
        reply(usage)
        return
    end
    local first = words[1]
    if first == "stop" then
        if #words == 1 then
            local wars = war.all()
            if #wars == 0 then
                reply("<gray>戦争は行われていません。")
            else
                for i = 1, #wars do
                    end_war(wars[i], nil)
                end
                refresh_displays()
            end
            return
        end
        local team1 = words[2]
        local team2 = words[3]
        if team2 ~= nil then
            local found = nil
            local wars = war.all()
            for i = 1, #wars do
                local w = wars[i]
                if (w.team1 == team1 and w.team2 == team2)
                    or (w.team1 == team2 and w.team2 == team1) then
                    found = w
                end
            end
            if found == nil then
                reply("<red>チーム <white>" .. team1 .. "</white> とチーム <white>"
                    .. team2 .. "</white> の戦争は行われていません。")
                return
            end
            end_war(found, nil)
            refresh_displays()
            return
        end
        if not war.involves(team1) then
            reply("<red>チーム <white>" .. team1 .. "</white> は戦争中ではありません。")
            return
        end
        local wars = war.all()
        for i = 1, #wars do
            local w = wars[i]
            if w.team1 == team1 or w.team2 == team1 then
                end_war(w, nil)
            end
        end
        refresh_displays()
        reply("<gray>チーム <white>" .. team1 .. "</white> の戦争を終了しました。")
        return
    end
    if first == "status" then
        local wars = war.all()
        if #wars == 0 then
            reply("<gray>戦争は行われていません。")
        else
            for i = 1, #wars do
                local w = wars[i]
                reply("<gray>" .. i .. ". <gold>" .. w.team1 .. " vs " .. w.team2
                    .. " <gray>基地: " .. w.team1 .. "=" .. bases.count(w.team1)
                    .. ", " .. w.team2 .. "=" .. bases.count(w.team2))
            end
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
        reply(usage)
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
    if war.has(team1, team2) then
        reply("<red>チーム <white>" .. team1 .. "</white> とチーム <white>"
            .. team2 .. "</white> はすでに戦争中です。")
        return
    end
    war.start(team1, team2)
    refresh_displays()
    broadcast("<gold>戦争開始！ <white>" .. team1 .. "</white> vs <white>" .. team2 .. "</white>")
    notify_discord(
        "戦争開始",
        "チーム " .. team1 .. " vs チーム " .. team2 .. " の戦争が開始されました。",
        WAR_START_COLOR
    )
    reply("<gray>基地が光ります。相手の基地をすべて破壊すると勝利です。")
end, war_suggest)

tuff.log("info", "lua-host team base & war game mode loaded")
