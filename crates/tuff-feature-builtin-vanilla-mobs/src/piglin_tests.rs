use super::*;
use crate::target::NearestAttackableEntity;
use rand::SeedableRng;
use tuff_core::world::entity::EntitySummary;

#[tuff_core::watchdog]
#[test]
fn an_angry_zombified_piglin_speeds_up_and_a_calm_one_does_not() {
    use tuff_vanilla_data::registry::Attribute;
    crate::tests::with_context(|core, cx| {
        let mut piglin = ZombifiedPiglin::default();
        piglin.custom_ai_step(core, cx);
        assert_eq!(
            core.modifier_amount(Attribute::MovementSpeed, ATTACKING_MODIFIER),
            None
        );
        core.anger = Some(crate::target::Anger {
            target: 1,
            ticks: 400,
            universal: false,
        });
        piglin.custom_ai_step(core, cx);
        assert_eq!(
            core.modifier_amount(Attribute::MovementSpeed, ATTACKING_MODIFIER),
            Some(0.05)
        );
        core.anger = None;
        piglin.custom_ai_step(core, cx);
        assert_eq!(
            core.modifier_amount(Attribute::MovementSpeed, ATTACKING_MODIFIER),
            None
        );
    });
}

#[tuff_core::watchdog]
#[test]
fn a_new_target_starts_the_alert_and_anger_sound_timers() {
    crate::tests::with_context(|core, cx| {
        let mut piglin = ZombifiedPiglin::default();
        core.target = Some(7);
        piglin.track_target(core, cx);
        assert!((80..=120).contains(&piglin.next_alert));
        assert!(piglin.first_anger_sound_in <= 20);
    });
}

#[tuff_core::watchdog]
#[test]
fn a_brute_zombifies_after_fifteen_seconds_unless_immune() {
    for immune in [false, true] {
        crate::tests::with_context(|core, cx| {
            let mut brute = PiglinBrute {
                immune_to_zombification: immune,
                ..Default::default()
            };
            for _ in 0..=CONVERSION_TICKS {
                brute.tick(core, cx);
            }
            let spawned = cx.effects.iter().any(|e| matches!(e, Effect::Spawn(_)));
            assert_eq!(spawned, !immune);
            assert_eq!(core.discarded, !immune);
        });
    }
}

#[tuff_core::watchdog]
#[test]
fn a_brute_keeps_a_home_and_only_takes_a_golden_axe() {
    crate::tests::with_context(|core, cx| {
        let mut brute = PiglinBrute::default();
        brute.finalize_spawn(core, cx);
        assert!(core.home.is_some());
        core.equipment.set(EquipmentSlot::Mainhand, None);
        let mut take = crate::tests::took_context(cx);
        brute.took_item(
            core,
            ItemStack::mint(Item::GoldIngot, 1, MintReason::Test),
            &mut take,
        );
        assert!(core.equipment.get(EquipmentSlot::Mainhand).is_none());
        brute.took_item(
            core,
            ItemStack::mint(Item::GoldenAxe, 1, MintReason::Test),
            &mut take,
        );
        assert_eq!(
            core.equipment
                .get(EquipmentSlot::Mainhand)
                .map(|s| s.item()),
            Some(Item::GoldenAxe)
        );
    });
}

#[tuff_core::watchdog]
#[test]
fn a_piglin_baby_gets_the_baby_speed_bonus_and_an_adult_does_not() {
    use tuff_vanilla_data::registry::Attribute;
    crate::tests::with_context(|core, _| {
        set_piglin_baby(core, true);
        assert!(core.is_baby());
        assert_eq!(
            core.modifier_amount(Attribute::MovementSpeed, "minecraft:baby"),
            Some(f64::from(0.2_f32))
        );
        set_piglin_baby(core, false);
        assert!(!core.is_baby());
        assert_eq!(
            core.modifier_amount(Attribute::MovementSpeed, "minecraft:baby"),
            None
        );
    });
}

