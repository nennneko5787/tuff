use super::*;
use crate::goals::RandomLookAround;
use crate::target::{HurtByTarget, NearestAttackablePlayer};

#[derive(Debug, Default)]
pub struct ZombifiedPiglin {
    pub(super) zombie: super::super::zombie::Zombie,
    pub(super) had_target: bool,
    pub(super) first_anger_sound_in: i32,
    pub(super) next_alert: i32,
}

pub(super) const ALERT_RANGE_Y: f64 = 10.0;
pub(super) const ATTACKING_MODIFIER: &str = "attacking";

fn slot_count_limit(slot: EquipmentSlot) -> Option<u8> {
    match slot {
        EquipmentSlot::Offhand => Some(5),
        slot if super::is_armor_slot(slot) || slot == EquipmentSlot::Saddle => Some(1),
        _ => None,
    }
}

impl ZombifiedPiglin {
    pub(super) fn pick_up_items(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        if !core.can_pick_up_loot
            || !core.is_alive()
            || !cx.shared.game_rules.borrow().bool("mob_griefing")
        {
            return;
        }
        let reach = super::super::physics::inflate(core.bounds(), [1.0, 0.0, 1.0]);
        let mut taken = Vec::new();
        for entity in cx.entities {
            let Some((item, count, takeable)) = entity.item else {
                continue;
            };
            if !takeable || count == 0 || !super::super::physics::intersects(entity.bounds, reach) {
                continue;
            }
            if !can_hold_item(core, item) {
                continue;
            }
            let Some(slot) = equip_slot_for_item(core, item) else {
                continue;
            };
            let count = slot_count_limit(slot).map_or(count, |limit| count.min(limit));
            taken.push((entity.id, count));
        }
        for (item, count) in taken {
            cx.effects.push(Effect::TakeItem { item, count });
        }
    }

