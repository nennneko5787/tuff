//! Piglins and zombified piglins.
//!
//! Piglins attack players who wear no gold, and anyone who hurts them,
//! opens a chest or breaks gold near them. Handed a gold ingot, a piglin
//! admires it for six seconds and then throws its barter (the
//! `piglin_bartering` loot table) towards the nearest player.
//!
//! Zombified piglins are neutral until hurt, then they and every other
//! zombified piglin nearby hold a grudge against the attacker.

use std::collections::{HashMap, HashSet};

use rand::Rng;
use tuff_vanilla_data::Item;
use tuff_vanilla_data::item::EquipmentSlot;
use tuff_vanilla_data::registry::{Attribute, EntityType, SoundEvent};

use super::attack::MeleeAttack;
use super::goal::{Flags, Goal, GoalSelector};
use super::goals::{LookAtMob, LookAtPlayer, RandomStroll};
use super::monster;
use super::ranged::RangedCrossbowAttack;
use super::target::TargetView;
use super::{Damage, MobCore, MobSounds, Species, data};
use tuff_core::protocol::play::MetadataValue;
use tuff_core::world::drops::EntityFacts;
use tuff_core::world::entity::{
    Effect, EntityInteraction, InteractOutcome, NearbyPlayer, TickContext, TookItemContext,
};
use tuff_core::world::messages::HandEffect;
use tuff_item::item::{ItemStack, MintReason};

const BARTER_TABLE: &str = "minecraft:gameplay/piglin_bartering";
/// Ticks a piglin admires the gold it was handed.
const ADMIRE_TICKS: i32 = 119;
/// A piglin hurt by a player will not barter for this long.
const ADMIRING_DISABLED_TICKS: u64 = 400;
const MAX_REACH_TICKS: i32 = 200;
const REACH_GIVE_UP_DISABLE_TICKS: u64 = 200;
const ARMOR_CHANCE: f32 = 0.1;
const BABY_CHANCE: f32 = 0.2;
const THROW_SPEED: f64 = 0.300_000_011_920_929;
/// Piglins this close to a player who opens a chest or breaks gold turn on
/// them.
pub const ANGER_RANGE: f64 = 16.0;

fn nearest_visible_player(core: &MobCore, cx: &TickContext<'_>) -> Option<[f64; 3]> {
    let range = core.follow_range();
    cx.players
        .iter()
        .copied()
        .filter(|p| {
            let effective = (range * p.visibility(core.kind())).max(2.0);
            !core.blind
                && core.distance_sq(p.position) <= effective * effective
                && core.can_see_point(p.eye(), cx)
        })
        .min_by(|a, b| {
            core.distance_sq(a.position)
                .total_cmp(&core.distance_sq(b.position))
        })
        .map(|p| p.position)
}

fn wears_gold(player: &NearbyPlayer) -> bool {
    player.armor.iter().flatten().any(|item| {
        tuff_datapack::tags::is(tuff_vanilla_data::tag::item::key::PIGLIN_SAFE_ARMOR, *item)
    })
}

/// Adult piglins go for players without gold, and for those they hold a
/// grudge against.
fn piglin_prey(mob: &MobCore, player: &NearbyPlayer) -> bool {
    !mob.is_baby() && (!wears_gold(player) || mob.anger.is_some_and(|a| a.target == player.uuid))
}

/// How far a piglin walks for something it wants.
const WANTED_ITEM_RANGE: f64 = 9.0;
const INVENTORY_SLOTS: usize = 8;
const EAT_COOLDOWN: u64 = 200;
const HUNT_DELAY: std::ops::RangeInclusive<u64> = 600..=2400;
const AVOID_ZOMBIFIED_RANGE_SQ: f64 = 36.0;
const AVOID_DISTANCE: f64 = 12.0;

