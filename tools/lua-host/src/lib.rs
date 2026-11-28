// SPDX-License-Identifier: MIT
//! A prototype Lua scripting host for tuff, using the pure-Rust `piccolo` VM
//! (so it builds for `wasm32-unknown-unknown` without a C toolchain).
//!
//! Loads every `.lua` file under the plugin directory and runs `main.lua`,
//! exposing a `tuff` table (`tuff.log`, `tuff.on`) and forwarding events to
//! the script's handlers.
//!
//! Hot reload: edit any `.lua` file, then `/tuff plugin reload lua-host`.
//!
//! Prototype: the `tuff` API is intentionally small and meant to grow.

#![deny(deprecated)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use piccolo::{
    Callback, CallbackReturn, Closure, Context, Executor, FromValue, Fuel, Function, FunctionPrototype, Lua,
    Stack, Table, Value,
};
use tuff_plugin_sdk::files;
use tuff_plugin_sdk::prelude::*;

// piccolo -> rand -> getrandom needs a random source on wasm32; the plugin
// sandbox has no browser JS, so provide a small deterministic one.
thread_local! {
    static RNG: Cell<u64> = const { Cell::new(0x9E37_79B9_7F4A_7C15) };
}

fn custom_getrandom(buf: &mut [u8]) -> Result<(), getrandom::Error> {
    RNG.with(|cell| {
        let mut x = cell.get();
        for byte in buf {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *byte = (x & 0xFF) as u8;
        }
        cell.set(x);
    });
    Ok(())
}

getrandom::register_custom_getrandom!(custom_getrandom);

thread_local! {
    static LUA: RefCell<Option<Lua>> = const { RefCell::new(None) };
    static SOURCES: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

fn with_lua<R>(f: impl FnOnce(&mut Lua) -> R) -> Option<R> {
    LUA.with(|cell| {
        let mut borrow = cell.borrow_mut();
        borrow.as_mut().map(f)
    })
}

fn pop_string(stack: &mut Stack) -> String {
    match stack.pop_front() {
        Value::String(s) => s.to_string(),
        _ => String::new(),
    }
}

fn level_of(name: &str) -> Level {
    match name {
        "error" => Level::Error,
        "warn" => Level::Warn,
        "debug" => Level::Debug,
        _ => Level::Info,
    }
}

/// Installs the `tuff` table (log / on) into the globals.
fn install_tuff(ctx: Context) {
    let globals = ctx.globals();
    let tuff = Table::new(&ctx);

    let log_cb = Callback::from_fn(&ctx, |_ctx, _exec, mut stack| {
        let level = pop_string(&mut stack);
        let message = pop_string(&mut stack);
        log(level_of(&level), &message);
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "log", Value::from(log_cb)).ok();

    let on_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let event = pop_string(&mut stack);
        let handler = stack.pop_front();
        let tuff: Table = match ctx.globals().get(ctx, "tuff") { Value::Table(t) => t, _ => return Ok(CallbackReturn::Return) };
        let handlers: Table = match tuff.get(ctx, "_handlers") { Value::Table(t) => t, _ => return Ok(CallbackReturn::Return) };
        handlers.set(ctx, event, handler).ok();
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "on", Value::from(on_cb)).ok();

    let broadcast_cb = Callback::from_fn(&ctx, |_ctx, _exec, mut stack| {
        let text = pop_string(&mut stack);
        broadcast(&text);
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "broadcast", Value::from(broadcast_cb)).ok();

    tuff.set(ctx, "_handlers", Value::from(Table::new(&ctx))).ok();
    globals.set(ctx, "tuff", Value::from(tuff)).ok();
}

fn call_handler(lua: &mut Lua, event: &str, fields: &[(&str, String)]) {
    let _ = lua.enter(|ctx| -> Result<(), String> {
        let tuff: Table = match ctx.globals().get(ctx, "tuff") { Value::Table(t) => t, _ => return Ok(()) };
        let handlers: Table = match tuff.get(ctx, "_handlers") { Value::Table(t) => t, _ => return Ok(()) };
        let handler = handlers.get(ctx, event.to_owned());
        if handler.is_nil() {
            return Ok(());
        }
        let function = Function::from_value(ctx, handler).map_err(|e| e.to_string())?;
        let table = Table::new(&ctx);
        for (key, value) in fields {
            table.set(ctx, (*key).to_owned(), value.clone()).ok();
        }
        let executor = Executor::start(ctx, function, (Value::from(table),));
        let mut fuel = Fuel::with(10_000_000);
        while !executor.step(ctx, &mut fuel) {
            fuel = Fuel::with(10_000_000);
        }
        Ok(())
    });
}

fn load_script(sources: HashMap<String, String>) {
    let main = sources.get("main.lua").cloned().unwrap_or_default();
    let mut lua = Lua::full();
    let result = lua.enter(|ctx| -> Result<(), String> {
        install_tuff(ctx);
        let prototype =
            FunctionPrototype::compile(ctx, "main.lua", std::io::Cursor::new(main.as_bytes()))
                .map_err(|e| e.to_string())?;
        let closure = Closure::new(&ctx, prototype, None).map_err(|e| e.to_string())?;
        let function = Function::from(closure);
        let executor = Executor::start(ctx, function, ());
        let mut fuel = Fuel::with(10_000_000);
        while !executor.step(ctx, &mut fuel) {
            fuel = Fuel::with(10_000_000);
        }
        Ok(())
    });
    match result {
        Ok(()) => {
            LUA.with(|cell| *cell.borrow_mut() = Some(lua));
            log(Level::Info, "lua-host: scripts loaded");
        }
        Err(error) => log(Level::Error, &format!("lua-host: main.lua error: {error}")),
    }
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
    version: "0.6.0",
    description: "Runs main.lua (Lua 5.3, piccolo) with a tuff API",
    caps: [
        files("4 MiB", "Reads the Lua scripts"),
    ],
});