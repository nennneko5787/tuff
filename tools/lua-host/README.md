# lua-host (prototype)

Write plugin logic in **Lua 5.4** and hot-reload it. The plugin embeds a Lua
VM (`mlua`, vendored) in WebAssembly, loads **every `.lua` file** under its
directory (split code across files/folders with `require("name")`), and
exposes a `tuff` API plus `tuff.on(event, fn)` handlers.

> Prototype. `mlua` vendored compiles C, so the wasm target needs a C
> toolchain (clang).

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

Events (`tuff.on(event, fn)`):

| event | table |
|-------|-------|
| `chat` | `{ name, message }` |
| `join` / `leave` | `{ name }` |
| `block_break` / `block_place` | `{ x, y, z, state }` |

Actions:

- `tuff.log(level, message)` — `"info" | "warn" | "error" | "debug"`.
- `tuff.broadcast(text)` — every player.
- `tuff.tell(text)` — the acting player (the event/command's player).
- `tuff.action_bar(text)` — the acting player.
- `tuff.block_get(x, y, z)` → state string (acting player's dimension).
- `tuff.block_set(x, y, z, state)` — world write (not as a player).
- `tuff.give(item, count)` — the acting player.
- `tuff.teleport(x, y, z)` — the acting player.
- `tuff.every(ticks, fn)` / `tuff.after(ticks, fn)` — timers (20 ticks = 1s).
- `require("name")` — `name.lua` (dots → `/`), cached.

## Hot reload

Edit any `.lua` file, then `/tuff plugin reload lua-host`.

## What is **not** possible (ABI limits)

The plugin ABI is deliberately narrow, so these Paper/Spigot-style features
are **not** available to a plugin:

- **Acting as a player** (`Player#chat`, `Player#breakBlock`,
  `Player#placeBlock`): the ABI has no way to make a real player perform
  actions; `block_set` writes the world directly, not "as the player".
- **Showing a block to one client** (client-side block change): not exposed;
  only world `set_block`.
- **MiniMessage parsing**: not exposed to plugins (only plain text / the
  SDK's `Span`/`Styled` builders). Rich text can be built with those, but not
  parsed from a MiniMessage string here.
- **Arbitrary player lookup** (act on a player who is not the event/command's
  player): no lookup API; actions target the acting player.

## Next steps

- A fixed command table in `register()` dispatching to Lua functions
  (dynamic command registration is not allowed by the ABI).
- Swap `mlua` (C) for a pure-Rust VM (e.g. `piccolo`) to drop the C
  toolchain requirement.
- Expose `store` (per-plugin storage), `items`, and more `world` calls.