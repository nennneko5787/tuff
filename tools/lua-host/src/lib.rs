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
//!   tuff.broadcast(text)            -- message every player; a string is plain,
//!                                   --   `{ text = "...", minimessage = true }` is MiniMessage
//!   tuff.on(event, handler)         -- register an event handler; the handler
//!                                   --   gets a context table with native Lua
//!                                   --   values (strings, numbers, booleans, nil,
//!                                   --   Location, Player tables). chat, command,
//!                                   --   join, leave, the pre-events and
//!                                   --   block_break_finish may call
//!                                   --   `ctx:cancel()`; join/leave also offer
//!                                   --   `ctx:set_message(text|nil)` to replace or
//!                                   --   suppress the vanilla yellow announcement.
//!   tuff.intercept_state(kind)      -- registration-time refusal of a player
//!                                   --   state change: "game_mode", "hunger_loss",
//!                                   --   "teleport" or "bed_spawn"
//!   tuff.on("damage_pre", fn)      -- before a player takes damage; ctx has
//!                                   --   `damage`, `attacker` and `player`;
//!                                   --   `ctx:set_damage(0)` deals 0 HP while
//!                                   --   keeping knockback, `ctx:cancel()`
//!                                   --   cancels the hit
//!   tuff.players.online()           -- every online player object
//!   tuff.players.by_name(name)      -- an online player object, or nil
//!   tuff.players.by_uuid(uuid)      -- an online player object, or nil
//!   tuff.teams.all()                -- every scoreboard Team object
//!   tuff.teams.by_name(name)        -- a Team object, or nil
//!   tuff.spawn_entity(dim, kind, x, y, z, snbt)
//!                                   -- spawn an entity; returns its uuid string
//!                                   --   or nil (needs world-write)
//!   tuff.remove_entity(uuid)        -- remove a non-player entity
//!   tuff.merge_entity(uuid, snbt)   -- merge an SNBT compound into an entity
//!   tuff.discord.notify(title, message[, color])
//!                                   -- post an embed through the loaded
//!                                   --   discord-srv plugin (needs cross-plugin);
//!                                   --   returns true when queued
//!   tuff.command(name, handler[, suggest])
//!                                   -- register a slash command `/name`; the
//!                                   --   handler gets `{ name, args, player }`;
//!                                   --   the optional suggest function gets
//!                                   --   `{ name, line, partial, player }` and
//!                                   --   returns an array of completions
//!   tuff.after(ticks, fn)           -- run fn once after ticks (20 per second)
//!   tuff.every(ticks, fn)           -- run fn every ticks until reload/unload
//!   tuff.store.get(key)             -- a persistent string, or nil
//!   tuff.store.set(key, value)      -- store a string; false when refused
//!   tuff.store.remove(key)          -- remove a key; false when refused
//!   require("name")                 -- load a module (a .lua file) once
//!
//! A player object (from `tuff.players.*` or the `player` field of an event)
//! has `name`/`uuid` fields, `team` (a Team object or nil), and the action
//! methods; per-player chest menus are the `open_menu`/`update_menu`/
//! `close_menu` player methods. Players can also check permissions
//! (`has_permission`), read the acting held stack (`held_item`), scale
//! outgoing/incoming damage, and clear respawn points. A Team object has
//! `name`, `members()` (names) and `players()` (online Player objects).
//!
//! A menu item is a table `{ item = "minecraft:stone", count = 1,
//! name = "Stone", lore = { "A line" }, components = "{}", slot = 0 }`;
//! only `item` is required, and `slot` defaults to the item's array index
//! minus one (0 is the top-left slot).
//!
//! The module declares one structured recipe (eight diamonds around any
//! bed make a Team Base) without data pack JSON. Scripts get
//! `join`/`leave` before the vanilla yellow announcement is sent:
//! `ctx:set_message(text)` replaces it, and `ctx:set_message(nil)`
//! suppresses it. Without a handler, or without calling `set_message`,
//! the vanilla announcement stays.
//!
//! Protected gameplay APIs: `player:has_permission(node)`,
//! `player:held_item()`, `player:set_outgoing_damage_scale(scale)`,
//! `player:set_incoming_damage_scale(scale)`,
//! `player:clear_respawn_point()`, and `tuff.spawn_entity` /
//! `tuff.remove_entity` for effect entities. The `enable` and `unload`
//! lifecycle events run after the plugin becomes live and before it drops
//! the scripts.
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

/// The data components of a Team Base item: a vanilla bed (in the color used
/// to craft it) carrying a `custom_data` marker scripts can recognize when it
/// is placed.
const TEAM_BASE_COMPONENTS: &str =
    r#"{"minecraft:custom_data":{"lua_host_team_base":1b},"minecraft:item_name":"Team Base"}"#;

/// Bed colors that each have a Team Base recipe returning that color's bed.
const TEAM_BASE_COLORS: [&str; 16] = [
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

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

fn text_value<'gc>(ctx: Context<'gc>, value: Value<'gc>) -> (String, bool) {
    match value {
        Value::String(text) => (text.to_string(), false),
        Value::Table(table) => {
            let mut mini = false;
            if let Value::Boolean(true) = table.get(ctx, "minimessage".to_owned()) {
                mini = true;
            }
            if let Value::Boolean(true) = table.get(ctx, "mini".to_owned()) {
                mini = true;
            }
            let mut text = None;
            for key in ["text", "minimessage", "mini"] {
                if let Value::String(value) = table.get(ctx, key.to_owned()) {
                    if key != "text" {
                        mini = true;
                    }
                    text = Some(value.to_string());
                    break;
                }
            }
            if text.is_none()
                && let Value::String(value) = table.get(ctx, 1i64)
            {
                text = Some(value.to_string());
            }
            (text.unwrap_or_default(), mini)
        }
        _ => (String::new(), false),
    }
}

/// Pops a text argument. A plain string is sent as-is; a table
/// `{ text = "...", minimessage = true }` (or `mini = true`, or a
/// `minimessage`/`mini` string) is parsed as MiniMessage. Returns the text
/// and whether it is MiniMessage.
fn pop_text<'gc>(ctx: Context<'gc>, stack: &mut Stack<'gc, '_>) -> (String, bool) {
    text_value(ctx, stack.pop_front())
}

/// Pops a `{ x, y, z, dimension }` location table as block coordinates.
fn pop_block_pos<'gc>(
    ctx: Context<'gc>,
    stack: &mut Stack<'gc, '_>,
) -> Option<(String, i32, i32, i32)> {
    let Value::Table(location) = stack.pop_front() else {
        return None;
    };
    let dimension = table_string(ctx, &location, "dimension")?;
    let x = table_number(ctx, &location, "x").unwrap_or(0.0) as i32;
    let y = table_number(ctx, &location, "y").unwrap_or(0.0) as i32;
    let z = table_number(ctx, &location, "z").unwrap_or(0.0) as i32;
    Some((dimension, x, y, z))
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

/// Pops an optional boolean, using `default` when absent or nil.
fn pop_bool_default(stack: &mut Stack, default: bool) -> bool {
    match stack.pop_front() {
        Value::Boolean(value) => value,
        Value::Nil => default,
        _ => default,
    }
}

/// A typed event-context field. Event fields use native Lua values instead
/// of passing every number and boolean as a string.
enum Field {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Player(String, String),
    Nil,
}

impl Field {
    fn set<'gc>(&self, ctx: Context<'gc>, table: Table<'gc>, key: &str) {
        let value = match self {
            Field::Str(text) => Value::from(piccolo::String::from_slice(&ctx, text)),
            Field::Int(value) => Value::Integer(*value),
            Field::Float(value) => Value::Number(*value),
            Field::Bool(value) => Value::Boolean(*value),
            Field::Player(name, uuid) => Value::from(player_table(ctx, name, uuid)),
            Field::Nil => Value::Nil,
        };
        table.set(ctx, key.to_owned(), value).ok();
    }
}

/// Reads a string field from a Lua table, if present.
fn table_string<'gc>(ctx: Context<'gc>, table: &Table<'gc>, key: &str) -> Option<String> {
    match table.get(ctx, key.to_owned()) {
        Value::String(s) => Some(s.to_string()),
        _ => None,
    }
}

