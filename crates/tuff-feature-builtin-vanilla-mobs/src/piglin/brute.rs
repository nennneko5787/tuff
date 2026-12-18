use super::*;

pub(crate) const BRUTE_IMMUNE_TO_ZOMBIFICATION: u8 = data::MOB_FLAGS + 1;
pub(crate) const BRUTE_HOME_RADIUS: i32 = 100;
pub(crate) const BRUTE_ALLIES: &[EntityType] = &[EntityType::Piglin, EntityType::PiglinBrute];
pub(crate) const BRUTE_ANGER_TICKS: u64 = 600;
pub(crate) const BRUTE_IDLE_SPEED: f64 = 0.6;
pub(crate) const BRUTE_HOME_CLOSE: f64 = 2.0;
pub(crate) const BRUTE_HOME_STROLL: f64 = 5.0;

fn brute_find_target(mob: &MobCore, cx: &TickContext) -> Option<i32> {
    if let Some(anger) = mob.anger
        && let Some(target) = target_view_by_uuid(cx, anger.target)
        && attackable_ignoring_los(mob, &target, cx)
    {
        return Some(target.id);
    }
    if let Some(id) = nearest_visible_attackable_player(mob, cx) {
        return Some(id);
    }
    nearest_visible_nemesis(mob, cx)
}

/// StartAttacking/StopAttackingIfTargetInvalid for a brute: ANGRY_AT
/// ignoring sight, then the nearest visible attackable player, then the
/// nearest visible nemesis.
#[derive(Debug, Default)]
pub(crate) struct PiglinBruteTarget {
    found: Option<i32>,
}

fn brute_target_keepable(mob: &MobCore, current: i32, cx: &TickContext) -> bool {
    if mob
        .navigation
        .cant_reach_since
        .is_some_and(|since| cx.tick.saturating_sub(since) > 200)
    {
        return false;
    }
    brute_find_target(mob, cx) == Some(current)
        && super::super::target::view(cx, current)
            .is_some_and(|target| mob.can_attack(&target, cx) && !mob.allied_to(&target, cx))
}

impl Goal for PiglinBruteTarget {
    fn flags(&self) -> Flags {
        Flags::TARGET
    }

    fn can_use(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        if let Some(current) = mob.target {
            if brute_target_keepable(mob, current, cx) {
                self.found = Some(current);
                return true;
            }
            mob.target = None;
        }
        self.found = brute_find_target(mob, cx);
        let usable = self
            .found
            .and_then(|id| super::super::target::view(cx, id))
            .is_some_and(|target| mob.can_attack(&target, cx) && !mob.allied_to(&target, cx));
        if !usable {
            self.found = None;
        }
        usable
    }