/// What a piglin remembers: its pockets and the timers of its habits.
#[derive(Debug, Default)]
pub struct PiglinBrain {
    pub inventory: Vec<ItemStack>,
    ate_until: u64,
    admiring_disabled_until: u64,
    /// Ticks spent walking to a loved item, and until when walking to
    /// loved items is off after giving up.
    reach_ticks: i32,
    walk_to_loved_disabled_until: u64,
    next_hunt: u64,
    hunting: Option<i32>,
    /// Ticks left admiring the item in its off hand.
    admire: i32,
    /// Items it picked up, with their components, not yet put away.
    received: Vec<ItemStack>,
    /// Fleeing hoglins that outnumber its kind: from whom, and until when.
    retreat: Option<(i32, u64)>,
    /// Celebrating a kill at a spot until a tick, maybe dancing.
    celebrate: Option<Celebration>,
    /// A baby's countdown to looking for a baby hoglin to ride.
    ride_ticker: i32,
    /// The baby hoglin it means to ride, and until when.
    ride: Option<(i32, u64)>,
    dancing_shown: bool,
    /// A fellow piglin called a retreat from this entity.
    retreat_pending: Option<i32>,
    /// A player it can see within sixteen blocks holds something it loves.
    jealous: bool,
    /// The CannotHunt flag: this piglin will not start hunting hoglins.
    pub cannot_hunt: bool,
    /// A baby's hurt avoidance of an arbitrary attacker, and until when.
    avoid_attacker: Option<(i32, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Celebration {
    at: [f64; 3],
    until: u64,
    dancing: bool,
}

impl PiglinBrain {
    fn can_add(&self, item: Item) -> bool {
        self.inventory.len() < INVENTORY_SLOTS
            || self
                .inventory
                .iter()
                .any(|s| s.item() == item && s.count() < s.item().max_stack_size())
    }

    fn add(&mut self, mut stack: ItemStack) -> Option<ItemStack> {
        for held in &mut self.inventory {
            if held.item() == stack.item() && held.components == stack.components {
                let room = held.item().max_stack_size().saturating_sub(held.count());
                held.transfer(&mut stack, room);
            }
        }
        if stack.count() == 0 {
            return None;
        }
        if self.inventory.len() < INVENTORY_SLOTS {
            self.inventory.push(stack);
            return None;
        }
        Some(stack)
    }
}

/// An anger message one piglin or brute passes to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PiglinAlert {
    /// Turn on `attacker` unless the receiver's current grudge is closer.
    Anger { attacker: i32 },
    /// Turn on the nearest visible attackable player (universal anger).
    UniversalAnger,
}

/// What other mobs need to know about ticking piglins: whether they can
/// hunt, how long until they may hunt hoglins again, and pending anger
/// broadcasts to deliver when they tick.
#[derive(Debug, Default)]
pub(crate) struct PiglinStatus {
    cannot_hunt: HashSet<i32>,
    hunt_until: HashMap<i32, u64>,
    alerts: Vec<(i32, PiglinAlert)>,
}

fn sync_piglin_hunt_timer(core: &mut MobCore, cx: &TickContext) {
    let until = {
        let status = cx.state.get::<PiglinStatus>();
        status.hunt_until.get(&core.base.id).copied()
    };
    if let Some(until) = until {
        core.piglin.next_hunt = until;
    }
}

fn set_piglin_hunt_until(cx: &TickContext, id: i32, until: u64) {
    cx.state.get::<PiglinStatus>().hunt_until.insert(id, until);
}

fn dont_hunt_after_hoglin(core: &mut MobCore, cx: &mut TickContext) {
    let until = cx.tick + cx.rng.gen_range(HUNT_DELAY);
    core.piglin.next_hunt = until;
    set_piglin_hunt_until(cx, core.base.id, until);
}

pub(crate) fn publish_piglin_status(core: &MobCore, cx: &TickContext) {
    let mut status = cx.state.get::<PiglinStatus>();
    if core.piglin.cannot_hunt {
        status.cannot_hunt.insert(core.base.id);
    } else {
        status.cannot_hunt.remove(&core.base.id);
    }
    if core.piglin.next_hunt > cx.tick {
        status
            .hunt_until
            .insert(core.base.id, core.piglin.next_hunt);
    } else {
        status.hunt_until.remove(&core.base.id);
    }
}

pub(crate) fn piglin_can_hunt(cx: &TickContext, id: i32, kind: EntityType) -> bool {
    if kind == EntityType::PiglinBrute {
        return false;
    }
    // Accessing the state creates it; a plain Piglin is allowed to hunt.
    !cx.state.get::<PiglinStatus>().cannot_hunt.contains(&id)
}

pub(crate) fn piglin_hunted_recently(cx: &TickContext, id: i32) -> bool {
    let status = cx.state.get::<PiglinStatus>();
    status
        .hunt_until
        .get(&id)
        .is_some_and(|until| *until > cx.tick)
}

fn queue_piglin_alert(cx: &TickContext, id: i32, alert: PiglinAlert) {
    cx.state.get::<PiglinStatus>().alerts.push((id, alert));
}

pub(crate) fn take_piglin_alerts(cx: &TickContext, id: i32) -> Vec<PiglinAlert> {
    let mut status = cx.state.get::<PiglinStatus>();
    let mut out = Vec::new();
    status.alerts.retain(|(recipient, alert)| {
        if *recipient == id {
            out.push(*alert);
            false
        } else {
            true
        }
    });
    out
}

/// Removes the grudge when its target died (players only if
/// `forgive_dead_players` is on), as `StopBeingAngryIfTargetDead` does.
pub(crate) fn stop_anger_on_dead_target(core: &mut MobCore, cx: &TickContext) {
    let Some(anger) = core.anger else {
        return;
    };
    let Some(target) = target_view_by_uuid(cx, anger.target) else {
        return;
    };
    if target.alive {
        return;
    }
    let forgive = cx.shared.game_rules.borrow().bool("forgive_dead_players");
    if !target.is_player() || forgive {
        core.anger = None;
    }
}

fn is_loved(item: Item) -> bool {
    tuff_datapack::tags::is(tuff_vanilla_data::tag::item::key::PIGLIN_LOVED, item)
}

fn is_preferred_weapon(item: Item) -> bool {
    tuff_datapack::tags::is(
        tuff_vanilla_data::tag::item::key::PIGLIN_PREFERRED_WEAPONS,
        item,
    )
}

fn holds_loved_offhand(mob: &MobCore) -> bool {
    mob.equipment
        .get(EquipmentSlot::Offhand)
        .is_some_and(|s| is_loved(s.item()))
}

fn prefers_weapon(mob: &MobCore, item: Item) -> bool {
    !mob.is_baby() && is_preferred_weapon(item)
}

/// An approximate attribute value a single stack would give in `slot`
/// (the `attribute_modifiers` component only, as mobs compare gear).
fn approximate_attribute(
    core: &MobCore,
    stack: &ItemStack,
    slot: EquipmentSlot,
    attribute: Attribute,
) -> f64 {
    let base = if core.kind().base_attribute(attribute).is_some()
        || core.attribute_bases.iter().any(|(a, _)| *a == attribute)
    {
        core.attribute_base(attribute)
    } else {
        0.0
    };
    let mut by_id: Vec<(String, f64, tuff_vanilla_data::item::ModifierOperation)> = Vec::new();
    stack.for_each_attribute_modifier(|modifier| {
        if modifier.attribute == attribute && modifier.slot.contains(slot) {
            let id = modifier.id.to_owned();
            if let Some(existing) = by_id.iter_mut().find(|(known, ..)| *known == id) {
                existing.1 = modifier.amount;
                existing.2 = modifier.operation;
            } else {
                by_id.push((id, modifier.amount, modifier.operation));
            }
        }
    });
    let mut base_value = base;
    for (_, amount, op) in &by_id {
        if *op == tuff_vanilla_data::item::ModifierOperation::AddValue {
            base_value += amount;
        }
    }
    let mut result = base_value;
    for (_, amount, op) in &by_id {
        if *op == tuff_vanilla_data::item::ModifierOperation::AddMultipliedBase {
            result += base_value * amount;
        }
    }
    for (_, amount, op) in &by_id {
        if *op == tuff_vanilla_data::item::ModifierOperation::AddMultipliedTotal {
            result *= 1.0 + amount;
        }
    }
    attribute.sanitize(result)
}

fn approximate_item_attribute(
    core: &MobCore,
    item: Item,
    slot: EquipmentSlot,
    attribute: Attribute,
) -> f64 {
    #[expect(clippy::disallowed_methods, reason = "comparing mob equipment")]
    let stack = ItemStack::mint(item, 1, MintReason::Test);
    approximate_attribute(core, &stack, slot, attribute)
}

fn is_armor_slot(slot: EquipmentSlot) -> bool {
    matches!(
        slot,
        EquipmentSlot::Head
            | EquipmentSlot::Chest
            | EquipmentSlot::Legs
            | EquipmentSlot::Feet
            | EquipmentSlot::Body
    )
}

fn enchantment_count(stack: &ItemStack) -> usize {
    stack
        .is_enchanted()
        .then(|| {
            stack
                .components
                .enchantments
                .as_ref()
                .map_or(0, |e| e.entries().len())
        })
        .unwrap_or(0)
}

fn can_replace_equal_item(new: &ItemStack, current: &ItemStack) -> bool {
    let new_count = enchantment_count(new);
    let current_count = enchantment_count(current);
    if new_count != current_count {
        return new_count > current_count;
    }
    if new.damage() != current.damage() {
        return new.damage() < current.damage();
    }
    new.components.custom_name.is_some() && current.components.custom_name.is_none()
}

fn compare_armor(
    core: &MobCore,
    new: &ItemStack,
    current: &ItemStack,
    slot: EquipmentSlot,
) -> bool {
    if current.has_enchantment_effect(|e| e.prevent_armor_change) {
        return false;
    }
    let new_armor = approximate_attribute(core, new, slot, Attribute::Armor);
    let current_armor = approximate_attribute(core, current, slot, Attribute::Armor);
    if new_armor != current_armor {
        return new_armor > current_armor;
    }
    let new_toughness = approximate_attribute(core, new, slot, Attribute::ArmorToughness);
    let current_toughness = approximate_attribute(core, current, slot, Attribute::ArmorToughness);
    if new_toughness != current_toughness {
        return new_toughness > current_toughness;
    }
    can_replace_equal_item(new, current)
}

fn compare_weapons(
    core: &MobCore,
    new: &ItemStack,
    current: &ItemStack,
    slot: EquipmentSlot,
) -> bool {
    let new_item = new.item();
    let current_item = current.item();
    if !core.is_baby() {
        let new_preferred = is_preferred_weapon(new_item);
        let current_preferred = is_preferred_weapon(current_item);
        if current_preferred && !new_preferred {
            return false;
        }
        if new_preferred && !current_preferred {
            return true;
        }
    }
    let new_damage = approximate_attribute(core, new, slot, Attribute::AttackDamage);
    let current_damage = approximate_attribute(core, current, slot, Attribute::AttackDamage);
    if new_damage != current_damage {
        return new_damage > current_damage;
    }
    can_replace_equal_item(new, current)
}

/// Piglin.canReplaceCurrentItem for a stack against what it holds.
fn can_replace_current(
    core: &MobCore,
    new: &ItemStack,
    current: Option<&ItemStack>,
    slot: EquipmentSlot,
) -> bool {
    if current.is_some_and(|c| c.has_enchantment_effect(|e| e.prevent_armor_change)) {
        return false;
    }
    let new_wanted = is_loved(new.item()) || prefers_weapon(core, new.item());
    let current_wanted =
        current.is_some_and(|c| is_loved(c.item()) || prefers_weapon(core, c.item()));
    if new_wanted != current_wanted {
        return new_wanted;
    }
    let Some(current) = current else {
        return true;
    };
    if is_armor_slot(slot) {
        compare_armor(core, new, current, slot)
    } else if slot == EquipmentSlot::Mainhand {
        compare_weapons(core, new, current, slot)
    } else {
        false
    }
}

/// The slot a piglin would wear or hold `stack` in, if it would take it
/// over what is there (equipItemIfPossible and its main-hand fallback).
fn replaces_current(mob: &MobCore, stack: &ItemStack) -> Option<EquipmentSlot> {
    let slot = stack
        .equippable()
        .map_or(EquipmentSlot::Mainhand, |e| e.slot);
    if stack.restricted_for(mob.kind()) || !stack.allows_wearer(mob.kind()) {
        return None;
    }
    let current = mob.equipment.get(slot);
    let mut target = slot;
    let mut replace = can_replace_current(mob, stack, current, slot);
    if is_armor_slot(slot) && !replace {
        target = EquipmentSlot::Mainhand;
        replace = mob
            .equipment
            .get(EquipmentSlot::Mainhand)
            .is_none_or(ItemStack::is_empty);
    }
    replace.then_some(target)
}

fn replaces_current_item(mob: &MobCore, item: Item) -> Option<EquipmentSlot> {
    #[expect(clippy::disallowed_methods, reason = "comparing mob equipment")]
    let stack = ItemStack::mint(item, 1, MintReason::Test);
    if stack.restricted_for(mob.kind()) || !stack.allows_wearer(mob.kind()) {
        return None;
    }
    let slot = stack
        .equippable()
        .map_or(EquipmentSlot::Mainhand, |e| e.slot);
    let current = mob.equipment.get(slot);
    can_replace_current(mob, &stack, current, slot).then_some(slot)
}

/// Whether a piglin takes this item off the ground now.
fn wants_item(mob: &MobCore, item: Item, cx: &TickContext) -> bool {
    if !mob.can_pick_up_loot || !cx.shared.game_rules.borrow().bool("mob_griefing") {
        return false;
    }
    let brain = &mob.piglin;
    if (mob.is_baby()
        && tuff_datapack::tags::is(
            tuff_vanilla_data::tag::item::key::IGNORED_BY_PIGLIN_BABIES,
            item,
        ))
        || tuff_datapack::tags::is(tuff_vanilla_data::tag::item::key::PIGLIN_REPELLENTS, item)
        || (cx.tick < brain.admiring_disabled_until && mob.target.is_some())
    {
        return false;
    }
    if item == Item::GoldIngot {
        return !holds_loved_offhand(mob);
    }
    let space = brain.can_add(item);
    if item == Item::GoldNugget {
        return space;
    }
    if tuff_datapack::tags::is(tuff_vanilla_data::tag::item::key::PIGLIN_FOOD, item) {
        return cx.tick >= brain.ate_until && space;
    }
    if is_loved(item) {
        return !holds_loved_offhand(mob) && space;
    }
    replaces_current_item(mob, item).is_some()
}

fn is_takeable(
    mob: &MobCore,
    entity: &tuff_core::world::entity::EntitySummary,
    cx: &TickContext,
) -> bool {
    entity
        .item
        .is_some_and(|(item, count, takeable)| takeable && count > 0 && wants_item(mob, item, cx))
}

/// Walks to the nearest wanted item it sees within nine blocks.
#[derive(Debug, Default)]
struct SeekItem {
    item: Option<i32>,
}

impl SeekItem {
    fn nearest(mob: &MobCore, cx: &TickContext) -> Option<i32> {
        let disabled = cx.tick < mob.piglin.walk_to_loved_disabled_until;
        cx.entities
            .iter()
            .filter(|e| {
                e.item
                    .is_some_and(|(item, count, takeable)| takeable && count > 0 && is_loved(item))
            })
            .filter(|_| !disabled)
            .filter(|e| mob.distance_sq(e.position) <= WANTED_ITEM_RANGE * WANTED_ITEM_RANGE)
            .filter(|e| {
                let [x, y, z] = e.position;
                mob.can_see_point([x, y + (e.bounds[4] - e.bounds[1]) * 0.85, z], cx)
            })
            .filter(|e| e.item.is_some_and(|(item, _, _)| wants_item(mob, item, cx)))
            .min_by(|a, b| {
                mob.distance_sq(a.position)
                    .total_cmp(&mob.distance_sq(b.position))
            })
            .map(|e| e.id)
    }
}

impl Goal for SeekItem {
    fn flags(&self) -> Flags {
        Flags::MOVE | Flags::LOOK
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if mob.is_baby() && mob.target.is_some() {
            return false;
        }
        self.item = Self::nearest(mob, cx);
        self.item.is_some()
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if mob.piglin.reach_ticks > MAX_REACH_TICKS {
            mob.piglin.reach_ticks = 0;
            mob.piglin.walk_to_loved_disabled_until = cx.tick + REACH_GIVE_UP_DISABLE_TICKS;
            return false;
        }
        self.item
            .and_then(|id| cx.entities.iter().find(|e| e.id == id))
            .is_some_and(|e| {
                is_takeable(mob, e, cx)
                    && mob.distance_sq(e.position) <= WANTED_ITEM_RANGE * WANTED_ITEM_RANGE
            })
    }

    fn every_tick(&self) -> bool {
        true
    }