/// Reads a numeric field from a Lua table, if present.
fn table_number<'gc>(ctx: Context<'gc>, table: &Table<'gc>, key: &str) -> Option<f64> {
    match table.get(ctx, key.to_owned()) {
        Value::Integer(i) => Some(i as f64),
        Value::Number(n) => Some(n),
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

/// Builds a Team table: `{ name, members(), players() }`. `members()`
/// returns the team's member names and `players()` the online Player objects.
fn team_table<'gc>(ctx: Context<'gc>, name: &str) -> Table<'gc> {
    let team = Table::new(&ctx);
    team.set(ctx, "name", piccolo::String::from_slice(&ctx, name))
        .ok();
    let members_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let name = match &self_value {
            Value::Table(self_table) => table_string(ctx, self_table, "name").unwrap_or_default(),
            _ => String::new(),
        };
        let members = Table::new(&ctx);
        for (index, member) in world::team_members(&name).into_iter().enumerate() {
            members
                .set(
                    ctx,
                    (index + 1) as i64,
                    Value::from(piccolo::String::from_slice(&ctx, &member)),
                )
                .ok();
        }
        stack.push_back(Value::from(members));
        Ok(CallbackReturn::Return)
    });
    team.set(ctx, "members", Value::from(members_cb)).ok();
    let players_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let name = match &self_value {
            Value::Table(self_table) => table_string(ctx, self_table, "name").unwrap_or_default(),
            _ => String::new(),
        };
        let players = Table::new(&ctx);
        let mut index = 1i64;
        for member in world::team_members(&name) {
            if let Some(player) = world::player_by_name(&member) {
                players
                    .set(
                        ctx,
                        index,
                        Value::from(player_table(ctx, &player.name, &player.uuid.to_string())),
                    )
                    .ok();
                index += 1;
            }
        }
        stack.push_back(Value::from(players));
        Ok(CallbackReturn::Return)
    });
    team.set(ctx, "players", Value::from(players_cb)).ok();
    team
}