    fn equip_stack(&mut self, core: &mut MobCore, stack: ItemStack, cx: &mut TookItemContext) {
        let TookItemContext { rng, effects } = cx;
        let rng = &mut **rng;
        let effects = &mut **effects;
        if !can_hold_item(core, stack.item()) {
            stack.burn(tuff_item::item::BurnReason::Discarded);
            return;
        }
        let Some(slot) = equip_slot(core, &stack) else {
            core.drop_item_with_rng(stack, 0.0, rng, effects);
            return;
        };
        let drop_chance = core.equipment.drop_chance(slot);
        let (stack, rest) = if let Some(limit) = slot_count_limit(slot)
            && stack.count() > limit
        {
            stack.split(limit)
        } else {
            (stack, None)
        };
        if let Some(old) = core.equipment.replace(slot, Some(stack))
            && !old.is_empty()
        {
            let roll = (rng.r#gen::<f32>() - 0.1).max(0.0);
            if roll < drop_chance {
                core.drop_item_with_rng(old, 0.0, rng, effects);
            } else {
                old.burn(tuff_item::item::BurnReason::Discarded);
            }
        }
        if let Some(held) = core.equipment.get(slot) {
            core.equip_feedback(slot, held, rng, effects);
        }
        if let Some(rest) = rest {
            core.drop_item_with_rng(rest, 0.0, rng, effects);
        }
        core.equipment
            .set_drop_chance(slot, super::super::equipment::PRESERVED_DROP_CHANCE);
        core.persistence_required = true;
    }

    pub(super) fn track_target(&mut self, core: &MobCore, cx: &mut TickContext) {
        let has_target = core.target.is_some();
        if has_target && !self.had_target {
            self.first_anger_sound_in = cx.rng.gen_range(0..=20);
            self.next_alert = cx.rng.gen_range(80..=120);
        }
        self.had_target = has_target;
    }

    pub(super) fn alert_others(&self, core: &MobCore, target: i32, cx: &mut TickContext) {
        let Some(target) = super::super::target::view(cx, target) else {
            return;
        };
        let range = core.follow_range();
        let [x, y, z] = core.base.position;
        let area = [
            x - range,
            y - ALERT_RANGE_Y,
            z - range,
            x + 1.0 + range,
            y + 1.0 + ALERT_RANGE_Y,
            z + 1.0 + range,
        ];
        for other in cx.entities {
            let helps = other.id != core.base.id
                && other.kind == EntityType::ZombifiedPiglin
                && other.living.is_some_and(|l| l.alive && l.target.is_none())
                && super::super::physics::intersects(other.bounds, area)
                && !allied_to_target(cx, other, &target);
            if helps {
                cx.effects.push(Effect::Notify {
                    target: other.id,
                    notice: tuff_core::world::entity::Notice::Alert {
                        attacker: target.id,
                    },
                });
            }
        }
    }
}

/// ZombifiedPiglin alerts its kin that are not allied to its target.
fn allied_to_target(
    cx: &TickContext,
    other: &tuff_core::world::entity::EntitySummary,
    target: &TargetView,
) -> bool {
    let mine_owner = other.living.and_then(|l| l.owner);
    let mine_root = mine_owner.map(|owner| super::super::target::root_owner(cx, owner));
    let their_root = target
        .owner
        .map(|owner| super::super::target::root_owner(cx, owner));
    if mine_owner == Some(target.uuid)
        || mine_root == Some(target.uuid)
        || target.owner == Some(other.uuid)
        || their_root == Some(other.uuid)
    {
        return true;
    }
    let teams = cx.shared.scoreboard.teams();
    let mine = super::super::target::team_member(cx, mine_root.unwrap_or(other.uuid), None);
    let theirs = super::super::target::team_member(cx, their_root.unwrap_or(target.uuid), None);
    teams.allied(mine, theirs)
}

/// Burning, empty-handed zombie piglins set what they hit alight. This is
/// the Zombie `doHurtTarget` hook the species inherits.
fn zombified_ignite_hook(
    mob: &MobCore,
    _target: &TargetView,
    hit: &mut tuff_core::world::entity::EntityHit,
    cx: &mut TickContext,
) {
    let difficulty = super::super::monster::LocalDifficulty::at(cx, mob.base.position).effective;
    if mob.equipment.main_hand().is_none_or(ItemStack::is_empty)
        && mob.base.on_fire()
        && cx.rng.r#gen::<f32>() < difficulty * 0.3
    {
        hit.ignite = (2 * difficulty as i32) as f32;
    }
}

fn can_hold_item(core: &MobCore, item: Item) -> bool {
    !(core.is_baby()
        && core.base.vehicle.is_some()
        && tuff_datapack::tags::is(tuff_vanilla_data::tag::item::key::EGGS, item))
}

fn can_replace_equipped(
    core: &MobCore,
    new: &ItemStack,
    current: Option<&ItemStack>,
    slot: EquipmentSlot,
) -> bool {
    let Some(current) = current else {
        return true;
    };
    if super::is_armor_slot(slot) {
        return super::compare_armor(core, new, current, slot);
    }
    if slot == EquipmentSlot::Mainhand {
        let new_damage = super::approximate_attribute(core, new, slot, Attribute::AttackDamage);
        let current_damage =
            super::approximate_attribute(core, current, slot, Attribute::AttackDamage);
        return if new_damage != current_damage {
            new_damage > current_damage
        } else {
            super::can_replace_equal_item(new, current)
        };
    }
    false
}

fn is_equippable_in_slot(core: &MobCore, stack: &ItemStack, slot: EquipmentSlot) -> bool {
    match stack.equippable() {
        Some(equippable) => equippable.slot == slot && !stack.restricted_for(core.kind()),
        None => slot == EquipmentSlot::Mainhand,
    }
}

/// The slot Mob.equipItemIfPossible would use, with its armor-to-main-hand
/// fallback, or none when it would not replace what is there.
fn equip_slot(core: &MobCore, stack: &ItemStack) -> Option<EquipmentSlot> {
    let mut slot = stack
        .equippable()
        .map_or(EquipmentSlot::Mainhand, |equippable| equippable.slot);
    if !is_equippable_in_slot(core, stack, slot) {
        return None;
    }
    let mut replace = can_replace_equipped(
        core,
        stack,
        core.equipment.get(slot).filter(|held| !held.is_empty()),
        slot,
    );
    if super::is_armor_slot(slot) && !replace {
        slot = EquipmentSlot::Mainhand;
        replace = core.equipment.get(slot).is_none_or(ItemStack::is_empty);
    }
    replace.then_some(slot)
}

fn equip_slot_for_item(core: &MobCore, item: Item) -> Option<EquipmentSlot> {
    #[expect(clippy::disallowed_methods, reason = "comparing mob equipment")]
    let stack = ItemStack::mint(item, 1, MintReason::Test);
    equip_slot(core, &stack)
}

/// Zombified piglins only go for players they are angry with.
pub(super) fn grudge(mob: &MobCore, player: &NearbyPlayer) -> bool {
    mob.angry_at_player(player.uuid)
}

/// A zombified piglin's default gear: a golden sword or, rarely, spear.
pub(crate) fn arm_zombified(core: &mut MobCore, cx: &mut TickContext) {
    if core.equipment.get(EquipmentSlot::Mainhand).is_some() {
        return;
    }
    let weapon = if cx.rng.gen_range(0..20) == 0 {
        Item::GoldenSpear
    } else {
        Item::GoldenSword
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "item a mob spawns, wears or throws (arm_zombified)"
    )]
    core.equipment.set(
        EquipmentSlot::Mainhand,
        Some(ItemStack::mint(weapon, 1, MintReason::Spawn)),
    );
}

impl Species for ZombifiedPiglin {
    fn create(_rng: &mut rand::rngs::StdRng) -> Self {
        Self::default()
    }

    fn load(&mut self, core: &mut MobCore, nbt: &mut tuff_nbt::Compound) {
        self.zombie.load(core, nbt);
    }

    fn save(&self, core: &MobCore, out: &mut tuff_nbt::Compound) {
        self.zombie.save(core, out);
    }

