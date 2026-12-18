//! Hoglins and zoglins.
//!
//! Hoglins hunt players they see, throw what they hit into the air, call
//! the adult hoglins around them when hurt, breed on crimson fungus, and
//! flee piglins that outnumber them (babies flee whoever hurt them), and
//! keep away from warped fungus, portals and respawn anchors (which calm
//! them for ten seconds). Outside the nether they turn into zoglins after
//! fifteen seconds. Zoglins attack anything living but creepers and other
//! zoglins.

use std::collections::{HashMap, HashSet};

use rand::Rng;
use rand::rngs::StdRng;
use tuff_vanilla_data::registry::{Attribute, EntityType, SoundEvent};

use super::attack::MeleeAttack;
use super::goal::{Flags, Goal, GoalSelector};
use super::goals::{Breed, FollowParent, LookAtMob, LookAtPlayer, RandomStroll};
use super::target::TargetView;
use super::{MobCore, MobSounds, Species, data, monster};
use tuff_core::protocol::play::MetadataValue;
use tuff_core::world::entity::{Effect, EntityHit, Notice, TickContext, take_bool, take_number};
use tuff_item::item::ItemStack;
use tuff_nbt::Compound;
use tuff_world_model::BlockPos;

const IMMUNE_TO_ZOMBIFICATION: u8 = data::SPECIES;
const ZOGLIN_BABY: u8 = data::BABY;
const ATTACK_EVENT: i8 = 4;
const CONVERSION_TICKS: i32 = 300;
const PACIFIED_TICKS: i32 = 200;
const REPELLENT_RANGE: i32 = 8;
const REPELLENT_RANGE_Y: i32 = 4;
const SENSOR_INTERVAL: u64 = 20;
const ADULT_ATTACK_INTERVAL: i32 = 40;
const BABY_ATTACK_INTERVAL: i32 = 15;
const BABY_ATTACK_DAMAGE: f64 = 0.5;
const ADULT_ATTACK_DAMAGE: f64 = 6.0;
const BABY_CHANCE: f32 = 0.2;
const ADULT_XP: i32 = 5;
const BABY_XP: i32 = 3;
const RETREAT_TICKS: std::ops::RangeInclusive<u64> = 100..=400;
const RETREAT_DISTANCE: f64 = 15.0;
const RETREAT_SPEED: f64 = 1.3;
const PIGLIN_AVOID_RANGE: f64 = 8.0;
const PIGLIN_AVOID_SPEED: f64 = 0.4;

const HURT_TARGET_TICKS: u64 = 200;

/// What other mobs need to know about ticking hoglins: whether they can be
/// hunted, whether they are pacified, and what they are avoiding.
#[derive(Debug, Default)]
pub(crate) struct HoglinStatus {
    cannot_be_hunted: HashSet<i32>,
    pacified: HashSet<i32>,
    avoid: HashMap<i32, Option<i32>>,
}

impl HoglinStatus {
    pub(crate) fn can_be_hunted(&self, id: i32) -> bool {
        !self.cannot_be_hunted.contains(&id)
    }

    pub(crate) fn is_pacified(&self, id: i32) -> bool {
        self.pacified.contains(&id)
    }

    pub(crate) fn avoid_target(&self, id: i32) -> Option<i32> {
        self.avoid.get(&id).copied().flatten()
    }
}

pub(crate) fn hoglin_can_be_hunted(cx: &TickContext, id: i32) -> bool {
    cx.state.get::<HoglinStatus>().can_be_hunted(id)
}

pub(crate) fn hoglin_is_pacified(cx: &TickContext, id: i32) -> bool {
    cx.state.get::<HoglinStatus>().is_pacified(id)
}

fn hoglin_avoid_target(cx: &TickContext, id: i32) -> Option<i32> {
    cx.state.get::<HoglinStatus>().avoid_target(id)
}

fn publish_hoglin_status(
    core: &MobCore,
    cx: &TickContext,
    cannot_be_hunted: bool,
    pacified: bool,
    avoid: Option<i32>,
) {
    let mut status = cx.state.get::<HoglinStatus>();
    if cannot_be_hunted {
        status.cannot_be_hunted.insert(core.base.id);
    } else {
        status.cannot_be_hunted.remove(&core.base.id);
    }
    if pacified {
        status.pacified.insert(core.base.id);
    } else {
        status.pacified.remove(&core.base.id);
    }
    status.avoid.insert(core.base.id, avoid);
}

/// Attack targets broadcast by a hoglin to its visible adult kin. The
/// recipient resolves them against its own current target when it ticks.
#[derive(Debug, Default)]
pub(crate) struct HoglinAttackAlerts(Vec<(i32, i32)>);

fn take_attack_alerts(cx: &TickContext, id: i32) -> Vec<i32> {
    let mut alerts = cx.state.get::<HoglinAttackAlerts>();
    let mut out = Vec::new();
    alerts.0.retain(|(recipient, target)| {
        if *recipient == id {
            out.push(*target);
            false
        } else {
            true
        }
    });
    out
}

/// A hoglin that hit an outnumbering piglin avoids that piglin directly,
/// rather than picking the nearest target as its kin do.
#[derive(Debug, Default)]
pub(crate) struct HoglinDirectRetreats(Vec<(i32, i32)>);

fn take_direct_retreat(cx: &TickContext, id: i32) -> Option<i32> {
    let mut queued = cx.state.get::<HoglinDirectRetreats>();
    let mut chosen = None;
    queued.0.retain(|(recipient, from)| {
        if *recipient == id {
            chosen = Some(*from);
            false
        } else {
            true
        }
    });
    chosen
}

fn entity_position(cx: &TickContext, id: i32) -> Option<[f64; 3]> {
    if let Some(player) = cx.players.iter().find(|p| p.id == id) {
        return Some(player.position);
    }
    cx.entities.iter().find(|e| e.id == id).map(|e| e.position)
}