#[tuff_core::watchdog]
#[test]
fn a_zombified_piglin_equips_a_picked_up_item_immediately() {
    crate::tests::with_context(|core, cx| {
        core.base.kind = EntityType::ZombifiedPiglin;
        core.equipment.set(EquipmentSlot::Head, None);
        let mut piglin = ZombifiedPiglin::default();
        let mut take = crate::tests::took_context(cx);
        piglin.took_item(
            core,
            ItemStack::mint(Item::IronHelmet, 1, MintReason::Test),
            &mut take,
        );
        assert_eq!(
            core.equipment.get(EquipmentSlot::Head).map(|s| s.item()),
            Some(Item::IronHelmet)
        );
        assert_eq!(
            core.equipment.drop_chance(EquipmentSlot::Head),
            crate::equipment::PRESERVED_DROP_CHANCE
        );
        assert!(core.persistence_required);

        core.equipment.set(
            EquipmentSlot::Head,
            Some(ItemStack::mint(Item::Stick, 1, MintReason::Test)),
        );
        core.equipment
            .set_drop_chance(EquipmentSlot::Head, crate::equipment::PRESERVED_DROP_CHANCE);
        piglin.took_item(
            core,
            ItemStack::mint(Item::IronHelmet, 1, MintReason::Test),
            &mut take,
        );
        assert_eq!(
            core.equipment.get(EquipmentSlot::Head).map(|s| s.item()),
            Some(Item::IronHelmet)
        );
        assert_eq!(
            core.equipment.drop_chance(EquipmentSlot::Head),
            crate::equipment::PRESERVED_DROP_CHANCE
        );
        assert!(take.effects.iter().any(|effect| matches!(
            effect,
            Effect::DropItem { stack, pickup_delay, .. }
                if stack.item() == Item::Stick
                    && *pickup_delay == tuff_core::world::items::BLOCK_DROP_PICKUP_DELAY
        )));
    });
}

#[tuff_core::watchdog]
#[test]
fn a_zombified_piglin_takes_every_item_it_can_equip_in_reach() {
    let mut helmet = summary(2, EntityType::Item, 0.5, 0, true);
    helmet.item = Some((Item::IronHelmet, 1, true));
    let mut sword = summary(3, EntityType::Item, 0.5, 0, true);
    sword.item = Some((Item::IronSword, 1, true));
    crate::tests::with_entities(&[helmet, sword], |core, cx| {
        core.base.kind = EntityType::ZombifiedPiglin;
        core.can_pick_up_loot = true;
        let mut piglin = ZombifiedPiglin::default();
        piglin.pick_up_items(core, cx);
        let taken: Vec<_> = cx
            .effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::TakeItem { item, count } => Some((*item, *count)),
                _ => None,
            })
            .collect();
        assert_eq!(taken, vec![(2, 1), (3, 1)]);
    });
}

#[tuff_core::watchdog]
#[test]
fn arming_a_zombified_piglin_keeps_a_handed_item() {
    crate::tests::with_context(|core, cx| {
        let fungus = ItemStack::mint(Item::WarpedFungusOnAStick, 1, MintReason::Test);
        core.equipment
            .set(EquipmentSlot::Mainhand, Some(fungus.test_copy()));
        arm_zombified(core, cx);
        assert_eq!(core.equipment.get(EquipmentSlot::Mainhand), Some(&fungus));
        core.equipment.set(EquipmentSlot::Mainhand, None);
        arm_zombified(core, cx);
        assert!(core.equipment.get(EquipmentSlot::Mainhand).is_some());
    });
}

#[tuff_core::watchdog]
#[test]
fn spawned_piglins_may_be_babies_or_carry_a_crossbow_sword_or_spear() {
    let mut babies = 0;
    let mut weapons = std::collections::HashMap::new();
    super::super::tests::with_context(|core, cx| {
        for seed in 0..1000 {
            *cx.rng = rand::rngs::StdRng::seed_from_u64(seed);
            core.equipment = Default::default();
            core.baby = false;
            core.age = None;
            Piglin::default().finalize_spawn(core, cx);
            if core.is_baby() {
                babies += 1;
                assert!(core.equipment.main_hand().is_none());
            } else {
                let weapon = core.equipment.main_hand().unwrap().item();
                *weapons.entry(weapon).or_insert(0) += 1;
            }
        }
    });
    assert!((140..260).contains(&babies), "{babies}");
    let crossbows = weapons[&Item::Crossbow];
    assert!((330..470).contains(&crossbows), "{crossbows}");
    assert!(weapons[&Item::GoldenSword] > weapons[&Item::GoldenSpear]);
}

