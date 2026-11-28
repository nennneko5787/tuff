# lua-host (prototype)

Write plugin logic in **Lua 5.4** and hot-reload it. The plugin embeds a Lua
VM (`mlua`, vendored) in WebAssembly, loads **every `.lua` file** under its
directory (split code across files/folders with `require("name")`), and
exposes a `tuff` API plus `tuff.on(event, fn)` handlers. Players are passed as
objects with methods.

> Prototype. `mlua` vendored compiles C, so the wasm target needs a C
> toolchain (clang). The ABI does not expose acting as a player
   (chat/break/place) or client-side block display.

## Build & install

```sh
cargo build --release --target wasm32-unknown-unknown --manifest-path tools/lua-host/Cargo.toml
mkdir -p plugins/lua-host
cp tools/lua-host/target/wasm32-unknown-unknown/release/lua_host.wasm plugins/lua-host/
cp tools/lua-host/*.lua plugins/lua-host/
```

The plugin reads every `.lua` file in its own directory (`plugins/lua-host/`),
recursively.

## Script API

Events (`tuff.on(event, fn)`) — the handler gets a **player object** (or a
block table):

| event | argument |
|-------|----------|
| `chat` | player object + `.message` |
| `join` / `leave` | player object |
| `block_break` / `block_place` | `{ x, y, z, state }` |

Player object: `player:tell(text)`, `player:tell_minimessage(text)`,
`player:action_bar(text)`, `player:give(item, count)`, `player:teleport(x, y, z)`,
plus `.name` and `.uuid`.

Actions:

- `tuff.log(level, message)` — `"info" | "warn" | "error" | "debug"`.
- `tuff.broadcast(text)` / `tuff.broadcast_minimessage(text)` — everyone.
- `tuff.player_by_name(name)` → player object or `nil`.
- `tuff.minimessage_parse(text)` → component JSON.
- `tuff.block_get(x, y, z)` / `tuff.block_set(x, y, z, state)`.
- `tuff.every(ticks, fn)` / `tuff.after(ticks, fn)` — timers (20 ticks = 1s).
- `require("name")` — `name.lua` (dots → `/`), cached.

## Hot reload

Edit any `.lua` file, then `/tuff plugin reload lua-host`.

## Notes

- `player:tell`/`give`/`teleport` act on that player; `teleport` uses the
  acting player's dimension.
- MiniMessage is parsed by the host (`tuff.tell_minimessage` /
  `player:tell_minimessage` / `tuff.broadcast_minimessage`).
- Not in the ABI: acting as a player (chat/break/place), per-client block
  display, and arbitrary-dimension teleport for a non-acting player.

## Next steps

- A fixed command table in `register()` dispatching to Lua functions.
- Swap `mlua` (C) for a pure-Rust VM (e.g. `piccolo`) to drop the C
  toolchain requirement.
- Expose `store` (per-plugin storage), `items`, and more `world` calls.