    fn start(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        mob.target = None;
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(item) = self
            .item
            .and_then(|id| cx.entities.iter().find(|e| e.id == id))
        else {
            return;
        };
        let position = item.position;
        if item.item.is_some_and(|(item, _, _)| is_loved(item)) {
            mob.piglin.reach_ticks += 1;
        }
        mob.look_at_point(position);
        mob.move_to_position(position, 1.0, cx);
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        self.item = None;
        mob.piglin.reach_ticks = 0;
        mob.navigation.stop();
    }
}

/// Runs from zombified piglins and zoglins that come within six blocks,
/// for five to seven seconds.
#[derive(Debug, Default)]
struct AvoidZombified {
    from: Option<i32>,
    until: u64,
}

const NEMESES: &[EntityType] = &[EntityType::WitherSkeleton, EntityType::Wither];

fn grown_up(mob: &MobCore, _cx: &TickContext) -> bool {
    !mob.is_baby()
}

fn visible_nemesis(
    mob: &MobCore,
    e: &tuff_core::world::entity::EntitySummary,
    cx: &TickContext,
) -> bool {
    let eye = e.living.map_or(0.0, |l| f64::from(l.eye_height));
    !mob.blind
        && NEMESES.contains(&e.kind)
        && e.living.is_some_and(|l| l.alive)
        && mob.distance_sq(e.position) <= mob.follow_range() * mob.follow_range()
        && mob.can_see_point([e.position[0], e.position[1] + eye, e.position[2]], cx)
}

fn nearest_visible_nemesis(mob: &MobCore, cx: &TickContext) -> Option<i32> {
    cx.entities
        .iter()
        .filter(|e| e.id != mob.base.id && visible_nemesis(mob, e, cx))
        .min_by(|a, b| {
            mob.distance_sq(a.position)
                .total_cmp(&mob.distance_sq(b.position))
        })
        .map(|e| e.id)
}

fn nearest_visible_zombified(mob: &MobCore, cx: &TickContext) -> Option<(i32, [f64; 3])> {
    let range = mob.follow_range();
    if mob.blind {
        return None;
    }
    cx.entities
        .iter()
        .filter(|e| {
            e.id != mob.base.id
                && matches!(e.kind, EntityType::ZombifiedPiglin | EntityType::Zoglin)
                && e.living.is_some_and(|l| l.alive)
                && mob.distance_sq(e.position) <= range * range
        })
        .filter(|e| {
            let eye = e.living.map_or(0.0, |l| f64::from(l.eye_height));
            mob.can_see_point([e.position[0], e.position[1] + eye, e.position[2]], cx)
        })
        .min_by(|a, b| {
            mob.distance_sq(a.position)
                .total_cmp(&mob.distance_sq(b.position))
        })
        .map(|e| (e.id, e.position))
}

fn is_near_zombified(mob: &MobCore, cx: &TickContext) -> bool {
    nearest_visible_zombified(mob, cx)
        .is_some_and(|(_, position)| mob.distance_sq(position) < AVOID_ZOMBIFIED_RANGE_SQ)
}

fn entity_kind(cx: &TickContext, id: i32) -> Option<EntityType> {
    if cx.players.iter().any(|p| p.id == id) {
        return Some(EntityType::Player);
    }
    cx.entities.iter().find(|e| e.id == id).map(|e| e.kind)
}

fn entity_position(cx: &TickContext, id: i32) -> Option<[f64; 3]> {
    if let Some(player) = cx.players.iter().find(|p| p.id == id) {
        return Some(player.position);
    }
    cx.entities.iter().find(|e| e.id == id).map(|e| e.position)
}

fn other_target_much_further_piglin(
    core: &MobCore,
    attacker: i32,
    gap: f64,
    cx: &TickContext,
) -> bool {
    let Some(current) = core.target else {
        return false;
    };
    let (Some(current_pos), Some(attacker_pos)) =
        (entity_position(cx, current), entity_position(cx, attacker))
    else {
        return false;
    };
    core.distance_sq(attacker_pos) > core.distance_sq(current_pos) + gap * gap
}

fn avoid_source(mob: &MobCore, cx: &TickContext) -> Option<(i32, bool)> {
    if mob.piglin.retreat.is_some_and(|(_, until)| cx.tick < until) {
        return None;
    }
    if let Some((id, until)) = mob.piglin.avoid_attacker
        && cx.tick < until
    {
        let zombie = matches!(
            entity_kind(cx, id),
            Some(EntityType::ZombifiedPiglin | EntityType::Zoglin)
        );
        return Some((id, zombie));
    }
    if mob.is_baby()
        && let Some(id) = nearest_visible_nemesis(mob, cx)
    {
        return Some((id, false));
    }
    if let Some((id, position)) = nearest_visible_zombified(mob, cx)
        && mob.distance_sq(position) < AVOID_ZOMBIFIED_RANGE_SQ
    {
        return Some((id, true));
    }
    None
}

fn zombified_near(mob: &MobCore, cx: &TickContext) -> Option<[f64; 3]> {
    if mob.is_baby()
        && let Some(id) = nearest_visible_nemesis(mob, cx)
    {
        return entity_position(cx, id);
    }
    nearest_visible_zombified(mob, cx)
        .filter(|(_, position)| mob.distance_sq(*position) < AVOID_ZOMBIFIED_RANGE_SQ)
        .map(|(_, position)| position)
}

impl Goal for AvoidZombified {
    fn flags(&self) -> Flags {
        Flags::MOVE | Flags::TARGET
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        let Some((id, _)) = avoid_source(mob, cx) else {
            self.from = None;
            return false;
        };
        if mob.piglin.retreat.is_some() {
            self.from = None;
            return false;
        }
        self.from = Some(id);
        true
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if cx.tick >= self.until {
            return false;
        }
        let Some(from) = self.from else {
            return false;
        };
        let zombie = matches!(
            entity_kind(cx, from),
            Some(EntityType::ZombifiedPiglin | EntityType::Zoglin)
        );
        if zombie {
            nearest_visible_zombified(mob, cx).map(|(id, _)| id) == Some(from)
        } else {
            true
        }
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        self.until = match (self.from, mob.piglin.avoid_attacker) {
            (Some(from), Some((avoid, until))) if from == avoid => until,
            _ => cx.tick + cx.rng.gen_range(100..=140),
        };
        mob.target = None;
        mob.navigation.stop();
    }

    fn every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        mob.target = None;
        let Some(from) = self.from.and_then(|id| entity_position(cx, id)) else {
            return;
        };
        if mob.distance_sq(from) >= AVOID_DISTANCE * AVOID_DISTANCE || !mob.navigation.is_done() {
            return;
        }
        if let Some(away) = super::random_pos::pos_away(mob, 16, 7, from, cx) {
            let path = mob.create_path(super::physics::block_pos(away), 0, false, cx);
            mob.move_along(path, 1.0, cx);
        }
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        if self.from.is_some() && self.from == mob.piglin.avoid_attacker.map(|(id, _)| id) {
            mob.piglin.avoid_attacker = None;
        }
        self.from = None;
        mob.navigation.stop();
    }
}

fn can_hunt(mob: &MobCore, _cx: &TickContext) -> bool {
    !mob.piglin.cannot_hunt
}

fn huntable_hoglin(entity: &tuff_core::world::entity::EntitySummary) -> bool {
    entity.living.is_some_and(|l| l.alive && l.age >= 0)
}

fn huntable_hoglin_for(cx: &TickContext, entity: &tuff_core::world::entity::EntitySummary) -> bool {
    huntable_hoglin(entity) && super::hoglin::hoglin_can_be_hunted(cx, entity.id)
}

/// Stands still while admiring gold.
#[derive(Debug, Default)]
struct Admire;

impl Goal for Admire {
    fn flags(&self) -> Flags {
        Flags::MOVE | Flags::LOOK | Flags::JUMP
    }

    fn can_use(&mut self, mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        mob.piglin.admire > 0
    }

    fn start(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        mob.navigation.stop();
    }
}

const REPELLENT_SCAN_INTERVAL: u64 = 20;
const CROSSBOW_BACK_UP_DISTANCE: f64 = 5.0;
const SENSOR_RANGE: f64 = 16.0;
const RETREAT_TICKS: std::ops::RangeInclusive<u64> = 100..=400;
const CELEBRATE_TICKS: u64 = 300;
const DANCE_CHANCE: f32 = 0.1;
const RIDE_START_INTERVAL: std::ops::RangeInclusive<i32> = 200..=800;
const RIDE_TICKS: std::ops::RangeInclusive<u64> = 200..=600;
const RIDE_WALK_RANGE: f64 = 8.0;
const MAX_RIDE_STACK: usize = 3;

/// Lit soul fire and the other blocks piglins keep away from.
fn is_piglin_repellent(state: tuff_vanilla_data::BlockState) -> bool {
    let block = state.block();
    tuff_datapack::tags::is(tuff_vanilla_data::tag::block::key::PIGLIN_REPELLENTS, block)
        && (block != tuff_vanilla_data::Block::SoulCampfire || state.get("lit") == Some("true"))
}

/// Living entities it sees within its follow range that pass `wanted`
/// and are adults.
pub(crate) fn visible_adults(
    mob: &MobCore,
    cx: &TickContext,
    wanted: impl Fn(&tuff_core::world::entity::EntitySummary) -> bool,
) -> Vec<i32> {
    let range = mob.follow_range();
    let area = super::physics::inflate(mob.bounds(), [range, range, range]);
    if mob.blind {
        return Vec::new();
    }
    cx.entities
        .iter()
        .filter(|e| e.id != mob.base.id && wanted(e))
        .filter(|e| e.living.is_some_and(|l| l.alive && l.age >= 0))
        .filter(|e| super::physics::intersects(area, e.bounds))
        .filter(|e| {
            let eye = e.living.map_or(0.0, |l| f64::from(l.eye_height));
            mob.can_see_point([e.position[0], e.position[1] + eye, e.position[2]], cx)
        })
        .map(|e| e.id)
        .collect()
}

/// More adult hoglins in sight than adult piglins, itself included.
fn hoglins_outnumber_piglins(mob: &MobCore, cx: &TickContext) -> bool {
    let hoglins = visible_adults(mob, cx, |e| e.kind == EntityType::Hoglin).len();
    let piglins = visible_adults(mob, cx, |e| {
        matches!(e.kind, EntityType::Piglin | EntityType::PiglinBrute)
    })
    .len();
    hoglins > piglins + 1
}

/// Drops its fight and flees `from` for five to twenty seconds, resting
/// from hunting.
fn start_retreat(core: &mut MobCore, from: i32, cx: &mut TickContext) {
    core.target = None;
    core.anger = None;
    core.navigation.stop();
    core.piglin.retreat = Some((from, cx.tick + cx.rng.gen_range(RETREAT_TICKS)));
    core.piglin.avoid_attacker = None;
    if let Some(goal) = core.goals.find_mut::<AvoidZombified>() {
        goal.from = None;
        goal.until = 0;
    }
    dont_hunt_after_hoglin(core, cx);
}

fn avoid_active(core: &MobCore, cx: &TickContext) -> bool {
    core.piglin
        .retreat
        .is_some_and(|(_, until)| cx.tick < until)
        || core
            .piglin
            .avoid_attacker
            .is_some_and(|(_, until)| cx.tick < until)
        || core
            .goals
            .find::<AvoidZombified>()
            .is_some_and(|goal| goal.from.is_some() && cx.tick < goal.until)
}

fn piglin_is_idle(core: &MobCore, cx: &TickContext) -> bool {
    core.target.is_none()
        && core.piglin.admire == 0
        && core.piglin.celebrate.is_none()
        && core.piglin.ride.is_none()
        && !avoid_active(core, cx)
}

/// Runs from the hoglins it retreats from until they no longer outnumber
/// its kind.
#[derive(Debug, Default)]
struct Retreat;

impl Goal for Retreat {
    fn flags(&self) -> Flags {
        Flags::MOVE | Flags::TARGET
    }

    fn can_use(&mut self, mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        mob.piglin.retreat.is_some() && mob.target.is_none()
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if let Some((_, until)) = mob.piglin.retreat
            && (cx.tick >= until || !hoglins_outnumber_piglins(mob, cx))
        {
            mob.piglin.retreat = None;
        }
        mob.piglin.retreat.is_some() && mob.target.is_none()
    }

    fn every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(from) = mob.piglin.retreat else {
            return;
        };
        let Some(from) = entity_position(cx, from.0) else {
            return;
        };
        if mob.distance_sq(from) >= AVOID_DISTANCE * AVOID_DISTANCE || !mob.navigation.is_done() {
            return;
        }
        if let Some(away) = super::random_pos::pos_away(mob, 16, 7, from, cx) {
            let path = mob.create_path(super::physics::block_pos(away), 0, false, cx);
            mob.move_along(path, 1.0, cx);
        }
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        mob.navigation.stop();
    }
}