#[tuff_core::watchdog]
#[test]
fn structure_piglins_skip_the_baby_roll_and_the_spawn_weapon() {
    super::super::tests::with_context(|core, cx| {
        cx.state.get::<crate::spawning::SettingUp>().0 =
            Some(crate::spawning::SpawnReason::Structure);
        for seed in 0..200 {
            *cx.rng = rand::rngs::StdRng::seed_from_u64(seed);
            core.equipment = Default::default();
            core.baby = false;
            core.age = None;
            Piglin::default().finalize_spawn(core, cx);
            assert!(!core.is_baby());
            assert!(core.equipment.main_hand().is_none());
        }
    });
}

#[tuff_core::watchdog]
#[test]
fn pockets_hold_eight_stacks() {
    let mut brain = PiglinBrain::default();
    for _ in 0..8 {
        assert!(
            brain
                .add(ItemStack::mint(Item::GoldNugget, 64, MintReason::Test))
                .is_none()
        );
    }
    assert!(!brain.can_add(Item::Stick));
    assert!(
        brain
            .add(ItemStack::mint(Item::Stick, 1, MintReason::Test))
            .is_some()
    );
}

pub(crate) fn summary(id: i32, kind: EntityType, x: f64, age: i32, alive: bool) -> EntitySummary {
    EntitySummary {
        id,
        uuid: id as u128,
        kind,
        position: [x, 64.0, 0.5],
        velocity: [0.0; 3],
        yaw: 0.0,
        bounds: [x - 0.3, 64.0, 0.2, x + 0.3, 64.9, 0.8],
        living: Some(tuff_core::world::entity::LivingSummary {
            unpushable: false,
            alive,
            target: None,
            age,
            in_love: false,
            panicking: false,
            eye_height: 0.8,
            in_water: false,
            seen_as_enemy: true,
            enemy: false,
            health: 10.0,
            tamed: false,
            owner: None,
            chasing: None,
            knockback_resistance: 0.0,
        }),
        pickable: true,
        item: None,
        vehicle: None,
        carries: false,
        ominous_banner: false,
        blue_sheep: false,
    }
}

#[tuff_core::watchdog]
#[test]
fn babies_run_from_a_wither_skeleton_in_sight_and_adults_do_not() {
    let entities = [summary(2, EntityType::WitherSkeleton, 3.5, 0, true)];
    crate::tests::with_entities(&entities, |core, cx| {
        core.baby = true;
        assert!(AvoidZombified::default().can_use(core, cx));
        core.baby = false;
        assert!(!AvoidZombified::default().can_use(core, cx));
        assert!(!grown_up(core, cx) || visible_nemesis(core, &entities[0], cx));
    });
}

#[tuff_core::watchdog]
#[test]
fn only_adult_piglins_pick_a_wither_skeleton_as_a_target() {
    let entities = [summary(2, EntityType::WitherSkeleton, 3.5, 0, true)];
    crate::tests::with_entities(&entities, |core, cx| {
        let mut goal = NearestAttackableEntity::new(NEMESES, true).when(grown_up);
        core.baby = true;
        assert!(!(0..500).any(|_| goal.can_use(core, cx)));
        core.baby = false;
        assert!((0..500).any(|_| goal.can_use(core, cx)));
    });
}

#[tuff_core::watchdog]
#[test]
fn dance_rolls_match_the_time_seeded_random() {
    assert!((time_seeded_float(0) - 0.730_967_76).abs() < 1e-6);
    assert!((time_seeded_float(42) - 0.727_563_7).abs() < 1e-6);
}