/// Builds a Lua player object with `name`/`uuid` fields and methods.
fn player_table<'gc>(ctx: Context<'gc>, name: &str, uuid: &str) -> Table<'gc> {
    let player = Table::new(&ctx);
    player.set(ctx, "name", name.to_owned()).ok();
    player.set(ctx, "uuid", uuid.to_owned()).ok();
    match world::team_of(uuid) {
        Some(team) => {
            player
                .set(ctx, "team", Value::from(team_table(ctx, &team)))
                .ok();
        }
        None => {
            player.set(ctx, "team", Value::Nil).ok();
        }
    }

    let tell_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let (text, mini) = pop_text(ctx, &mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u))
            {
                let player = Player {
                    uuid,
                    name: String::new(),
                };
                if mini {
                    player.tell_minimessage(&text).ok();
                } else {
                    player.tell(text).ok();
                }
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "tell", Value::from(tell_cb)).ok();

    let title_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let (text, mini) = pop_text(ctx, &mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u))
            {
                let player = Player {
                    uuid,
                    name: String::new(),
                };
                if mini {
                    player.show_title_minimessage(&Title::new(Span::new(text))).ok();
                } else {
                    player.title(Span::new(&text)).ok();
                }
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "title", Value::from(title_cb)).ok();

    let action_bar_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let (text, mini) = pop_text(ctx, &mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u))
            {
                let player = Player {
                    uuid,
                    name: String::new(),
                };
                if mini {
                    player.action_bar_minimessage(&text).ok();
                } else {
                    player.action_bar(Span::new(&text)).ok();
                }
            }
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "action_bar", Value::from(action_bar_cb))
        .ok();

    let give_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let item = pop_string(&mut stack);
        let count = pop_opt_u32(&mut stack).unwrap_or(1);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u))
            {
                Player {
                    uuid,
                    name: String::new(),
                }
                .give(&item, count)
                .ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "give", Value::from(give_cb)).ok();

    let give_tagged_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let item = pop_string(&mut stack);
        let count = pop_opt_u32(&mut stack).unwrap_or(1);
        let custom_data = match stack.pop_front() {
            Value::String(text) if !text.is_empty() => Some(text.to_string()),
            _ => None,
        };
        let custom_name = match stack.pop_front() {
            Value::String(text) if !text.is_empty() => Some(text.to_string()),
            _ => None,
        };
        if let Some(uuid) = uuid_arg(ctx, &self_value) {
            tuff_plugin_sdk::players::give_tagged(
                &uuid,
                &item,
                count,
                custom_data.as_deref(),
                custom_name.as_deref(),
            )
            .ok();
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "give_tagged", Value::from(give_tagged_cb))
        .ok();

    let take_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let item = pop_string(&mut stack);
        let count = pop_opt_u32(&mut stack).unwrap_or(1);
        let all_or_nothing = matches!(stack.pop_front(), Value::Boolean(true));
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u))
            {
                Player {
                    uuid,
                    name: String::new(),
                }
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
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u))
            {
                Player {
                    uuid,
                    name: String::new(),
                }
                .clear_inventory()
                .ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "clear_inventory", Value::from(clear_inventory_cb))
        .ok();

    let heal_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let health = pop_opt_f64(&mut stack).map(|v| v as f32);
        let food = pop_opt_i32(&mut stack);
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
    player
        .set(ctx, "set_game_mode", Value::from(gamemode_cb))
        .ok();

    let teleport_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let first = stack.pop_front();
        let (dimension, x, y, z, yaw, pitch) = match &first {
            Value::Table(location) => {
                let dimension = table_string(ctx, location, "dimension").unwrap_or_default();
                let x = table_number(ctx, location, "x").unwrap_or(0.0);
                let y = table_number(ctx, location, "y").unwrap_or(0.0);
                let z = table_number(ctx, location, "z").unwrap_or(0.0);
                let yaw = table_number(ctx, location, "yaw");
                let pitch = table_number(ctx, location, "pitch");
                (dimension, x, y, z, yaw, pitch)
            }
            _ => {
                let dimension = match &first {
                    Value::String(text) => text.to_string(),
                    _ => String::new(),
                };
                let x = pop_f64(&mut stack);
                let y = pop_f64(&mut stack);
                let z = pop_f64(&mut stack);
                let yaw = pop_opt_f64(&mut stack);
                let pitch = pop_opt_f64(&mut stack);
                (dimension, x, y, z, yaw, pitch)
            }
        };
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

    let respawn_point_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let first = stack.pop_front();
        let (dimension, x, y, z) = match &first {
            Value::Table(location) => {
                let dimension = table_string(ctx, location, "dimension").unwrap_or_default();
                let x = table_number(ctx, location, "x").unwrap_or(0.0) as i32;
                let y = table_number(ctx, location, "y").unwrap_or(0.0) as i32;
                let z = table_number(ctx, location, "z").unwrap_or(0.0) as i32;
                (dimension, x, y, z)
            }
            _ => {
                let dimension = match &first {
                    Value::String(text) => text.to_string(),
                    _ => String::new(),
                };
                let x = pop_opt_i32(&mut stack).unwrap_or(0);
                let y = pop_opt_i32(&mut stack).unwrap_or(0);
                let z = pop_opt_i32(&mut stack).unwrap_or(0);
                (dimension, x, y, z)
            }
        };
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid") {
                tuff_plugin_sdk::players::set_respawn_point(&uuid, &dimension, [x, y, z], 0.0, 0.0)
                    .ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "set_respawn_point", Value::from(respawn_point_cb))
        .ok();

    let show_title_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let (title, title_mini) = pop_text(ctx, &mut stack);
        let (subtitle, subtitle_mini) = pop_text(ctx, &mut stack);
        let fade_in = pop_opt_u32(&mut stack);
        let stay = pop_opt_u32(&mut stack);
        let fade_out = pop_opt_u32(&mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u))
            {
                let mut spec = Title::new(Span::new(&title));
                if !subtitle.is_empty() {
                    spec = spec.subtitle(Span::new(&subtitle));
                }
                if let (Some(fade_in), Some(stay), Some(fade_out)) = (fade_in, stay, fade_out) {
                    spec = spec.times(fade_in, stay, fade_out);
                }
                let player = Player {
                    uuid,
                    name: String::new(),
                };
                if title_mini || subtitle_mini {
                    player.show_title_minimessage(&spec).ok();
                } else {
                    player.show_title(&spec).ok();
                }
            }
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "show_title", Value::from(show_title_cb))
        .ok();

    let clear_title_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid").and_then(|u| Uuid::parse(&u))
            {
                Player {
                    uuid,
                    name: String::new(),
                }
                .clear_title()
                .ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "clear_title", Value::from(clear_title_cb))
        .ok();

    let get_location_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let location = match &self_value {
            Value::Table(self_table) => table_string(ctx, self_table, "uuid")
                .and_then(|uuid| tuff_plugin_sdk::players::location(&uuid)),
            _ => None,
        };
        match location {
            Some(location) => {
                let table = Table::new(&ctx);
                table.set(ctx, "x", location.pos.x).ok();
                table.set(ctx, "y", location.pos.y).ok();
                table.set(ctx, "z", location.pos.z).ok();
                table
                    .set(
                        ctx,
                        "dimension",
                        piccolo::String::from_slice(&ctx, location.dimension),
                    )
                    .ok();
                if let Some(rotation) = location.rotation {
                    table.set(ctx, "yaw", f64::from(rotation.yaw)).ok();
                    table.set(ctx, "pitch", f64::from(rotation.pitch)).ok();
                }
                stack.push_back(Value::from(table));
            }
            None => stack.push_back(Value::Nil),
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "get_location", Value::from(get_location_cb))
        .ok();

    let is_sneaking_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let sneaking = match &self_value {
            Value::Table(self_table) => match table_string(ctx, self_table, "uuid") {
                Some(uuid) => {
                    let tuff: Table = match ctx.globals().get(ctx, "tuff") {
                        Value::Table(t) => t,
                        _ => return Ok(CallbackReturn::Return),
                    };
                    let sneak: Table = match tuff.get(ctx, "_sneak") {
                        Value::Table(t) => t,
                        _ => return Ok(CallbackReturn::Return),
                    };
                    matches!(sneak.get(ctx, uuid), Value::Boolean(true))
                }
                None => false,
            },
            _ => false,
        };
        stack.push_back(Value::Boolean(sneaking));
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "is_sneaking", Value::from(is_sneaking_cb))
        .ok();

    let has_permission_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let node = pop_string(&mut stack);
        let allowed = uuid_arg(ctx, &self_value).is_some_and(|uuid| {
            world::acting::player().is_some_and(|acting| acting.uuid.to_string() == uuid)
                && world::acting::has_permission(&node) == Some(true)
        });
        stack.push_back(Value::Boolean(allowed));
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "has_permission", Value::from(has_permission_cb))
        .ok();

    let held_item_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let snbt = uuid_arg(ctx, &self_value).and_then(|uuid| {
            let acting = world::acting::player()?;
            if acting.uuid.to_string() != uuid {
                return None;
            }
            world::acting::held_item_snbt()
        });
        match snbt {
            Some(text) => stack.into_back(ctx, text),
            None => stack.push_back(Value::Nil),
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "held_item", Value::from(held_item_cb)).ok();

    let outgoing_scale_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let scale = pop_opt_f64(&mut stack).map(|value| value as f32);
        if let (Some(uuid), Some(scale)) = (uuid_arg(ctx, &self_value), scale) {
            tuff_plugin_sdk::players::set_outgoing_damage_scale(&uuid, scale).ok();
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(
            ctx,
            "set_outgoing_damage_scale",
            Value::from(outgoing_scale_cb),
        )
        .ok();

    let incoming_scale_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let scale = pop_opt_f64(&mut stack).map(|value| value as f32);
        if let (Some(uuid), Some(scale)) = (uuid_arg(ctx, &self_value), scale) {
            tuff_plugin_sdk::players::set_incoming_damage_scale(&uuid, scale).ok();
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(
            ctx,
            "set_incoming_damage_scale",
            Value::from(incoming_scale_cb),
        )
        .ok();

    let clear_respawn_point_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        if let Some(uuid) = uuid_arg(ctx, &self_value) {
            tuff_plugin_sdk::players::clear_respawn_point(&uuid).ok();
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(
            ctx,
            "clear_respawn_point",
            Value::from(clear_respawn_point_cb),
        )
        .ok();

    let open_menu_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let id = pop_string(&mut stack);
        let rows = pop_opt_u32(&mut stack).unwrap_or(1).clamp(1, 6) as u8;
        let title = pop_string(&mut stack);
        let items = stack.pop_front();
        let opened = uuid_arg(ctx, &self_value).is_some_and(|uuid| {
            tuff_plugin_sdk::menu::open(&uuid, &id, rows, &title, &menu_items(ctx, &items)).is_ok()
        });
        stack.push_back(Value::Boolean(opened));
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "open_menu", Value::from(open_menu_cb)).ok();

    let update_menu_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let slot = pop_opt_u32(&mut stack).unwrap_or(255).min(255) as u8;
        let item = stack.pop_front();
        let parsed = match &item {
            Value::Nil => Some(None),
            value => menu_item(ctx, value, slot).map(Some),
        };
        let updated = match (uuid_arg(ctx, &self_value), parsed) {
            (Some(uuid), Some(item)) => {
                tuff_plugin_sdk::menu::update_slot(&uuid, slot, item.as_ref()).is_ok()
            }
            _ => false,
        };
        stack.push_back(Value::Boolean(updated));
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "update_menu", Value::from(update_menu_cb))
        .ok();

    let close_menu_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        if let Some(uuid) = uuid_arg(ctx, &self_value) {
            tuff_plugin_sdk::menu::close(&uuid);
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "close_menu", Value::from(close_menu_cb))
        .ok();

    let update_inventory_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let updated = match &self_value {
            Value::Table(self_table) => match table_string(ctx, self_table, "uuid") {
                Some(uuid) => {
                    let tuff: Table = match ctx.globals().get(ctx, "tuff") {
                        Value::Table(t) => t,
                        _ => return Ok(CallbackReturn::Return),
                    };
                    let open: Table = match tuff.get(ctx, "_open") {
                        Value::Table(t) => t,
                        _ => return Ok(CallbackReturn::Return),
                    };
                    let id = table_string(ctx, &open, &uuid).unwrap_or_default();
                    if id.is_empty() {
                        false
                    } else {
                        let menus: Table = match tuff.get(ctx, "_menus") {
                            Value::Table(t) => t,
                            _ => return Ok(CallbackReturn::Return),
                        };
                        let per_player: Table = match menus.get(ctx, uuid.clone()) {
                            Value::Table(t) => t,
                            _ => return Ok(CallbackReturn::Return),
                        };
                        let meta: Table = match per_player.get(ctx, id.clone()) {
                            Value::Table(t) => t,
                            _ => return Ok(CallbackReturn::Return),
                        };
                        let rows = table_int(ctx, &meta, "rows").unwrap_or(1).clamp(1, 6) as u8;
                        let title = table_string(ctx, &meta, "title").unwrap_or_default();
                        let items = meta.get(ctx, "items");
                        tuff_plugin_sdk::menu::open(
                            &uuid,
                            &id,
                            rows,
                            &title,
                            &menu_items(ctx, &items),
                        )
                        .is_ok()
                    }
                }
                None => false,
            },
            _ => false,
        };
        stack.push_back(Value::Boolean(updated));
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "update_inventory", Value::from(update_inventory_cb))
        .ok();

    let add_effect_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let effect = pop_string(&mut stack);
        let duration = pop_opt_i32(&mut stack).unwrap_or(0);
        let amplifier = pop_opt_u32(&mut stack).unwrap_or(0).min(255) as u8;
        let particles = matches!(stack.pop_front(), Value::Boolean(true));
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid") {
                tuff_plugin_sdk::players::add_effect(
                    &uuid, &effect, duration, amplifier, particles,
                )
                .ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "add_effect", Value::from(add_effect_cb))
        .ok();

    let clear_effects_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let effect = pop_string(&mut stack);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid") {
                let effect = (!effect.is_empty()).then_some(effect.as_str());
                tuff_plugin_sdk::players::clear_effects(&uuid, effect).ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player
        .set(ctx, "clear_effects", Value::from(clear_effects_cb))
        .ok();

    let set_xp_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let self_value = stack.pop_front();
        let level = pop_opt_i32(&mut stack).unwrap_or(0);
        let points = pop_opt_i32(&mut stack).unwrap_or(0);
        if let Value::Table(self_table) = self_value {
            if let Some(uuid) = table_string(ctx, &self_table, "uuid") {
                tuff_plugin_sdk::players::set_xp(&uuid, level, points).ok();
            }
        }
        Ok(CallbackReturn::Return)
    });
    player.set(ctx, "set_xp", Value::from(set_xp_cb)).ok();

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
fn menu_items<'gc>(ctx: Context<'gc>, value: &Value<'gc>) -> Vec<tuff_plugin_sdk::menu::MenuItem> {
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

