// SPDX-License-Identifier: MIT
//! A prototype Lua scripting host for tuff, using the pure-Rust `piccolo` VM
//! (so it builds for `wasm32-unknown-unknown` without a C toolchain).
//!
//! Loads every `.lua` file under the plugin's file store
//! (`plugins/lua-host/files/`) and runs `main.lua`, exposing a `tuff` table and
//! forwarding events to the script's handlers.
//!
//! The `tuff` API:
//!   tuff.log(level, message)        -- write to the server log
//!   tuff.broadcast(text)            -- message every player
//!   tuff.on(event, handler)         -- register a handler for "chat", "join",
//!                                   --   "leave", "block_break", "block_place",
//!                                   --   "bed_sleep", "menu_click", "menu_close"
//!   tuff.player_by_name(name)       -- a player object, or nil
//!   tuff.after(ticks, fn)           -- run fn once after ticks (20 per second)
//!   tuff.every(ticks, fn)           -- run fn every ticks until reload/unload
//!   tuff.menu.open(player, id, rows, title, items) -- open a chest menu
//!   tuff.menu.update(player, slot, item)           -- change one slot (nil clears)
//!   tuff.menu.close(player)                        -- close the menu
//!   require("name")                 -- load a module (a .lua file) once
//!
//! A player object (from `tuff.player_by_name` or the `player` field of an
//! event) has `name`/`uuid` fields and methods: `tell`, `tell_minimessage`,
//! `title`, `show_title`, `clear_title`, `action_bar`, `give`, `take`,
//! `clear_inventory`, `heal`, `set_game_mode`, `teleport`.
//!
//! A menu item is a table `{ item = "minecraft:stone", count = 1,
//! name = "Stone", lore = { "A line" }, components = "{}", slot = 0 }`;
//! only `item` is required, and `slot` defaults to the item's array index
//! minus one (0 is the top-left slot).
//!
//! Hot reload: edit any `.lua` file, then `/tuff plugin reload lua-host`.
//!
//! Prototype: the `tuff` API is intentionally small and meant to grow.

#![deny(deprecated)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use piccolo::{
    Callback, CallbackReturn, Closure, Context, Executor, FromValue, Fuel, Function,
    FunctionPrototype, Lua, Stack, Table, Value,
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
    static TIMER_ID: Cell<i64> = const { Cell::new(0) };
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

/// Pops a non-negative tick count from the stack (integer or float).
fn pop_u64(stack: &mut Stack) -> u64 {
    match stack.pop_front() {
        Value::Integer(i) => i.max(0) as u64,
        Value::Number(n) => n.max(0.0) as u64,
        _ => 0,
    }
}

fn pop_opt_f64(stack: &mut Stack) -> Option<f64> {
    match stack.pop_front() {
        Value::Integer(i) => Some(i as f64),
        Value::Number(n) => Some(n),
        _ => None,
    }
}

fn pop_f64(stack: &mut Stack) -> f64 {
    pop_opt_f64(stack).unwrap_or(0.0)
}

fn pop_opt_u32(stack: &mut Stack) -> Option<u32> {
    match stack.pop_front() {
        Value::Integer(i) => Some(i.max(0) as u32),
        Value::Number(n) => Some(n.max(0.0) as u32),
        _ => None,
    }
}

fn pop_opt_i32(stack: &mut Stack) -> Option<i32> {
    match stack.pop_front() {
        Value::Integer(i) => Some(i as i32),
        Value::Number(n) => Some(n as i32),
        _ => None,
    }
}