fn other_target_much_further(core: &MobCore, attacker: i32, gap: f64, cx: &TickContext) -> bool {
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

/// `BehaviorUtils.getNearestTarget`: keep `first` only when it is strictly
/// closer to `observer`; ties go to `second`.
fn closest_of(
    observer: [f64; 3],
    first: Option<i32>,
    second: Option<i32>,
    cx: &TickContext,
) -> Option<i32> {
    let first_pos = first.and_then(|id| entity_position(cx, id));
    let second_pos = second.and_then(|id| entity_position(cx, id));
    match (first, first_pos, second_pos) {
        (Some(first), Some(first_pos), Some(second_pos)) => {
            let first_distance = tuff_core::world::distance_sq(observer, first_pos);
            let second_distance = tuff_core::world::distance_sq(observer, second_pos);
            if first_distance < second_distance {
                Some(first)
            } else {
                second.or(Some(first))
            }
        }
        (_, _, _) => second.or(first),
    }
}

fn attackable_with_los(core: &MobCore, target: &TargetView, cx: &TickContext) -> bool {
    let visibility = if target.is_player() {
        if core.target == Some(target.id) {
            1.0
        } else {
            cx.players
                .iter()
                .find(|p| p.id == target.id)
                .map_or(1.0, |p| p.visibility(core.kind()))
        }
    } else {
        1.0
    };
    core.targetable_within(target, core.follow_range(), visibility, true, cx)
}

/// The visible adult player `PlayerSensor` would mark attackable.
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

/// Hoglin StopAttackingIfTargetInvalid: validity only, without dropping a
/// target that merely moved out of sight or range.
fn target_keepable(core: &MobCore, id: i32, cx: &TickContext) -> bool {
    let Some(target) = super::target::view(cx, id) else {
        return false;
    };
    target.alive
        && core.can_attack(&target, cx)
        && !(target.is_player() && target.creative)
        && !core
            .navigation
            .cant_reach_since
            .is_some_and(|since| cx.tick.saturating_sub(since) > 200)
}

fn throw_velocity(
    mob: &MobCore,
    defender: [f64; 3],
    resistance: f64,
    cx: &mut TickContext,
) -> Option<[f64; 3]> {
    let power = mob.attribute(Attribute::AttackKnockback) - resistance;
    if power <= 0.0 {
        return None;
    }
    let dx = defender[0] - mob.base.position[0];
    let dz = defender[2] - mob.base.position[2];
    let angle = (cx.rng.gen_range(0..21) - 10) as f32;
    let scale = power * f64::from(cx.rng.r#gen::<f32>() * 0.5 + 0.2);
    let vertical = power * f64::from(cx.rng.r#gen::<f32>()) * 0.5;
    let length = (dx * dx + dz * dz).sqrt();
    let (x, z) = if length < 1.0e-4 {
        (0.0, 0.0)
    } else {
        (dx / length * scale, dz / length * scale)
    };
    let sin = f64::from(tuff_core::mth::sin(f64::from(angle)));
    let cos = f64::from(tuff_core::mth::cos(f64::from(angle)));
    Some([x * cos + z * sin, vertical, z * cos - x * sin])
}

fn knockback_resistance(cx: &TickContext, id: i32) -> f64 {
    if let Some(player) = cx.players.iter().find(|p| p.id == id) {
        return player.knockback_resistance;
    }
    cx.entities
        .iter()
        .find(|e| e.id == id)
        .and_then(|e| e.living)
        .map_or(0.0, |living| living.knockback_resistance)
}

fn throw_defender(core: &MobCore, defender: i32, cx: &mut TickContext) {
    let Some(position) = entity_position(cx, defender) else {
        return;
    };
    let resistance = knockback_resistance(cx, defender);
    if let Some(push) = throw_velocity(core, position, resistance, cx) {
        cx.effects.push(Effect::Push {
            target: defender,
            push,
        });
    }
}

fn broadcast_attack_target(mob: &MobCore, target: &TargetView, cx: &mut TickContext) {
    let others = super::piglin::visible_adults(mob, cx, |e| e.kind == EntityType::Hoglin);
    for id in others {
        if hoglin_is_pacified(cx, id) {
            continue;
        }
        let Some(other) = cx.entities.iter().find(|e| e.id == id).copied() else {
            continue;
        };
        let current = other.living.and_then(|l| l.target);
        let chosen = closest_of(other.position, current, Some(target.id), cx).unwrap_or(target.id);
        cx.state.get::<HoglinAttackAlerts>().0.push((id, target.id));
        cx.effects.push(Effect::Notify {
            target: id,
            notice: Notice::Alert { attacker: chosen },
        });
    }
}

fn attack_interval(mob: &MobCore) -> i32 {
    if mob.is_baby() {
        BABY_ATTACK_INTERVAL
    } else {
        ADULT_ATTACK_INTERVAL
    }
}

/// The hit of a hoglin or zoglin: an adult's damage is half its attack
/// plus a random part of it, and it throws its victim up and away.
fn throw_hook(mob: &MobCore, target: &TargetView, hit: &mut EntityHit, cx: &mut TickContext) {
    hit.knockback = None;
    hit.report_blocked = true;
    mob.entity_event(ATTACK_EVENT, cx);
    let sound = if mob.kind() == EntityType::Zoglin {
        SoundEvent::EntityZoglinAttack
    } else {
        SoundEvent::EntityHoglinAttack
    };
    let pitch = mob.voice_pitch(cx.rng);
    mob.sound(sound, 1.0, pitch, cx);
    if mob.kind() == EntityType::Hoglin && !mob.is_baby() {
        if target.kind == EntityType::Piglin && piglins_outnumber_hoglins(mob, cx) {
            // The hitter avoids the piglin directly; its kin choose whichever
            // of their avoid, attack target and the piglin is nearest.
            cx.state
                .get::<HoglinDirectRetreats>()
                .0
                .push((mob.base.id, target.id));
            for other in super::piglin::visible_adults(mob, cx, |e| e.kind == EntityType::Hoglin) {
                let Some(summary) = cx.entities.iter().find(|e| e.id == other).copied() else {
                    continue;
                };
                let avoid = hoglin_avoid_target(cx, other);
                let attack = summary.living.and_then(|l| l.target);
                let mut chosen = Some(target.id);
                chosen = closest_of(summary.position, avoid, chosen, cx);
                chosen = closest_of(summary.position, attack, chosen, cx);
                cx.effects.push(Effect::Notify {
                    target: other,
                    notice: Notice::Retreat {
                        from: chosen.unwrap_or(target.id),
                    },
                });
            }
        } else {
            broadcast_attack_target(mob, target, cx);
        }
    }
    let attack = hit.amount;
    if mob.is_baby() || attack as i32 <= 0 {
        return;
    }
    hit.amount = attack / 2.0 + cx.rng.gen_range(0..attack as i32) as f32;
    let power = mob.attribute(Attribute::AttackKnockback);
    if power <= 0.0 {
        return;
    }
    let angle = (cx.rng.gen_range(0..21) - 10) as f32;
    let scale = power * f64::from(cx.rng.r#gen::<f32>() * 0.5 + 0.2);
    let vertical = power * f64::from(cx.rng.r#gen::<f32>()) * 0.5;
    let (dx, dz) = (
        target.position[0] - mob.base.position[0],
        target.position[2] - mob.base.position[2],
    );
    let length = (dx * dx + dz * dz).sqrt();
    let (x, z) = if length < 1.0e-4 {
        (0.0, 0.0)
    } else {
        (dx / length * scale, dz / length * scale)
    };
    // Vanilla passes the raw -10..=10 float straight to `Vec3.yRot`, which
    // treats it as radians; no degree conversion is involved.
    let sin = f64::from(tuff_core::mth::sin(f64::from(angle)));
    let cos = f64::from(tuff_core::mth::cos(f64::from(angle)));
    hit.push = Some([x * cos + z * sin, vertical, z * cos - x * sin]);
    hit.push_power = Some(power);
}

/// Walks away from the repellent it noticed (`MobCore::avoid`).
#[derive(Debug, Default)]
pub(crate) struct AvoidRepellent;

impl Goal for AvoidRepellent {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        mob.avoid.is_some() && mob.navigation.is_done()
    }

    fn can_continue(&mut self, mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        mob.avoid.is_some() && !mob.navigation.is_done()
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(repellent) = mob.avoid else {
            return;
        };
        let from = [
            f64::from(repellent.x) + 0.5,
            f64::from(repellent.y),
            f64::from(repellent.z) + 0.5,
        ];
        if mob.distance_sq(from) >= f64::from(REPELLENT_RANGE * REPELLENT_RANGE) {
            return;
        }
        for _ in 0..10 {
            if let Some(pos) = super::random_pos::land_pos_away(mob, 16, 7, from, cx) {
                mob.move_to_position(pos, 1.0, cx);
                return;
            }
        }
    }
}

/// The nearest adult piglin in sight closer than eight blocks, for an
/// idle adult hoglin to walk away from.
fn piglin_to_avoid(mob: &MobCore, cx: &TickContext) -> Option<[f64; 3]> {
    if mob.is_baby() || mob.target.is_some() {
        return None;
    }
    super::piglin::visible_adults(mob, cx, |e| e.kind == EntityType::Piglin)
        .into_iter()
        .filter_map(|id| cx.entities.iter().find(|e| e.id == id))
        .map(|e| e.position)
        .filter(|&p| mob.distance_sq(p) < PIGLIN_AVOID_RANGE * PIGLIN_AVOID_RANGE)
        .min_by(|&a, &b| mob.distance_sq(a).total_cmp(&mob.distance_sq(b)))
}

/// An idle adult hoglin slowly walks away from piglins near it.
#[derive(Debug, Default)]
struct AvoidPiglin;

impl Goal for AvoidPiglin {
    fn flags(&self) -> Flags {
        Flags::MOVE
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        mob.navigation.is_done() && piglin_to_avoid(mob, cx).is_some()
    }

    fn can_continue(&mut self, mob: &mut MobCore, _cx: &mut TickContext) -> bool {
        mob.target.is_none() && !mob.navigation.is_done()
    }

    fn start(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(from) = piglin_to_avoid(mob, cx) else {
            return;
        };
        for _ in 0..10 {
            if let Some(pos) = super::random_pos::land_pos_away(mob, 16, 7, from, cx) {
                mob.move_to_position(pos, PIGLIN_AVOID_SPEED, cx);
                return;
            }
        }
    }
}

/// More adult piglins in sight than adult hoglins, itself included; never
/// for a baby.
fn piglins_outnumber_hoglins(mob: &MobCore, cx: &TickContext) -> bool {
    if mob.is_baby() {
        return false;
    }
    let visible = |kind| super::piglin::visible_adults(mob, cx, |e| e.kind == kind).len();
    visible(EntityType::Piglin) > visible(EntityType::Hoglin) + 1
}

/// Runs from a piglin (or, for a baby, whoever hurt it) for five to
/// twenty seconds; an adult stops once piglins no longer outnumber its
/// kind.
#[derive(Debug, Default)]
struct Retreat {
    pending: Option<i32>,
    from: Option<i32>,
    until: u64,
}

impl Retreat {
    fn take_pending(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        if let Some(from) = self.pending.take() {
            self.from = Some(from);
            self.until = cx.tick + cx.rng.gen_range(RETREAT_TICKS);
            mob.target = None;
            mob.navigation.stop();
        }
    }

    /// Whether the avoid memory is present and its activity applies:
    /// memory expires, adults stop once piglins no longer outnumber them,
    /// and fighting suspends (but does not erase) the memory.
    fn active(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        self.take_pending(mob, cx);
        if self.from.is_some()
            && (cx.tick >= self.until || (!mob.is_baby() && !piglins_outnumber_hoglins(mob, cx)))
        {
            self.from = None;
        }
        self.from.is_some() && cx.tick < self.until && mob.target.is_none()
    }
}

impl Goal for Retreat {
    fn flags(&self) -> Flags {
        Flags::MOVE | Flags::TARGET
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        self.active(mob, cx)
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        self.active(mob, cx)
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        mob.navigation.stop();
    }

    fn every_tick(&self) -> bool {
        true
    }

    fn tick(&mut self, mob: &mut MobCore, cx: &mut TickContext) {
        let Some(from) = self.from.and_then(|id| entity_position(cx, id)) else {
            return;
        };
        if mob.distance_sq(from) >= RETREAT_DISTANCE * RETREAT_DISTANCE || !mob.navigation.is_done()
        {
            return;
        }
        if let Some(away) = super::random_pos::pos_away(mob, 16, 7, from, cx) {
            let path = mob.create_path(super::physics::block_pos(away), 0, false, cx);
            mob.move_along(path, RETREAT_SPEED, cx);
        }
    }
}

fn in_avoid(core: &MobCore) -> bool {
    core.target.is_none()
        && core
            .goals
            .find::<Retreat>()
            .is_some_and(|r| r.from.is_some() || r.pending.is_some())
}

fn nearest_retreat_target(core: &MobCore, attacker: i32, cx: &TickContext) -> i32 {
    let current_avoid = core
        .goals
        .find::<Retreat>()
        .and_then(|r| r.from.or(r.pending));
    let mut chosen = Some(attacker);
    chosen = closest_of(core.base.position, current_avoid, chosen, cx);
    chosen = closest_of(core.base.position, core.target, chosen, cx);
    chosen.unwrap_or(attacker)
}

/// Tracks the hoglin's attack target, or its own periodic search for a
/// visible attackable player when it has none.
#[derive(Debug, Default)]
struct HoglinTarget {
    found: Option<i32>,
}

impl Goal for HoglinTarget {
    fn flags(&self) -> Flags {
        Flags::TARGET
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if let Some(current) = mob.target {
            if target_keepable(mob, current, cx) {
                self.found = Some(current);
                return true;
            }
            mob.target = None;
        }
        if !calm(mob, cx) {
            self.found = None;
            return false;
        }
        self.found = nearest_visible_attackable_player(mob, cx);
        self.found.is_some()
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        let Some(current) = mob.target else {
            return false;
        };
        target_keepable(mob, current, cx)
    }

    fn start(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        if mob.target.is_none() {
            mob.navigation.cant_reach_since = None;
        }
        mob.target = self.found;
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        mob.target = None;
        self.found = None;
    }
}

fn start_retreat(core: &mut MobCore, from: i32) {
    core.target = None;
    core.navigation.stop();
    if let Some(retreat) = core.goals.find_mut::<Retreat>() {
        retreat.pending = Some(from);
    }
}

fn nearest_repellent(mob: &MobCore, cx: &TickContext) -> Option<BlockPos> {
    nearest_block(mob, cx, |s| {
        tuff_datapack::tags::is(
            tuff_vanilla_data::tag::block::key::HOGLIN_REPELLENTS,
            s.block(),
        )
    })
}

/// The nearest block matching `wanted` within eight blocks (four up or
/// down), by block steps.
pub(crate) fn nearest_block(
    mob: &MobCore,
    cx: &TickContext,
    wanted: impl Fn(tuff_vanilla_data::BlockState) -> bool,
) -> Option<BlockPos> {
    let origin = super::physics::block_pos(mob.base.position);
    let mut best: Option<(i32, BlockPos)> = None;
    for dx in -REPELLENT_RANGE..=REPELLENT_RANGE {
        for dz in -REPELLENT_RANGE..=REPELLENT_RANGE {
            for dy in -REPELLENT_RANGE_Y..=REPELLENT_RANGE_Y {
                let distance = dx.abs() + dy.abs() + dz.abs();
                if best.is_some_and(|(d, _)| d <= distance) {
                    continue;
                }
                let pos = BlockPos::new(origin.x + dx, origin.y + dy, origin.z + dz);
                if (cx.block)(pos).is_some_and(&wanted) {
                    best = Some((distance, pos));
                }
            }
        }
    }
    best.map(|(_, pos)| pos)
}

fn is_pacified(core: &MobCore) -> bool {
    core.signal > 0
}

fn is_breeding(core: &MobCore, cx: &TickContext) -> bool {
    if !core.love.as_ref().is_some_and(|l| l.is_in_love()) {
        return false;
    }
    let range = core.follow_range();
    cx.entities.iter().any(|e| {
        e.id != core.base.id
            && e.kind == EntityType::Hoglin
            && e.living
                .is_some_and(|l| l.alive && l.age >= 0 && l.in_love && !l.panicking)
            && core.distance_sq(e.position) <= range * range
            && {
                let eye_height = e.living.map_or(0.0, |l| f64::from(l.eye_height));
                core.can_see_point(
                    [e.position[0], e.position[1] + eye_height, e.position[2]],
                    cx,
                )
            }
    })
}

fn calm(core: &MobCore, cx: &TickContext) -> bool {
    !is_pacified(core) && !is_breeding(core, cx)
}

fn hoglin_walk_value(mob: &MobCore, pos: BlockPos, cx: &TickContext) -> f32 {
    if mob.avoid.is_some_and(|r| {
        let d = [pos.x - r.x, pos.y - r.y, pos.z - r.z].map(f64::from);
        d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < 64.0
    }) {
        return -1.0;
    }
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    if (cx.block)(below).is_some_and(|s| s.block() == tuff_vanilla_data::Block::CrimsonNylium) {
        10.0
    } else {
        0.0
    }
}

/// Whether hoglins and piglins turn into their zombie kinds where the mob
/// is (outside the nether).
pub fn zombifies_here(cx: &TickContext) -> bool {
    cx.shared
        .dimensions
        .get(cx.dimension)
        .environment()
        .piglins_zombify
}

#[derive(Debug, Default)]
pub struct Hoglin {
    immune_to_zombification: bool,
    time_in_overworld: i32,
    cannot_be_hunted: bool,
    /// Whether the attack damage and experience were last set for a baby.
    baby_stats_baby: bool,
    activity: Activity,
    /// The target last seen by the species tick, and when a target set by
    /// retaliation or a broadcast expires.
    observed_target: Option<i32>,
    attack_target_expires: Option<u64>,
    /// A shield blocked its hit; the defender is thrown on the next tick.
    blocked_by: Option<i32>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Activity {
    #[default]
    Idle,
    Fight,
    Avoid,
}

impl Activity {
    fn of(core: &MobCore) -> Self {
        if core.target.is_some() {
            Self::Fight
        } else if core
            .goals
            .find::<Retreat>()
            .is_some_and(|r| r.from.is_some())
        {
            Self::Avoid
        } else {
            Self::Idle
        }
    }

    fn sound(self, core: &MobCore) -> SoundEvent {
        match self {
            Self::Avoid => SoundEvent::EntityHoglinRetreat,
            Self::Fight => SoundEvent::EntityHoglinAngry,
            Self::Idle if core.avoid.is_some() => SoundEvent::EntityHoglinRetreat,
            Self::Idle => SoundEvent::EntityHoglinAmbient,
        }
    }
}

impl MobCore {
    fn set_hoglin_baby_stats(&mut self) {
        let (damage, xp) = if self.is_baby() {
            (BABY_ATTACK_DAMAGE, BABY_XP)
        } else {
            (ADULT_ATTACK_DAMAGE, ADULT_XP)
        };
        self.set_attribute_base(Attribute::AttackDamage, damage);
        self.xp_reward = xp;
    }
}

impl Hoglin {
    /// An adult hoglin that has not been marked as unable to be hunted.
    pub(crate) fn can_be_hunted(&self, core: &MobCore) -> bool {
        !core.is_baby() && !self.cannot_be_hunted
    }

    pub(crate) fn pacified(&self, core: &MobCore) -> bool {
        is_pacified(core)
    }

    fn is_converting(&self, core: &MobCore, cx: &TickContext) -> bool {
        !self.immune_to_zombification && !core.no_ai && zombifies_here(cx)
    }

    /// `HoglinAi.setAttackTarget`: clears the stuck path memory and gives
    /// the target a two-hundred-tick memory.
    fn set_attack_target(&mut self, core: &mut MobCore, target: i32, now: u64) {
        core.target = Some(target);
        core.navigation.cant_reach_since = None;
        if let Some(love) = &mut core.love {
            love.reset();
        }
        self.observed_target = Some(target);
        self.attack_target_expires = Some(now + HURT_TARGET_TICKS);
    }

    fn clear_attack_target(&mut self, core: &mut MobCore) {
        core.target = None;
        self.observed_target = None;
        self.attack_target_expires = None;
    }

    fn sync_target_expiry(&mut self, core: &mut MobCore, cx: &TickContext) {
        if self.observed_target != core.target {
            self.observed_target = core.target;
            self.attack_target_expires = None;
        }
        if core.target.is_some()
            && self
                .attack_target_expires
                .is_some_and(|until| cx.tick >= until)
        {
            self.clear_attack_target(core);
        }
    }
}

impl Species for Hoglin {
    fn brain_state(&self, core: &MobCore) -> crate::brain_debug::BrainState {
        let mut state = crate::brain_debug::BrainState::default();
        if core.target.is_some() {
            state.activity = Some("fight");
        } else if let Some(from) = core.goals.find::<Retreat>().and_then(|r| r.from) {
            state.activity = Some("avoid");
            state.avoid_target = Some(from);
        }
        if core.signal > 0 {
            state.memories.push("pacified: true".to_owned());
        }
        state
    }

    fn create(_rng: &mut StdRng) -> Self {
        Self::default()
    }

    fn configure(core: &mut MobCore) {
        core.make_animal();
        core.hostile = true;
        core.xp_reward = ADULT_XP;
        core.attack_hook = Some(throw_hook);
        core.walk_value = Some(hoglin_walk_value);
        let mut goals = GoalSelector::default();
        goals.add(0, Retreat::default());
        goals.add(2, HoglinTarget::default());
        goals.add(1, AvoidRepellent);
        goals.add(
            2,
            MeleeAttack::new(1.0, true)
                .with_interval(attack_interval)
                .gives_up_unreachable(),
        );
        goals.add(3, Breed::new(0.6).brain());
        goals.add(4, AvoidPiglin);
        goals.add(5, FollowParent::new(0.6));
        goals.add(6, RandomStroll::water_avoiding(0.4));
        goals.add(7, LookAtPlayer::with_probability(8.0, 0.03));
        goals.add(7, LookAtMob::with_probability(8.0, 0.03));
        core.goals = goals;
    }

    fn load(&mut self, core: &mut MobCore, nbt: &mut Compound) {
        self.immune_to_zombification = take_bool(nbt, "IsImmuneToZombification").unwrap_or(false);
        self.time_in_overworld = take_number(nbt, "TimeInOverworld").map_or(0, |v| v as i32);
        self.cannot_be_hunted = take_bool(nbt, "CannotBeHunted").unwrap_or(false);
        let baby = core.is_baby();
        let saved_damage = core
            .attribute_bases
            .iter()
            .any(|(attribute, _)| *attribute == Attribute::AttackDamage);
        if saved_damage {
            core.xp_reward = if baby { BABY_XP } else { ADULT_XP };
        } else {
            core.set_hoglin_baby_stats();
        }
        self.baby_stats_baby = baby;
    }

    fn save(&self, _core: &MobCore, out: &mut Compound) {
        out.insert("IsImmuneToZombification", self.immune_to_zombification);
        out.insert("TimeInOverworld", self.time_in_overworld);
        out.insert("CannotBeHunted", self.cannot_be_hunted);
    }

    fn metadata(&self, _core: &MobCore) -> Vec<(u8, MetadataValue)> {
        vec![(
            IMMUNE_TO_ZOMBIFICATION,
            MetadataValue::Boolean(self.immune_to_zombification),
        )]
    }

    fn sounds(&self, core: &MobCore) -> MobSounds {
        let converting = !self.immune_to_zombification && !core.no_ai && self.time_in_overworld > 0;
        let ambient = if converting {
            SoundEvent::EntityHoglinRetreat
        } else {
            Activity::of(core).sound(core)
        };
        monster::sounds(
            ambient,
            SoundEvent::EntityHoglinHurt,
            SoundEvent::EntityHoglinDeath,
            Some(SoundEvent::EntityHoglinStep),
        )
    }

    fn can_fall_in_love(&self, core: &MobCore) -> bool {
        !is_pacified(core)
    }

    fn is_food<M: tuff_item::item::Mode>(&self, stack: &ItemStack<M>) -> bool {
        tuff_datapack::tags::is(tuff_vanilla_data::tag::item::key::HOGLIN_FOOD, stack.item())
    }

    fn tick(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        self.sync_target_expiry(core, cx);
        for candidate in take_attack_alerts(cx, core.base.id) {
            if core.signal > 0 || !core.is_alive() {
                continue;
            }
            let chosen = closest_of(core.base.position, core.target, Some(candidate), cx)
                .unwrap_or(candidate);
            self.set_attack_target(core, chosen, cx.tick);
        }
        if let Some(from) = take_direct_retreat(cx, core.base.id) {
            start_retreat(core, from);
            self.clear_attack_target(core);
        }
        if let Some(defender) = self.blocked_by.take()
            && !core.is_baby()
            && core.is_alive()
        {
            throw_defender(core, defender, cx);
        }
        if (cx.tick + core.base.id as u64).is_multiple_of(SENSOR_INTERVAL) {
            core.avoid = nearest_repellent(core, cx);
        }
        if core.signal > 0 {
            core.signal -= 1;
        }
        let avoiding = core.target.is_none()
            && core
                .goals
                .find::<Retreat>()
                .is_some_and(|retreat| retreat.pending.is_some() || retreat.from.is_some());
        if core.avoid.is_some() && core.signal == 0 && !avoiding {
            core.signal = PACIFIED_TICKS;
            self.clear_attack_target(core);
        }
        if core.signal > 0 && core.target.is_some() {
            self.clear_attack_target(core);
        }
        if core.target.is_some() && is_breeding(core, cx) {
            self.clear_attack_target(core);
        }
        let baby = core.is_baby();
        if baby != self.baby_stats_baby {
            self.baby_stats_baby = baby;
            core.set_hoglin_baby_stats();
        }
        let avoid = core
            .goals
            .find::<Retreat>()
            .and_then(|r| r.pending.or(r.from));
        publish_hoglin_status(core, cx, self.cannot_be_hunted, core.signal > 0, avoid);
        let converting = self.is_converting(core, cx) && core.is_alive();
        if !converting {
            self.time_in_overworld = 0;
            return;
        }
        self.time_in_overworld += 1;
        if self.time_in_overworld > CONVERSION_TICKS {
            let pitch = core.voice_pitch(cx.rng);
            core.sound(SoundEvent::EntityHoglinConvertedToZombified, 1.0, pitch, cx);
            let mut zoglin = super::convert::<Zoglin>(core, EntityType::Zoglin, true, cx);
            zoglin.species.baby = core.is_baby();
            zoglin.core.set_zoglin_baby(zoglin.species.baby);
            zoglin.core.changed.clear();
            zoglin
                .core
                .add_effect(tuff_core::world::effects::ActiveEffect::timed(
                    tuff_vanilla_data::registry::MobEffect::Nausea,
                    super::CONVERSION_NAUSEA,
                    0,
                ));
            cx.effects
                .push(tuff_core::world::entity::Effect::Spawn(Box::new(zoglin)));
            core.discarded = true;
        }
    }

    fn ai_step(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        let converting = self.is_converting(core, cx);
        let activity = Activity::of(core);
        if activity != self.activity {
            self.activity = activity;
            let sound = if converting {
                SoundEvent::EntityHoglinRetreat
            } else {
                activity.sound(core)
            };
            let pitch = core.voice_pitch(cx.rng);
            core.sound(sound, 1.0, pitch, cx);
        }
        let aggressive = core.target.is_some();
        core.set_aggressive(aggressive);
    }

    fn heard(&mut self, core: &mut MobCore, notice: Notice) {
        match notice {
            Notice::Retreat { from } if !core.is_baby() && core.is_alive() => {
                start_retreat(core, from);
                self.clear_attack_target(core);
            }
            Notice::ShieldBlocked { defender } => {
                self.blocked_by = Some(defender);
            }
            _ => {}
        }
    }

    fn after_hurt(&mut self, core: &mut MobCore, damage: &super::Damage, cx: &mut TickContext) {
        let Some((attacker, attacker_kind)) = damage.attacker else {
            return;
        };
        core.signal = 0;
        if let Some(love) = &mut core.love {
            love.reset();
        }
        if core.is_baby() {
            let chosen = nearest_retreat_target(core, attacker, cx);
            start_retreat(core, chosen);
            self.clear_attack_target(core);
            publish_hoglin_status(core, cx, self.cannot_be_hunted, false, Some(chosen));
            return;
        }
        let avoid = core
            .goals
            .find::<Retreat>()
            .and_then(|r| r.pending.or(r.from));
        publish_hoglin_status(core, cx, self.cannot_be_hunted, false, avoid);
        if attacker_kind == EntityType::Piglin && in_avoid(core) {
            return;
        }
        if attacker_kind == EntityType::Hoglin {
            return;
        }
        if other_target_much_further(core, attacker, 4.0, cx) {
            return;
        }
        let Some(target) = super::target::view(cx, attacker) else {
            return;
        };
        if !attackable_with_los(core, &target, cx) {
            return;
        }
        self.set_attack_target(core, attacker, cx.tick);
        broadcast_attack_target(core, &target, cx);
    }

    fn finalize_spawn(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        if cx.rng.r#gen::<f32>() < BABY_CHANCE {
            core.set_baby(true);
        }
        core.set_hoglin_baby_stats();
        self.baby_stats_baby = core.is_baby();
        publish_hoglin_status(core, cx, self.cannot_be_hunted, core.signal > 0, None);
    }

    fn offspring(&self, _partner: &Self, _rng: &mut StdRng) -> Self {
        Self::default()
    }

    fn experience(&self, core: &MobCore, rng: &mut StdRng) -> i32 {
        core.xp_reward + core.equipment.experience_bonus(rng)
    }
}

/// Whether a zoglin goes for an entity of this type.
fn zoglin_prey(kind: EntityType) -> bool {
    !matches!(kind, EntityType::Zoglin | EntityType::Creeper)
}

/// Zoglin StopAttackingIfTargetInvalid: target validity without a
/// line-of-sight or range check, plus the two-hundred-tick unreachable
/// timeout.
fn zoglin_target_keepable(mob: &MobCore, id: i32, cx: &TickContext) -> bool {
    let Some(target) = super::target::view(cx, id) else {
        return false;
    };
    target.alive
        && mob.can_attack(&target, cx)
        && !(target.is_player() && target.creative)
        && !mob
            .navigation
            .cant_reach_since
            .is_some_and(|since| cx.tick.saturating_sub(since) > 200)
}

/// Now and then picks the nearest living entity in sight (players
/// included) that a zoglin attacks, and keeps an existing target while it
/// remains valid.
#[derive(Debug, Default)]
struct NearestLivingPrey {
    found: Option<i32>,
}

impl Goal for NearestLivingPrey {
    fn flags(&self) -> Flags {
        Flags::TARGET
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if let Some(current) = mob.target {
            if zoglin_target_keepable(mob, current, cx) {
                self.found = Some(current);
                return true;
            }
            mob.target = None;
        }
        let range = mob.follow_range();
        let players = cx.players.iter().map(|p| (p.id, p.visibility(mob.kind())));
        let entities = cx.entities.iter().map(|e| (e.id, 1.0));
        self.found = players
            .chain(entities)
            .filter_map(|(id, visibility)| {
                let target = super::target::view(cx, id)?;
                (target.id != mob.base.id
                    && zoglin_prey(target.kind)
                    && !(target.is_player() && target.creative)
                    && mob.targetable_within(&target, range, visibility, true, cx))
                .then_some(target)
            })
            .min_by(|a, b| {
                mob.distance_sq(a.position)
                    .total_cmp(&mob.distance_sq(b.position))
            })
            .map(|t| t.id);
        self.found.is_some()
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        let Some(current) = mob.target else {
            return false;
        };
        zoglin_target_keepable(mob, current, cx)
    }

    fn start(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        if mob.target.is_none() {
            mob.navigation.cant_reach_since = None;
        }
        mob.target = self.found;
    }

    fn stop(&mut self, mob: &mut MobCore, _cx: &mut TickContext) {
        mob.target = None;
        self.found = None;
    }
}

#[derive(Debug, Default)]
pub struct Zoglin {
    baby: bool,
    /// The target last seen by the species tick, and when a target set by
    /// hurtServer expires.
    observed_target: Option<i32>,
    attack_target_expires: Option<u64>,
    was_fighting: bool,
    /// A shield blocked its hit; the defender is thrown on the next tick.
    blocked_by: Option<i32>,
}

impl Zoglin {
    /// `Zoglin.setAttackTarget`: clears the stuck path memory and gives the
    /// target a two-hundred-tick memory.
    fn set_attack_target(&mut self, core: &mut MobCore, target: i32, now: u64) {
        core.target = Some(target);
        core.navigation.cant_reach_since = None;
        self.observed_target = Some(target);
        self.attack_target_expires = Some(now + HURT_TARGET_TICKS);
    }

    fn sync_target_expiry(&mut self, core: &mut MobCore, cx: &TickContext) {
        if self.observed_target != core.target {
            self.observed_target = core.target;
            self.attack_target_expires = None;
        }
        if core.target.is_some()
            && self
                .attack_target_expires
                .is_some_and(|until| cx.tick >= until)
        {
            core.target = None;
            self.observed_target = None;
            self.attack_target_expires = None;
        }
    }
}

impl MobCore {
    fn set_zoglin_baby(&mut self, baby: bool) {
        self.set_baby(baby);
        if baby {
            self.set_attribute_base(Attribute::AttackDamage, BABY_ATTACK_DAMAGE);
        }
    }
}

impl Species for Zoglin {
    fn create(_rng: &mut StdRng) -> Self {
        Self::default()
    }

    fn configure(core: &mut MobCore) {
        core.make_monster();
        core.attack_hook = Some(throw_hook);
        let mut goals = GoalSelector::default();
        goals.add(2, NearestLivingPrey::default());
        goals.add(
            2,
            MeleeAttack::new(1.0, true)
                .with_interval(attack_interval)
                .gives_up_unreachable(),
        );
        goals.add(6, RandomStroll::water_avoiding(0.4));
        goals.add(7, LookAtPlayer::with_probability(8.0, 0.03));
        goals.add(7, LookAtMob::with_probability(8.0, 0.03));
        core.goals = goals;
    }

    fn load(&mut self, core: &mut MobCore, nbt: &mut Compound) {
        self.baby = take_bool(nbt, "IsBaby").unwrap_or(false);
        core.set_zoglin_baby(self.baby);
    }

    fn save(&self, core: &MobCore, out: &mut Compound) {
        out.insert("IsBaby", core.is_baby());
    }

    fn metadata(&self, core: &MobCore) -> Vec<(u8, MetadataValue)> {
        vec![(ZOGLIN_BABY, MetadataValue::Boolean(core.is_baby()))]
    }

    fn sounds(&self, core: &MobCore) -> MobSounds {
        let ambient = if core.target.is_some() {
            SoundEvent::EntityZoglinAngry
        } else {
            SoundEvent::EntityZoglinAmbient
        };
        monster::sounds(
            ambient,
            SoundEvent::EntityZoglinHurt,
            SoundEvent::EntityZoglinDeath,
            Some(SoundEvent::EntityZoglinStep),
        )
    }

    fn heard(&mut self, _core: &mut MobCore, notice: Notice) {
        if let Notice::ShieldBlocked { defender } = notice {
            self.blocked_by = Some(defender);
        }
    }

    fn tick(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        self.sync_target_expiry(core, cx);
        if let Some(defender) = self.blocked_by.take()
            && !core.is_baby()
            && core.is_alive()
        {
            throw_defender(core, defender, cx);
        }
    }

    fn after_hurt(&mut self, core: &mut MobCore, damage: &super::Damage, cx: &mut TickContext) {
        let Some((attacker, _)) = damage.attacker else {
            return;
        };
        let Some(target) = super::target::view(cx, attacker) else {
            return;
        };
        if !core.can_attack(&target, cx) {
            return;
        }
        if other_target_much_further(core, attacker, 4.0, cx) {
            return;
        }
        self.set_attack_target(core, attacker, cx.tick);
    }

    fn ai_step(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        let fighting = core.target.is_some();
        if fighting && !self.was_fighting {
            let pitch = core.voice_pitch(cx.rng);
            core.sound(SoundEvent::EntityZoglinAngry, 1.0, pitch, cx);
        }
        self.was_fighting = fighting;
        core.set_aggressive(fighting);
    }

    fn finalize_spawn(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        if cx.rng.r#gen::<f32>() < BABY_CHANCE {
            self.baby = true;
            core.set_zoglin_baby(true);
        }
    }
}

pub fn register(registry: &mut tuff_core::world::entity::Registry) {
    registry.register(EntityType::Hoglin, super::load::<Hoglin>);
    registry.register(EntityType::Zoglin, super::load::<Zoglin>);
    registry.register_spawn_rule(EntityType::Hoglin, not_on_nether_wart);
}

/// Hoglins never spawn on nether wart blocks.
fn not_on_nether_wart(
    _kind: EntityType,
    level: &super::spawning::SpawnLevel,
    pos: BlockPos,
    _reason: super::spawning::SpawnReason,
    _rng: &mut StdRng,
) -> bool {
    !(level.block)(BlockPos::new(pos.x, pos.y - 1, pos.z))
        .is_some_and(|s| s.block() == tuff_vanilla_data::Block::NetherWartBlock)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tuff_core::watchdog]
    #[test]
    fn hoglin_data_indices_match_the_dumped_layouts() {
        let boolean = MetadataValue::Boolean(false).type_id() as u8;
        let hoglin = EntityType::Hoglin.data_layout();
        assert_eq!(hoglin.len(), IMMUNE_TO_ZOMBIFICATION as usize + 1);
        assert_eq!(hoglin[IMMUNE_TO_ZOMBIFICATION as usize], boolean);
        let zoglin = EntityType::Zoglin.data_layout();
        assert_eq!(zoglin.len(), ZOGLIN_BABY as usize + 1);
        assert_eq!(zoglin[ZOGLIN_BABY as usize], boolean);
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_pacified_hoglin_will_not_fall_in_love() {
        crate::tests::with_context(|core, _| {
            let hoglin = Hoglin::default();
            assert!(hoglin.can_fall_in_love(core));
            core.avoid = Some(BlockPos::new(1, 64, 1));
            assert!(hoglin.can_fall_in_love(core), "only pacified stops love");
            core.signal = PACIFIED_TICKS;
            assert!(!hoglin.can_fall_in_love(core));
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_throw_loses_power_by_the_victims_knockback_resistance() {
        use tuff_core::world::entity::RegionEntity;
        let throw = |resistance: f64| {
            let mut velocity = [0.0; 3];
            crate::tests::with_context(|_, cx| {
                let base = tuff_core::world::entity::EntityBase::new(
                    EntityType::Zombie,
                    5,
                    5,
                    [0.5, 64.0, 0.5],
                    [0.0; 3],
                );
                let mut victim = crate::Mob::<crate::zombie::Zombie>::new(base, cx.rng);
                victim
                    .core
                    .set_attribute_base(Attribute::KnockbackResistance, resistance);
                let mut hit = EntityHit::new(1.0, &tuff_vanilla_data::damage_type::MOB_ATTACK);
                hit.push = Some([0.4, 0.3, 0.2]);
                hit.push_power = Some(1.0);
                victim.hit(&hit, cx);
                velocity = victim.core.base.velocity;
            });
            velocity
        };
        assert!((throw(0.0)[1] - 0.3).abs() < 1.0e-9);
        assert!((throw(0.5)[1] - 0.15).abs() < 1.0e-9);
        assert!(throw(1.0)[1].abs() < 1.0e-9);
    }

    #[tuff_core::watchdog]
    #[test]
    fn idle_adults_walk_away_from_a_nearby_piglin_only() {
        use crate::piglin::tests::summary;
        let near = [summary(2, EntityType::Piglin, 5.5, 0, true)];
        crate::tests::with_entities(&near, |core, cx| {
            assert_eq!(piglin_to_avoid(core, cx), Some([5.5, 64.0, 0.5]));
            assert!(AvoidPiglin.can_use(core, cx));
            core.target = Some(9);
            assert_eq!(piglin_to_avoid(core, cx), None, "not while fighting");
            core.target = None;
            core.baby = true;
            assert_eq!(piglin_to_avoid(core, cx), None, "babies stay");
        });
        let others = [
            summary(2, EntityType::Piglin, 9.5, 0, true),
            summary(3, EntityType::Piglin, 3.5, -100, true),
            summary(4, EntityType::PiglinBrute, 3.5, 0, true),
        ];
        crate::tests::with_entities(&others, |core, cx| {
            assert_eq!(piglin_to_avoid(core, cx), None);
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn entering_a_fight_plays_the_angry_sound_once() {
        crate::tests::with_context(|core, cx| {
            let mut hoglin = Hoglin {
                immune_to_zombification: true,
                ..Default::default()
            };
            hoglin.ai_step(core, cx);
            assert_eq!(hoglin.activity, Activity::Idle);
            core.target = Some(9);
            hoglin.ai_step(core, cx);
            assert_eq!(hoglin.activity, Activity::Fight);
            assert_eq!(Activity::Fight.sound(core), SoundEvent::EntityHoglinAngry);
            core.target = None;
            hoglin.ai_step(core, cx);
            assert_eq!(hoglin.activity, Activity::Idle);
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_repellent_pacifies_a_hoglin_and_clears_its_target() {
        crate::tests::with_context(|core, cx| {
            let mut hoglin = Hoglin {
                immune_to_zombification: true,
                ..Default::default()
            };
            core.avoid = Some(BlockPos::new(1, 64, 1));
            core.target = Some(9);
            hoglin.tick(core, cx);
            assert_eq!(core.signal, PACIFIED_TICKS);
            assert_eq!(core.target, None);
            assert!(!hoglin.can_fall_in_love(core));
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_hurt_target_is_dropped_after_two_hundred_ticks() {
        use crate::piglin::tests::summary;
        let attacker = [summary(2, EntityType::Zombie, 3.5, 0, true)];
        crate::tests::with_entities(&attacker, |core, cx| {
            let mut hoglin = Hoglin {
                immune_to_zombification: true,
                ..Default::default()
            };
            let damage = crate::Damage {
                attacker: Some((2, EntityType::Zombie)),
                ..crate::Damage::of(&tuff_vanilla_data::damage_type::MOB_ATTACK)
            };
            hoglin.after_hurt(core, &damage, cx);
            assert_eq!(core.target, Some(2));
            assert_eq!(
                hoglin.attack_target_expires,
                Some(cx.tick + HURT_TARGET_TICKS)
            );
            cx.tick += HURT_TARGET_TICKS - 1;
            hoglin.tick(core, cx);
            assert_eq!(core.target, Some(2));
            cx.tick += 1;
            hoglin.tick(core, cx);
            assert_eq!(core.target, None);
        });
    }
}
