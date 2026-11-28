// SPDX-License-Identifier: MIT
//! A prototype Lua scripting host for tuff.
//!
//! It embeds a Lua 5.4 VM (`mlua`, vendored) in a WebAssembly plugin, loads
//! `main.lua` from the plugin directory, and forwards chat/join/leave events to
//! the script's global `on_chat` / `on_join` / `on_leave` functions. The script
//! can log through `tuff.log(level, message)`.
//!
//! Hot reload: edit `main.lua`, then `/tuff plugin reload lua-host` (the module
//! is re-instantiated and `enable` reads the script again).
//!
//! Prototype only: commands cannot be registered from Lua (the ABI allows that
//! only in `register`), so this covers events and logging. The `mlua` vendored
//! build compiles C, so the wasm target needs a C toolchain (clang) available.

#![deny(deprecated)]

use std::cell::RefCell;

use mlua::{Function, Lua};
use tuff_plugin_sdk::files;
use tuff_plugin_sdk::prelude::*;

thread_local! {
    static LUA: RefCell<Option<Lua>> = const { RefCell::new(None) };
}

fn with_lua<R>(f: impl FnOnce(&Lua) -> R) -> Option<R> {
    LUA.with(|cell| {
        let borrow = cell.borrow();
        borrow.as_ref().map(f)
    })
}

/// Installs the `tuff` table the script calls.
fn install(lua: &Lua) {
    let tuff = lua.create_table().expect("create tuff table");
    let log = lua
        .create_function(|_, (level, message): (String, String)| {
            let level = match level.as_str() {
                "error" => Level::Error,
                "warn" => Level::Warn,
                "debug" => Level::Debug,
                _ => Level::Info,
            };
            log(level, &message);
            Ok(())
        })
        .expect("create tuff.log");
    tuff.set("log", log).expect("set tuff.log");
    lua.globals().set("tuff", tuff).expect("set global tuff");
}

fn call_global(lua: &Lua, name: &str, fields: &[(&str, String)]) {
    let Ok(function) = lua.globals().get::<_, Function>(name) else {
        return;
    };
    let table = lua.create_table().expect("create event table");
    for (key, value) in fields {
        table.set(*key, value.clone()).ok();
    }
    if let Err(error) = function.call::<_, ()>(table) {
        log(Level::Warn, &format!("lua {name} failed: {error}"));
    }
}

fn load_script(source: &str) {
    LUA.with(|cell| {
        let lua = Lua::new();
        install(&lua);
        if let Err(error) = lua.load(source).exec() {
            log(Level::Error, &format!("lua-host: script error: {error}"));
            return;
        }
        *cell.borrow_mut() = Some(lua);
        log(Level::Info, "lua-host: main.lua loaded");
    });
}

struct LuaHost;

impl Plugin for LuaHost {
    fn register() -> Result<(), String> {
        on::<ev::Chat>(|chat| {
            with_lua(|lua| {
                call_global(
                    lua,
                    "on_chat",
                    &[
                        ("name", chat.player.name.clone()),
                        ("message", chat.message.clone()),
                    ],
                );
            });
        })?;

        on::<ev::Join>(|player| {
            with_lua(|lua| {
                call_global(lua, "on_join", &[("name", player.name.clone())]);
            });
        })?;

        on::<ev::Leave>(|player| {
            with_lua(|lua| {
                call_global(lua, "on_leave", &[("name", player.name.clone())]);
            });
        })?;

        Ok(())
    }

    fn enable() {
        spawn(async move {
            match files::read_string("main.lua").await {
                Ok(source) => load_script(&source),
                Err(error) => log(
                    Level::Warn,
                    &format!("lua-host: cannot read main.lua: {error}"),
                ),
            }
        });
    }

    fn disable() {
        LUA.with(|cell| *cell.borrow_mut() = None);
    }
}

plugin!(LuaHost {
    id: "lua-host",
    version: "0.1.0",
    description: "Runs main.lua (Lua 5.4) and forwards chat/join/leave to it",
    caps: [
        files("1 MiB", "Reads the Lua script"),
    ],
});