/// The game's per-tick random for the dance roll: a fresh linear
/// congruential generator seeded with the game time.
fn time_seeded_float(seed: u64) -> f32 {
    const MULTIPLIER: u64 = 0x5_DEEC_E66D;
    const MASK: u64 = (1 << 48) - 1;
    let state = (seed ^ MULTIPLIER) & MASK;
    let next = (state.wrapping_mul(MULTIPLIER).wrapping_add(0xB)) & MASK;
    (next >> 24) as f32 / (1u32 << 24) as f32
}

/// Its target died: it celebrates where it fell (dancing, now and then,
/// over a hoglin) and rests from hunting after a hoglin kill.
fn celebrate_kills(core: &mut MobCore, cx: &mut TickContext) {
    if core.piglin.celebrate.is_some_and(|c| cx.tick >= c.until) {
        core.piglin.celebrate = None;
    }
    let Some(target) = core.target else {
        return;
    };
    let Some(dead) = cx
        .entities
        .iter()
        .find(|e| e.id == target && e.living.is_some_and(|l| !l.alive))
    else {
        return;
    };
    let hoglin = dead.kind == EntityType::Hoglin;
    if core.piglin.celebrate.is_none() {
        core.piglin.celebrate = Some(Celebration {
            at: dead.position,
            until: cx.tick + CELEBRATE_TICKS,
            dancing: hoglin && time_seeded_float(cx.tick) < DANCE_CHANCE,
        });
    }
    if hoglin {
        core.piglin.next_hunt = cx.tick + cx.rng.gen_range(HUNT_DELAY);
    }
    core.target = None;
    core.anger = None;
}

/// Goes to where its kill fell and stays near it.
#[derive(Debug, Default)]
struct Celebrate;

impl Goal for Celebrate {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        mob.piglin.celebrate.is_some() && mob.target.is_none()
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let pitch = mob.voice_pitch(cx.rng);
        mob.sound(SoundEvent::EntityPiglinCelebrate, 1.0, pitch, cx);
    }

    fn every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(celebration) = mob.piglin.celebrate else {
            return;
        };
        let (close, speed) = if celebration.dancing {
            (4.0, 0.6)
        } else {
            (2.0, 1.0)
        };
        if mob.distance_sq(celebration.at) > close * close && mob.navigation.is_done() {
            mob.move_to_position(celebration.at, speed, cx);
        }
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        mob.navigation.stop();
    }
}

/// The topmost rider of `id`'s stack, at most three up: where a baby
/// climbs on.
fn top_of_stack(id: i32, cx: &TickContext) -> i32 {
    let mut top = id;
    for _ in 0..MAX_RIDE_STACK {
        match cx.entities.iter().find(|e| e.vehicle == Some(top)) {
            Some(rider) => top = rider.id,
            None => break,
        }
    }
    top
}

/// A baby now and then picks a baby hoglin it sees to ride for a while,
/// and gets off when that time is up, it is hurt or its mount grew up.
fn update_ride(core: &mut MobCore, cx: &mut TickContext) {
    if !core.is_baby() {
        core.piglin.ride = None;
        return;
    }
    let vehicle = core.base.vehicle.as_ref().map(|m| m.id);
    if core.piglin.ride.is_some_and(|(_, until)| cx.tick >= until) {
        core.piglin.ride = None;
    }
    let riding_baby = vehicle.and_then(|id| cx.entities.iter().find(|e| e.id == id));
    if let Some(mount) = riding_baby {
        let baby = matches!(mount.kind, EntityType::Hoglin | EntityType::Piglin)
            && mount.living.is_some_and(|l| l.age < 0);
        let unfit = !mount.living.is_some_and(|l| l.alive && l.age < 0) || core.hurt_time > 0;
        if (baby && core.piglin.ride.is_none()) || (core.piglin.ride.is_some() && unfit) {
            core.piglin.ride = None;
            cx.effects.push(Effect::StopRiding);
        }
    } else if let Some((target, _)) = core.piglin.ride {
        let near = cx
            .entities
            .iter()
            .find(|e| e.id == target)
            .is_some_and(|e| mob_distance_ok(core, e.position));
        if !near {
            core.piglin.ride = None;
        }
    }
    if core.piglin.ride_ticker > 0 {
        core.piglin.ride_ticker -= 1;
        return;
    }
    core.piglin.ride_ticker = cx.rng.gen_range(RIDE_START_INTERVAL);
    if core.piglin.ride.is_some() || vehicle.is_some() {
        return;
    }
    let baby_hoglin = cx
        .entities
        .iter()
        .filter(|e| e.kind == EntityType::Hoglin && e.living.is_some_and(|l| l.alive && l.age < 0))
        .filter(|e| mob_distance_ok(core, e.position))
        .filter(|e| {
            let eye = e.living.map_or(0.0, |l| f64::from(l.eye_height));
            core.can_see_point([e.position[0], e.position[1] + eye, e.position[2]], cx)
        })
        .min_by(|a, b| {
            core.distance_sq(a.position)
                .total_cmp(&core.distance_sq(b.position))
        })
        .map(|e| e.id);
    if let Some(hoglin) = baby_hoglin {
        core.piglin.ride = Some((hoglin, cx.tick + cx.rng.gen_range(RIDE_TICKS)));
    }
}

fn mob_distance_ok(core: &MobCore, at: [f64; 3]) -> bool {
    core.distance_sq(at) <= RIDE_WALK_RANGE * RIDE_WALK_RANGE
}

/// Walks to the baby hoglin it picked and climbs on.
#[derive(Debug, Default)]
struct RideBabyHoglin;

impl Goal for RideBabyHoglin {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        mob.piglin.ride.is_some() && mob.base.vehicle.is_none()
    }

    fn every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some((target, _)) = mob.piglin.ride else {
            return;
        };
        let Some(at) = cx
            .entities
            .iter()
            .find(|e| e.id == target)
            .map(|e| e.position)
        else {
            return;
        };
        if mob.distance_sq(at) < 1.0 {
            mob.navigation.stop();
            cx.effects.push(Effect::Mount {
                passenger: mob.base.id,
                vehicle: top_of_stack(target, cx),
            });
        } else if mob.navigation.is_done() {
            mob.move_to_entity_reach(at, 0, 0.8, cx);
        }
    }
}

fn target_view_by_uuid(cx: &TickContext, uuid: u128) -> Option<TargetView> {
    if let Some(player) = cx.players.iter().find(|p| p.uuid == uuid) {
        return super::target::view(cx, player.id);
    }
    let entity = cx.entities.iter().find(|e| e.uuid == uuid)?;
    super::target::view(cx, entity.id)
}

fn attackable_ignoring_los(core: &MobCore, target: &TargetView, cx: &TickContext) -> bool {
    if !core.can_attack(target, cx)
        || core.allied_to(target, cx)
        || (target.is_player() && target.creative)
    {
        return false;
    }
    let visibility = if target.is_player() && core.target != Some(target.id) {
        cx.players
            .iter()
            .find(|p| p.id == target.id)
            .map_or(1.0, |p| p.visibility(core.kind()))
    } else {
        1.0
    };
    let range = (core.follow_range() * visibility).max(2.0);
    core.distance_sq(target.position) <= range * range
}

fn nearest_visible_attackable_player(core: &MobCore, cx: &TickContext) -> Option<i32> {
    let range = core.follow_range();
    if core.blind {
        return None;
    }
    cx.players
        .iter()
        .filter_map(|player| {
            let target = TargetView::of_player(player);
            let effective = (range * player.visibility(core.kind())).max(2.0);
            (!player.creative
                && core.can_attack(&target, cx)
                && !core.allied_to(&target, cx)
                && core.distance_sq(target.position) <= effective * effective
                && core.has_line_of_sight(&target, cx))
            .then_some((core.distance_sq(target.position), player.id))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, id)| id)
}

fn nearest_visible_not_gold_player(core: &MobCore, cx: &TickContext) -> Option<i32> {
    let range = core.follow_range();
    if core.blind {
        return None;
    }
    cx.players
        .iter()
        .filter(|player| !wears_gold(player) && !player.creative)
        .filter_map(|player| {
            let target = TargetView::of_player(player);
            core.targetable_within(&target, range, player.visibility(core.kind()), true, cx)
                .then_some((core.distance_sq(target.position), player.id))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, id)| id)
}

fn find_nearest_valid_attack_target(mob: &MobCore, cx: &TickContext) -> Option<i32> {
    if is_near_zombified(mob, cx) {
        return None;
    }
    if let Some(anger) = mob.anger {
        if let Some(target) = target_view_by_uuid(cx, anger.target)
            && attackable_ignoring_los(mob, &target, cx)
        {
            return Some(target.id);
        }
        if anger.universal
            && let Some(id) = nearest_visible_attackable_player(mob, cx)
        {
            return Some(id);
        }
    }
    if let Some(id) = nearest_visible_nemesis(mob, cx) {
        return Some(id);
    }
    nearest_visible_not_gold_player(mob, cx)
}

/// Every adult piglin or brute within its follow range, not only those in
/// sight (`NEARBY_ADULT_PIGLINS`).
fn nearby_adult_piglins(core: &MobCore, cx: &TickContext) -> Vec<i32> {
    let range = core.follow_range();
    let area = super::physics::inflate(core.bounds(), [range, range, range]);
    cx.entities
        .iter()
        .filter(|e| {
            e.id != core.base.id
                && matches!(e.kind, EntityType::Piglin | EntityType::PiglinBrute)
                && e.living.is_some_and(|l| l.alive && l.age >= 0)
                && super::physics::intersects(area, e.bounds)
        })
        .map(|e| e.id)
        .collect()
}

fn visible_adult_piglins(core: &MobCore, cx: &TickContext) -> Vec<(i32, EntityType)> {
    let range = core.follow_range();
    let area = super::physics::inflate(core.bounds(), [range, range, range]);
    if core.blind {
        return Vec::new();
    }
    cx.entities
        .iter()
        .filter(|e| {
            e.id != core.base.id
                && matches!(e.kind, EntityType::Piglin | EntityType::PiglinBrute)
                && e.living.is_some_and(|l| l.alive && l.age >= 0)
                && super::physics::intersects(area, e.bounds)
        })
        .filter(|e| {
            let eye = e.living.map_or(0.0, |l| f64::from(l.eye_height));
            core.can_see_point([e.position[0], e.position[1] + eye, e.position[2]], cx)
        })
        .map(|e| (e.id, e.kind))
        .collect()
}

fn nearest_visible_huntable_hoglin(mob: &MobCore, cx: &TickContext) -> Option<i32> {
    let range = mob.follow_range();
    let area = super::physics::inflate(mob.bounds(), [range, range, range]);
    if mob.blind {
        return None;
    }
    cx.entities
        .iter()
        .filter(|e| {
            e.kind == EntityType::Hoglin
                && e.id != mob.base.id
                && huntable_hoglin_for(cx, e)
                && super::physics::intersects(area, e.bounds)
        })
        .filter(|e| {
            let eye = e.living.map_or(0.0, |l| f64::from(l.eye_height));
            mob.can_see_point([e.position[0], e.position[1] + eye, e.position[2]], cx)
        })
        .min_by(|a, b| {
            mob.distance_sq(a.position)
                .total_cmp(&mob.distance_sq(b.position))
        })
        .map(|e| e.id)
}

