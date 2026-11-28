// SPDX-License-Identifier: MIT
//! A prototype Lua scripting host for tuff, using the pure-Rust `piccolo` VM
//! (so it builds for `wasm32-unknown-unknown` without a C toolchain).
//!
//! Loads every `.lua` file under the plugin directory and runs `main.lua`.
//!
//! Hot reload: edit any `.lua` file, then `/tuff plugin reload lua-host`.
//!
//! Prototype / work in progress: only script loading is wired so far. The
//! `tuff` API (log / on / broadcast / player lookup / require) is the next
//! step; piccolo values are branded to the GC arena, so the API must be built
//! inside `Lua::enter` and run on an `Executor`.

#![deny(deprecated)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use piccolo::compiler::interning::BasicInterner;
use piccolo::compiler::{compile_chunk, parse_chunk};
use piccolo::{Closure, Executor, Fuel, Function, Lua};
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

fn load_script(sources: HashMap<String, String>) {
    let main = sources.get("main.lua").cloned().unwrap_or_default();
    let mut lua = Lua::full();
    let result = lua.enter(|ctx| -> Result<(), String> {
        let mut interner = BasicInterner::default();
        let chunk = parse_chunk(std::io::Cursor::new(main.as_bytes()), &mut interner)
            .map_err(|e| e.to_string())?;
        let compiled = compile_chunk(&chunk, &mut interner).map_err(|e| e.to_string())?;
        let prototype = compiled.into_prototype();
        let closure = Closure::new(ctx, prototype, None).map_err(|e| e.to_string())?;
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
    version: "0.5.0",
    description: "Runs main.lua (Lua 5.3, piccolo) from the plugin directory",
    caps: [
        files("4 MiB", "Reads the Lua scripts"),
    ],
});