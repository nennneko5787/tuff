---@meta
-- Type hints for the tuff lua-host API (LuaLS / sumneko in VSCode).
-- This file is declarations only; the host never requires it at runtime.

---@class MessageTable
--- A chat message: a plain string, or this table for MiniMessage.
---@field text string
---@field minimessage boolean|nil
---@field mini boolean|nil

---@class Location
--- A position in a dimension.
---@field x number
---@field y number
---@field z number
---@field dimension string
---@field yaw number|nil
---@field pitch number|nil

---@class MenuItem
--- One chest-menu slot.
---@field item string
---@field slot integer|nil
---@field count integer|nil
---@field name string|nil
---@field lore string[]|nil
---@field components string|nil

---@class Team
---@field name string
---@field members fun(self: Team): string[]
---@field players fun(self: Team): Player[]

---@class Player
---@field name string
---@field uuid string
---@field team Team|nil
---@field tell fun(self: Player, text: string|MessageTable): nil
---@field title fun(self: Player, text: string|MessageTable): nil
---@field show_title fun(self: Player, title: string|MessageTable, subtitle?: string|MessageTable, fade_in?: integer, stay?: integer, fade_out?: integer): nil
---@field clear_title fun(self: Player): nil
---@field action_bar fun(self: Player, text: string|MessageTable): nil
---@field give fun(self: Player, item: string, count?: integer): nil
---@field give_tagged fun(self: Player, item: string, count?: integer, custom_data?: string, custom_name?: string): nil
---@field take fun(self: Player, item: string, count?: integer, all_or_nothing?: boolean): nil
---@field clear_inventory fun(self: Player): nil
---@field heal fun(self: Player, health?: number, food?: integer): nil
---@field set_game_mode fun(self: Player, mode: "survival"|"creative"|"adventure"|"spectator"): nil
---@field teleport fun(self: Player, location: Location|string, x?: number, y?: number, z?: number, yaw?: number, pitch?: number): nil
---@field set_respawn_point fun(self: Player, location: Location|string, x?: integer, y?: integer, z?: integer): nil
---@field clear_respawn_point fun(self: Player): nil
---@field set_outgoing_damage_scale fun(self: Player, scale: number): nil
---@field set_incoming_damage_scale fun(self: Player, scale: number): nil
---@field has_permission fun(self: Player, node: string): boolean
---@field held_item fun(self: Player): string|nil
---@field set_xp fun(self: Player, level: integer, points: integer): nil
---@field add_effect fun(self: Player, effect: string, duration: integer, amplifier?: integer, particles?: boolean): nil
---@field clear_effects fun(self: Player, effect?: string): nil
---@field get_location fun(self: Player): Location|nil
---@field is_sneaking fun(self: Player): boolean
---@field open_menu fun(self: Player, id: string, rows: integer, title: string, items: MenuItem[]): boolean
---@field update_menu fun(self: Player, slot: integer, item?: MenuItem): boolean
---@field close_menu fun(self: Player): nil
---@field update_inventory fun(self: Player): boolean

---@class Store
---@field get fun(key: string): string|nil
---@field set fun(key: string, value: string|nil): boolean
---@field remove fun(key: string): boolean

---@class Players
---@field online fun(): Player[]
---@field by_name fun(name: string): Player|nil
---@field by_uuid fun(uuid: string): Player|nil

---@class Teams
---@field all fun(): Team[]
---@field by_name fun(name: string): Team|nil

---@class EventContext
--- The context passed to `tuff.on` handlers. Fields vary by event.
--- On `join`/`leave`, `ctx:set_message(value)` replaces the vanilla yellow
--- announcement and `ctx:set_message(nil)` suppresses it.
--- The lifecycle events `enable` and `unload` receive no fields; `enable`
--- runs once the plugin is live and `unload` before the scripts are dropped.
---@field name string|nil
---@field message string|nil
---@field command string|nil
---@field player Player|nil
---@field state string|nil
---@field face string|nil
---@field cancel fun(self: EventContext)|nil
---@field set_message fun(self: EventContext, value: string|MessageTable|nil)|nil
---@field location Location|nil
---@field sneaking boolean|nil
---@field damage_type string|nil
---@field health_lost number|nil
---@field menu string|nil
---@field slot integer|nil
---@field click string|nil
---@field victim string|nil
---@field kind string|nil
---@field custom string|nil
---@field cancelled boolean|nil
---@field container string|nil
---@field item string|nil
---@field count integer|nil
---@field entity string|nil
---@field blocks integer|nil
---@field igniter string|nil
---@field radius number|nil

---@class CommandContext
--- The context passed to `tuff.command` handlers.
---@field name string
---@field args string
---@field player Player|nil

---@class CommandSuggestContext
--- The context passed to an optional `tuff.command` completion handler.
--- Return an array of candidate strings.
---@field name string
---@field line string
---@field partial string
---@field player Player|nil

---@class Discord
--- Notifications through a loaded discord-srv plugin.
---@field notify fun(title: string, message: string, color?: integer): boolean

---@class Tuff
---@field log fun(level: "info"|"warn"|"error"|"debug", message: string): nil
---@field broadcast fun(text: string|MessageTable): nil
---@field discord Discord
---@field on fun(event: string, handler: fun(ctx: EventContext)): nil
---@field players Players
---@field teams Teams
---@field block_get fun(location: Location): string|nil
---@field block_set fun(location: Location, state: string, updates?: boolean): boolean
---@field spawn_entity fun(dimension: string, kind: string, x: number, y: number, z: number, snbt?: string): string|nil
---@field remove_entity fun(uuid: string): boolean
---@field merge_entity fun(uuid: string, snbt: string): boolean
---@field command fun(name: string, handler: fun(ctx: CommandContext), suggest?: fun(ctx: CommandSuggestContext): string[]): boolean
---@field intercept_state fun(kind: "game_mode"|"hunger_loss"|"teleport"|"bed_spawn"): boolean
---@field after fun(ticks: integer, fn: fun()): nil
---@field every fun(ticks: integer, fn: fun()): nil
---@field store Store

---@type Tuff
tuff = nil