/// `setAngerTarget`: a 600-tick grudge, resting from hoglin hunts when a
/// huntable hoglin is the target, and universal anger under the rule.
fn set_anger_target(core: &mut MobCore, target: &TargetView, cx: &mut TickContext) {
    if !attackable_ignoring_los(core, target, cx) {
        return;
    }
    core.navigation.cant_reach_since = None;
    let universal = target.is_player() && cx.shared.game_rules.borrow().bool("universal_anger");
    core.anger = Some(super::target::Anger {
        target: target.uuid,
        ticks: 600,
        universal,
    });
    if target.kind == EntityType::Hoglin
        && core.kind() != EntityType::PiglinBrute
        && can_hunt(core, cx)
    {
        dont_hunt_after_hoglin(core, cx);
    }
}

fn nearest_anger_target(core: &MobCore, attacker: &TargetView, cx: &TickContext) -> TargetView {
    let Some(current) = core
        .anger
        .and_then(|anger| target_view_by_uuid(cx, anger.target))
    else {
        return *attacker;
    };
    if core.distance_sq(current.position) < core.distance_sq(attacker.position) {
        current
    } else {
        *attacker
    }
}

pub(crate) fn apply_piglin_alert(core: &mut MobCore, alert: PiglinAlert, cx: &mut TickContext) {
    match alert {
        PiglinAlert::Anger { attacker } => {
            let Some(target) = super::target::view(cx, attacker) else {
                return;
            };
            let chosen = nearest_anger_target(core, &target, cx);
            if !core.anger.is_some_and(|anger| anger.target == chosen.uuid) {
                set_anger_target(core, &chosen, cx);
            }
            if core.anger.is_some_and(|anger| anger.target == chosen.uuid)
                && attackable_ignoring_los(core, &chosen, cx)
            {
                core.target = Some(chosen.id);
            }
        }
        PiglinAlert::UniversalAnger => {
            let Some(id) = nearest_visible_attackable_player(core, cx) else {
                return;
            };
            let Some(target) = super::target::view(cx, id) else {
                return;
            };
            set_anger_target(core, &target, cx);
            if core.anger.is_some_and(|anger| anger.target == target.uuid) {
                core.target = Some(target.id);
            }
        }
    }
}

fn broadcast_anger_target(
    core: &MobCore,
    target_id: i32,
    target_kind: EntityType,
    cx: &mut TickContext,
) {
    if target_kind == EntityType::Hoglin && !super::hoglin::hoglin_can_be_hunted(cx, target_id) {
        return;
    }
    let target_position = entity_position(cx, target_id);
    let recipients = nearby_adult_piglins(core, cx);
    for id in recipients {
        let Some(kind) = entity_kind(cx, id) else {
            continue;
        };
        if target_kind == EntityType::Hoglin && !piglin_can_hunt(cx, id, kind) {
            continue;
        }
        if let (Some(target), Some(other)) = (
            target_position,
            cx.entities.iter().find(|e| e.id == id).map(|e| e.position),
        ) && tuff_core::world::distance_sq(target, other) > 16.0 * 16.0
        {
            continue;
        }
        queue_piglin_alert(
            cx,
            id,
            PiglinAlert::Anger {
                attacker: target_id,
            },
        );
        cx.effects.push(Effect::Notify {
            target: id,
            notice: tuff_core::world::entity::Notice::Alert {
                attacker: target_id,
            },
        });
    }
}

fn broadcast_universal_anger(core: &MobCore, cx: &mut TickContext) {
    let recipients = nearby_adult_piglins(core, cx);
    let range = core.follow_range();
    let alerts: Vec<(i32, Option<i32>)> = recipients
        .into_iter()
        .map(|id| {
            let nearest = cx.entities.iter().find(|e| e.id == id).and_then(|other| {
                let eye_height = other.living.map_or(0.0, |l| f64::from(l.eye_height));
                let eye = [
                    other.position[0],
                    other.position[1] + eye_height,
                    other.position[2],
                ];
                cx.players
                    .iter()
                    .filter(|player| {
                        !player.creative
                            && tuff_core::world::distance_sq(other.position, player.position)
                                <= range * range
                            && {
                                let from = [
                                    player.position[0],
                                    player.position[1] + player.eye_height,
                                    player.position[2],
                                ];
                                let level = |pos: tuff_world_model::BlockPos| {
                                    (cx.block)(pos)
                                        .unwrap_or(tuff_vanilla_data::Block::Stone.default_state())
                                };
                                tuff_core::world::raycast::cast_colliders(eye, from, &level)
                                    .is_none()
                            }
                    })
                    .min_by(|a, b| {
                        tuff_core::world::distance_sq(other.position, a.position)
                            .total_cmp(&tuff_core::world::distance_sq(other.position, b.position))
                    })
                    .map(|player| player.id)
            });
            (id, nearest)
        })
        .collect();
    for (id, nearest) in alerts {
        queue_piglin_alert(cx, id, PiglinAlert::UniversalAnger);
        if let Some(player) = nearest {
            cx.effects.push(Effect::Notify {
                target: id,
                notice: tuff_core::world::entity::Notice::Alert { attacker: player },
            });
        }
    }
}

fn clear_avoid_target(core: &mut MobCore, attacker_kind: EntityType, cx: &mut TickContext) {
    if let Some((from, _)) = core.piglin.retreat
        && entity_kind(cx, from).is_some_and(|kind| kind != attacker_kind)
    {
        core.piglin.retreat = None;
    }
    if let Some((from, _)) = core.piglin.avoid_attacker
        && entity_kind(cx, from).is_some_and(|kind| kind != attacker_kind)
    {
        core.piglin.avoid_attacker = None;
    }
    if let Some(goal) = core.goals.find_mut::<AvoidZombified>()
        && let Some(from) = goal.from
        && entity_kind(cx, from).is_some_and(|kind| kind != attacker_kind)
    {
        goal.from = None;
        goal.until = 0;
    }
}

fn piglin_target_keepable(mob: &MobCore, current: i32, cx: &TickContext) -> bool {
    if mob
        .navigation
        .cant_reach_since
        .is_some_and(|since| cx.tick.saturating_sub(since) > MAX_REACH_TICKS as u64)
    {
        return false;
    }
    super::target::view(cx, current)
        .is_some_and(|target| mob.can_attack(&target, cx) && !mob.allied_to(&target, cx))
        && find_nearest_valid_attack_target(mob, cx) == Some(current)
}

/// The idle/adult target finder: ANGRY_AT ignoring sight, universal anger,
/// nemesis, then the nearest non-gold player. Close zombified piglins or
/// zoglins suppress every target.
#[derive(Debug, Default)]
struct PiglinTarget {
    found: Option<i32>,
}

impl Goal for PiglinTarget {
    fn flags(&self) -> Flags {
        Flags::TARGET
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if mob.is_baby() {
            mob.target = None;
            return false;
        }
        if let Some(current) = mob.target {
            if piglin_target_keepable(mob, current, cx) {
                self.found = Some(current);
                return true;
            }
            mob.target = None;
        }
        if mob.piglin.admire > 0 || mob.piglin.ride.is_some() || avoid_active(mob, cx) {
            return false;
        }
        self.found = find_nearest_valid_attack_target(mob, cx);
        let usable = self
            .found
            .and_then(|id| super::target::view(cx, id))
            .is_some_and(|target| mob.can_attack(&target, cx) && !mob.allied_to(&target, cx));
        if !usable {
            self.found = None;
        }
        usable
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if mob.is_baby() {
            mob.target = None;
            return false;
        }
        let Some(current) = mob.target else {
            return false;
        };
        if piglin_target_keepable(mob, current, cx) {
            return true;
        }
        mob.target = None;
        false
    }

    fn start(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        if mob.target.is_none() {
            mob.navigation.cant_reach_since = None;
        }
        mob.target = self.found;
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        mob.target = None;
    }
}

/// StartHuntingHoglin: an idle adult piglin that may hunt starts hunting a
/// visible huntable hoglin, setting its anger and resting from hunting.
#[derive(Debug, Default)]
struct PiglinHuntHoglin {
    target: Option<i32>,
}

impl Goal for PiglinHuntHoglin {
    fn flags(&self) -> Flags {
        Flags::NONE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if !can_hunt(mob, cx)
            || !piglin_is_idle(mob, cx)
            || mob.anger.is_some()
            || cx.tick < mob.piglin.next_hunt
            || piglin_hunted_recently(cx, mob.base.id)
        {
            return false;
        }
        if visible_adult_piglins(mob, cx)
            .into_iter()
            .any(|(other, _)| piglin_hunted_recently(cx, other))
        {
            return false;
        }
        self.target = nearest_visible_huntable_hoglin(mob, cx);
        self.target.is_some()
    }

    fn can_continue(&mut self, _mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        false
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(id) = self.target.take() else {
            return;
        };
        let Some(target) = super::target::view(cx, id) else {
            return;
        };
        set_anger_target(mob, &target, cx);
        // StartHuntingHoglin calls dontKillAnyMoreHoglinsForAWhile twice:
        // once inside setAngerTarget and once directly.
        dont_hunt_after_hoglin(mob, cx);
        broadcast_anger_target(mob, id, EntityType::Hoglin, cx);
        for (other, _) in visible_adult_piglins(mob, cx) {
            let until = cx.tick + cx.rng.gen_range(HUNT_DELAY);
            set_piglin_hunt_until(cx, other, until);
        }
    }
}

/// Looks at the nearest visible player holding a loved item within 14
/// blocks (SetEntityLookTarget with isPlayerHoldingLovedItem).
#[derive(Debug, Default)]
struct LookAtLovedPlayer {
    player: Option<i32>,
    look_time: i32,
}

impl Goal for LookAtLovedPlayer {
    fn flags(&self) -> Flags {
        Flags::LOOK
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        self.player = cx
            .players
            .iter()
            .filter(|player| {
                player.held.iter().flatten().any(|item| is_loved(*item))
                    && mob.distance_sq(player.position) <= 14.0 * 14.0
                    && mob.has_line_of_sight(&TargetView::of_player(player), cx)
            })
            .min_by(|a, b| {
                mob.distance_sq(a.position)
                    .total_cmp(&mob.distance_sq(b.position))
            })
            .map(|player| player.id);
        self.player.is_some()
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        let Some(player) = self
            .player
            .and_then(|id| cx.players.iter().find(|p| p.id == id).copied())
        else {
            return false;
        };
        player.held.iter().flatten().any(|item| is_loved(*item))
            && mob.distance_sq(player.position) <= 14.0 * 14.0
            && mob.has_line_of_sight(&TargetView::of_player(&player), cx)
            && self.look_time > 0
    }

    fn start(&mut self, _mob: &mut MobCore, cx: &mut TickContext) {
        self.look_time = 40 + cx.rng.gen_range(0..40);
    }

    fn stop(&mut self, _mob: &mut MobCore, _cx: &mut TickContext) {
        self.player = None;
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(player) = self
            .player
            .and_then(|id| cx.players.iter().find(|p| p.id == id).copied())
        else {
            return;
        };
        mob.look_at_point(player.eye());
        self.look_time -= 1;
    }
}

/// Walks toward a nearby visible piglin (InteractWith).
#[derive(Debug)]
struct InteractWithPiglin {
    kinds: &'static [EntityType],
    target: Option<i32>,
}

impl InteractWithPiglin {
    fn new(kinds: &'static [EntityType]) -> Self {
        Self {
            kinds,
            target: None,
        }
    }
}