    fn after_hurt(&mut self, core: &mut MobCore, damage: &Damage, cx: &mut TickContext) {
        let Some((position, target)) =
            super::super::zombie::Zombie::reinforcement_spot(core, damage, cx)
        else {
            return;
        };
        let base = tuff_core::world::entity::EntityBase::new(
            core.kind(),
            cx.shared.next_entity_id(),
            cx.rng.r#gen(),
            position,
            [0.0; 3],
        );
        let mut child = crate::Mob::<ZombifiedPiglin>::new(base, cx.rng);
        child.core.target = Some(target);
        child.species.finalize_spawn(&mut child.core, cx);
        super::super::zombie::Zombie::mark_callee(&mut child.core);
        cx.effects.push(Effect::Spawn(Box::new(child)));
    }

    fn experience(&self, core: &MobCore, rng: &mut rand::rngs::StdRng) -> i32 {
        self.zombie.experience(core, rng)
    }

    fn configure(core: &mut MobCore) {
        core.make_monster();
        core.attack_hook = Some(zombified_ignite_hook);
        core.set_path_malus(tuff_vanilla_data::entity::PathType::Lava, 8.0);
        let mut goals = GoalSelector::default();
        goals.add(
            1,
            HurtByTarget::new(&[]).alerting(&[EntityType::ZombifiedPiglin]),
        );
        goals.add(
            2,
            NearestAttackablePlayer::with_interval(10, true, Some(grudge)),
        );
        goals.add(3, super::super::target::ResetUniversalAnger::new(true));
        goals.add(1, super::super::spear::SpearUse::standard());
        goals.add(2, MeleeAttack::zombie(1.0, false));
        goals.add(4, super::super::zombie::AttackTurtleEgg::new());
        goals.add(7, RandomStroll::water_avoiding(1.0));
        goals.add(8, LookAtPlayer::new(8.0));
        goals.add(8, RandomLookAround::default());
        core.goals = goals;
    }

    fn metadata(&self, core: &MobCore) -> Vec<(u8, MetadataValue)> {
        vec![
            (data::BABY, MetadataValue::Boolean(core.is_baby())),
            (data::BABY + 1, MetadataValue::VarInt(0)),
            (data::BABY + 2, MetadataValue::Boolean(false)),
            (data::BABY + 3, MetadataValue::Boolean(false)),
        ]
    }

    fn sounds(&self, core: &MobCore) -> MobSounds {
        let angry = core.anger.is_some();
        monster::sounds(
            if angry {
                SoundEvent::EntityZombifiedPiglinAngry
            } else {
                SoundEvent::EntityZombifiedPiglinAmbient
            },
            SoundEvent::EntityZombifiedPiglinHurt,
            SoundEvent::EntityZombifiedPiglinDeath,
            Some(SoundEvent::EntityZombieStep),
        )
    }

    fn ai_step(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        self.pick_up_items(core, cx);
    }

    fn custom_ai_step(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        self.track_target(core, cx);
        if core.anger.is_some() {
            if !core.is_baby() {
                core.set_modifier(
                    tuff_vanilla_data::registry::Attribute::MovementSpeed,
                    ATTACKING_MODIFIER,
                    Some((0.05, tuff_vanilla_data::item::ModifierOperation::AddValue)),
                );
            }
            if self.first_anger_sound_in > 0 {
                self.first_anger_sound_in -= 1;
                if self.first_anger_sound_in == 0 {
                    let pitch = core.voice_pitch(cx.rng) * 1.8;
                    core.sound(SoundEvent::EntityZombifiedPiglinAngry, 2.0, pitch, cx);
                }
            }
        } else {
            core.set_modifier(
                tuff_vanilla_data::registry::Attribute::MovementSpeed,
                ATTACKING_MODIFIER,
                None,
            );
        }
        core.update_anger(true, cx);
        if core.target.is_some() {
            if self.next_alert > 0 {
                self.next_alert -= 1;
            } else {
                if let Some(target) = core.target_view(cx)
                    && core.has_line_of_sight(&target, cx)
                {
                    self.alert_others(core, target.id, cx);
                }
                self.next_alert = cx.rng.gen_range(80..=120);
            }
        }
    }

    fn took_item(&mut self, core: &mut MobCore, stack: ItemStack, cx: &mut TookItemContext) {
        self.equip_stack(core, stack, cx);
    }

    /// A zombie's spawn (babies, chicken jockeys, door breakers, leaders)
    /// with a golden sword or, rarely, spear in place of a zombie's gear.
    fn finalize_spawn(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        let difficulty = monster::LocalDifficulty::at(cx, core.base.position);
        let special = difficulty.special_multiplier();
        core.can_pick_up_loot = cx.rng.r#gen::<f32>() < 0.55 * special;
        if cx.rng.r#gen::<f32>() < super::super::zombie::BABY_CHANCE {
            core.set_zombie_baby(true);
            super::super::zombie::ride_chicken(core, cx);
        }
        let can_break = cx.rng.r#gen::<f32>() < special * 0.1;
        self.zombie.set_can_break_doors(core, can_break);
        arm_zombified(core, cx);
        core.populate_spawn_enchantments(difficulty, cx.rng);
        core.wear_halloween_head(cx.rng, super::super::calendar::halloween_now());
        self.zombie.handle_attributes(core, special, true, cx.rng);
    }
}
