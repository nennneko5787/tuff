// SPDX-License-Identifier: MIT
//! A prototype Lua scripting host for tuff.
//!
//! It embeds Lua 5.4 (`mlua`, vendored) in a WebAssembly plugin, loads every
//! `.lua` file under the plugin directory (scripts can be split across
//! files/folders and use `require("name")`), and exposes a `tuff` API plus
//! `tuff.on(event, fn)` handlers. Players are passed as objects with methods
//! (`player:tell`, `player:tell_minimessage`, `player:give`, ...).
//!
//! Hot reload: edit any `.lua` file, then `/tuff plugin reload lua-host`.
//!
//! Prototype: `mlua` vendored compiles C, so the wasm target needs a C
//! toolchain (clang). The API covers what the plugin ABI exposes; acting as a
//! player (chat/break/place) and client-side block display are not in the ABI.

#![deny(deprecated)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use mlua::{Function, Lua, Table};
use tuff_plugin_sdk::files;
use tuff_plugin_sdk::prelude::*;
use tuff_plugin_sdk::world::acting;

thread_local! {
    static LUA: RefCell<Option<Lua>> = const { RefCell::new(None) };
    /// Preloaded `.lua` sources by relative path, read once at `enable`.
    static SOURCES: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
}

fn with_lua<R>(f: impl FnOnce(&Lua) -> R) -> Option<R> {
    LUA.with(|cell| {
        let borrow = cell.borrow();
        borrow.as_ref().map(f)
    })
}

fn tuff_table(lua: &Lua) -> Table {
    lua.globals()
        .get::<_, Table>("tuff")
        .expect("tuff table installed")
}

/// A Lua table for a player, with methods bound to that player.
fn make_player(lua: &Lua, player: &Player) -> Table {
    let table = lua.create_table().expect("create player table");
    table.set("name", player.name.clone()).ok();
    table.set("uuid", format!("{:?}", player.uuid)).ok();

    let p = player.clone();
    table
        .set(
            "tell",
            lua.create_function(move |_, text: String| -> mlua::Result<()> {
                p.tell(text)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))
            })
            .unwrap(),
        )
        .ok();

    let p = player.clone();
    table
        .set(
            "tell_minimessage",
            lua.create_function(move |_, text: String| -> mlua::Result<()> {
                p.tell_minimessage(&text)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))
            })
            .unwrap(),
        )
        .ok();

    let p = player.clone();
    table
        .set(
            "action_bar",
            lua.create_function(move |_, text: String| -> mlua::Result<()> {
                p.action_bar(Span::new(text))
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))
            })
            .unwrap(),
        )
        .ok();

    let p = player.clone();
    table
        .set(
            "give",
            lua.create_function(move |_, (item, count): (String, u32)| -> mlua::Result<()> {
                p.give(&item, count)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))
            })
            .unwrap(),
        )
        .ok();

    let p = player.clone();
    table
        .set(
            "teleport",
            lua.create_function(move |_, (x, y, z): (f64, f64, f64)| -> mlua::Result<()> {
                let Some(world) = acting::world() else { return Ok(()) };
                p.teleport(&world, Vec3 { x, y, z }, None)
                    .map_err(|e| mlua::Error::RuntimeError(e.to_string()))
            })
            .unwrap(),
        )
        .ok();

    table
}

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
            let tuff = tuff_table(lua);
            let handlers: Table = tuff
                .get("_handlers")
                .unwrap_or_else(|_| lua.create_table().unwrap());
            handlers.set(event, handler)?;
            tuff.set("_handlers", handlers)?;
            Ok(())
        })
        .expect("create tuff.on");
    tuff.set("on", on).expect("set tuff.on");

    // tuff.broadcast(text): every player.
    let broadcast = lua
        .create_function(|_, text: String| {
            broadcast(&text);
            Ok(())
        })
        .expect("create tuff.broadcast");
    tuff.set("broadcast", broadcast).expect("set tuff.broadcast");

    // tuff.broadcast_minimessage(text): MiniMessage to everyone.
    let broadcast_mm = lua
        .create_function(|_, text: String| -> mlua::Result<()> {
            tuff_plugin_sdk::world::broadcast_minimessage(&text)
                .map_err(|e| mlua::Error::RuntimeError(e.to_string()))
        })
        .expect("create tuff.broadcast_minimessage");
    tuff.set("broadcast_minimessage", broadcast_mm).ok();

    // tuff.minimessage_parse(text) -> component JSON.
    let mm_parse = lua
        .create_function(|_, text: String| -> mlua::Result<String> {
            tuff_plugin_sdk::world::minimessage_parse(&text).map_err(mlua::Error::RuntimeError)
        })
        .expect("create tuff.minimessage_parse");
    tuff.set("minimessage_parse", mm_parse).ok();

    // tuff.player_by_name(name) -> player object or nil.
    let by_name = lua
        .create_function(|lua, name: String| -> mlua::Result<Option<Table>> {
            Ok(tuff_plugin_sdk::world::player_by_name(&name)
                .map(|player| make_player(lua, &player)))
        })
        .expect("create tuff.player_by_name");
    tuff.set("player_by_name", by_name).ok();

    // tuff.block_get(x, y, z) -> state string (acting player's dimension).
    let block_get = lua
        .create_function(|_, (x, y, z): (i32, i32, i32)| -> mlua::Result<Option<String>> {
            let Some(world) = acting::world() else { return Ok(None) };
            world
                .block(BlockPos::new(x, y, z))
                .map(Some)
                .map_err(|e| mlua::Error::RuntimeError(e.to_string()))
        })
        .expect("create tuff.block_get");
    tuff.set("block_get", block_get).expect("set tuff.block_get");

    // tuff.block_set(x, y, z, state): world write (not as a player).
    let block_set = lua
        .create_function(|_, (x, y, z, state): (i32, i32, i32, String)| -> mlua::Result<()> {
            let Some(world) = acting::world() else { return Ok(()) };
            world
                .set_block(BlockPos::new(x, y, z), &state)
                .map_err(|e| mlua::Error::RuntimeError(e.to_string()))
        })
        .expect("create tuff.block_set");
    tuff.set("block_set", block_set).expect("set tuff.block_set");

    // tuff.every(ticks, fn) / tuff.after(ticks, fn): timers.
    let every_fn = lua
        .create_function(|lua, (ticks, handler): (u64, Function)| -> mlua::Result<()> {
            let id = store_timer(lua, handler)?;
            every(ticks, move || with_lua(|lua| call_timer(lua, id)));
            Ok(())
        })
        .expect("create tuff.every");
    tuff.set("every", every_fn).expect("set tuff.every");

    let after_fn = lua
        .create_function(|lua, (ticks, handler): (u64, Function)| -> mlua::Result<()> {
            let id = store_timer(lua, handler)?;
            after(ticks, move || with_lua(|lua| call_timer(lua, id)));
            Ok(())
        })
        .expect("create tuff.after");
    tuff.set("after", after_fn).expect("set tuff.after");

    tuff.set("_handlers", lua.create_table().unwrap()).ok();
    tuff.set("_timers", lua.create_table().unwrap()).ok();
    lua.globals().set("tuff", tuff).expect("set global tuff");
}

