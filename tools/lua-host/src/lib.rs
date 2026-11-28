// SPDX-License-Identifier: MIT
//! A prototype Lua scripting host for tuff.
//!
//! It embeds Lua 5.4 (`mlua`, vendored) in a WebAssembly plugin, loads every
//! `.lua` file under the plugin directory (so scripts can be split across
//! files/folders and use `require("name")`), and forwards events to the
//! script's `tuff.on(event, fn)` handlers. `tuff.log(level, message)` writes to
//! the server log.
//!
//! Hot reload: edit any `.lua` file, then `/tuff plugin reload lua-host`.
//!
//! Prototype: `mlua` vendored compiles C, so the wasm target needs a C
//! toolchain (clang). The `tuff` API is intentionally small; it is meant to be
//! extended (commands, world, items, store, timers, ...).

#![deny(deprecated)]

use std::cell::RefCell;
use std::collections::HashMap;

use mlua::{Function, Lua, Table};
use tuff_plugin_sdk::files;
use tuff_plugin_sdk::prelude::*;

thread_local! {
    static LUA: RefCell<Option<Lua>> = const { RefCell::new(None) };
    /// Preloaded `.lua` sources by relative path, read once at `enable`.
    static SOURCES: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

fn with_lua<R>(f: impl FnOnce(&Lua) -> R) -> Option<R> {
    LUA.with(|cell| {
        let borrow = cell.borrow();
        borrow.as_ref().map(f)
    })
}

/// Installs the `tuff` table and a `require` that loads from `SOURCES`.
fn install(lua: &Lua) {
    // require("foo.bar") -> foo/bar.lua, cached in __loaded.
    let require = lua
        .create_function(|lua, name: String| -> mlua::Result<Table> {
            let path = format!("{}.lua", name.replace('.', "/"));
            let loaded: Table = lua
                .globals()
                .get("__loaded")
                .unwrap_or_else(|_| lua.create_table().unwrap());
            if let Ok(module) = loaded.get::<_, Table>(name.as_str()) {
                return Ok(module);
            }
            let source = SOURCES
                .with(|sources| sources.borrow().get(&path).cloned())
                .ok_or_else(|| mlua::Error::RuntimeError(format!("module {name} not found")))?;
            let module: Table = lua.load(&source).eval()?;
            loaded.set(name.as_str(), module.clone())?;
            lua.globals().set("__loaded", loaded)?;
            Ok(module)
        })
        .expect("create require");
    lua.globals().set("require", require).expect("set require");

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

    // tuff.on(event, fn): store the handler in tuff._handlers.
    let on = lua
        .create_function(|lua, (event, handler): (String, Function)| -> mlua::Result<()> {
            let tuff: Table = lua.globals().get("tuff")?;
            let handlers: Table = tuff
                .get("_handlers")
                .unwrap_or_else(|_| lua.create_table().unwrap());
            handlers.set(event, handler)?;
            tuff.set("_handlers", handlers)?;
            Ok(())
        })
        .expect("create tuff.on");
    tuff.set("on", on).expect("set tuff.on");

    tuff.set("_handlers", lua.create_table().unwrap()).ok();
    lua.globals().set("tuff", tuff).expect("set global tuff");
}

fn call_handler(lua: &Lua, event: &str, fields: &[(&str, String)]) {
    let tuff: Table = match lua.globals().get("tuff") {
        Ok(tuff) => tuff,
        Err(_) => return,
    };
    let handlers: Table = match tuff.get("_handlers") {
        Ok(handlers) => handlers,
        Err(_) => return,
    };
    let handler: Function = match handlers.get(event) {
        Ok(handler) => handler,
        Err(_) => return,
    };
    let table = lua.create_table().expect("create event table");
    for (key, value) in fields {
        table.set(*key, value.clone()).ok();
    }
    if let Err(error) = handler.call::<_, ()>(table) {
        log(Level::Warn, &format!("lua {event} handler failed: {error}"));
    }
}

fn load_script(sources: HashMap<String, String>) {
    let main = sources.get("main.lua").cloned().unwrap_or_default();
    LUA.with(|cell| {
        let lua = Lua::new();
        install(&lua);
        if let Err(error) = lua.load(&main).exec() {
            log(Level::Error, &format!("lua-host: main.lua error: {error}"));
            return;
        }
        *cell.borrow_mut() = Some(lua);
        log(Level::Info, "lua-host: scripts loaded");
    });
}

/// Reads every `.lua` file under the plugin directory (recursively).
async fn read_sources() -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut queue = vec![String::new()];
    while let Some(dir) = queue.pop() {
        let entries = match files::list_dir(&dir).await {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries {
            let path = if dir.is_empty() {
                entry.name.clone()
            } else {
                format!("{dir}/{}", entry.name)
            };
            if entry.is_dir {
                queue.push(path);
            } else if path.ends_with(".lua") {
                if let Ok(source) = files::read_string(&path).await {
                    out.insert(path, source);
                }
            }
        }
    }
    out
}

struct LuaHost;

impl Plugin for LuaHost {
    fn register() -> Result<(), String> {
        on::<ev::Chat>(|chat| {
            with_lua(|lua| {
                call_handler(
                    lua,
                    "chat",
                    &[
                        ("name", chat.player.name.clone()),
                        ("message", chat.message.clone()),
                    ],
                );
            });
        })?;

        on::<ev::Join>(|player| {
            with_lua(|lua| call_handler(lua, "join", &[("name", player.name.clone())]));
        })?;

        on::<ev::Leave>(|player| {
            with_lua(|lua| call_handler(lua, "leave", &[("name", player.name.clone())]));
        })?;

        on::<ev::BlockBreak>(|block| {
            with_lua(|lua| {
                call_handler(
                    lua,
                    "block_break",
                    &[
                        ("x", block.pos.x.to_string()),
                        ("y", block.pos.y.to_string()),
                        ("z", block.pos.z.to_string()),
                        ("state", block.state.clone()),
                    ],
                );
            });
        })?;

        on::<ev::BlockPlace>(|block| {
            with_lua(|lua| {
                call_handler(
                    lua,
                    "block_place",
                    &[
                        ("x", block.pos.x.to_string()),
                        ("y", block.pos.y.to_string()),
                        ("z", block.pos.z.to_string()),
                        ("state", block.state.clone()),
                    ],
                );
            });
        })?;

        Ok(())
    }

    fn enable() {
        spawn(async move {
            let sources = read_sources().await;
            SOURCES.with(|cell| *cell.borrow_mut() = sources.clone());
            load_script(sources);
        });
    }

    fn disable() {
        LUA.with(|cell| *cell.borrow_mut() = None);
        SOURCES.with(|cell| cell.borrow_mut().clear());
    }
}

plugin!(LuaHost {
    id: "lua-host",
    version: "0.2.0",
    description = "Runs main.lua + require() modules (Lua 5.4) and forwards events",
    caps: [
        files("4 MiB", "Reads the Lua scripts"),
    ],
});