impl Goal for InteractWithPiglin {
    fn flags(&self) -> Flags {
        Flags::MOVE | Flags::LOOK
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if !mob.navigation.is_done() {
            return false;
        }
        self.target = cx
            .entities
            .iter()
            .filter(|e| {
                e.id != mob.base.id
                    && self.kinds.contains(&e.kind)
                    && e.living.is_some_and(|l| l.alive)
                    && mob.distance_sq(e.position) <= 8.0 * 8.0
            })
            .filter(|e| {
                let eye = e.living.map_or(0.0, |l| f64::from(l.eye_height));
                mob.can_see_point([e.position[0], e.position[1] + eye, e.position[2]], cx)
            })
            .min_by(|a, b| {
                mob.distance_sq(a.position)
                    .total_cmp(&mob.distance_sq(b.position))
            })
            .map(|e| e.id);
        self.target.is_some()
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        let Some(target) = self
            .target
            .and_then(|id| cx.entities.iter().find(|e| e.id == id).copied())
        else {
            return false;
        };
        self.kinds.contains(&target.kind)
            && target.living.is_some_and(|l| l.alive)
            && mob.distance_sq(target.position) <= 8.0 * 8.0
            && mob.distance_sq(target.position) > 4.0
            && {
                let eye = target.living.map_or(0.0, |l| f64::from(l.eye_height));
                mob.can_see_point(
                    [
                        target.position[0],
                        target.position[1] + eye,
                        target.position[2],
                    ],
                    cx,
                )
            }
    }

