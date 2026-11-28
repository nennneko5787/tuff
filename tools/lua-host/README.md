# lua-host (prototype)

A prototype that lets you write plugin logic in **Lua 5.4** and hot-reload it.
It embeds a Lua VM (`mlua`, vendored) in a WebAssembly plugin, loads
`main.lua` from the plugin directory, and forwards chat/join/leave to the
script.

> Prototype: only events + logging are wired. Commands cannot be registered
> from Lua (the ABI allows that only in `register`), and the `mlua` vendored
> build compiles C, so the wasm target needs a C toolchain (clang) available.

## Build

```sh
cargo build --release --target wasm32-unknown-unknown --manifest-path tools/lua-host/Cargo.toml
mkdir -p plugins/lua-host
cp tools/lua-host/target/wasm32-unknown-unknown/release/lua_host.wasm plugins/lua-host/
cp tools/lua-host/main.lua plugins/lua-host/
```

The plugin reads `main.lua` from its own directory (`plugins/lua-host/`).

## Use

Start the server, then:

```
/tuff plugin load lua-host
```

The script's `on_chat` / `on_join` / `on_leave` are called with a table
(`{ name = ..., message = ... }`), and `tuff.log(level, message)` writes to the
server log (`level` = `"info" | "warn" | "error" | "debug"`).

## Hot reload

Edit `plugins/lua-host/main.lua`, then:

```
/tuff plugin reload lua-host
```

The module is re-instantiated and `main.lua` is read again.

## Next steps (if this direction is kept)

- Register a fixed set of commands in `register()` and dispatch to Lua
  functions by name (since dynamic registration is not allowed).
- Add a `tuff.command(name, fn)` shim backed by a pre-declared command table.
- Swap `mlua` (C) for a pure-Rust Lua VM (e.g. `piccolo`) to drop the C
  toolchain requirement and shrink the module.
- Expose more of the SDK (`world`, `items`, `store`, timers) to Lua.