fn store_timer(lua: &Lua, handler: Function) -> mlua::Result<u64> {
    let tuff = tuff_table(lua);
    let timers: Table = tuff
        .get("_timers")
        .unwrap_or_else(|_| lua.create_table().unwrap());
    let id = NEXT_ID.with(|cell| {
        let id = cell.get();
        cell.set(id + 1);
        id
    });
    timers.set(id, handler)?;
    tuff.set("_timers", timers)?;
    Ok(id)
}

fn call_timer(lua: &Lua, id: u64) {
    let tuff = tuff_table(lua);
    let timers: Table = match tuff.get("_timers") {
        Ok(timers) => timers,
        Err(_) => return,
    };
    let handler: Function = match timers.get(id) {
        Ok(handler) => handler,
        Err(_) => return,
    };
    if let Err(error) = handler.call::<_, ()>(()) {
        log(Level::Warn, &format!("lua timer {id} failed: {error}"));
    }
}

fn call_handler(lua: &Lua, event: &str, table: Table) {
    let tuff = tuff_table(lua);
    let handlers: Table = match tuff.get("_handlers") {
        Ok(handlers) => handlers,
        Err(_) => return,
    };
    let handler: Function = match handlers.get(event) {
        Ok(handler) => handler,
        Err(_) => return,
    };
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
                let table = make_player(lua, &chat.player);
                table.set("message", chat.message.clone()).ok();
                call_handler(lua, "chat", table);
            });
        })?;

        on::<ev::Join>(|player| {
            with_lua(|lua| {
                let table = make_player(lua, &player);
                call_handler(lua, "join", table);
            });
        })?;

        on::<ev::Leave>(|player| {
            with_lua(|lua| {
                let table = make_player(lua, &player);
                call_handler(lua, "leave", table);
            });
        })?;

        on::<ev::BlockBreak>(|block| {
            with_lua(|lua| {
                let table = lua.create_table().expect("block table");
                table.set("x", block.pos.x).ok();
                table.set("y", block.pos.y).ok();
                table.set("z", block.pos.z).ok();
                table.set("state", block.state.clone()).ok();
                call_handler(lua, "block_break", table);
            });
        })?;

        on::<ev::BlockPlace>(|block| {
            with_lua(|lua| {
                let table = lua.create_table().expect("block table");
                table.set("x", block.pos.x).ok();
                table.set("y", block.pos.y).ok();
                table.set("z", block.pos.z).ok();
                table.set("state", block.state.clone()).ok();
                call_handler(lua, "block_place", table);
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
    version: "0.4.0",
    description = "Runs main.lua + require() modules (Lua 5.4) with a broad tuff API",
    caps: [
        files("4 MiB", "Reads the Lua scripts"),
    ],
});