    fn start(&mut self, _mob: &mut MobCore, _cx: &mut TickContext) {}

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        self.target = None;
        mob.navigation.stop();
    }

    fn every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(target) = self.target.and_then(|id| super::target::view(cx, id)) else {
            return;
        };
        mob.look_at_point(target.eye);
        if mob.navigation.is_done() && mob.distance_sq(target.position) > 4.0 {
            mob.move_to_entity_reach(target.position, 1, 0.6, cx);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PiglinActivity {
    #[default]
    Idle,
    Admire,
    Fight,
    Avoid,
    Celebrate,
    Ride,
}

impl PiglinActivity {
    fn sound(self, core: &MobCore, converting: bool, near_avoid_target: bool) -> SoundEvent {
        if self == Self::Fight {
            return SoundEvent::EntityPiglinAngry;
        }
        if converting {
            return SoundEvent::EntityPiglinRetreat;
        }
        if self == Self::Avoid && near_avoid_target {
            return SoundEvent::EntityPiglinRetreat;
        }
        if self == Self::Admire {
            return SoundEvent::EntityPiglinAdmiringItem;
        }
        if self == Self::Celebrate {
            return SoundEvent::EntityPiglinCelebrate;
        }
        if core.piglin.jealous {
            return SoundEvent::EntityPiglinJealous;
        }
        if core.avoid.is_some() {
            return SoundEvent::EntityPiglinRetreat;
        }
        SoundEvent::EntityPiglinAmbient
    }
}

#[derive(Debug, Default)]
pub struct Piglin {
    immune_to_zombification: bool,
    time_in_overworld: i32,
    activity: PiglinActivity,
    charging_shown: bool,
}

/// `Piglin.setBaby`: smaller, and twenty percent faster.
fn set_piglin_baby(core: &mut MobCore, baby: bool) {
    core.set_baby(baby);
    let bonus = baby.then_some((
        f64::from(0.2_f32),
        tuff_vanilla_data::item::ModifierOperation::AddMultipliedBase,
    ));
    core.set_modifier(Attribute::MovementSpeed, "minecraft:baby", bonus);
}

const IMMUNE_TO_ZOMBIFICATION: u8 = data::MOB_FLAGS + 1;
const PIGLIN_BABY: u8 = IMMUNE_TO_ZOMBIFICATION + 1;
const CHARGING_CROSSBOW: u8 = PIGLIN_BABY + 1;
const DANCING: u8 = CHARGING_CROSSBOW + 1;
const CONVERSION_TICKS: i32 = 300;
const CROSSBOW_RANGE: f32 = 15.0;

/// Counts the ticks a piglin spends where piglins zombify and converts
/// it into a zombified piglin after fifteen seconds; true once it has.
fn tick_zombification(
    core: &mut MobCore,
    immune: bool,
    time_in_overworld: &mut i32,
    cx: &mut TickContext,
) -> bool {
    let converting = !immune && !core.no_ai && core.is_alive() && super::hoglin::zombifies_here(cx);
    if !converting {
        *time_in_overworld = 0;
        return false;
    }
    *time_in_overworld += 1;
    if *time_in_overworld <= CONVERSION_TICKS {
        return false;
    }
    if *cx.shared.difficulty.borrow() != tuff_core::world::player::Difficulty::Peaceful {
        let pitch = core.voice_pitch(cx.rng);
        core.sound(SoundEvent::EntityPiglinConvertedToZombified, 1.0, pitch, cx);
    }
    // Piglin.finishConversion: cancel admiring (dropping the off hand
    // item) and drop everything in its inventory before turning.
    if core.piglin.admire > 0 {
        if let Some(held) = core.equipment.take(EquipmentSlot::Offhand) {
            core.drop_item(held, 0.0, cx);
        }
        core.piglin.admire = 0;
    }
    Piglin::drop_inventory(core, cx);
    let mut zombified =
        super::convert::<ZombifiedPiglin>(core, EntityType::ZombifiedPiglin, true, cx);
    if core.is_baby() {
        zombified.core.set_zombie_baby(true);
    }
    zombified.core.can_pick_up_loot = core.can_pick_up_loot;
    zombified.core.changed.clear();
    zombified
        .core
        .add_effect(tuff_core::world::effects::ActiveEffect::timed(
            tuff_vanilla_data::registry::MobEffect::Nausea,
            super::CONVERSION_NAUSEA,
            0,
        ));
    cx.effects
        .push(tuff_core::world::entity::Effect::Spawn(Box::new(zombified)));
    core.discarded = true;
    true
}

impl Piglin {
    fn is_converting(&self, core: &MobCore, cx: &TickContext) -> bool {
        !self.immune_to_zombification && !core.no_ai && super::hoglin::zombifies_here(cx)
    }

    fn current_activity(&self, core: &MobCore, cx: &TickContext) -> PiglinActivity {
        if core.piglin.admire > 0 {
            PiglinActivity::Admire
        } else if core.target.is_some() {
            PiglinActivity::Fight
        } else if avoid_active(core, cx) {
            PiglinActivity::Avoid
        } else if core.piglin.celebrate.is_some() {
            PiglinActivity::Celebrate
        } else if core.piglin.ride.is_some() {
            PiglinActivity::Ride
        } else {
            PiglinActivity::Idle
        }
    }

    fn avoid_target_near(&self, core: &MobCore, cx: &TickContext) -> bool {
        let from = core
            .piglin
            .retreat
            .filter(|(_, until)| cx.tick < *until)
            .map(|(id, _)| id)
            .or_else(|| {
                core.piglin
                    .avoid_attacker
                    .filter(|(_, until)| cx.tick < *until)
                    .map(|(id, _)| id)
            })
            .or_else(|| {
                core.goals
                    .find::<AvoidZombified>()
                    .filter(|goal| cx.tick < goal.until)
                    .and_then(|goal| goal.from)
            });
        from.and_then(|id| entity_position(cx, id))
            .is_some_and(|position| core.distance_sq(position) <= AVOID_DISTANCE * AVOID_DISTANCE)
    }

    /// Takes whatever wanted item lies within reach.
    fn pick_up_items(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        if !core.can_pick_up_loot || !core.is_alive() {
            return;
        }
        let reach = super::physics::inflate(core.bounds(), [1.0, 0.0, 1.0]);
        let taken: Vec<(i32, u8)> = cx
            .entities
            .iter()
            .filter_map(|e| {
                let (item, count, _) = e.item?;
                (is_takeable(core, e, cx) && super::physics::intersects(e.bounds, reach))
                    .then_some((e.id, if item == Item::GoldNugget { count } else { 1 }))
            })
            .collect();
        if taken.is_empty() {
            return;
        }
        core.navigation.stop();
        for (item, count) in taken {
            cx.effects.push(Effect::TakeItem { item, count });
        }
    }

    /// Puts away what it picked up: admires what it loves, eats food, and
    /// wears, holds or pockets the rest.
    fn put_away(&mut self, core: &mut MobCore, stack: ItemStack, cx: &mut TickContext) {
        let item = stack.item();
        if is_loved(item) {
            self.hold_and_admire(core, stack, cx);
        } else if tuff_datapack::tags::is(tuff_vanilla_data::tag::item::key::PIGLIN_FOOD, item)
            && cx.tick >= core.piglin.ate_until
        {
            core.piglin.ate_until = cx.tick + EAT_COOLDOWN;
            stack.burn(tuff_item::item::BurnReason::Consumed);
        } else {
            self.equip_or_store(core, stack, cx);
        }
    }

    fn equip_if_possible(
        &mut self,
        core: &mut MobCore,
        stack: ItemStack,
        cx: &mut TickContext,
    ) -> Result<(), ItemStack> {
        let Some(slot) = replaces_current(core, &stack) else {
            return Err(stack);
        };
        let drop_chance = core.equipment.drop_chance(slot);
        if let Some(old) = core.equipment.replace(slot, Some(stack)) {
            if (cx.rng.r#gen::<f32>() - 0.1).max(0.0) < drop_chance {
                core.drop_item(old, 0.0, cx);
            } else {
                old.burn(tuff_item::item::BurnReason::Discarded);
            }
        }
        core.equipment
            .set_drop_chance(slot, super::equipment::PRESERVED_DROP_CHANCE);
        core.persistence_required = true;
        Ok(())
    }

    fn put_in_inventory(&mut self, core: &mut MobCore, stack: ItemStack, cx: &mut TickContext) {
        if let Some(rest) = core.piglin.add(stack) {
            self.throw_items_toward_random_pos(core, vec![rest], cx);
        }
    }

    /// Wears or holds `stack` if it would take it over what it has,
    /// dropping the old; otherwise it goes in a pocket, and what does not
    /// fit is thrown.
    fn equip_or_store(&mut self, core: &mut MobCore, stack: ItemStack, cx: &mut TickContext) {
        if let Err(stack) = self.equip_if_possible(core, stack, cx) {
            self.put_in_inventory(core, stack, cx);
        }
    }

    /// Holds `stack` in its off hand (dropping what was there) and
    /// admires it.
    fn hold_and_admire(&mut self, core: &mut MobCore, stack: ItemStack, cx: &mut TickContext) {
        let persistence = stack.item() != Item::GoldIngot;
        if let Some(held) = core.equipment.replace(EquipmentSlot::Offhand, Some(stack)) {
            core.drop_item(held, 0.0, cx);
        }
        core.equipment.set_drop_chance(
            EquipmentSlot::Offhand,
            super::equipment::PRESERVED_DROP_CHANCE,
        );
        if persistence {
            core.persistence_required = true;
        }
        core.piglin.admire = ADMIRE_TICKS;
        core.target = None;
        core.navigation.stop();
    }

    fn stop_holding_off_hand_item(
        &mut self,
        core: &mut MobCore,
        success: bool,
        cx: &mut TickContext,
    ) {
        let Some(stack) = core.equipment.take(EquipmentSlot::Offhand) else {
            return;
        };
        if !core.is_baby() {
            let currency = stack.item() == Item::GoldIngot;
            if success && currency {
                stack.burn(tuff_item::item::BurnReason::TradePayment);
                self.barter(core, cx);
            } else if !currency {
                self.equip_or_store(core, stack, cx);
            } else {
                stack.burn(tuff_item::item::BurnReason::Consumed);
            }
            return;
        }
        if let Err(stack) = self.equip_if_possible(core, stack, cx) {
            if let Some(main) = core.equipment.take(EquipmentSlot::Mainhand) {
                if is_loved(main.item()) {
                    self.put_in_inventory(core, main, cx);
                } else {
                    self.throw_items_toward_random_pos(core, vec![main], cx);
                }
            }
            core.equipment.replace(EquipmentSlot::Mainhand, Some(stack));
            core.equipment.set_drop_chance(
                EquipmentSlot::Mainhand,
                super::equipment::PRESERVED_DROP_CHANCE,
            );
            core.persistence_required = true;
        }
    }

    /// The admiring is over: gold is traded for its barter, anything
    /// else it loves is worn or pocketed. A shield is left alone.
    fn finish_admiring(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        if core
            .equipment
            .get(EquipmentSlot::Offhand)
            .is_some_and(|stack| !stack.is_empty() && stack.item().blocks_attacks().is_some())
        {
            return;
        }
        self.stop_holding_off_hand_item(core, true, cx);
    }

    fn throw_items_toward(
        &self,
        core: &MobCore,
        items: Vec<ItemStack>,
        target: [f64; 3],
        cx: &mut TickContext,
    ) {
        if items.is_empty() {
            return;
        }
        core.swing(cx);
        let eye = core.eye_position();
        let [x, y, z] = core.base.position;
        let toward = [target[0] - x, target[1] + 1.0 - y, target[2] - z];
        let length = toward.iter().map(|c| c * c).sum::<f64>().sqrt().max(1.0e-5);
        let velocity = toward.map(|c| c / length * THROW_SPEED);
        for stack in items {
            cx.effects.push(Effect::DropItem {
                stack,
                position: [x, eye[1] - 0.300_000_011_920_929, z],
                velocity,
                pickup_delay: tuff_core::world::items::BLOCK_DROP_PICKUP_DELAY,
            });
        }
    }

    fn throw_items_toward_random_pos(
        &self,
        core: &MobCore,
        items: Vec<ItemStack>,
        cx: &mut TickContext,
    ) {
        let target = super::random_pos::land_pos(core, 4, 2, cx).unwrap_or(core.base.position);
        self.throw_items_toward(core, items, target, cx);
    }

    /// Throws the barter for the gold it admired towards the nearest
    /// visible player, or somewhere near itself.
    fn barter(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        let facts = EntityFacts {
            kind: Some(core.kind()),
            tables: Some(cx.shared.loot_tables()),
            ..Default::default()
        };
        let items = cx
            .shared
            .block_loot()
            .entity_drops(BARTER_TABLE, &facts, cx.rng);
        let visible_player = nearest_visible_player(core, cx);
        if items.is_empty() {
            return;
        }
        match visible_player {
            Some(position) => self.throw_items_toward(core, items, position, cx),
            None => self.throw_items_toward_random_pos(core, items, cx),
        }
    }

    fn drop_inventory(core: &mut MobCore, cx: &mut TickContext) {
        let mut stacks = std::mem::take(&mut core.piglin.inventory);
        stacks.append(&mut core.piglin.received);
        for stack in stacks {
            core.drop_item(stack, 0.0, cx);
        }
    }
}

impl Species for Piglin {
    fn create(_rng: &mut rand::rngs::StdRng) -> Self {
        Self::default()
    }

    fn configure(core: &mut MobCore) {
        core.make_monster();
        core.can_pick_up_loot = true;
        core.navigation.can_open_doors = true;
        core.set_path_malus(tuff_vanilla_data::entity::PathType::FireInNeighbor, 16.0);
        core.set_path_malus(tuff_vanilla_data::entity::PathType::Fire, -1.0);
        let mut goals = GoalSelector::default();
        goals.add(2, PiglinTarget::default());
        goals.add(2, PiglinHuntHoglin::default());
        goals.add(0, Admire);
        goals.add(0, AvoidZombified::default());
        goals.add(3, super::door::OpenDoor::new(true));
        goals.add(1, SeekItem::default());
        goals.add(0, Retreat);
        goals.add(
            3,
            RangedCrossbowAttack::new(
                1.0,
                CROSSBOW_RANGE,
                Item::Crossbow,
                SoundEvent::ItemCrossbowShoot,
            )
            .backing_up(CROSSBOW_BACK_UP_DISTANCE),
        );
        goals.add(4, super::hoglin::AvoidRepellent);
        goals.add(5, RideBabyHoglin);
        goals.add(5, Celebrate);
        goals.add(2, super::spear::SpearUse::standard());
        goals.add(
            3,
            MeleeAttack::new(1.0, false)
                .unless_holding(Item::Crossbow)
                .gives_up_unreachable(),
        );
        goals.add(7, InteractWithPiglin::new(&[EntityType::Piglin]));
        goals.add(7, RandomStroll::water_avoiding(0.6));
        goals.add(8, LookAtLovedPlayer::default());
        goals.add(8, LookAtPlayer::with_probability(8.0, 0.02));
        goals.add(8, LookAtMob::with_probability(8.0, 0.02));
        goals.add(8, LookAtPlayer::with_probability(4.0, 1.0));
        core.goals = goals;
    }

    fn load(&mut self, core: &mut MobCore, nbt: &mut tuff_nbt::Compound) {
        use tuff_core::world::entity::{take_bool, take_number};
        self.immune_to_zombification = take_bool(nbt, "IsImmuneToZombification").unwrap_or(false);
        self.time_in_overworld = take_number(nbt, "TimeInOverworld").map_or(0, |v| v as i32);
        core.piglin.cannot_hunt = take_bool(nbt, "CannotHunt").unwrap_or(false);
        let baby = take_bool(nbt, "IsBaby").unwrap_or(false);
        set_piglin_baby(core, baby);
        if let Some(tuff_nbt::Tag::List(list)) = nbt.remove("Inventory") {
            #[expect(clippy::disallowed_methods, reason = "saved stack")]
            let minted = list
                .iter()
                .filter_map(|tag| ItemStack::from_storage(tag.as_compound()?))
                .take(INVENTORY_SLOTS)
                .collect();
            core.piglin.inventory = minted;
        }
    }

    fn save(&self, core: &MobCore, out: &mut tuff_nbt::Compound) {
        out.insert("IsImmuneToZombification", self.immune_to_zombification);
        out.insert("TimeInOverworld", self.time_in_overworld);
        out.insert("IsBaby", core.is_baby());
        out.insert("CannotHunt", core.piglin.cannot_hunt);
        out.insert(
            "Inventory",
            tuff_nbt::Tag::List(
                core.piglin
                    .inventory
                    .iter()
                    .chain(&core.piglin.received)
                    .take(INVENTORY_SLOTS)
                    .map(|stack| tuff_nbt::Tag::Compound(stack.to_storage()))
                    .collect(),
            ),
        );
    }

    fn metadata(&self, core: &MobCore) -> Vec<(u8, MetadataValue)> {
        vec![
            (
                IMMUNE_TO_ZOMBIFICATION,
                MetadataValue::Boolean(self.immune_to_zombification),
            ),
            (PIGLIN_BABY, MetadataValue::Boolean(core.is_baby())),
            (CHARGING_CROSSBOW, MetadataValue::Boolean(core.signal != 0)),
            (DANCING, MetadataValue::Boolean(core.piglin.dancing_shown)),
        ]
    }

    /// Outside the nether it turns into a zombified piglin after fifteen
    /// seconds, dropping its inventory but keeping its equipment.
    fn tick(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        tick_zombification(
            core,
            self.immune_to_zombification,
            &mut self.time_in_overworld,
            cx,
        );
    }

    fn sounds(&self, core: &MobCore) -> MobSounds {
        let converting = !self.immune_to_zombification && !core.no_ai && self.time_in_overworld > 0;
        let mut sounds = monster::sounds(
            self.activity.sound(core, converting, false),
            SoundEvent::EntityPiglinHurt,
            SoundEvent::EntityPiglinDeath,
            Some(SoundEvent::EntityPiglinStep),
        );
        if self.activity != PiglinActivity::Idle {
            sounds.ambient = None;
        }
        sounds
    }

    fn ai_step(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        if core.piglin.next_hunt == 0 {
            core.piglin.next_hunt = cx.tick + cx.rng.gen_range(HUNT_DELAY);
        }
        sync_piglin_hunt_timer(core, cx);
        for alert in take_piglin_alerts(cx, core.base.id) {
            apply_piglin_alert(core, alert, cx);
        }
        if let Some(anger) = &mut core.anger
            && anger.ticks > 0
        {
            anger.ticks -= 1;
        }
        if core.anger.is_some_and(|anger| anger.ticks == 0) {
            core.anger = None;
        }
        stop_anger_on_dead_target(core, cx);
        if core
            .piglin
            .avoid_attacker
            .is_some_and(|(_, until)| cx.tick >= until)
        {
            core.piglin.avoid_attacker = None;
        }
        core.piglin.jealous = cx.players.iter().any(|player| {
            !player.creative
                && player.held.iter().flatten().any(|item| is_loved(*item))
                && core.distance_sq(player.position) <= 256.0
                && core.has_line_of_sight(&TargetView::of_player(player), cx)
        });
        for stack in std::mem::take(&mut core.piglin.received) {
            self.put_away(core, stack, cx);
        }
        self.pick_up_items(core, cx);
        if (cx.tick + core.base.id as u64).is_multiple_of(REPELLENT_SCAN_INTERVAL) {
            core.avoid = super::hoglin::nearest_block(core, cx, is_piglin_repellent);
        }
        if let Some(from) = core.piglin.retreat_pending.take() {
            let current_avoid = core
                .piglin
                .retreat
                .filter(|(_, until)| cx.tick < *until)
                .map(|(id, _)| id)
                .or_else(|| {
                    core.piglin
                        .avoid_attacker
                        .filter(|(_, until)| cx.tick < *until)
                        .map(|(id, _)| id)
                })
                .or_else(|| {
                    core.goals
                        .find::<AvoidZombified>()
                        .filter(|goal| cx.tick < goal.until)
                        .and_then(|goal| goal.from)
                });
            let mut chosen = from;
            let compare = |candidate: Option<i32>, chosen: &mut i32| {
                let Some(candidate) = candidate else {
                    return;
                };
                let (Some(candidate_pos), Some(chosen_pos)) =
                    (entity_position(cx, candidate), entity_position(cx, *chosen))
                else {
                    return;
                };
                if core.distance_sq(candidate_pos) < core.distance_sq(chosen_pos) {
                    *chosen = candidate;
                }
            };
            compare(current_avoid, &mut chosen);
            compare(core.target, &mut chosen);
            start_retreat(core, chosen, cx);
        }
        celebrate_kills(core, cx);
        update_ride(core, cx);
        if core.piglin.admire > 0 {
            core.target = None;
            core.piglin.admire -= 1;
            if core.piglin.admire == 0 {
                self.finish_admiring(core, cx);
            }
        } else if core
            .equipment
            .get(EquipmentSlot::Offhand)
            .is_some_and(|stack| !stack.is_empty() && stack.item().blocks_attacks().is_none())
        {
            self.stop_holding_off_hand_item(core, true, cx);
        }
        if core.is_baby() {
            core.target = None;
        }
        if core.target.is_some() && is_near_zombified(core, cx) {
            core.target = None;
        }
        if core
            .piglin
            .retreat
            .is_some_and(|(_, until)| cx.tick >= until)
        {
            core.piglin.retreat = None;
        }
        let activity = self.current_activity(core, cx);
        if activity != self.activity {
            self.activity = activity;
            let converting = self.is_converting(core, cx);
            let near_avoid = self.avoid_target_near(core, cx);
            let sound = activity.sound(core, converting, near_avoid);
            let pitch = core.voice_pitch(cx.rng);
            core.sound(sound, 1.0, pitch, cx);
        }
        let charging = core.signal != 0;
        if charging != self.charging_shown {
            self.charging_shown = charging;
            core.changed(CHARGING_CROSSBOW);
        }
        let dancing = core.piglin.celebrate.is_some_and(|c| c.dancing);
        if dancing != core.piglin.dancing_shown {
            core.piglin.dancing_shown = dancing;
            core.changed(DANCING);
        }
        self.note_hunt(core, cx);
        core.set_aggressive(core.target.is_some());
        publish_piglin_status(core, cx);
    }

    fn interact(
        &mut self,
        core: &mut MobCore,
        interaction: &EntityInteraction,
        cx: &mut TickContext,
    ) -> InteractOutcome {
        let stack = interaction.stack.as_deref()?;
        if stack.item() != Item::GoldIngot
            || core.piglin.admire > 0
            || core.is_baby()
            || cx.tick < core.piglin.admiring_disabled_until
        {
            return None;
        }
        let gold = interaction.hand.take(1)?;
        self.hold_and_admire(core, gold, cx);
        Some(HandEffect::None)
    }

    fn after_hurt(&mut self, core: &mut MobCore, damage: &Damage, cx: &mut TickContext) {
        let Some((attacker, attacker_kind)) = damage.attacker else {
            return;
        };
        if attacker_kind == EntityType::Piglin {
            return;
        }
        if core
            .equipment
            .get(EquipmentSlot::Offhand)
            .is_some_and(|stack| !stack.is_empty())
        {
            self.stop_holding_off_hand_item(core, false, cx);
        }
        core.piglin.celebrate = None;
        core.piglin.admire = 0;
        if attacker_kind == EntityType::Player {
            core.piglin.admiring_disabled_until = cx.tick + ADMIRING_DISABLED_TICKS;
        }
        clear_avoid_target(core, attacker_kind, cx);
        if core.is_baby() {
            core.piglin.retreat = None;
            core.piglin.avoid_attacker = Some((attacker, cx.tick + 100));
            if let Some(goal) = core.goals.find_mut::<AvoidZombified>() {
                goal.from = None;
                goal.until = 0;
            }
            if super::target::view(cx, attacker)
                .is_some_and(|target| attackable_ignoring_los(core, &target, cx))
            {
                self.call_adults(core, attacker, cx);
            }
            return;
        }
        if attacker_kind == EntityType::Hoglin && hoglins_outnumber_piglins(core, cx) {
            start_retreat(core, attacker, cx);
            for other in visible_adults(core, cx, |e| e.kind == EntityType::Piglin) {
                cx.effects.push(Effect::Notify {
                    target: other,
                    notice: tuff_core::world::entity::Notice::Retreat { from: attacker },
                });
            }
            return;
        }
        if avoid_active(core, cx) {
            return;
        }
        let Some(attacker_view) = super::target::view(cx, attacker) else {
            return;
        };
        if !attackable_ignoring_los(core, &attacker_view, cx) {
            return;
        }
        if other_target_much_further_piglin(core, attacker, 4.0, cx) {
            return;
        }
        let universal = cx.shared.game_rules.borrow().bool("universal_anger");
        if attacker_view.is_player() && universal {
            let chosen = nearest_visible_attackable_player(core, cx)
                .and_then(|id| super::target::view(cx, id))
                .unwrap_or(attacker_view);
            set_anger_target(core, &chosen, cx);
            broadcast_universal_anger(core, cx);
            return;
        }
        set_anger_target(core, &attacker_view, cx);
        broadcast_anger_target(core, attacker_view.id, attacker_kind, cx);
    }

    fn took_item(&mut self, core: &mut MobCore, stack: ItemStack, _cx: &mut TookItemContext) {
        core.piglin.received.push(stack);
    }

    fn heard(&mut self, core: &mut MobCore, notice: tuff_core::world::entity::Notice) {
        if let tuff_core::world::entity::Notice::Retreat { from } = notice
            && !core.is_baby()
            && core.is_alive()
        {
            core.piglin.retreat_pending = Some(from);
        }
    }

    fn died(&mut self, core: &mut MobCore, _damage: &Damage, cx: &mut TickContext) {
        Self::drop_inventory(core, cx);
    }

    fn finalize_spawn(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        core.can_pick_up_loot = true;
        let structure = super::spawning::spawning_from_structure(cx);
        let baby = if structure {
            core.is_baby()
        } else {
            cx.rng.r#gen::<f32>() < BABY_CHANCE
        };
        set_piglin_baby(core, baby);
        if !structure && !baby {
            let weapon = if cx.rng.r#gen::<f32>() < 0.5 {
                Item::Crossbow
            } else if cx.rng.gen_range(0..10) == 0 {
                Item::GoldenSpear
            } else {
                Item::GoldenSword
            };
            #[expect(clippy::disallowed_methods, reason = "mob equipment")]
            core.equipment.set(
                EquipmentSlot::Mainhand,
                Some(ItemStack::mint(weapon, 1, MintReason::Spawn)),
            );
        }
        core.piglin.next_hunt = cx.tick + cx.rng.gen_range(HUNT_DELAY);
        if !core.is_baby() {
            for (slot, item) in [
                (EquipmentSlot::Head, Item::GoldenHelmet),
                (EquipmentSlot::Chest, Item::GoldenChestplate),
                (EquipmentSlot::Legs, Item::GoldenLeggings),
                (EquipmentSlot::Feet, Item::GoldenBoots),
            ] {
                if cx.rng.r#gen::<f32>() < ARMOR_CHANCE {
                    #[expect(clippy::disallowed_methods, reason = "mob equipment")]
                    core.equipment
                        .set(slot, Some(ItemStack::mint(item, 1, MintReason::Spawn)));
                }
            }
        }
        core.populate_spawn_enchantments(
            super::monster::LocalDifficulty::at(cx, core.base.position),
            cx.rng,
        );
        publish_piglin_status(core, cx);
    }
}

