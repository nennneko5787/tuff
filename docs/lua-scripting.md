# Lua scripting (prototype)

`tools/lua-host` is a prototype runtime plugin that runs Lua scripts inside the
server. It embeds [piccolo](https://github.com/kyren/piccolo), a pure-Rust Lua
VM, and exposes a small `tuff` table for events, player actions, timers and
chest menus. Scripts live outside the module, so you can edit them and reload
the plugin without rebuilding the server.

The Lua host is not part of the stable plugin ABI. Its API can change, and it
does not expose commands, permissions, settings, storage, block reads or
writes, or most of the rest of the ABI. Use the Rust or C++ SDK for production
plugins. This page describes `lua-host` 0.7.0 as implemented in
`tools/lua-host`.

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
cp tools/lua-host/main.lua tools/lua-host/util.lua plugins/lua-host/files/
```

The Lua host only sees this store, not the rest of `plugins/lua-host/`.

Start the server, or load the module with `/tuff plugin load lua-host`. The
`load` argument is the module's file name without `.wasm`, not the plugin id;
the id in the manifest is `lua-host`.

Nothing a plugin requests is allowed until it is granted. This plugin needs
`files` to read its scripts and `player-write` to message players, change their
inventory or open menus:

```text
/tuff plugin grant lua-host files all-requested
/tuff plugin grant lua-host player-write all-requested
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
    player:tell_minimessage("<yellow>Welcome, " .. player.name .. "!")
end

return M
```

```lua
-- plugins/lua-host/files/main.lua
local greet = require("greet")

tuff.on("join", function(ctx)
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

## The `tuff` API

| Call | Purpose |
|---|---|
| `tuff.log(level, message)` | Write to the server log. Levels: `"info"`, `"warn"`, `"error"`, `"debug"`; anything else is `info`. |
| `tuff.broadcast(text)` | Send a plain chat message to every player. |
| `tuff.player_by_name(name)` | An online player object, or `nil`. The name must match exactly. |
| `tuff.on(event, handler)` | Register the handler for an event. |
| `tuff.after(ticks, fn)` | Run `fn` once after a delay. |
| `tuff.every(ticks, fn)` | Run `fn` repeatedly until the script is reloaded or unloaded. |
| `tuff.menu.open/update/close` | Chest menus; see below. |

## Events

`tuff.on(event, fn)` registers one handler per event name. A second call for
the same event **replaces** the first, so keep all logic for an event in one
function.

The handler receives one context table. Player events put a player object in
`ctx.player`; the context itself is not a player. Call
`ctx.player:tell_minimessage(...)`, not `ctx:tell_minimessage(...)`.

| Event | Context fields | `ctx.player` |
|---|---|---|
| `chat` | `name`, `message` | yes |
| `join` | `name` | yes |
| `leave` | `name` | yes |
| `block_break` | `x`, `y`, `z`, `dimension`, `state` | usually, but may be `nil` |
| `block_place` | `x`, `y`, `z`, `dimension`, `state` | usually, but may be `nil` |
| `bed_sleep` | `x`, `y`, `z`, `dimension` | yes |
| `menu_click` | `menu`, `slot`, `click` | yes |
| `menu_close` | `menu` | yes |

Every context field is a Lua **string**, including coordinates and menu slots.
Compare a slot as `ctx.slot == "0"`. When an API needs a number, `ctx.slot + 0`
turns a numeric string into one.

`menu_click` has these `click` values: `left`, `right`, `shift-left`,
`shift-right`, `middle`, `drop`, `drop-all`, `hotbar-swap`, `double` and
`drag`.

Handlers observe events; they cannot cancel or change them. Block events
arrive after the change, menu clicks never move an item by themselves, and a
chat handler cannot suppress the chat message.

```lua
tuff.log("info", "scripts loaded")

tuff.on("join", function(ctx)
    ctx.player:tell_minimessage("<green>Welcome, " .. ctx.name .. "!")
    ctx.player:show_title("Welcome", "Enjoy your stay", 10, 70, 20)
end)

tuff.on("chat", function(ctx)
    if ctx.message == "!ping" then
        ctx.player:tell("pong")
    end
end)

tuff.on("block_break", function(ctx)
    if ctx.player then
        tuff.log("info", ctx.player.name .. " broke " .. ctx.state
            .. " at " .. ctx.x .. " " .. ctx.y .. " " .. ctx.z)
    end
end)
```

## Player objects

`ctx.player` and `tuff.player_by_name(name)` return a table with `name` and
`uuid` fields plus these methods:

| Method | Effect |
|---|---|
| `player:tell(text)` | Plain chat message. |
| `player:tell_minimessage(text)` | Chat message parsed as MiniMessage. |
| `player:title(text)` | Title with the default timings (10, 70, 20 ticks). |
| `player:show_title(title[, subtitle[, fade_in, stay, fade_out]])` | Title with optional subtitle; give all three timings or none. |
| `player:clear_title()` | Remove the current title. |
| `player:action_bar(text)` | Action bar message. |
| `player:give(item[, count])` | Give an item; `count` defaults to 1. What does not fit drops at the player's feet. |
| `player:take(item[, count[, all_or_nothing]])` | Remove an item; `count` defaults to 1, `all_or_nothing` to false. |
| `player:clear_inventory()` | Empty the inventory. |
| `player:heal([health[, food]])` | Set health and/or food. `heal(20, 20)` restores both. |
| `player:set_game_mode(mode)` | `"survival"`, `"creative"`, `"adventure"` or `"spectator"`; anything else means survival. |
| `player:teleport(dimension, x, y, z[, yaw, pitch])` | Teleport to a dimension and position. Rotation is applied only when both yaw and pitch are given. |

Player methods return nothing and swallow errors. An unknown item id, an
offline player or a missing grant fails silently, so validate what you can and
keep a `tuff.log` line nearby while developing.

```lua
local target = tuff.player_by_name("Steve")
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
receive no arguments and no context, so use `tuff.player_by_name` or captured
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
| `tuff.menu.open(player, id, rows, title, items)` | `true` when opened. `rows` is 1 to 6. |
| `tuff.menu.update(player, slot, item)` | `true` when updated. `item` is a menu item table, or `nil` to empty the slot. |
| `tuff.menu.close(player)` | Close the player's menu. |

`player` may also be a UUID string. `id` is a string you choose; the same value
appears as `ctx.menu` in the click and close events.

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
        if not tuff.menu.open(ctx.player, "shop", 1, "Shop", items) then
            ctx.player:tell("The shop could not be opened.")
        end
    end
end)

tuff.on("menu_click", function(ctx)
    if ctx.menu ~= "shop" then
        return
    end
    if ctx.slot == "0" then
        ctx.player:give("minecraft:stone", 8)
    elseif ctx.slot == "8" then
        tuff.menu.close(ctx.player)
    end
end)
```

## Text formatting

Only `tell_minimessage` parses MiniMessage markup such as `<green>` and
`<gray>`. `tell`, `broadcast`, titles, action bars, menu titles and item names
are plain text: MiniMessage tags appear literally, while legacy `§` formatting
codes render. There is no `tuff.minimessage_parse` and no
`tuff.broadcast_minimessage`.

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

- No commands, permissions, settings or persistent storage.
- No block or world reads or writes, entity queries, inventory reads, or a list
  of online players.
- No event cancellation or mutation.
- No asynchronous work; timers are the only deferral.
- One handler per event, and player methods cannot report failure.
- Runtime errors in handlers are not reported. Wrap risky work in `pcall` and
  log the result while developing.
- Scripts have no Lua-level instruction budget. A runaway loop keeps the
  plugin busy until the sandbox's fuel limit stops it; keep handlers small.

## Troubleshooting

| Symptom | Check |
|---|---|
| Nothing happens | `files` and `player-write` grants, the script directory `plugins/lua-host/files/`, a root `main.lua`, and the server log. |
| `lua-host: main.lua error: ...` | Any `.lua` file under the directory can have the syntax error, even one nothing requires. |
| `module not found` | The module is a `.lua` file, `require` uses its base name without the suffix, and the names are unique. |
| MiniMessage tags show up literally | Use `tell_minimessage`; titles, action bars, broadcasts and menus are plain text. |
| `ctx:tell` is nil | The context is not a player. Use `ctx.player:tell`. |
| A chat handler stopped working | A later `tuff.on("chat", ...)` replaced it. |
| A menu will not open | Check the grants, item id, count, lore count and text length. |
| A menu click compares wrong | `ctx.slot` is a string; compare it with `"0"`, or use `ctx.slot + 0`. |

## See also

- [WebAssembly plugins](plugins.md) for the stable plugin ABI, grants and the
  `/tuff plugin` commands.
- [`crates/tuff-plugin-sdk/GUIDE.md`](../crates/tuff-plugin-sdk/GUIDE.md) for
  writing a plugin in Rust.
