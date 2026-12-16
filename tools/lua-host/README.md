# lua-host (prototype)

A prototype runtime plugin that runs Lua scripts with a small `tuff` API. It
embeds [piccolo](https://github.com/kyren/piccolo), a pure-Rust Lua VM, so the
WebAssembly build needs no C toolchain.

The full guide -- installation, events, player actions, timers, menus, the Lua
environment and current limits -- is in
[`docs/lua-scripting.md`](../../docs/lua-scripting.md).

```sh
cargo build --release --target wasm32-unknown-unknown \
    --manifest-path tools/lua-host/Cargo.toml
mkdir -p plugins/lua-host/files
cp tools/lua-host/target/wasm32-unknown-unknown/release/lua_host.wasm \
    plugins/lua-host.wasm
cp tools/lua-host/*.lua tools/lua-host/.luarc.json plugins/lua-host/files/
```

`tuff.d.lua` + `.luarc.json` give VSCode (LuaLS) type and argument hints when
you open the scripts folder: argument names/types as you type, `Location` /
`Player` / `MenuItem` types, and hover docs. See
[`docs/lua-scripting.md`](../../docs/lua-scripting.md) for details.

The module goes in `plugins/`; scripts go in the plugin's file store,
`plugins/lua-host/files/`. Grant the plugin `files`, `player-write` and
`content` (the bundled Team Bed recipe and join/leave text override), then
load `lua-host` or restart:

```text
/tuff plugin grant lua-host files all-requested
/tuff plugin grant lua-host player-write all-requested
/tuff plugin grant lua-host content lua-host
/tuff plugin grant lua-host content minecraft
/tuff plugin load lua-host
```

If the plugin was already loaded when you granted, run
`/tuff plugin reload lua-host` so it reads the scripts.

The sample scripts use the vanilla scoreboard teams (`/team create|join|...`)
and a player's team via `player.team`: placing or sleeping in a bed records it for the
player's team, a `/beds` command lists them, and on respawn the player picks
one of the team's beds to teleport to.

> Prototype: the API is not stable and does not expose permissions, block
> reads or writes, or the rest of the plugin ABI. Slash commands
> (`tuff.command`) and persistent storage (`tuff.store`) are available.