/// Reads a string field from a Lua table, if present.
fn table_string<'gc>(ctx: Context<'gc>, table: &Table<'gc>, key: &str) -> Option<String> {
    match table.get(ctx, key.to_owned()) {
        Value::String(s) => Some(s.to_string()),
        _ => None,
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

/// Builds a Lua player object with `name`/`uuid` fields and methods.
fn player_table<'gc>(ctx: Context<'gc>, name: &str, uuid: &str) -> Table<'gc> {
    let player = Table::new(&ctx);
    player.set(ctx, "name", name.to_owned()).ok();
    player.set(ctx, "uuid", uuid.to_owned()).ok();

    let tell_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let text = pop_string(&mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u)) {
                Player { uuid, name: String::new() }.tell(text).ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "tell", Value::from(tell_cb)).ok();

    let tell_mm_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let text = pop_string(&mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u)) {
                Player { uuid, name: String::new() }
                    .tell_minimessage(&text)
                    .ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "tell_minimessage", Value::from(tell_mm_cb)).ok();

    let title_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let text = pop_string(&mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u)) {
                Player { uuid, name: String::new() }.title(Span::new(&text)).ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "title", Value::from(title_cb)).ok();

    let action_bar_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let text = pop_string(&mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u)) {
                Player { uuid, name: String::new() }
                    .action_bar(Span::new(&text))
                    .ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "action_bar", Value::from(action_bar_cb)).ok();

    let give_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let count = pop_opt_u32(&mut stack).unwrap_or(1);
        let item = pop_string(&mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u)) {
                Player { uuid, name: String::new() }.give(&item, count).ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "give", Value::from(give_cb)).ok();

    let take_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let all_or_nothing = matches!(stack.pop_front(), Value::Boolean(true));
        let count = pop_opt_u32(&mut stack).unwrap_or(1);
        let item = pop_string(&mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u)) {
                Player { uuid, name: String::new() }
                    .take(&item, count, all_or_nothing)
                    .ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "take", Value::from(take_cb)).ok();

    let clear_inventory_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u)) {
                Player { uuid, name: String::new() }.clear_inventory().ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "clear_inventory", Value::from(clear_inventory_cb)).ok();

    let heal_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let food = pop_opt_i32(&mut stack);
        let health = pop_opt_f64(&mut stack).map(|v| v as f32);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid") {
                tuff_plugin_sdk::players::set_vitals(&uuid, health, food).ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "heal", Value::from(heal_cb)).ok();

    let gamemode_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let mode = pop_string(&mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid") {
                let mode = match mode.as_str() {
                    "creative" => tuff_plugin_sdk::types::GameMode::Creative,
                    "adventure" => tuff_plugin_sdk::types::GameMode::Adventure,
                    "spectator" => tuff_plugin_sdk::types::GameMode::Spectator,
                    _ => tuff_plugin_sdk::types::GameMode::Survival,
                };
                tuff_plugin_sdk::players::set_game_mode(&uuid, mode).ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "set_game_mode", Value::from(gamemode_cb)).ok();

    let teleport_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let pitch = pop_opt_f64(&mut stack);
        let yaw = pop_opt_f64(&mut stack);
        let z = pop_f64(&mut stack);
        let y = pop_f64(&mut stack);
        let x = pop_f64(&mut stack);
        let dimension = pop_string(&mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid") {
                let rotation = match (yaw, pitch) {
                    (Some(yaw), Some(pitch)) => Some((yaw as f32, pitch as f32)),
                    _ => None,
                };
                teleport_player(&uuid, &dimension, [x, y, z], rotation).ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "teleport", Value::from(teleport_cb)).ok();

    let show_title_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let fade_out = pop_opt_u32(&mut stack);
        let stay = pop_opt_u32(&mut stack);
        let fade_in = pop_opt_u32(&mut stack);
        let subtitle = pop_string(&mut stack);
        let title = pop_string(&mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u)) {
                let mut spec = Title::new(Span::new(&title));
                if !subtitle.is_empty() {
                    spec = spec.subtitle(Span::new(&subtitle));
                }
                if let (Some(fade_in), Some(stay), Some(fade_out)) = (fade_in, stay, fade_out) {
                    spec = spec.times(fade_in, stay, fade_out);
                }
                Player { uuid, name: String::new() }.show_title(&spec).ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "show_title", Value::from(show_title_cb)).ok();

    let clear_title_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u)) {
                Player { uuid, name: String::new() }.clear_title().ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "clear_title", Value::from(clear_title_cb)).ok();

    player
}

/// Reads an integer field from a Lua table, if present.
fn table_int<'gc>(ctx: Context<'gc>, table: &Table<'gc>, key: &str) -> Option<i64> {
    match table.get(ctx, key.to_owned()) {
        Value::Integer(i) => Some(i),
        Value::Number(n) => Some(n as i64),
        _ => None,
    }
}

/// A player table or a uuid string, as the uuid the menu calls take.
fn uuid_arg<'gc>(ctx: Context<'gc>, value: &Value<'gc>) -> Option<String> {
    match value {
        Value::Table(table) => table_string(ctx, table, "uuid"),
        Value::String(text) => Some(text.to_string()),
        _ => None,
    }
}