/// The item id shown in the player's open plugin menu at `slot`, if any.
fn menu_item_name<'gc>(ctx: Context<'gc>, uuid: &str, slot: i64) -> String {
    let tuff: Table = match ctx.globals().get(ctx, "tuff") {
        Value::Table(t) => t,
        _ => return String::new(),
    };
    let open: Table = match tuff.get(ctx, "_open") {
        Value::Table(t) => t,
        _ => return String::new(),
    };
    let id = table_string(ctx, &open, uuid).unwrap_or_default();
    if id.is_empty() {
        return String::new();
    }
    let menus: Table = match tuff.get(ctx, "_menus") {
        Value::Table(t) => t,
        _ => return String::new(),
    };
    let per_player: Table = match menus.get(ctx, uuid.to_owned()) {
        Value::Table(t) => t,
        _ => return String::new(),
    };
    let meta: Table = match per_player.get(ctx, id) {
        Value::Table(t) => t,
        _ => return String::new(),
    };
    let items: Table = match meta.get(ctx, "items") {
        Value::Table(t) => t,
        _ => return String::new(),
    };
    match items.get(ctx, slot + 1) {
        Value::Table(entry) => table_string(ctx, &entry, "item").unwrap_or_default(),
        _ => String::new(),
    }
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
        let tuff: Table = match ctx.globals().get(ctx, "tuff") {
            Value::Table(t) => t,
            _ => return Ok(CallbackReturn::Return),
        };
        let handlers: Table = match tuff.get(ctx, "_handlers") {
            Value::Table(t) => t,
            _ => return Ok(CallbackReturn::Return),
        };
        handlers.set(ctx, event, handler).ok();
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "on", Value::from(on_cb)).ok();

    let broadcast_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let (text, mini) = pop_text(ctx, &mut stack);
        if mini {
            tuff_plugin_sdk::world::broadcast_minimessage(&text).ok();
        } else {
            broadcast(&text);
        }
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "broadcast", Value::from(broadcast_cb)).ok();

    let intercept_state_cb = Callback::from_fn(&ctx, |_ctx, _exec, mut stack| {
        let kind = pop_string(&mut stack);
        let state_kind = match kind.as_str() {
            "game_mode" | "game-mode" => Some(tuff_plugin_sdk::StateKind::GameMode),
            "hunger_loss" | "hunger-loss" => Some(tuff_plugin_sdk::StateKind::HungerLoss),
            "teleport" => Some(tuff_plugin_sdk::StateKind::Teleport),
            "bed_spawn" | "bed-spawn" => Some(tuff_plugin_sdk::StateKind::BedSpawn),
            _ => None,
        };
        let accepted = state_kind.is_some_and(|kind| {
            tuff_plugin_sdk::events::intercept_state(kind, None, "", "").is_ok()
        });
        stack.push_back(Value::Boolean(accepted));
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "intercept_state", Value::from(intercept_state_cb))
        .ok();

    let discord = Table::new(&ctx);
    let discord_notify_cb = Callback::from_fn(&ctx, |_ctx, _exec, mut stack| {
        let title = pop_string(&mut stack);
        let message = pop_string(&mut stack);
        let color = pop_opt_u32(&mut stack);
        let posted = tuff_discord_api::webhook::Webhook::any()
            .notify_embed(title, message, color)
            .is_ok_and(|providers| providers > 0);
        stack.push_back(Value::Boolean(posted));
        Ok(CallbackReturn::Return)
    });
    discord
        .set(ctx, "notify", Value::from(discord_notify_cb))
        .ok();
    tuff.set(ctx, "discord", Value::from(discord)).ok();

    let block_get_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let Some((dimension, x, y, z)) = pop_block_pos(ctx, &mut stack) else {
            stack.push_back(Value::Nil);
            return Ok(CallbackReturn::Return);
        };
        let mut buffer = [0u8; 512];
        match tuff_plugin_sdk::block_get(&dimension, [x, y, z], &mut buffer) {
            Ok(state) => stack.into_back(ctx, state.to_owned()),
            Err(_) => stack.push_back(Value::Nil),
        }
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "block_get", Value::from(block_get_cb)).ok();

    let block_set_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let Some((dimension, x, y, z)) = pop_block_pos(ctx, &mut stack) else {
            stack.push_back(Value::Boolean(false));
            return Ok(CallbackReturn::Return);
        };
        let state = pop_string(&mut stack);
        let updates = pop_bool_default(&mut stack, true);
        let applied = tuff_plugin_sdk::block_set(&dimension, [x, y, z], &state, updates).is_ok();
        stack.push_back(Value::Boolean(applied));
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "block_set", Value::from(block_set_cb)).ok();

    let spawn_entity_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let dimension = pop_string(&mut stack);
        let kind = pop_string(&mut stack);
        let x = pop_f64(&mut stack);
        let y = pop_f64(&mut stack);
        let z = pop_f64(&mut stack);
        let snbt = match stack.pop_front() {
            Value::String(text) => Some(text.to_string()),
            _ => None,
        };
        match World::new(&dimension).spawn(&kind, vec3(x, y, z), snbt.as_deref()) {
            Ok(entity) => stack.into_back(ctx, entity.uuid().to_string()),
            Err(_) => stack.push_back(Value::Nil),
        }
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "spawn_entity", Value::from(spawn_entity_cb))
        .ok();

    let remove_entity_cb = Callback::from_fn(&ctx, |_ctx, _exec, mut stack| {
        let text = pop_string(&mut stack);
        let removed = Uuid::parse(&text).is_some_and(|uuid| EntityRef(uuid).remove().is_ok());
        stack.push_back(Value::Boolean(removed));
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "remove_entity", Value::from(remove_entity_cb))
        .ok();

    let merge_entity_cb = Callback::from_fn(&ctx, |_ctx, _exec, mut stack| {
        let uuid_text = pop_string(&mut stack);
        let snbt = pop_string(&mut stack);
        let merged =
            Uuid::parse(&uuid_text).is_some_and(|uuid| EntityRef(uuid).merge(&snbt).is_ok());
        stack.push_back(Value::Boolean(merged));
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "merge_entity", Value::from(merge_entity_cb))
        .ok();

    let players = Table::new(&ctx);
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
    players
        .set(ctx, "by_name", Value::from(player_by_name_cb))
        .ok();

    let player_by_uuid_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let uuid = pop_string(&mut stack);
        let found = tuff_plugin_sdk::players::online()
            .into_iter()
            .find(|player| player.uuid.to_string() == uuid);
        match found {
            Some(player) => {
                let table = player_table(ctx, &player.name, &player.uuid.to_string());
                stack.push_back(Value::from(table));
            }
            None => stack.push_back(Value::Nil),
        }
        Ok(CallbackReturn::Return)
    });
    players
        .set(ctx, "by_uuid", Value::from(player_by_uuid_cb))
        .ok();

    let online_players_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let list = Table::new(&ctx);
        for (index, player) in tuff_plugin_sdk::players::online().into_iter().enumerate() {
            list.set(
                ctx,
                (index + 1) as i64,
                Value::from(player_table(ctx, &player.name, &player.uuid.to_string())),
            )
            .ok();
        }
        stack.push_back(Value::from(list));
        Ok(CallbackReturn::Return)
    });
    players
        .set(ctx, "online", Value::from(online_players_cb))
        .ok();
    tuff.set(ctx, "players", Value::from(players)).ok();

    let teams = Table::new(&ctx);
    let teams_all_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let list = Table::new(&ctx);
        for (index, name) in world::teams().into_iter().enumerate() {
            list.set(ctx, (index + 1) as i64, Value::from(team_table(ctx, &name)))
                .ok();
        }
        stack.push_back(Value::from(list));
        Ok(CallbackReturn::Return)
    });
    teams.set(ctx, "all", Value::from(teams_all_cb)).ok();

    let team_by_name_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let name = pop_string(&mut stack);
        if world::teams().into_iter().any(|team| team == name) {
            stack.push_back(Value::from(team_table(ctx, &name)));
        } else {
            stack.push_back(Value::Nil);
        }
        Ok(CallbackReturn::Return)
    });
    teams.set(ctx, "by_name", Value::from(team_by_name_cb)).ok();
    tuff.set(ctx, "teams", Value::from(teams)).ok();

    let after_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let ticks = pop_u64(&mut stack);
        let handler = stack.pop_front();
        let id = TIMER_ID.with(|cell| {
            let next = cell.get() + 1;
            cell.set(next);
            next
        });
        let tuff: Table = match ctx.globals().get(ctx, "tuff") {
            Value::Table(t) => t,
            _ => return Ok(CallbackReturn::Return),
        };
        let timers: Table = match tuff.get(ctx, "_timers") {
            Value::Table(t) => t,
            _ => return Ok(CallbackReturn::Return),
        };
        timers.set(ctx, id, handler).ok();
        after(ticks, move || {
            with_lua(|lua| call_timer(lua, id, true));
        });
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "after", Value::from(after_cb)).ok();

    let every_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let ticks = pop_u64(&mut stack);
        let handler = stack.pop_front();
        let id = TIMER_ID.with(|cell| {
            let next = cell.get() + 1;
            cell.set(next);
            next
        });
        let tuff: Table = match ctx.globals().get(ctx, "tuff") {
            Value::Table(t) => t,
            _ => return Ok(CallbackReturn::Return),
        };
        let timers: Table = match tuff.get(ctx, "_timers") {
            Value::Table(t) => t,
            _ => return Ok(CallbackReturn::Return),
        };
        timers.set(ctx, id, handler).ok();
        every(ticks, move || {
            with_lua(|lua| call_timer(lua, id, false));
        });
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "every", Value::from(every_cb)).ok();

    let storage = Table::new(&ctx);

    let store_get_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let key = pop_string(&mut stack);
        match tuff_plugin_sdk::store::get_bytes(&key) {
            Some(bytes) => match String::from_utf8(bytes) {
                Ok(value) => stack.into_back(ctx, value),
                Err(_) => stack.push_back(Value::Nil),
            },
            None => stack.push_back(Value::Nil),
        }
        Ok(CallbackReturn::Return)
    });
    storage.set(ctx, "get", Value::from(store_get_cb)).ok();

    let store_set_cb = Callback::from_fn(&ctx, |_ctx, _exec, mut stack| {
        let key = pop_string(&mut stack);
        let value = stack.pop_front();
        let stored = match value {
            Value::String(value) => {
                tuff_plugin_sdk::store::set_bytes(&key, value.to_string().as_bytes()).is_ok()
            }
            Value::Nil => tuff_plugin_sdk::store::remove_bytes(&key).is_ok(),
            _ => false,
        };
        stack.push_back(Value::Boolean(stored));
        Ok(CallbackReturn::Return)
    });
    storage.set(ctx, "set", Value::from(store_set_cb)).ok();

    let store_remove_cb = Callback::from_fn(&ctx, |_ctx, _exec, mut stack| {
        let key = pop_string(&mut stack);
        let removed = tuff_plugin_sdk::store::remove_bytes(&key).is_ok();
        stack.push_back(Value::Boolean(removed));
        Ok(CallbackReturn::Return)
    });
    storage
        .set(ctx, "remove", Value::from(store_remove_cb))
        .ok();

    tuff.set(ctx, "store", Value::from(storage)).ok();

    let command_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
        let name = pop_string(&mut stack);
        let handler = stack.pop_front();
        let suggester = stack.pop_front();
        let tuff: Table = match ctx.globals().get(ctx, "tuff") {
            Value::Table(t) => t,
            _ => return Ok(CallbackReturn::Return),
        };
        let commands: Table = match tuff.get(ctx, "_commands") {
            Value::Table(t) => t,
            _ => return Ok(CallbackReturn::Return),
        };
        commands.set(ctx, name.clone(), handler).ok();
        let has_suggester = !suggester.is_nil();
        if let Value::Table(suggesters) = tuff.get(ctx, "_suggesters") {
            if has_suggester {
                suggesters.set(ctx, name.clone(), suggester).ok();
            } else {
                suggesters.set(ctx, name.clone(), Value::Nil).ok();
            }
        }
        let args_node =
            argument("args", parser::greedy()).executes(make_command_handler(name.clone()));
        let args_node = if has_suggester {
            let suggest_name = name.clone();
            args_node.suggests(move |req| suggest_command(&suggest_name, req))
        } else {
            args_node
        };
        let registered = literal(name.clone())
            .executes(make_command_handler(name.clone()))
            .then(args_node)
            .register()
            .is_ok();
        stack.push_back(Value::Boolean(registered));
        Ok(CallbackReturn::Return)
    });
    tuff.set(ctx, "command", Value::from(command_cb)).ok();

    tuff.set(ctx, "_commands", Value::from(Table::new(&ctx)))
        .ok();
    tuff.set(ctx, "_suggesters", Value::from(Table::new(&ctx)))
        .ok();
    tuff.set(ctx, "_handlers", Value::from(Table::new(&ctx)))
        .ok();
    tuff.set(ctx, "_timers", Value::from(Table::new(&ctx))).ok();
    tuff.set(ctx, "_sneak", Value::from(Table::new(&ctx))).ok();
    tuff.set(ctx, "_menus", Value::from(Table::new(&ctx))).ok();
    tuff.set(ctx, "_open", Value::from(Table::new(&ctx))).ok();
    globals.set(ctx, "tuff", Value::from(tuff)).ok();
}

