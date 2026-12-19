# Lua scripting (prototype)

`tools/lua-host` is a prototype runtime plugin that runs Lua scripts inside the
server. It embeds [piccolo](https://github.com/kyren/piccolo), a pure-Rust Lua
VM, and exposes a small `tuff` table for events, player actions, timers and
chest menus. Scripts live outside the module, so you can edit them and reload
the plugin without rebuilding the server.

The Lua host is not part of the stable plugin ABI. Its API can change, and it
does not expose settings or most of the rest of the ABI. Use the Rust or C++
SDK for production plugins. This page describes `lua-host` 0.10.7 as
implemented in `tools/lua-host`.

## Build and install

The VM is pure Rust, so the WebAssembly build needs no C toolchain:

```sh
cargo build --release --target wasm32-unknown-unknown \
    --manifest-path tools/lua-host/Cargo.toml
```

The module is written to
`tools/lua-host/target/wasm32-unknown-unknown/release/lua_host.wasm`.

The server loads modules from the top level of `plugins/` only. Scripts go in
the plugin's file store, which is the `files` capability root
`plugins/<plugin-id>/files/`; for this plugin that is
`plugins/lua-host/files/`:

```text
plugins/
  lua-host.wasm        # the loaded module
  lua-host/
    files/             # this plugin's file store
      main.lua         # entry point
      greet.lua        # optional module, loaded with require("greet")
```

```sh
mkdir -p plugins/lua-host/files
cp tools/lua-host/target/wasm32-unknown-unknown/release/lua_host.wasm \
    plugins/lua-host.wasm
cp tools/lua-host/*.lua tools/lua-host/.luarc.json plugins/lua-host/files/
```

The Lua host only sees this store, not the rest of `plugins/lua-host/`.

Start the server, or load the module with `/tuff plugin load lua-host`. The
`load` argument is the module's file name without `.wasm`, not the plugin id;
the id in the manifest is `lua-host`.

Nothing a plugin requests is allowed until it is granted. This plugin needs
`files` to read its scripts, `player-write` to message players, change their
inventory, open menus and edit gameplay state, `player-read` to read teams,
players and held items, `world-write` to spawn and remove effect entities,
`content` for the bundled Team Base recipe, and `cross-plugin` to notify the
Discord plugin:

```text
/tuff plugin grant lua-host files all-requested
/tuff plugin grant lua-host player-write all-requested
/tuff plugin grant lua-host player-read all-requested
/tuff plugin grant lua-host world-write all-requested
/tuff plugin grant lua-host content lua-host
/tuff plugin grant lua-host content minecraft
/tuff plugin grant lua-host cross-plugin all-requested
```

`/tuff plugin grants lua-host` shows what was requested and granted. If you
grant after the plugin loaded, run `/tuff plugin reload lua-host` so it reads
the scripts again. A missing `files` grant is silent: the host finds no
scripts, loads an empty `main.lua`, and still logs `lua-host: scripts loaded`.

## Reloading

After editing any `.lua` file:

```text
/tuff plugin reload lua-host
```

The reload rereads the module and every script, and discards the old Lua
state: globals, loaded modules, handlers and timers all start over. Rebuild and
replace the `.wasm` first if you changed the host itself.

## Script layout and `require`

The root `main.lua` is the entry point. Every other `.lua` file under
`plugins/lua-host/files/`, recursively, is compiled as a module. A module's
name is its file name with the directory and `.lua` removed:

```lua
-- plugins/lua-host/files/greet.lua
local M = {}

function M.welcome(player)
    player:tell({ text = "<yellow>Welcome, " .. player.name .. "!", minimessage = true })
end

return M
```

```lua
-- plugins/lua-host/files/main.lua
local greet = require("greet")

tuff.on("join", function(ctx)
    ctx:set_message({ text = "<yellow>" .. ctx.name .. "</yellow> joined", minimessage = true })
    greet.welcome(ctx.player)
end)
```

Rules and gotchas:

- `require("greet")` loads `greet.lua` once and caches its return value. It
  does not take a path or a `.lua` suffix.
- Module names come from the file's base name only. `lib/greet.lua` is still
  `require("greet")`, and two files named `greet.lua` in different
  subdirectories collide.
- `main.lua` is not a module and cannot be required.
- All `.lua` files are compiled when the plugin loads, even files that nothing
  requires. A syntax error in any of them prevents `main.lua` from running and
  is logged as `lua-host: main.lua error: ...`.
- Modules execute on first `require`. All scripts share the same globals.
- A missing `main.lua` is not an error; the plugin simply has no handlers.

## Editor hints (VSCode)

The host ships two files for [LuaLS](https://luals.github.io/) (the "Lua"
extension in VSCode):

- `tuff.d.lua` — `---@meta` declarations for the whole API (the `tuff`
  global, `Player`, `Team`, `Players`, `Teams`, `Location`, `MenuItem`,
  `MessageTable`, `Store`, `EventContext`, `CommandContext`).
- `.luarc.json` — LuaLS settings (Lua 5.3, the `tuff`/`require`/`print`
  globals, `workspace.library`).

Copy both next to the scripts (the install command above does), open
`plugins/lua-host/files/` in VSCode with the Lua extension installed, and you
get:

- **Argument hints** — parameter names and types as you type, e.g.
  `player:teleport(location)`, `tuff.store.get(key)`.
- **Type checking** — `player:get_location()` is `Location|nil`,
  `tuff.store.get(key)` is `string|nil`, and `team:members()` is
  `string[]`.
- **Hover docs** — the field comments above each class.

`tuff.d.lua` is declarations only: the host compiles it as a module but never
`require`s it, so it has no runtime effect.

## Types

| Type | Fields |
|---|---|
| `Location` | `x`, `y`, `z` (number), `dimension` (string), `yaw?`, `pitch?` (number) |
| `MessageTable` | `text` (string), `minimessage?`, `mini?` (boolean) — a MiniMessage message |
| `MenuItem` | `item` (string), `slot?`, `count?` (integer), `name?` (string), `lore?` (string[]), `components?` (string) |
| `Player` | `name`, `uuid` (string), `team` (`Team|nil`) + the methods in [Player objects](#player-objects) |
| `Team` | `name` (string), `members()` (`string[]`), `players()` (`Player[]`, online players) |
| `Players` | `online()`, `by_name(name)`, `by_uuid(uuid)` |
| `Teams` | `all()`, `by_name(name)` |
| `Store` | `get(key)`, `set(key, value)`, `remove(key)` |
| `EventContext` | typed event fields (see [Events](#events)); `location` is a `Location` |
| `CommandContext` | `name`, `args` (string), `player?` (`Player`) |

A chat message argument is `string | MessageTable`: a plain string, or
`{ text = "...", minimessage = true }` for MiniMessage.

## The `tuff` API

| Call | Purpose |
|---|---|
| `tuff.log(level, message)` | Write to the server log. Levels: `"info"`, `"warn"`, `"error"`, `"debug"`; anything else is `info`. |
| `tuff.broadcast(text)` | Send a message to every player. A string is plain; a table `{ text = "...", minimessage = true }` is MiniMessage. |
| `tuff.intercept_state(kind)` | Registration-time: refuse a player state change without running Lua handlers each time. `kind` is `"game_mode"`, `"hunger_loss"`, `"teleport"` or `"bed_spawn"` (beds never set respawn points). Returns `true` when accepted. |
| `tuff.players.online()` | Every online player as a `Player[]`. |
| `tuff.players.by_name(name)` | An online player object, or `nil`. The name must match exactly. |
| `tuff.players.by_uuid(uuid)` | An online player object, or `nil`. The uuid is 32 hex digits. |
| `tuff.teams.all()` | An array of `Team` objects (vanilla scoreboard teams). |
| `tuff.teams.by_name(name)` | The `Team` object for that name, or `nil`. |
| `tuff.block_get(location)` | The block state string at `location` (`{x,y,z,dimension}`), or `nil`. |
| `tuff.block_set(location, state[, updates])` | Set a block; `updates` defaults to `true`. |
| `tuff.spawn_entity(dimension, kind, x, y, z[, snbt])` | Spawn an entity such as `minecraft:block_display` with optional SNBT data; returns its uuid string, or `nil` when refused. An entity whose SNBT has `TuffViewerTeams:["team", ...]` is only shown to members of those scoreboard teams. |
| `tuff.remove_entity(uuid)` | Remove a non-player entity; returns `true` when accepted. |
| `tuff.merge_entity(uuid, snbt)` | Merge an SNBT compound into a non-player entity's data; returns `true` when accepted. |
| `tuff.discord.notify(title, message[, color])` | Post an embed to the Discord plugin (`discord-srv`) through `tuff-discord:api/webhook`; `color` is an RGB number. Returns `true` when queued, or `false` when no Discord plugin/provider or `cross-plugin` grant is missing. |
| `tuff.command(name, handler[, suggest])` | Register a slash command `/name`. The handler gets `{ name, args, player }`. The optional `suggest(ctx)` returns an array of completion candidates; its context has `name`, `line`, `partial` and `player`. The host filters candidates by the typed prefix. |
| `tuff.on(event, handler)` | Register the handler for an event. |
| `tuff.after(ticks, fn)` | Run `fn` once after a delay. |
| `tuff.every(ticks, fn)` | Run `fn` repeatedly until the script is reloaded or unloaded. |
| `tuff.store.get(key)` | A persistent string, or `nil`. |
| `tuff.store.set(key, value)` | Store a string; `nil` removes the key. Returns `true` when stored. |
| `tuff.store.remove(key)` | Remove a key. Returns `true` when removed. |

## Events

`tuff.on(event, fn)` registers one handler per event name. A second call for
the same event **replaces** the first, so keep all logic for an event in one
function.

The handler receives one context table. Player events put a player object in
`ctx.player`; the context itself is not a player. Call
`ctx.player:tell(...)`, not `ctx:tell(...)`.

| Event | Context fields | `ctx.player` |
|---|---|---|
| `chat` | `name`, `message`; call `ctx:cancel()` to drop the message | yes |
| `command` | `name`, `command` (without its slash), `message` (the same line); call `ctx:cancel()` to refuse it | yes |
| `join` | `name`; runs before the vanilla yellow announcement; call `ctx:set_message(value)` to replace it or `ctx:set_message(nil)` to suppress it | yes |
| `leave` | `name`; runs before the vanilla yellow announcement; call `ctx:set_message(value)` to replace it or `ctx:set_message(nil)` to suppress it | yes |
| `block_break` | `location`, `state` (after the block is removed) | usually, but may be `nil` |
| `block_place` | `location`, `state` | usually, but may be `nil` |
| `block_break_pre` | `location`, `state`, `face`; left-click start; call `ctx:cancel()` to refuse the click | yes |
| `block_break_finish` | `location`, `state`, `face`; fires only when the break would actually remove the block; call `ctx:cancel()` to keep it | yes |
| `block_place_pre` | `location`, `state`, `face`; call `ctx:cancel()` to refuse the use/placement | yes |
| `damage_pre` | `damage_type`, `damage` (number), `attacker` (`Player` or `nil`), `attacker_kind` (`string` or `nil`), `location`; call `ctx:set_damage(0)` to deal 0 HP but keep knockback/hurt animation, or `ctx:cancel()` to cancel the hit | yes |
| `bed_sleep` | `location` | yes |
| `respawn` | `location` | yes |
| `sneak` | `sneaking` (boolean) | yes |
| `damage` | `damage_type`, `health_lost` (number), `location` | yes |
| `death` | `damage_type`, `location` | yes |
| `menu_click` | `menu`, `slot` (integer), `click` | yes |
| `menu_close` | `menu` | yes |
| `explosion` | `blocks` (integer), `igniter` (uuid string or `nil`), `radius` (number), `location` | no |
| `player_attack` | `victim`, `kind`, `custom` (string or `nil`), `cancelled` (boolean) | yes |
| `inventory_open` | `container` | yes |
| `inventory_close` | `container` | yes |
| `inventory_click` | `container`, `slot` (integer), `click`, `item` | yes |
| `inventory_pickup` | `container`, `slot` (integer), `item` | yes |
| `inventory_item_move` | `container`, `slot` (integer), `click`, `item` | yes |
| `inventory_drag` | `container`, `slot` (integer), `item` | yes |
| `item_drop` / `item_pickup` | `item`, `count` (integer) | yes |
| `use_item` | `item` | yes |
| `entity_death` | `entity`, `kind`, `location` | no |
| `enable` | none — runs after the plugin is live and its timers start; good for spawning/cleaning entities | no |
| `unload` | none — runs while the plugin is being unloaded or reloaded; use it to remove entities you spawned | no |

Context fields use native Lua types: strings, integers/numbers, booleans,
tables and `nil` for absent optional values. Menu and inventory slots are
integers, so compare `ctx.slot == 0` directly.

Events that carry a position set `ctx.location` to a table
`{ x, y, z, dimension, yaw?, pitch? }` with numeric `x`/`y`/`z` (and `yaw`/`pitch`
when known). Use `ctx.location`; there are no flat `ctx.x`/`ctx.y`/`ctx.z`/`ctx.dimension`
fields.

`menu_click` has these `click` values: `left`, `right`, `shift-left`,
`shift-right`, `middle`, `drop`, `drop-all`, `hotbar-swap`, `double` and
`drag`.

Handlers observe events and cannot change them, except `chat`, `command`,
`join`, `leave`, `block_break_pre`, `block_break_finish`, `block_place_pre`
and `damage_pre`, which run before the server acts and may call `ctx:cancel()`.
Any one handler can cancel the action. For `damage_pre`, `ctx:set_damage(amount)`
also changes the damage (0 keeps the hit's knockback and hurt animation with
no health loss). For `join`/`leave`, `ctx:set_message(value)` is the dedicated
Spigot-like setter: it replaces the vanilla yellow announcement with `value`
(a plain string or MessageTable) in one call, while `ctx:set_message(nil)`
suppresses it. Cancelling and broadcasting separately still works but is not
needed. Block break/place events arrive after the change, and menu clicks
never move an item by themselves.

`respawn` fires **after** the player has already respawned (at their old spawn
point), not before. A script that wants to choose a bed opens a menu here and
teleports the player, or calls `player:set_respawn_point(...)` for next time.

```lua
tuff.log("info", "scripts loaded")

tuff.on("join", function(ctx)
    ctx:set_message({ text = "<yellow>" .. ctx.name .. "</yellow> joined", minimessage = true })
    ctx.player:tell({ text = "<green>Welcome, " .. ctx.name .. "!", minimessage = true })
    ctx.player:show_title("Welcome", "Enjoy your stay", 10, 70, 20)
end)

tuff.on("chat", function(ctx)
    if ctx.message == "!ping" then
        ctx.player:tell("pong")
        ctx:cancel()
    end
end)

tuff.on("block_break", function(ctx)
    if ctx.player then
        local loc = ctx.location
        tuff.log("info", ctx.player.name .. " broke " .. ctx.state
            .. " at " .. loc.x .. " " .. loc.y .. " " .. loc.z)
    end
end)

tuff.on("block_break_pre", function(ctx)
    if ctx.state == "minecraft:diamond_ore" and ctx.player.name ~= "Admin" then
        ctx:cancel()
        ctx.player:tell("That ore is protected")
    end
end)

tuff.on("command", function(ctx)
    if ctx.command == "home" and ctx.player.name ~= "Admin" then
        ctx:cancel()
        ctx.player:tell("No home for you")
    end
end)
```

## Player objects

`ctx.player` and `tuff.players.by_name(name)` / `tuff.players.by_uuid(uuid)`
return a Player table with `name`, `uuid`, `team` fields plus these methods.
Use `player.team.name` for the team name, and `team:members()` for member names
or `team:players()` for online team members as Player tables.

| Method | Effect |
|---|---|
| `player:tell(text)` | Chat message. A string is plain; a table `{ text = "...", minimessage = true }` is MiniMessage. |
| `player:title(text)` | Title with the default timings (10, 70, 20 ticks). |
| `player:show_title(title[, subtitle[, fade_in, stay, fade_out]])` | Title with optional subtitle; give all three timings or none. |
| `player:clear_title()` | Remove the current title. |
| `player:action_bar(text)` | Action bar message. |
| `player:give(item[, count])` | Give an item; `count` defaults to 1. What does not fit drops at the player's feet. |
| `player:give_tagged(item[, count[, custom_data[, custom_name]]])` | Give an item with optional SNBT `custom_data` compound and plain custom name components. |
| `player:take(item[, count[, all_or_nothing]])` | Remove an item; `count` defaults to 1, `all_or_nothing` to false. |
| `player:clear_inventory()` | Empty the inventory. |
| `player:heal([health[, food]])` | Set health and/or food. `heal(20, 20)` restores both. |
| `player:set_game_mode(mode)` | `"survival"`, `"creative"`, `"adventure"` or `"spectator"`; anything else means survival. |
| `player:teleport(location)` or `player:teleport(dimension, x, y, z[, yaw, pitch])` | Teleport. A `location` table is `{ x, y, z, dimension, yaw?, pitch? }`; rotation is applied only when both yaw and pitch are given. |
| `player:set_respawn_point(location)` or `player:set_respawn_point(dimension, x, y, z)` | Set the player's forced respawn point (block coordinates). |
| `player:clear_respawn_point()` | Forget the player's respawn point (bed, anchor or forced point). |
| `player:get_location()` | The player's location as a table `{ x, y, z, dimension, yaw?, pitch? }`, or `nil`. |
| `player:has_permission(node)` | Whether the acting player (this player during a command/event) holds permission `node`; `lua-host.war` is declared at operator level 2. |
| `player:held_item()` | The acting player's selected hotbar stack as SNBT (`{id, count, components}`), or `nil`. Useful in pre-click events such as `block_place_pre`. |
| `player:set_outgoing_damage_scale(scale)` | Multiply all damage this player deals (melee, projectiles, mobs and players) by `scale`; 1 restores normal, 0 cancels. Cleared when the plugin unloads. |
| `player:set_incoming_damage_scale(scale)` | Multiply all damage this player takes by `scale`; 0 makes hits do nothing at all (no knockback or hurt animation). Cleared when the plugin unloads. |
| `player.team` | The player's `Team` object, or `nil`. |
| `player:update_inventory()` | Re-send the open chest menu (reflects mid-way item changes). |
| `player:add_effect(effect, duration[, amplifier[, particles]])` | Add a potion effect (duration in ticks). |
| `player:clear_effects([effect])` | Clear one effect, or all when omitted. |
| `player:set_xp(level, points)` | Set experience level and points. |
| `player:is_sneaking()` | `true` while the player is sneaking (tracked from `sneak` events). |
| `player:open_menu(id, rows, title, items)` | Open a chest menu for this player. |
| `player:update_menu(slot[, item])` | Update one slot; `nil` clears it. |
| `player:close_menu()` | Close the player's menu. |

Player methods return nothing and swallow errors. An unknown item id, an
offline player or a missing grant fails silently, so validate what you can and
keep a `tuff.log` line nearby while developing.

```lua
local target = tuff.players.by_name("Steve")
if target then
    target:tell("Hello from Lua")
    target:give("minecraft:stone", 64)
    target:heal(20, 20)
    target:set_game_mode("creative")
    target:teleport("minecraft:overworld", 0, 64, 0)
end
```

## Timers

`tuff.after(ticks, fn)` runs once; `tuff.every(ticks, fn)` repeats until the
script is reloaded or unloaded. There are 20 ticks per second. Timer functions
receive no arguments and no context, so use `tuff.players.by_name` or captured
values. There is no cancel function.

```lua
tuff.after(100, function()
    tuff.log("info", "five seconds later")
end)

tuff.every(1200, function()
    tuff.broadcast("A minute has passed.")
end)
```

## Chest menus

A menu is read-only: the host never moves an item because of a click. Every
click inside the menu arrives as a `menu_click` event, and you decide what
happens.

| Call | Result |
|---|---|
| `player:open_menu(id, rows, title, items)` | `true` when opened. `rows` is 1 to 6. |
| `player:update_menu(slot, item)` | `true` when updated. `item` is a menu item table, or `nil` to empty the slot. |
| `player:close_menu()` | Close the player's menu. |

`id` is a string you choose; the same value appears as `ctx.menu` in the click
and close events.

An item table has these fields:

| Field | Meaning |
|---|---|
| `item` | Item id such as `minecraft:stone`; required. |
| `slot` | Zero-based slot. For `open`, defaults to the item's position in the `items` array minus one; for `update`, defaults to the slot argument. |
| `count` | Stack size, 1 to 255. Defaults to 1. |
| `name` | Display name, plain text. |
| `lore` | Array of plain-text lore lines, at most 16. |
| `components` | Item components as an SNBT string. |

Item names and lore are plain text, not MiniMessage. Unknown or air item ids,
count 0, more than 16 lore lines, or text longer than 4096 bytes make `open`
or `update` return `false`.

```lua
tuff.on("chat", function(ctx)
    if ctx.message == "!shop" then
        local items = {
            { item = "minecraft:stone", count = 8, name = "8 Stone", lore = { "Click to buy" } },
            { slot = 8, item = "minecraft:barrier", name = "Close" },
        }
        if not ctx.player:open_menu("shop", 1, "Shop", items) then
            ctx.player:tell("The shop could not be opened.")
        end
    end
end)

tuff.on("menu_click", function(ctx)
    if ctx.menu ~= "shop" then
        return
    end
    if ctx.slot == 0 then
        ctx.player:give("minecraft:stone", 8)
    elseif ctx.slot == 8 then
        ctx.player:close_menu()
    end
end)
```

## Text formatting

`tell`, `broadcast`, `action_bar`, `title`, `show_title` and the join/leave
`ctx:set_message` take a plain string, or a table `{ text = "...", minimessage = true }`
(also `mini = true`, or a `minimessage`/`mini` string) to parse MiniMessage
markup such as `<green>` and `<gray>`. All of them, including titles and
action bars, use the native MiniMessage path. Menu titles and
item names are plain text: MiniMessage tags appear literally, while legacy `§`
formatting codes render. There is no `tuff.minimessage_parse`.

## Bundled content

The host declares structured content in code (using the SDK recipe builders,
without data pack JSON; it needs the `content` grant for the `lua-host` and
`minecraft` namespaces):

- Shaped recipes for every bed color (`lua-host:team_base` for white and
  `lua-host:team_base_<color>` for the 16 colors): eight diamonds around a
  bed (`DDD` / `DBD` / `DDD`, where `D` is `minecraft:diamond` and `B` is
  that color's bed) make **Team Base** in the same bed color, carrying a
  `custom_data` marker (`lua_host_team_base`) so scripts can recognize it
  before placement. Placement, recovery and the base menu keep that color.

Join and leave announcements are handled on the server, so scripts work in
every client language without a resource-pack text override: the vanilla
yellow broadcast is sent by default, and `ctx:set_message(value)` in
`join`/`leave` replaces it once (or `ctx:set_message(nil)` suppresses it).

The bundled scripts (`main.lua`, `bases.lua`, `war.lua`, `displays.lua`,
`util.lua`) implement the team base and war game mode using vanilla
scoreboard teams (`/team create|join|leave|list|modify`) and `player.team`:

- `join`/`leave` replace the announcement with
  `<gray>[<green>+<gray>] <name>` / `<gray>[<red>-<gray>] <name>`.
- A placed Team Base becomes a team base and respawn point. No bed can set the
  player's respawn point, and Team Base beds cannot be slept in; ordinary beds
  can still be slept in.
  Every base has a glowing bed display and a `Team Base N` hologram showing
  its health as a green/gray block bar (`100` hits). The owning team can
  right-click the base with an item to restore HP (consuming one):
  a diamond restores 5, an emerald restores 10, and a gold ingot restores 1.
  Outside a war only the owning team sees the hologram and glow, and
  during a war every player sees both the base glow and the hologram.
  Outside a war only the owning team can break its own base, which breaks
  immediately and returns the colored Team Base item; other teams are refused.
  During a war the owning team cannot break its own base, every other player
  can damage bases by one HP per completed break, and a base at zero HP breaks
  and returns its Team Base item. Base breaks are completed through
  `block_break_finish` and always cancelled so neither bed half drops.
- Damage between players on the same scoreboard team is 0 HP, but the hit
  still lands with its hurt animation and knockback (and does not consume the
  damage invulnerability window), written in Lua with a `damage_pre` handler
  that calls `ctx:set_damage(0)`.
- On respawn a menu lets the player choose one of the team's bases (paginated
  when there are many), teleports there, and grants one minute of invisibility
  and incoming invulnerability (damage scale 0) with outgoing damage scaled to
  1/10; attacking clears the invisibility and invulnerability.
- `/base` opens a paginated base teleport menu, `/base tp <n>` teleports
  directly, `/base list` lists bases with health and `/base cancel` cancels.
  The teleport waits three seconds; moving or attacking during the wait
  cancels it.
- `/war start <team1> <team2>` (also legacy `/war <team1> <team2>`, OP
  permission `lua-host.war`) starts a war; multiple wars may run at once.
  `/war stop` ends all wars, `/war stop <team1> <team2>` ends one pair,
  `/war stop <team1>` ends wars involving that team, and `/war status` lists
  every active war. `/war` tab-completes subcommands and team names. During
  war new bases cannot be placed, the owning team cannot break its own base,
  every other player can damage bases, and destroying all of an opponent's
  bases wins that war. `/bases` lists the player's team bases.
- When a Discord plugin (`discord-srv`) is loaded and configured, war start,
  base destruction and war end (winner and loser / victory and defeat)
  notifications are also posted as Discord embeds through
  `tuff.discord.notify(...)` and the `tuff-discord:api/webhook` interface.
  Missing Discord providers are ignored safely.

## The Lua environment

The VM is piccolo 0.3; the plugin manifest describes it as Lua 5.3. Most of the
language works, including closures, metatables, coroutines and `goto`, but the
standard library is much smaller than PUC-Lua's:

- Available base functions: `assert`, `collectgarbage`, `error`, `getmetatable`,
  `ipairs`, `next`, `pairs`, `pcall`, `rawget`, `rawset`, `select`,
  `setmetatable`, `tostring` and `type`.
- `math` is broadly available, as are `coroutine` and `print`.
- `string` has only `len`, `lower`, `upper`, `sub` and `reverse`.
- `table` has only `pack` and `unpack`.
- `require` is the host's loader described above, not Lua's package loader.

Common functions that are missing include `tonumber`, `string.format`,
`string.find`, `string.gsub`, `string.match`, `string.byte`, `string.char`,
`string.rep`, `table.insert`, `table.remove`, `table.concat` and `table.sort`.
`os`, `io`, `package`, `debug` and `utf8` are unavailable; `print` is the only
I/O function loaded. Strings also have no method syntax; use
`string.sub(text, 1, 3)`, not `text:sub(1, 3)`.

Build tables with literals or `t[#t + 1] = value`, format text with `..`, and
check command prefixes with `string.sub`. `print` exists, but it may not reach
the server log; use `tuff.log`.

## Current limits

- No server settings or config declarations; slash commands are available
  through `tuff.command` (registered when scripts load), permissions can be
  checked with `player:has_permission(node)` (`lua-host.war` is declared at
  operator level 2), and persistent key/value storage is available through
  `tuff.store`.
- Commands registered from Lua are added when the plugin loads; a command added
  at runtime (after a hot reload) is live, but the client's tab-completion may
  need a reconnect to see it.
- Online players and teams are available through `tuff.players.online()`,
  `tuff.teams.*` and `player.team`; the acting player's held stack is available
  only during callbacks that know it (such as `block_place_pre`).
- Cancelable events are `chat`, `command`, `join`, `leave`, `block_break_pre`,
  `block_break_finish`, `block_place_pre` and `damage_pre`; every other event observes, and no event can change
  its action directly. Gameplay values can be changed through the host calls
  above (damage scales, effects, spawn points, inventory and entities).
- No asynchronous work; timers are the only deferral.
- One handler per event, and most player methods cannot report failure.
- Runtime errors in handlers are not reported. Wrap risky work in `pcall` and
  log the result while developing.
- Scripts have no Lua-level instruction budget. A runaway loop keeps the
  plugin busy until the sandbox's fuel limit stops it; keep handlers small.

## Troubleshooting

| Symptom | Check |
|---|---|
| Nothing happens | `files`, `player-write`, `player-read`, `world-write` and `content` grants, the script directory `plugins/lua-host/files/`, a root `main.lua`, and the server log. |
| `lua-host: main.lua error: ...` | Any `.lua` file under the directory can have the syntax error, even one nothing requires. |
| `module not found` | The module is a `.lua` file, `require` uses its base name without the suffix, and the names are unique. |
| MiniMessage tags show up literally | Use a message table `{ text = "...", minimessage = true }` with `tell`/`broadcast`/`action_bar`/`title`; menus are plain text. |
| `ctx:tell` is nil | The context is not a player. Use `ctx.player:tell`. |
| A chat handler stopped working | A later `tuff.on("chat", ...)` replaced it. |
| A menu will not open | Check the grants, item id, count, lore count and text length. |
| A menu click compares wrong | `ctx.slot` is an integer; compare it with `0` directly. |
| The Team Base recipe is missing | Grant `content` for `lua-host` and `minecraft`, then restart or reload. |
| Player teams are all `nil` | Grant `player-read` (also needed for `tuff.teams.*` and `tuff.players.online()`). |
| Glow displays do not appear | Grant `world-write`; display entities are spawned in the base's dimension. |
| War notifications do not reach Discord | Grant `lua-host` `cross-plugin`, load/configure `discord-srv` in the same server, and check `tuff.discord.notify(...)` returns `true`. |
| Default join/leave lines still show | In the `join`/`leave` handler call `ctx:set_message(value)` to replace the vanilla yellow line (or `ctx:set_message(nil)` to hide it). |

## See also

- [WebAssembly plugins](plugins.md) for the stable plugin ABI, grants and the
  `/tuff plugin` commands.
- [`crates/tuff-plugin-sdk/GUIDE.md`](../crates/tuff-plugin-sdk/GUIDE.md) for
  writing a plugin in Rust.