/// Builds a menu item from a Lua table; `slot` defaults to `default_slot`.
fn menu_item<'gc>(
    ctx: Context<'gc>,
    value: &Value<'gc>,
    default_slot: u8,
) -> Option<tuff_plugin_sdk::menu::MenuItem> {
    let Value::Table(entry) = value else {
        return None;
    };
    let slot = table_int(ctx, entry, "slot").unwrap_or(i64::from(default_slot));
    let item = table_string(ctx, entry, "item")?;
    let count = table_int(ctx, entry, "count").unwrap_or(1);
    if !(0..=255).contains(&slot) || !(0..=255).contains(&count) {
        return None;
    }
    let mut out = tuff_plugin_sdk::menu::item(slot as u8, &item, count as u8);
    if let Some(name) = table_string(ctx, entry, "name") {
        out = out.named(&name);
    }
    if let Value::Table(lore) = entry.get(ctx, "lore") {
        for index in 1..=lore.length() {
            if let Value::String(line) = lore.get(ctx, index) {
                out = out.lore(&line.to_string());
            }
        }
    }
    if let Some(components) = table_string(ctx, entry, "components") {
        out = out.components(&components);
    }
    Some(out)
}

/// Builds the items of a Lua array of menu item tables.
fn menu_items<'gc>(
    ctx: Context<'gc>,
    value: &Value<'gc>,
) -> Vec<tuff_plugin_sdk::menu::MenuItem> {
    let Value::Table(items) = value else {
        return Vec::new();
    };
    (1..=items.length())
        .filter_map(|index| {
            let slot = u8::try_from(index - 1).unwrap_or(u8::MAX);
            menu_item(ctx, &items.get(ctx, index), slot)
        })
        .collect()
}

/// Installs the `tuff` table into the globals.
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

    let player_by_name_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let name = pop_string(&mut stack);
        match world::player_by_name(&name) {
            Some(player) => {
                let table = player_table(ctx, &player.name, &player.uuid.to_string());
                stack.push_back(Value::from(table));
            }
            None => stack.push_back(Value::Nil),
        }
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "player_by_name", Value::from(player_by_name_cb)).ok();

    let after_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let handler = stack.pop_front();
        let ticks = pop_u64(&mut stack);
        let id = TIMER_ID.with(|cell| {
            let next = cell.get() + 1;
            cell.set(next);
            next
        });
        let tuff: Table = match ctx.globals().get(ctx, "tuff") { Value::Table(t) => t, _ => return Ok(CallbackReturn::Return) };
        let timers: Table = match tuff.get(ctx, "_timers") { Value::Table(t) => t, _ => return Ok(CallbackReturn::Return) };
        timers.set(ctx, id, handler).ok();
        after(ticks, move || {
            with_lua(|lua| call_timer(lua, id, true));
        });
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "after", Value::from(after_cb)).ok();

    let every_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let handler = stack.pop_front();
        let ticks = pop_u64(&mut stack);
        let id = TIMER_ID.with(|cell| {
            let next = cell.get() + 1;
            cell.set(next);
            next
        });
        let tuff: Table = match ctx.globals().get(ctx, "tuff") { Value::Table(t) => t, _ => return Ok(CallbackReturn::Return) };
        let timers: Table = match tuff.get(ctx, "_timers") { Value::Table(t) => t, _ => return Ok(CallbackReturn::Return) };
        timers.set(ctx, id, handler).ok();
        every(ticks, move || {
            with_lua(|lua| call_timer(lua, id, false));
        });
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "every", Value::from(every_cb)).ok();

    let menu = Table::new(&ctx);

    let open_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let who = stack.pop_front();
        let id = pop_string(&mut stack);
        let rows = pop_opt_u32(&mut stack).unwrap_or(1).clamp(1, 6) as u8;
        let title = pop_string(&mut stack);
        let items = stack.pop_front();
        let opened = uuid_arg(ctx, &who).is_some_and(|uuid| {
            tuff_plugin_sdk::menu::open(&uuid, &id, rows, &title, &menu_items(ctx, &items)).is_ok()
        });
        stack.push_back(Value::Boolean(opened));
        Ok(CallbackReturn::Return)
    });
    menu.set(ctx, "open", Value::from(open_cb)).ok();

    let update_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let who = stack.pop_front();
        let slot = pop_opt_u32(&mut stack).unwrap_or(255).min(255) as u8;
        let item = stack.pop_front();
        let parsed = match &item {
            Value::Nil => Some(None),
            value => menu_item(ctx, value, slot).map(Some),
        };
        let updated = match (uuid_arg(ctx, &who), parsed) {
            (Some(uuid), Some(item)) => {
                tuff_plugin_sdk::menu::update_slot(&uuid, slot, item.as_ref()).is_ok()
            }
            _ => false,
        };
        stack.push_back(Value::Boolean(updated));
        Ok(CallbackReturn::Return)
    });
    menu.set(ctx, "update", Value::from(update_cb)).ok();

    let close_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let who = stack.pop_front();
        if let Some(uuid) = uuid_arg(ctx, &who) {
            tuff_plugin_sdk::menu::close(&uuid);
        }
        Ok(CallbackReturn::Return)
    });
    menu.set(ctx, "close", Value::from(close_cb)).ok();

    tuff.set(ctx, "menu", Value::from(menu)).ok();

    tuff.set(ctx, "_handlers", Value::from(Table::new(&ctx))).ok();
    tuff.set(ctx, "_timers", Value::from(Table::new(&ctx))).ok();
    globals.set(ctx, "tuff", Value::from(tuff)).ok();
}