fn call_handler(
    lua: &mut Lua,
    event: &str,
    fields: &[(&str, Field)],
    player: Option<(&str, &str)>,
    location: Option<(&str, f64, f64, f64)>,
) -> bool {
    match lua.enter(|ctx| -> Result<bool, String> {
        let tuff: Table = match ctx.globals().get(ctx, "tuff") {
            Value::Table(t) => t,
            _ => return Ok(false),
        };
        let handlers: Table = match tuff.get(ctx, "_handlers") {
            Value::Table(t) => t,
            _ => return Ok(false),
        };
        let handler = handlers.get(ctx, event.to_owned());
        if handler.is_nil() {
            return Ok(false);
        }
        let function = Function::from_value(ctx, handler).map_err(|e| e.to_string())?;
        let table = Table::new(&ctx);
        for (key, value) in fields {
            value.set(ctx, table, *key);
        }
        let cancel_cb = Callback::from_fn(&ctx, |_ctx, _exec, _stack| {
            let _ = tuff_plugin_sdk::events::cancel_event();
            Ok(CallbackReturn::Return)
        });
        table.set(ctx, "cancel", Value::from(cancel_cb)).ok();
        if event == "join" || event == "leave" {
            let set_message_cb = Callback::from_fn(&ctx, |ctx, _exec, mut stack| {
                let _self_value = stack.pop_front();
                let value = stack.pop_front();
                match value {
                    Value::Nil => {
                        let _ = tuff_plugin_sdk::events::suppress_announcement();
                    }
                    value => {
                        let (text, minimessage) = text_value(ctx, value);
                        if minimessage {
                            let _ = tuff_plugin_sdk::events::set_announcement_minimessage(&text);
                        } else {
                            let _ = tuff_plugin_sdk::events::set_announcement(&text);
                        }
                    }
                }
                Ok(CallbackReturn::Return)
            });
            table
                .set(ctx, "set_message", Value::from(set_message_cb))
                .ok();
        }
        if event == "damage_pre" {
            let set_damage_cb = Callback::from_fn(&ctx, |_ctx, _exec, mut stack| {
                let _self_value = stack.pop_front();
                let damage = pop_f64(&mut stack);
                let _ = tuff_plugin_sdk::events::set_event_damage(damage as f32);
                Ok(CallbackReturn::Return)
            });
            table
                .set(ctx, "set_damage", Value::from(set_damage_cb))
                .ok();
        }
        if let Some((dimension, x, y, z)) = location {
            let location = Table::new(&ctx);
            location.set(ctx, "x", x).ok();
            location.set(ctx, "y", y).ok();
            location.set(ctx, "z", z).ok();
            location
                .set(
                    ctx,
                    "dimension",
                    piccolo::String::from_slice(&ctx, dimension),
                )
                .ok();
            table.set(ctx, "location", Value::from(location)).ok();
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
        Ok(true)
    }) {
        Ok(ran) => ran,
        Err(error) => {
            log(Level::Debug, &format!("lua-host: {event} handler: {error}"));
            false
        }
    }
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
fn compile_function<'gc>(
    ctx: Context<'gc>,
    name: &str,
    source: &str,
) -> Result<Function<'gc>, String> {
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
        let tuff: Table = match ctx.globals().get(ctx, "tuff") {
            Value::Table(t) => t,
            _ => return Ok(()),
        };
        let timers: Table = match tuff.get(ctx, "_timers") {
            Value::Table(t) => t,
            _ => return Ok(()),
        };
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

fn mark_sneak(lua: &mut Lua, uuid: &str, sneaking: bool) {
    let _ = lua.enter(|ctx| -> Result<(), String> {
        let tuff: Table = match ctx.globals().get(ctx, "tuff") {
            Value::Table(t) => t,
            _ => return Ok(()),
        };
        let sneak: Table = match tuff.get(ctx, "_sneak") {
            Value::Table(t) => t,
            _ => return Ok(()),
        };
        sneak
            .set(ctx, uuid.to_owned(), Value::Boolean(sneaking))
            .ok();
        Ok(())
    });
}

/// Runs a lifecycle handler (`enable` after the plugin is live, `unload`
/// while it is being dropped) stored by `tuff.on`, if the script loaded.
fn run_lifecycle(event: &str) {
    with_lua(|lua| {
        call_handler(lua, event, &[], None, None);
    });
}

/// Runs a command handler stored by `tuff.command`, if the script is loaded.
fn run_command(name: &str, args: &str, sender: Option<&Player>) -> bool {
    with_lua(|lua| call_command(lua, name, args, sender)).is_some()
}

/// Builds the host handler for a command name registered from Lua.
fn make_command_handler(name: String) -> impl Fn(Ctx) -> Outcome + 'static {
    move |ctx: Ctx| -> Outcome {
        let args = ctx.get::<String>("args").unwrap_or_default();
        let sender = ctx.sender.clone();
        match run_command(&name, &args, sender.as_ref()) {
            true => Ok(0),
            false => Err("lua-host is not ready".to_owned()),
        }
    }
}