    fn can_continue(&mut self, mob: &mut MobCore, cx: &mut TickContext) -> bool {
        let Some(current) = mob.target else {
            return false;
        };
        if brute_target_keepable(mob, current, cx) {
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

/// Piglin brutes: always hostile to players (gold does not deter them),
/// never barter, only pick up golden axes, keep to the spot they spawned
/// at, and zombify in the overworld like piglins unless immune.
#[derive(Debug, Default)]
pub struct PiglinBrute {
    pub(super) immune_to_zombification: bool,
    pub(super) time_in_overworld: i32,
    was_fighting: bool,
}

impl PiglinBrute {
    fn take_axe(&self, core: &mut MobCore, cx: &mut TickContext) {
        if !core.can_pick_up_loot
            || core.equipment.get(EquipmentSlot::Mainhand).is_some()
            || !cx.shared.game_rules.borrow().bool("mob_griefing")
        {
            return;
        }
        let reach = crate::physics::inflate(core.bounds(), [1.0, 0.0, 1.0]);
        let Some(id) = cx.entities.iter().find_map(|e| {
            let (item, count, takeable) = e.item?;
            (takeable
                && count > 0
                && item == Item::GoldenAxe
                && crate::physics::intersects(e.bounds, reach))
            .then_some(e.id)
        }) else {
            return;
        };
        cx.effects.push(Effect::TakeItem { item: id, count: 1 });
    }
}

impl Species for PiglinBrute {
    fn create(_rng: &mut rand::rngs::StdRng) -> Self {
        Self::default()
    }

    fn configure(core: &mut MobCore) {
        core.make_monster();
        core.xp_reward = 20;
        core.can_pick_up_loot = true;
        core.navigation.can_open_doors = true;
        core.set_attribute_base(Attribute::FollowRange, 12.0);
        core.set_path_malus(tuff_vanilla_data::entity::PathType::FireInNeighbor, 16.0);
        core.set_path_malus(tuff_vanilla_data::entity::PathType::Fire, -1.0);
        let mut goals = GoalSelector::default();
        goals.add(2, PiglinBruteTarget::default());
        goals.add(3, crate::door::OpenDoor::new(true));
        goals.add(3, MeleeAttack::new(1.0, false));
        goals.add(7, InteractWithPiglin::new(BRUTE_ALLIES));
        goals.add(7, RandomStroll::water_avoiding(BRUTE_IDLE_SPEED));
        goals.add(
            7,
            crate::goals::WalkToHome::new(
                BRUTE_IDLE_SPEED,
                BRUTE_HOME_CLOSE,
                f64::from(BRUTE_HOME_RADIUS),
            ),
        );
        goals.add(
            7,
            crate::goals::StrollAroundHome::new(BRUTE_IDLE_SPEED, BRUTE_HOME_STROLL),
        );
        goals.add(8, LookAtPlayer::with_probability(8.0, 0.02));
        goals.add(8, LookAtMob::with_probability(8.0, 0.02));
        goals.add(8, LookAtPlayer::with_probability(4.0, 1.0));
        core.goals = goals;
    }

    fn load(&mut self, _core: &mut MobCore, nbt: &mut tuff_nbt::Compound) {
        use tuff_core::world::entity::{take_bool, take_number};
        self.immune_to_zombification = take_bool(nbt, "IsImmuneToZombification").unwrap_or(false);
        self.time_in_overworld = take_number(nbt, "TimeInOverworld").map_or(0, |v| v as i32);
    }

    fn save(&self, _core: &MobCore, out: &mut tuff_nbt::Compound) {
        out.insert("IsImmuneToZombification", self.immune_to_zombification);
        out.insert("TimeInOverworld", self.time_in_overworld);
    }

    fn metadata(&self, _core: &MobCore) -> Vec<(u8, MetadataValue)> {
        vec![(
            BRUTE_IMMUNE_TO_ZOMBIFICATION,
            MetadataValue::Boolean(self.immune_to_zombification),
        )]
    }

    fn tick(&mut self, core: &mut MobCore, cx: &mut TickContext) {
        tick_zombification(
            core,
            self.immune_to_zombification,
            &mut self.time_in_overworld,
            cx,
        );
    }

    fn ai_step(&mut self, core: &mut MobCore, cx: &mut TickContext) {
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
        self.take_axe(core, cx);
        let fighting = core.target.is_some();
        let entered = fighting && !self.was_fighting;
        self.was_fighting = fighting;
        if fighting && (entered || cx.rng.r#gen::<f32>() < 0.0125) {
            let pitch = core.voice_pitch(cx.rng);
            core.sound(SoundEvent::EntityPiglinBruteAngry, 1.0, pitch, cx);
        }
        core.set_aggressive(fighting);
    }

    fn after_hurt(&mut self, core: &mut MobCore, damage: &Damage, cx: &mut TickContext) {
        let Some((attacker, attacker_kind)) = damage.attacker else {
            return;
        };
        if matches!(attacker_kind, EntityType::Piglin | EntityType::PiglinBrute) {
            return;
        }
        let Some(target) = super::super::target::view(cx, attacker) else {
            return;
        };
        if !attackable_ignoring_los(core, &target, cx) {
            return;
        }
        if other_target_much_further_piglin(core, attacker, 4.0, cx) {
            return;
        }
        let universal = cx.shared.game_rules.borrow().bool("universal_anger");
        if target.is_player() && universal {
            let chosen = nearest_visible_attackable_player(core, cx)
                .and_then(|id| super::super::target::view(cx, id))
                .unwrap_or(target);
            set_anger_target(core, &chosen, cx);
            broadcast_universal_anger(core, cx);
            return;
        }
        set_anger_target(core, &target, cx);
        broadcast_anger_target(core, attacker, attacker_kind, cx);
    }

    fn took_item(&mut self, core: &mut MobCore, stack: ItemStack, _cx: &mut TookItemContext) {
        if stack.item() == Item::GoldenAxe && core.equipment.get(EquipmentSlot::Mainhand).is_none()
        {
            core.equipment.set(EquipmentSlot::Mainhand, Some(stack));
            core.equipment.set_drop_chance(
                EquipmentSlot::Mainhand,
                crate::equipment::PRESERVED_DROP_CHANCE,
            );
            core.persistence_required = true;
        } else {
            stack.burn(tuff_item::item::BurnReason::Discarded);
        }
    }

    fn sounds(&self, core: &MobCore) -> MobSounds {
        let mut sounds = monster::sounds(
            SoundEvent::EntityPiglinBruteAmbient,
            SoundEvent::EntityPiglinBruteHurt,
            SoundEvent::EntityPiglinBruteDeath,
            Some(SoundEvent::EntityPiglinBruteStep),
        );
        if core.target.is_some() {
            sounds.ambient = None;
        }
        sounds
    }

    fn finalize_spawn(&mut self, core: &mut MobCore, _cx: &mut TickContext) {
        core.home = Some(crate::Home {
            pos: crate::physics::block_pos(core.base.position),
            radius: BRUTE_HOME_RADIUS,
        });
        #[expect(clippy::disallowed_methods, reason = "mob equipment")]
        core.equipment.set(
            EquipmentSlot::Mainhand,
            Some(ItemStack::mint(Item::GoldenAxe, 1, MintReason::Spawn)),
        );
    }
}
