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
cp tools/lua-host/*.lua plugins/lua-host/files/
```

The module goes in `plugins/`; scripts go in the plugin's file store,
`plugins/lua-host/files/`. Grant the plugin `files` and `player-write`, then
load `lua-host` or restart:

```text
/tuff plugin grant lua-host files all-requested
/tuff plugin grant lua-host player-write all-requested
/tuff plugin load lua-host
```

If the plugin was already loaded when you granted, run
`/tuff plugin reload lua-host` so it reads the scripts.

> Prototype: the API is not stable and does not expose commands, storage,
> block reads or writes, or the rest of the plugin ABI.