#[tuff_core::watchdog]
#[test]
fn hoglins_outnumber_piglins_counting_itself() {
    let mut entities = vec![
        summary(2, EntityType::Hoglin, 3.5, 0, true),
        summary(3, EntityType::Hoglin, 4.5, -100, true),
    ];
    crate::tests::with_entities(&entities, |core, cx| {
        assert!(!hoglins_outnumber_piglins(core, cx), "babies do not count");
    });
    entities.push(summary(5, EntityType::Hoglin, 6.5, 0, true));
    crate::tests::with_entities(&entities, |core, cx| {
        assert!(hoglins_outnumber_piglins(core, cx));
    });
    entities.push(summary(6, EntityType::PiglinBrute, -3.5, 0, true));
    crate::tests::with_entities(&entities, |core, cx| {
        assert!(!hoglins_outnumber_piglins(core, cx));
    });
}

#[tuff_core::watchdog]
#[test]
fn retreating_drops_the_fight_and_rests_from_hunting() {
    crate::tests::with_context(|core, cx| {
        core.target = Some(9);
        start_retreat(core, 9, cx);
        assert_eq!(core.target, None);
        let (from, until) = core.piglin.retreat.unwrap();
        assert_eq!(from, 9);
        assert!(RETREAT_TICKS.contains(&(until - cx.tick)));
        assert!(core.piglin.next_hunt > cx.tick);
    });
}

#[tuff_core::watchdog]
#[test]
fn a_dead_target_is_celebrated_where_it_fell() {
    let entities = [summary(2, EntityType::Hoglin, 3.5, 0, false)];
    crate::tests::with_entities(&entities, |core, cx| {
        core.target = Some(2);
        celebrate_kills(core, cx);
        assert_eq!(core.target, None);
        let celebration = core.piglin.celebrate.unwrap();
        assert_eq!(celebration.at, [3.5, 64.0, 0.5]);
        assert_eq!(celebration.until, cx.tick + CELEBRATE_TICKS);
        assert_eq!(
            celebration.dancing,
            time_seeded_float(cx.tick) < DANCE_CHANCE
        );
        assert!(core.piglin.next_hunt > cx.tick);
        cx.tick += CELEBRATE_TICKS;
        celebrate_kills(core, cx);
        assert_eq!(core.piglin.celebrate, None);
    });
}

#[tuff_core::watchdog]
#[test]
fn babies_pick_a_baby_hoglin_in_sight_to_ride() {
    let entities = [
        summary(2, EntityType::Hoglin, 6.5, 0, true),
        summary(3, EntityType::Hoglin, 4.5, -100, true),
        summary(4, EntityType::Hoglin, 30.5, -100, true),
    ];
    crate::tests::with_entities(&entities, |core, cx| {
        update_ride(core, cx);
        assert_eq!(core.piglin.ride, None, "adults never ride");
        core.baby = true;
        core.piglin.ride_ticker = 0;
        update_ride(core, cx);
        let (hoglin, until) = core.piglin.ride.unwrap();
        assert_eq!(hoglin, 3);
        assert!(RIDE_TICKS.contains(&(until - cx.tick)));
        assert!(RIDE_START_INTERVAL.contains(&core.piglin.ride_ticker));
    });
}

#[tuff_core::watchdog]
#[test]
fn only_lit_soul_campfires_repel() {
    let campfire = tuff_vanilla_data::Block::SoulCampfire.default_state();
    let lit = campfire.with("lit", "true").unwrap();
    let unlit = campfire.with("lit", "false").unwrap();
    assert!(is_piglin_repellent(lit));
    assert!(!is_piglin_repellent(unlit));
    assert!(is_piglin_repellent(
        tuff_vanilla_data::Block::SoulLantern.default_state()
    ));
    assert!(!is_piglin_repellent(
        tuff_vanilla_data::Block::Lantern.default_state()
    ));
}

#[tuff_core::watchdog]
#[test]
fn a_piglin_gives_up_walking_to_a_loved_item_for_two_hundred_ticks() {
    let mut gold = summary(9, EntityType::Item, 3.5, 0, true);
    gold.item = Some((Item::GoldIngot, 1, true));
    crate::tests::with_entities(&[gold], |core, cx| {
        core.can_pick_up_loot = true;
        let mut seek = SeekItem::default();
        assert!(seek.can_use(core, cx));
        core.piglin.reach_ticks = MAX_REACH_TICKS;
        assert!(seek.can_continue(core, cx));
        core.piglin.reach_ticks += 1;
        assert!(!seek.can_continue(core, cx));
        assert!(!seek.can_use(core, cx));
        cx.tick += REACH_GIVE_UP_DISABLE_TICKS;
        assert!(seek.can_use(core, cx));
    });
}