/// Calls the Lua function registered as a command's completion handler.
fn suggest_command(name: &str, req: &tuff_plugin_sdk::command::Suggest) -> Vec<String> {
    with_lua(|lua| {
        lua.enter(|ctx| -> Result<Vec<String>, String> {
            let tuff: Table = match ctx.globals().get(ctx, "tuff") {
                Value::Table(t) => t,
                _ => return Ok(Vec::new()),
            };
            let suggesters: Table = match tuff.get(ctx, "_suggesters") {
                Value::Table(t) => t,
                _ => return Ok(Vec::new()),
            };
            let handler = suggesters.get(ctx, name.to_owned());
            if handler.is_nil() {
                return Ok(Vec::new());
            }
            let function = Function::from_value(ctx, handler).map_err(|e| e.to_string())?;
            let arguments = Table::new(&ctx);
            arguments
                .set(ctx, "name", piccolo::String::from_slice(&ctx, name))
                .ok();
            arguments
                .set(ctx, "line", piccolo::String::from_slice(&ctx, &req.line))
                .ok();
            arguments
                .set(
                    ctx,
                    "partial",
                    piccolo::String::from_slice(&ctx, &req.partial),
                )
                .ok();
            if let Some(player) = &req.sender {
                arguments
                    .set(
                        ctx,
                        "player",
                        Value::from(player_table(ctx, &player.name, &player.uuid.to_string())),
                    )
                    .ok();
            }
            let executor = Executor::start(ctx, function, (Value::from(arguments),));
            let mut fuel = Fuel::with(10_000_000);
            while !executor.step(ctx, &mut fuel) {
                fuel = Fuel::with(10_000_000);
            }
            let value = match executor.take_result::<Value>(ctx) {
                Ok(Ok(value)) => value,
                Ok(Err(error)) => {
                    log(
                        Level::Debug,
                        &format!("lua-host: {name} suggest handler: {error}"),
                    );
                    return Ok(Vec::new());
                }
                Err(_) => return Ok(Vec::new()),
            };
            let mut out = Vec::new();
            if let Value::Table(list) = value {
                for i in 1..=list.length() {
                    if let Value::String(text) = list.get(ctx, i) {
                        out.push(text.to_string());
                    }
                }
            }
            Ok(out)
        })
    })
    .unwrap_or_else(|| Ok(Vec::new()))
    .unwrap_or_default()
}

/// Calls the Lua function registered for command `name`.
fn call_command(lua: &mut Lua, name: &str, args: &str, sender: Option<&Player>) -> Option<()> {
    lua.enter(|ctx| -> Result<(), String> {
        let tuff: Table = match ctx.globals().get(ctx, "tuff") {
            Value::Table(t) => t,
            _ => return Ok(()),
        };
        let commands: Table = match tuff.get(ctx, "_commands") {
            Value::Table(t) => t,
            _ => return Ok(()),
        };
        let handler = commands.get(ctx, name.to_owned());
        if handler.is_nil() {
            return Ok(());
        }
        let function = Function::from_value(ctx, handler).map_err(|e| e.to_string())?;
        let table = Table::new(&ctx);
        table
            .set(ctx, "name", piccolo::String::from_slice(&ctx, name))
            .ok();
        table
            .set(ctx, "args", piccolo::String::from_slice(&ctx, args))
            .ok();
        if let Some(player) = sender {
            table
                .set(
                    ctx,
                    "player",
                    Value::from(player_table(ctx, &player.name, &player.uuid.to_string())),
                )
                .ok();
        }
        let executor = Executor::start(ctx, function, (Value::from(table),));
        let mut fuel = Fuel::with(10_000_000);
        while !executor.step(ctx, &mut fuel) {
            fuel = Fuel::with(10_000_000);
        }
        Ok(())
    })
    .ok()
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
            modules
                .set(ctx, name.to_owned(), Value::from(function))
                .ok();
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
#[allow(dead_code)]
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

/// Reads every `.lua` file synchronously, for the register phase (the async
/// executor does not run yet, so commands can be claimed as scripts load).
fn read_sources_sync() -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut queue = vec![String::new()];
    while let Some(dir) = queue.pop() {
        let entries = match files::list_dir_sync(&dir) {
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
            } else if path.ends_with(".lua")
                && let Ok(bytes) = files::read_sync(&path)
                && let Ok(source) = String::from_utf8(bytes)
            {
                out.insert(path, source);
            }
        }
    }
    out
}

