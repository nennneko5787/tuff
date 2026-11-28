# lua-host (prototype)

Write plugin logic in **Lua 5.4** and hot-reload it. The plugin embeds a Lua
VM (`mlua`, vendored) in WebAssembly, loads **every `.lua` file** under its
directory (so you can split code across files/folders and use
`require("name")`), and forwards events to `tuff.on(event, fn)` handlers.

> Prototype. `mlua` vendored compiles C, so the wasm target needs a C
> toolchain (clang). The `tuff` API is intentionally small and meant to grow
> (commands, world, items, store, timers, ...).

## Build & install

```sh
cargo build --release --target wasm32-unknown-unknown --manifest-path tools/lua-host/Cargo.toml
mkdir -p plugins/lua-host
cp tools/lua-host/target/wasm32-unknown-unknown/release/lua_host.wasm plugins/lua-host/
cp tools/lua-host/main.lua tools/lua-host/util.lua plugins/lua-host/
```

The plugin reads every `.lua` file in its own directory (`plugins/lua-host/`),
recursively.

## Script API

- `tuff.log(level, message)` — `level` = `"info" | "warn" | "error" | "debug"`.
- `tuff.on(event, fn)` — `event` = `"chat" | "join" | "leave" | "block_break" | "block_place"`.
  The handler gets a table:
  - chat: `{ name, message }`
  - join/leave: `{ name }`
  - block_break/block_place: `{ x, y, z, state }`
- `require("name")` — loads `name.lua` (dots become `/`, so `require("util")`
  → `util.lua`, `require("lib.util")` → `lib/util.lua`), cached.

## Hot reload

Edit any `.lua` file, then:

```
/tuff plugin reload lua-host
```

The module is re-instantiated and every script is read again.

## Next steps

- Register a fixed command table in `register()` and dispatch to Lua
  functions (dynamic command registration is not allowed by the ABI).
- Expose more of the SDK: `world` (blocks/teleport), `items`, `store`,
  timers (`every`/`after`), settings, `broadcast`.
- Swap `mlua` (C) for a pure-Rust VM (e.g. `piccolo`) to drop the C
  toolchain requirement.