mod brute_brain {
    use super::*;
    use crate::goal::Goal;
    use crate::goals::{StrollAroundHome, WalkToHome};
    use crate::target::{HurtByTarget, NearestAttackablePlayer};
    use tuff_core::world::entity::{NearbyPlayer, Notice};

    fn player(id: i32, x: f64) -> NearbyPlayer<'static> {
        NearbyPlayer {
            id,
            uuid: id as u128,
            name: "",
            position: [x, 64.0, 0.5],
            eye_height: 1.62,
            yaw: 0.0,
            pitch: 0.0,
            held: [None, None],
            creative: false,
            height: 1.8,
            sneaking: false,
            invisible: false,
            invulnerable: false,
            armor: [None; 4],
            effects: 0,
            movement: [0.0; 3],
            vehicle: None,
            sleeping: None,
            last_hurt_by: None,
            last_hurt_mob: None,
            perchable: false,
            sprinting: false,
            knockback_resistance: 0.0,
        }
    }

    fn brute_hurt_by(
        attacker: EntityType,
        f: impl FnOnce(&mut MobCore, &mut TickContext, &mut HurtByTarget) -> bool,
    ) -> bool {
        let others = [
            summary(2, attacker, 3.5, 0, true),
            summary(3, EntityType::PiglinBrute, 6.5, 0, true),
        ];
        let mut result = false;
        crate::tests::with_entities(&others, |core, cx| {
            core.last_hurt_by_mob = Some((2, cx.tick));
            let mut goal = HurtByTarget::new(BRUTE_ALLIES).alerting(BRUTE_ALLIES);
            result = f(core, cx, &mut goal);
        });
        result
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_brute_hurt_by_a_piglin_or_brute_does_not_target_it() {
        for kind in [EntityType::Piglin, EntityType::PiglinBrute] {
            assert!(!brute_hurt_by(kind, |core, cx, goal| goal.can_use(core, cx)));
        }
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_brute_hurt_by_another_mob_targets_it_and_alerts_nearby_piglins() {
        let alerted = brute_hurt_by(EntityType::Zombie, |core, cx, goal| {
            assert!(goal.can_use(core, cx));
            goal.start(core, cx);
            assert_eq!(core.target, Some(2));
            cx.effects.iter().any(|e| {
                matches!(
                    e,
                    Effect::Notify {
                        target: 3,
                        notice: Notice::Alert { attacker: 2 }
                    }
                )
            })
        });
        assert!(alerted);
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_brute_hurt_by_another_mob_gets_anger_and_alerts_nearby_adults() {
        let others = [
            summary(2, EntityType::Zombie, 3.5, 0, true),
            summary(3, EntityType::PiglinBrute, 6.5, 0, true),
        ];
        crate::tests::with_entities(&others, |core, cx| {
            core.base.kind = EntityType::PiglinBrute;
            let mut brute = PiglinBrute::default();
            let damage = crate::Damage {
                attacker: Some((2, EntityType::Zombie)),
                ..crate::Damage::of(&tuff_vanilla_data::damage_type::MOB_ATTACK)
            };
            brute.after_hurt(core, &damage, cx);
            let anger = core.anger.expect("anger");
            assert_eq!(
                (anger.target, anger.ticks, anger.universal),
                (2, 600, false)
            );
            assert_eq!(core.target, None);
            assert!(cx.effects.iter().any(|e| matches!(
                e,
                Effect::Notify {
                    target: 3,
                    notice: Notice::Alert { attacker: 2 }
                }
            )));
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_brutes_hurt_target_expires_after_600_ticks() {
        let attacker = [summary(2, EntityType::Zombie, 3.5, 0, true)];
        crate::tests::with_entities(&attacker, |core, cx| {
            core.last_hurt_by_mob = Some((2, cx.tick));
            let mut goal = HurtByTarget::new(BRUTE_ALLIES).expiring(BRUTE_ANGER_TICKS);
            goal.start(core, cx);
            assert_eq!(BRUTE_ANGER_TICKS, 600);
            assert_eq!(goal.expires_at, cx.tick + 600);
            assert!(goal.can_continue(core, cx));
            goal.expires_at = cx.tick;
            assert!(!goal.can_continue(core, cx));
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_brute_target_goal_keeps_an_existing_valid_target() {
        let block = |pos: tuff_world_model::BlockPos| {
            Some(if pos.y < 64 {
                tuff_vanilla_data::Block::GrassBlock.default_state()
            } else {
                tuff_vanilla_data::Block::Air.default_state()
            })
        };
        let players = [player(7, 3.5), player(8, 6.5)];
        crate::tests::with_players(&block, &[], &players, |core, cx| {
            PiglinBrute::configure(core);
            core.base.kind = EntityType::PiglinBrute;
            core.refresh_size();
            core.base.position = [0.5, 64.0, 0.5];
            core.target = Some(7);
            let mut goal = PiglinBruteTarget::default();
            assert!(goal.can_use(core, cx));
            goal.start(core, cx);
            assert_eq!(core.target, Some(7));
            assert!(goal.can_continue(core, cx));
            assert_eq!(core.target, Some(7));
            core.target = Some(99);
            assert!(goal.can_use(core, cx));
            goal.start(core, cx);
            assert_eq!(core.target, Some(7));
        });
    }

    #[tuff_core::watchdog]
    #[test]
    fn a_brute_switches_to_the_nearest_valid_target() {
        let block = |pos: tuff_world_model::BlockPos| {
            Some(if pos.y < 64 {
                tuff_vanilla_data::Block::GrassBlock.default_state()
            } else {
                tuff_vanilla_data::Block::Air.default_state()
            })
        };
        let players = [player(7, 3.5), player(8, 6.5)];
        crate::tests::with_players(&block, &[], &players, |core, cx| {
            PiglinBrute::configure(core);
            core.base.position = [0.5, 64.0, 0.5];
            let mut goal = NearestAttackablePlayer::new(true)
                .only_nearest(crate::target::nearest_visible_player);
            core.target = Some(8);
            assert!(!goal.can_continue(core, cx));
            core.target = Some(7);
            assert!(goal.can_continue(core, cx));
        });
    }

    fn at_distance(x: f64, f: impl FnOnce(&mut MobCore, &mut TickContext)) {
        crate::tests::with_context(|core, cx| {
            PiglinBrute::configure(core);
            core.home = Some(crate::Home {
                pos: crate::physics::block_pos([0.5, 64.0, 0.5]),
                radius: BRUTE_HOME_RADIUS,
            });
            core.base.position = [x, 64.0, 0.5];
            f(core, cx);
        });
    }

    fn uses_within<G: Goal>(goal: &mut G, core: &mut MobCore, cx: &mut TickContext) -> bool {
        (0..2000).any(|_| goal.can_use(core, cx))
    }

    #[tuff_core::watchdog]
    #[test]
    fn idle_brute_returns_home_from_far_away() {
        let mut walk = WalkToHome::new(BRUTE_IDLE_SPEED, BRUTE_HOME_CLOSE, 100.0);
        at_distance(10.5, |core, cx| {
            assert!(uses_within(&mut walk, core, cx));
        });
        at_distance(2.0, |core, cx| assert!(!uses_within(&mut walk, core, cx)));
        at_distance(150.5, |core, cx| assert!(!uses_within(&mut walk, core, cx)));
    }

    #[tuff_core::watchdog]
    #[test]
    fn idle_brute_strolls_within_five_of_home() {
        let mut stroll = StrollAroundHome::new(BRUTE_IDLE_SPEED, BRUTE_HOME_STROLL);
        at_distance(1.5, |core, cx| {
            assert!(uses_within(&mut stroll, core, cx));
        });
        at_distance(9.5, |core, cx| assert!(!uses_within(&mut stroll, core, cx)));
    }
}
