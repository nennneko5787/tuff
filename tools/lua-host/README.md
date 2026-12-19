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
`plugins/lua-host/files/`. Grant the plugin `files`, `player-write`,
`player-read`, `world-write`, `content` (the bundled Team Base recipe) and
`cross-plugin` (Discord war notifications), then load `lua-host` or restart:

```text
/tuff plugin grant lua-host files all-requested
/tuff plugin grant lua-host player-write all-requested
/tuff plugin grant lua-host player-read all-requested
/tuff plugin grant lua-host world-write all-requested
/tuff plugin grant lua-host content lua-host
/tuff plugin grant lua-host content minecraft
/tuff plugin grant lua-host cross-plugin all-requested
/tuff plugin load lua-host
```

If the plugin was already loaded when you granted, run
`/tuff plugin reload lua-host` so it reads the scripts.

The scripts implement a team base and war game mode with the vanilla
scoreboard teams (`/team create|join|...`) and a player's team via
`player.team`: eight diamonds around a white bed craft a Team Base, placing
it records a base and team respawn point (outside war a base can be broken
to recover the Team Base item and placed again), respawning offers a base
menu with one minute of invisibility/invulnerability and 1/10 damage until
attacking, and an operator starts a war with `/war <team1> <team2>` (enemy
bases glow, new bases and friendly-base breaks are blocked, and destroying
all enemy bases wins). With `discord-srv` loaded and configured, war start,
base destruction and victory/defeat results are also posted to Discord via
the plugin notification interface.

> Prototype: the API is not stable and does not expose the rest of the plugin
> ABI. Slash commands (`tuff.command`), permissions checks, held-item reads,
> runtime damage scaling, simple entity spawning/removal and persistent
> storage (`tuff.store`) are available.