fn block_state_field(state: &str) -> [(&'static str, Field); 1] {
    [("state", Field::Str(state.to_owned()))]
}

fn player_fields(player: &tuff_plugin_sdk::types::Player) -> (String, String) {
    (player.name.clone(), player.uuid.to_string())
}

fn has_handler(event: &str) -> bool {
    with_lua(|lua| {
        lua.enter(|ctx| {
            let Value::Table(tuff) = ctx.globals().get(ctx, "tuff") else {
                return false;
            };
            let Value::Table(handlers) = tuff.get(ctx, "_handlers") else {
                return false;
            };
            !handlers.get(ctx, event.to_owned()).is_nil()
        })
    })
    .unwrap_or(false)
}

/// Subscribes to `E` on the host only when the script registered a handler
/// for it; an unused event never wakes the guest or waits for a decision.
fn maybe_on<E: tuff_plugin_sdk::events::Case>(
    enabled: bool,
    handler: impl Fn(&E::Payload) + 'static,
) -> Result<(), tuff_plugin_sdk::types::RegisterError> {
    if enabled { on::<E>(handler) } else { Ok(()) }
}

struct LuaHost;

impl Plugin for LuaHost {
    fn register() -> Result<(), String> {
        // Load scripts first, in the register phase, so `tuff.command` can
        // claim commands and only events with a real Lua handler are
        // subscribed on the host.
        declare_permission("lua-host.war", 2);
        let sources = read_sources_sync();
        SOURCES.with(|cell| *cell.borrow_mut() = sources.clone());
        load_script(sources);
        maybe_on::<ev::Chat>(has_handler("chat"), |chat| {
            let name = chat.player.name.clone();
            let uuid = chat.player.uuid.to_string();
            with_lua(|lua| {
                call_handler(
                    lua,
                    "chat",
                    &[
                        ("name", Field::Str(name.clone())),
                        ("message", Field::Str(chat.message.clone())),
                    ],
                    Some((&name, &uuid)),
                    None,
                );
            });
        })?;
        maybe_on::<ev::Command>(has_handler("command"), |command| {
            let name = command.player.name.clone();
            let uuid = command.player.uuid.to_string();
            with_lua(|lua| {
                call_handler(
                    lua,
                    "command",
                    &[
                        ("name", Field::Str(name.clone())),
                        ("command", Field::Str(command.message.clone())),
                        ("message", Field::Str(command.message.clone())),
                    ],
                    Some((&name, &uuid)),
                    None,
                );
            });
        })?;
        maybe_on::<ev::Join>(has_handler("join"), |player| {
            let name = player.name.clone();
            let uuid = player.uuid.to_string();
            with_lua(|lua| {
                call_handler(
                    lua,
                    "join",
                    &[("name", Field::Str(name.clone()))],
                    Some((&name, &uuid)),
                    None,
                );
            });
        })?;
        maybe_on::<ev::Leave>(has_handler("leave"), |player| {
            let name = player.name.clone();
            let uuid = player.uuid.to_string();
            with_lua(|lua| {
                call_handler(
                    lua,
                    "leave",
                    &[("name", Field::Str(name.clone()))],
                    Some((&name, &uuid)),
                    None,
                );
            });
        })?;
        maybe_on::<ev::PlayerState>(
            has_handler("respawn") || has_handler("sneak"),
            |change| match change {
            tuff_plugin_sdk::types::StateChange::Respawn(respawn) => {
                let name = respawn.player.name.clone();
                let uuid = respawn.player.uuid.to_string();
                let location = Some((
                    respawn.dimension.as_str(),
                    respawn.pos.x,
                    respawn.pos.y,
                    respawn.pos.z,
                ));
                with_lua(|lua| {
                    call_handler(lua, "respawn", &[], Some((&name, &uuid)), location);
                });
            }
            tuff_plugin_sdk::types::StateChange::Sneak(sneak) => {
                let name = sneak.player.name.clone();
                let uuid = sneak.player.uuid.to_string();
                let fields = [("sneaking", Field::Bool(sneak.sneaking))];
                with_lua(|lua| {
                    mark_sneak(lua, &uuid, sneak.sneaking);
                    call_handler(lua, "sneak", &fields, Some((&name, &uuid)), None);
                });
            }
            _ => {}
        })?;
        maybe_on::<ev::PlayerHurt>(has_handler("damage"), |damage| {
            let name = damage.player.name.clone();
            let uuid = damage.player.uuid.to_string();
            let fields = [
                ("damage_type", Field::Str(damage.damage_type.clone())),
                ("health_lost", Field::Float(f64::from(damage.health_lost))),
            ];
            let location = Some((
                damage.dimension.as_str(),
                damage.pos.x,
                damage.pos.y,
                damage.pos.z,
            ));
            with_lua(|lua| {
                call_handler(lua, "damage", &fields, Some((&name, &uuid)), location);
            });
        })?;
        maybe_on::<ev::DamagePre>(has_handler("damage_pre"), |damage| {
            let victim = player_fields(&damage.player);
            let attacker = damage.attacker.as_ref().map_or(Field::Nil, |player| {
                Field::Player(player.name.clone(), player.uuid.to_string())
            });
            let attacker_kind = damage
                .attacker_kind
                .clone()
                .map_or(Field::Nil, Field::Str);
            let fields = [
                ("damage_type", Field::Str(damage.damage_type.clone())),
                ("damage", Field::Float(f64::from(damage.damage))),
                ("attacker_kind", attacker_kind),
                ("attacker", attacker),
            ];
            let location = Some((
                damage.dimension.as_str(),
                damage.pos.x,
                damage.pos.y,
                damage.pos.z,
            ));
            with_lua(|lua| {
                call_handler(
                    lua,
                    "damage_pre",
                    &fields,
                    Some((&victim.0, &victim.1)),
                    location,
                );
            });
        })?;
        maybe_on::<ev::PlayerDeath>(has_handler("death"), |death| {
            let name = death.player.name.clone();
            let uuid = death.player.uuid.to_string();
            let fields = [("damage_type", Field::Str(death.damage_type.clone()))];
            let location = Some((
                death.dimension.as_str(),
                death.pos.x,
                death.pos.y,
                death.pos.z,
            ));
            with_lua(|lua| {
                call_handler(lua, "death", &fields, Some((&name, &uuid)), location);
            });
        })?;
        maybe_on::<ev::Explosion>(has_handler("explosion"), |explosion| {
            let fields = [
                ("blocks", Field::Int(i64::from(explosion.blocks))),
                (
                    "igniter",
                    explosion
                        .igniter
                        .map_or(Field::Nil, |id| Field::Str(id.to_string())),
                ),
                ("radius", Field::Float(explosion.radius)),
            ];
            let location = Some((
                explosion.dimension.as_str(),
                explosion.center.x,
                explosion.center.y,
                explosion.center.z,
            ));
            with_lua(|lua| {
                call_handler(lua, "explosion", &fields, None, location);
            });
        })?;
        maybe_on::<ev::PlayerAttack>(has_handler("player_attack"), |attack| {
            let name = attack.player.name.clone();
            let uuid = attack.player.uuid.to_string();
            let fields = [
                ("victim", Field::Str(attack.victim.to_string())),
                ("kind", Field::Str(attack.kind.clone())),
                (
                    "custom",
                    attack
                        .custom
                        .clone()
                        .map_or(Field::Nil, |custom| Field::Str(custom)),
                ),
                ("cancelled", Field::Bool(attack.cancelled)),
            ];
            with_lua(|lua| {
                call_handler(lua, "player_attack", &fields, Some((&name, &uuid)), None);
            });
        })?;
        maybe_on::<ev::InventoryOpen>(has_handler("inventory_open"), |window| {
            let name = window.player.name.clone();
            let uuid = window.player.uuid.to_string();
            let fields = [("container", Field::Str(window.container.clone()))];
            with_lua(|lua| {
                call_handler(lua, "inventory_open", &fields, Some((&name, &uuid)), None);
            });
        })?;
        maybe_on::<ev::InventoryClick>(
            has_handler("inventory_click")
                || has_handler("inventory_pickup")
                || has_handler("inventory_item_move")
                || has_handler("inventory_drag"),
            |click| {
            use tuff_plugin_sdk::types::InventoryClickKind as Kind;
            let kind = match click.click {
                Kind::Pickup => "pickup",
                Kind::QuickMove => "quick-move",
                Kind::Swap => "swap",
                Kind::Clone => "clone",
                Kind::Drop => "drop",
                Kind::Drag => "drag",
                Kind::Double => "double",
                Kind::Close => "close",
            };
            let name = click.player.name.clone();
            let uuid = click.player.uuid.to_string();
            let slot = click.slot;
            let item = with_lua(|lua| {
                lua.enter(|ctx| -> Result<String, String> {
                    Ok(menu_item_name(ctx, &uuid, slot.into()))
                })
                .unwrap_or_default()
            })
            .unwrap_or_default();
            let fields = [
                ("container", Field::Str(click.container.clone())),
                ("slot", Field::Int(i64::from(slot))),
                ("click", Field::Str(kind.to_owned())),
                ("item", Field::Str(item)),
            ];
            let event = match kind {
                "pickup" => "inventory_pickup",
                "quick-move" | "swap" => "inventory_item_move",
                "drag" => "inventory_drag",
                _ => "inventory_click",
            };
            with_lua(|lua| {
                call_handler(lua, event, &fields, Some((&name, &uuid)), None);
            });
        })?;
        maybe_on::<ev::InventoryClose>(has_handler("inventory_close"), |close| {
            let name = close.player.name.clone();
            let uuid = close.player.uuid.to_string();
            let fields = [("container", Field::Str(close.container.clone()))];
            with_lua(|lua| {
                call_handler(lua, "inventory_close", &fields, Some((&name, &uuid)), None);
            });
        })?;
        maybe_on::<ev::ItemDrop>(has_handler("item_drop"), |action| {
            let name = action.player.name.clone();
            let uuid = action.player.uuid.to_string();
            let fields = [
                ("item", Field::Str(action.item.clone())),
                ("count", Field::Int(i64::from(action.count))),
            ];
            with_lua(|lua| {
                call_handler(lua, "item_drop", &fields, Some((&name, &uuid)), None);
            });
        })?;
        maybe_on::<ev::ItemPickup>(has_handler("item_pickup"), |action| {
            let name = action.player.name.clone();
            let uuid = action.player.uuid.to_string();
            let fields = [
                ("item", Field::Str(action.item.clone())),
                ("count", Field::Int(i64::from(action.count))),
            ];
            with_lua(|lua| {
                call_handler(lua, "item_pickup", &fields, Some((&name, &uuid)), None);
            });
        })?;
        maybe_on::<ev::UseItem>(has_handler("use_item"), |use_item| {
            let name = use_item.player.name.clone();
            let uuid = use_item.player.uuid.to_string();
            let fields = [("item", Field::Str(use_item.item.clone()))];
            with_lua(|lua| {
                call_handler(lua, "use_item", &fields, Some((&name, &uuid)), None);
            });
        })?;
        maybe_on::<ev::EntityDeath>(has_handler("entity_death"), |entity| {
            let fields = [
                ("entity", Field::Str(entity.uuid.to_string())),
                ("kind", Field::Str(entity.kind.clone())),
            ];
            let location = Some((
                entity.dimension.as_str(),
                entity.pos.x,
                entity.pos.y,
                entity.pos.z,
            ));
            with_lua(|lua| {
                call_handler(lua, "entity_death", &fields, None, location);
            });
        })?;
        maybe_on::<ev::BlockBreak>(has_handler("block_break"), |change| {
            let fields = block_state_field(&change.state);
            let who = change.player.as_ref().map(player_fields);
            let location = Some((
                change.dimension.as_str(),
                change.pos.x as f64,
                change.pos.y as f64,
                change.pos.z as f64,
            ));
            with_lua(|lua| {
                call_handler(
                    lua,
                    "block_break",
                    &fields,
                    who.as_ref()
                        .map(|(name, uuid)| (name.as_str(), uuid.as_str())),
                    location,
                );
            });
        })?;
        maybe_on::<ev::BlockPlace>(has_handler("block_place"), |change| {
            let fields = block_state_field(&change.state);
            let who = change.player.as_ref().map(player_fields);
            let location = Some((
                change.dimension.as_str(),
                change.pos.x as f64,
                change.pos.y as f64,
                change.pos.z as f64,
            ));
            with_lua(|lua| {
                call_handler(
                    lua,
                    "block_place",
                    &fields,
                    who.as_ref()
                        .map(|(name, uuid)| (name.as_str(), uuid.as_str())),
                    location,
                );
            });
        })?;
        maybe_on::<ev::LeftClick>(has_handler("block_break_pre"), |click| {
            let fields = [
                ("state", Field::Str(click.state.clone())),
                ("face", Field::Str(format!("{:?}", click.face))),
            ];
            let who = player_fields(&click.player);
            let location = Some((
                click.dimension.as_str(),
                click.pos.x as f64,
                click.pos.y as f64,
                click.pos.z as f64,
            ));
            with_lua(|lua| {
                call_handler(
                    lua,
                    "block_break_pre",
                    &fields,
                    Some((&who.0, &who.1)),
                    location,
                );
            });
        })?;
        maybe_on::<ev::BlockBreakFinish>(
            has_handler("block_break_finish"),
            |click| {
            let fields = [
                ("state", Field::Str(click.state.clone())),
                ("face", Field::Str(format!("{:?}", click.face))),
            ];
            let who = player_fields(&click.player);
            let location = Some((
                click.dimension.as_str(),
                click.pos.x as f64,
                click.pos.y as f64,
                click.pos.z as f64,
            ));
            with_lua(|lua| {
                call_handler(
                    lua,
                    "block_break_finish",
                    &fields,
                    Some((&who.0, &who.1)),
                    location,
                );
            });
        })?;
        maybe_on::<ev::RightClick>(has_handler("block_place_pre"), |click| {
            let fields = [
                ("state", Field::Str(click.state.clone())),
                ("face", Field::Str(format!("{:?}", click.face))),
            ];
            let who = player_fields(&click.player);
            let location = Some((
                click.dimension.as_str(),
                click.pos.x as f64,
                click.pos.y as f64,
                click.pos.z as f64,
            ));
            with_lua(|lua| {
                call_handler(
                    lua,
                    "block_place_pre",
                    &fields,
                    Some((&who.0, &who.1)),
                    location,
                );
            });
        })?;
        maybe_on::<ev::BedSleep>(has_handler("bed_sleep"), |sleep| {
            let who = player_fields(&sleep.player);
            let location = Some((
                sleep.dimension.as_str(),
                sleep.pos.x as f64,
                sleep.pos.y as f64,
                sleep.pos.z as f64,
            ));
            with_lua(|lua| {
                call_handler(lua, "bed_sleep", &[], Some((&who.0, &who.1)), location);
            });
        })?;
        maybe_on::<ev::MenuClick>(has_handler("menu_click"), |click| {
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
            let fields = [
                ("menu", Field::Str(click.menu.clone())),
                ("slot", Field::Int(i64::from(click.slot))),
                ("click", Field::Str(kind.to_owned())),
            ];
            let who = player_fields(&click.player);
            with_lua(|lua| {
                call_handler(lua, "menu_click", &fields, Some((&who.0, &who.1)), None);
            });
        })?;
        maybe_on::<ev::MenuClose>(has_handler("menu_close"), |close| {
            let fields = [("menu", Field::Str(close.menu.clone()))];
            let who = player_fields(&close.player);
            with_lua(|lua| {
                call_handler(lua, "menu_close", &fields, Some((&who.0, &who.1)), None);
            });
        })?;
        Ok(())
    }

    fn content(mut content: ContentBuilder) -> ContentBuilder {
        for color in TEAM_BASE_COLORS {
            let bed = format!("minecraft:{color}_bed");
            let id = if color == "white" {
                "lua-host:team_base".to_owned()
            } else {
                format!("lua-host:team_base_{color}")
            };
            content = content.shaped_recipe(
                ShapedRecipe::new(
                    &id,
                    &["DDD", "DBD", "DDD"],
                    RecipeResult::new(&bed, 1).components(TEAM_BASE_COMPONENTS),
                )
                .key('D', "minecraft:diamond")
                .key('B', &bed)
                .category("building")
                .group("lua-host"),
            );
        }
        content
    }

    fn enable() {
        run_lifecycle("enable");
    }

    fn disable() {
        run_lifecycle("unload");
        LUA.with(|cell| *cell.borrow_mut() = None);
        SOURCES.with(|cell| cell.borrow_mut().clear());
    }
}

plugin!(LuaHost {
    id: "lua-host",
    version: "0.10.7",
    description: "Runs main.lua (Lua 5.3, piccolo) with a tuff API",
    caps: [
        files("4 MiB", "Reads the Lua scripts"),
        player_write(
            "all",
            "Messages, items, menus and gameplay changes for scripts"
        ),
        player_read("all", "Reads players, teams and held items for scripts"),
        world_write(
            "all",
            "Spawns, updates and removes display entities for scripts"
        ),
        content("lua-host, minecraft", "Team Base recipe"),
    ],
    requests: ["cap.cross-plugin = all -- notifies the Discord plugin about war events",],
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_lua_scripts_compile() {
        let sources = [
            ("main.lua", include_str!("../main.lua")),
            ("util.lua", include_str!("../util.lua")),
            ("bases.lua", include_str!("../bases.lua")),
            ("beds.lua", include_str!("../beds.lua")),
            ("war.lua", include_str!("../war.lua")),
            ("displays.lua", include_str!("../displays.lua")),
            ("tuff.d.lua", include_str!("../tuff.d.lua")),
        ];
        for (name, source) in sources {
            let mut lua = Lua::full();
            let result = lua.enter(|ctx| -> Result<(), String> {
                FunctionPrototype::compile(ctx, name, std::io::Cursor::new(source.as_bytes()))
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            });
            result.unwrap_or_else(|error| panic!("{name}: {error}"));
        }
    }
}