fn call_handler(
    lua: &mut Lua,
    event: &str,
    fields: &[(&str, String)],
    player: Option<(&str, &str)>,
) {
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
        if let Some((name, uuid)) = player {
            table
                .set(ctx, "player", Value::from(player_table(ctx, name, uuid)))
                .ok();
        }
        let executor = Executor::start(ctx, function, (Value::from(table),));
        let mut fuel = Fuel::with(10_000_000);
        while !executor.step(ctx, &mut fuel) {
            fuel = Fuel::with(10_000_000);
        }
        Ok(())
    });
}

/// Lua source for `require`, backed by the `__tuff_modules` table of compiled
/// module functions. Runs on the same executor as the caller, so no nesting.
const REQUIRE_PRELUDE: &str = r#"
__tuff_cache = __tuff_cache or {}
function require(name)
    local cached = __tuff_cache[name]
    if cached ~= nil then
        return cached
    end
    local loader = __tuff_modules[name]
    if loader == nil then
        error("module not found: " .. tostring(name))
    end
    local result = loader()
    __tuff_cache[name] = result
    return result
end
"#;

/// Compiles `source` into a `Function` on `ctx`.
fn compile_function<'gc>(ctx: Context<'gc>, name: &str, source: &str) -> Result<Function<'gc>, String> {
    let prototype = FunctionPrototype::compile(ctx, name, std::io::Cursor::new(source.as_bytes()))
        .map_err(|e| e.to_string())?;
    let closure = Closure::new(&ctx, prototype, Some(ctx.globals())).map_err(|e| e.to_string())?;
    Ok(Function::from(closure))
}

/// Runs a compiled function to completion on a fresh executor.
fn run_function<'gc>(ctx: Context<'gc>, function: Function<'gc>) {
    let executor = Executor::start(ctx, function, ());
    let mut fuel = Fuel::with(10_000_000);
    while !executor.step(ctx, &mut fuel) {
        fuel = Fuel::with(10_000_000);
    }
}