impl Piglin {
    /// A hurt baby cries for the adults near it to deal with its attacker.
    fn call_adults(&mut self, core: &MobCore, attacker: i32, cx: &mut TickContext) {
        let kind = super::target::view(cx, attacker)
            .map(|target| target.kind)
            .or_else(|| entity_kind(cx, attacker))
            .unwrap_or(EntityType::Player);
        broadcast_anger_target(core, attacker, kind, cx);
    }

    /// Hunting a hoglin starts a rest from hunting.
    fn note_hunt(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        let hoglin = core.target.filter(|id| {
            cx.entities
                .iter()
                .any(|e| e.id == *id && e.kind == EntityType::Hoglin)
        });
        if hoglin != core.piglin.hunting {
            core.piglin.hunting = hoglin;
            if hoglin.is_some() {
                dont_hunt_after_hoglin(core, cx);
            }
        }
    }
}

/// Piglins and zombified piglins spawn anywhere but on nether wart
/// blocks.
fn not_on_nether_wart(
    _kind: EntityType,
    level: &super::spawning::SpawnLevel,
    pos: tuff_world_model::BlockPos,
    _reason: super::spawning::SpawnReason,
    _rng: &mut rand::rngs::StdRng,
) -> bool {
    let below = tuff_world_model::BlockPos::new(pos.x, pos.y - 1, pos.z);
    !(level.block)(below).is_some_and(|s| s.block() == tuff_vanilla_data::Block::NetherWartBlock)
}

fn zombified_spawn_rule(
    kind: EntityType,
    level: &super::spawning::SpawnLevel,
    pos: tuff_world_model::BlockPos,
    reason: super::spawning::SpawnReason,
    rng: &mut rand::rngs::StdRng,
) -> bool {
    level.difficulty != tuff_core::world::player::Difficulty::Peaceful
        && not_on_nether_wart(kind, level, pos, reason, rng)
}

pub fn register(registry: &mut tuff_core::world::entity::Registry) {
    registry.register(EntityType::Piglin, super::load::<Piglin>);
    registry.register_spawn_rule(EntityType::Piglin, not_on_nether_wart);
    registry.register(EntityType::ZombifiedPiglin, super::load::<ZombifiedPiglin>);
    registry.register_spawn_rule(EntityType::ZombifiedPiglin, zombified_spawn_rule);
    registry.register(EntityType::PiglinBrute, super::load::<PiglinBrute>);
    registry.register_spawn_rule(EntityType::PiglinBrute, not_on_nether_wart);
}

/// Piglins within 16 blocks of `player` (that can see it, if
/// `only_if_seen`) turn on it: it opened or broke something they guard.
pub fn anger_piglins(
    world: &mut dyn tuff_core::world::region_api::RegionWorld,
    player: tuff_core::world::messages::PlayerId,
    only_if_seen: bool,
) {
    let Some(presence) = world.present_players().into_iter().find(|p| p.id == player) else {
        return;
    };
    let [x, y, z] = presence.position;
    let range = ANGER_RANGE;
    let reach = [
        x - 0.3 - range,
        y - range,
        z - 0.3 - range,
        x + 0.3 + range,
        y + presence.height + range,
        z + 0.3 + range,
    ];
    let eye = [x, y + presence.eye_height, z];
    let piglins: Vec<(i32, [f64; 3])> = world
        .entity_ids()
        .into_iter()
        .filter_map(|id| {
            let tracked = world.entity(id)?;
            let base = tracked.entity.base();
            (base.kind == tuff_vanilla_data::registry::EntityType::Piglin
                && crate::physics::intersects(tracked.entity.bounds(), reach))
            .then(|| {
                let height = f64::from(base.kind.size().eye_height);
                (
                    id,
                    [
                        base.position[0],
                        base.position[1] + height,
                        base.position[2],
                    ],
                )
            })
        })
        .collect();
    for (id, from) in piglins {
        if only_if_seen {
            let level = |pos| {
                world
                    .block(pos)
                    .unwrap_or(tuff_vanilla_data::Block::Stone.default_state())
            };
            if tuff_core::world::raycast::cast_colliders(from, eye, &level).is_some() {
                continue;
            }
        }
        if let Some(tracked) = world.entity_mut(id) {
            tracked
                .entity
                .notice(tuff_core::world::entity::Notice::Alert { attacker: player });
        }
    }
}

mod brute;
pub use brute::*;
mod zombified;
pub use zombified::*;

#[cfg(test)]
#[path = "piglin_tests.rs"]
pub(crate) mod tests;