/// Invokes a stored timer handler by id, optionally removing it (one-shot).
fn call_timer(lua: &mut Lua, id: i64, remove: bool) {
    let _ = lua.enter(|ctx| -> Result<(), String> {
        let tuff: Table = match ctx.globals().get(ctx, "tuff") { Value::Table(t) => t, _ => return Ok(()) };
        let timers: Table = match tuff.get(ctx, "_timers") { Value::Table(t) => t, _ => return Ok(()) };
        let handler = timers.get(ctx, id);
        if handler.is_nil() {
            return Ok(());
        }
        if remove {
            timers.set(ctx, id, Value::Nil).ok();
        }
        let function = Function::from_value(ctx, handler).map_err(|e| e.to_string())?;
        let executor = Executor::start(ctx, function, ());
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

        // Compile every module (everything but main.lua) into `__tuff_modules`,
        // keyed by file name without the `.lua` extension.
        let modules = Table::new(&ctx);
        for (path, source) in &sources {
            if path == "main.lua" || !path.ends_with(".lua") {
                continue;
            }
            let name = path.rsplit('/').next().unwrap_or(path);
            let name = name.strip_suffix(".lua").unwrap_or(name);
            let function = compile_function(ctx, path, source)?;
            modules.set(ctx, name.to_owned(), Value::from(function)).ok();
        }
        ctx.globals()
            .set(ctx, "__tuff_modules", Value::from(modules))
            .ok();

        // Install `require`, then run the entry point.
        run_function(ctx, compile_function(ctx, "require.lua", REQUIRE_PRELUDE)?);
        run_function(ctx, compile_function(ctx, "main.lua", &main)?);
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

/// Reads every `.lua` file under the plugin's file store (recursively).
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

fn block_fields(change: &tuff_plugin_sdk::types::BlockChange) -> Vec<(&'static str, String)> {
    vec![
        ("x", change.pos.x.to_string()),
        ("y", change.pos.y.to_string()),
        ("z", change.pos.z.to_string()),
        ("dimension", change.dimension.clone()),
        ("state", change.state.clone()),
    ]
}

fn player_fields(player: &tuff_plugin_sdk::types::Player) -> (String, String) {
    (player.name.clone(), player.uuid.to_string())
}

struct LuaHost;

impl Plugin for LuaHost {
    fn register() -> Result<(), String> {
        on::<ev::Chat>(|chat| {
            let name = chat.player.name.clone();
            let uuid = chat.player.uuid.to_string();
            with_lua(|lua| {
                call_handler(
                    lua,
                    "chat",
                    &[("name", name.clone()), ("message", chat.message.clone())],
                    Some((&name, &uuid)),
                );
            });
        })?;
        on::<ev::Join>(|player| {
            let name = player.name.clone();
            let uuid = player.uuid.to_string();
            with_lua(|lua| {
                call_handler(lua, "join", &[("name", name.clone())], Some((&name, &uuid)));
            });
        })?;
        on::<ev::Leave>(|player| {
            let name = player.name.clone();
            let uuid = player.uuid.to_string();
            with_lua(|lua| {
                call_handler(lua, "leave", &[("name", name.clone())], Some((&name, &uuid)));
            });
        })?;
        on::<ev::BlockBreak>(|change| {
            let fields = block_fields(change);
            let who = change.player.as_ref().map(player_fields);
            with_lua(|lua| {
                call_handler(
                    lua,
                    "block_break",
                    &fields,
                    who.as_ref()
                        .map(|(name, uuid)| (name.as_str(), uuid.as_str())),
                );
            });
        })?;
        on::<ev::BlockPlace>(|change| {
            let fields = block_fields(change);
            let who = change.player.as_ref().map(player_fields);
            with_lua(|lua| {
                call_handler(
                    lua,
                    "block_place",
                    &fields,
                    who.as_ref()
                        .map(|(name, uuid)| (name.as_str(), uuid.as_str())),
                );
            });
        })?;
        on::<ev::BedSleep>(|sleep| {
            let fields = vec![
                ("x", sleep.pos.x.to_string()),
                ("y", sleep.pos.y.to_string()),
                ("z", sleep.pos.z.to_string()),
                ("dimension", sleep.dimension.clone()),
            ];
            let who = player_fields(&sleep.player);
            with_lua(|lua| {
                call_handler(lua, "bed_sleep", &fields, Some((&who.0, &who.1)));
            });
        })?;
        on::<ev::MenuClick>(|click| {
            let kind = match click.click {
                tuff_plugin_sdk::menu::MenuClickKind::Left => "left",
                tuff_plugin_sdk::menu::MenuClickKind::Right => "right",
                tuff_plugin_sdk::menu::MenuClickKind::ShiftLeft => "shift-left",
                tuff_plugin_sdk::menu::MenuClickKind::ShiftRight => "shift-right",
                tuff_plugin_sdk::menu::MenuClickKind::Middle => "middle",
                tuff_plugin_sdk::menu::MenuClickKind::Drop => "drop",
                tuff_plugin_sdk::menu::MenuClickKind::DropAll => "drop-all",
                tuff_plugin_sdk::menu::MenuClickKind::HotbarSwap => "hotbar-swap",
                tuff_plugin_sdk::menu::MenuClickKind::Double => "double",
                tuff_plugin_sdk::menu::MenuClickKind::Drag => "drag",
            };
            let fields = vec![
                ("menu", click.menu.clone()),
                ("slot", click.slot.to_string()),
                ("click", kind.to_owned()),
            ];
            let who = player_fields(&click.player);
            with_lua(|lua| {
                call_handler(lua, "menu_click", &fields, Some((&who.0, &who.1)));
            });
        })?;
        on::<ev::MenuClose>(|close| {
            let fields = vec![("menu", close.menu.clone())];
            let who = player_fields(&close.player);
            with_lua(|lua| {
                call_handler(lua, "menu_close", &fields, Some((&who.0, &who.1)));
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
    version: "0.7.0",
    description: "Runs main.lua (Lua 5.3, piccolo) with a tuff API",
    caps: [
        files("4 MiB", "Reads the Lua scripts"),
        player_write("all", "Messages, items and chest menus for scripts"),
    ],
});