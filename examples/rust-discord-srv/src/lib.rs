// SPDX-License-Identifier: MIT
//! A DiscordSRV-style bridge for tuff: joins, leaves and deaths go to a
//! Discord webhook as embeds (deaths in Japanese), and chat is relayed.
//!
//! This is not the Bukkit DiscordSRV plugin; it is a tuff-native plugin that
//! reimplements the core bridge on the WebAssembly plugin ABI. Set the
//! `plugins.discord-srv.webhook` setting to a Discord webhook URL and grant
//! the `cap.http` capability for `discord.com/api/webhooks/`.

#![deny(deprecated)]

use std::collections::{HashMap, VecDeque};

use tuff_plugin_sdk::combat;
use tuff_plugin_sdk::net::{self, Request, json_string};
use tuff_plugin_sdk::prelude::*;
use tuff_plugin_sdk::types::DamageVictim;

static WEBHOOK: Setting<String> = Setting::new(
    "webhook",
    "",
    "Discord webhook URL that joins, leaves, deaths and chat are posted to",
)
.secret();

const QUEUE_LIMIT: usize = 64;
const MAX_ATTEMPTS: u32 = 3;
const DEFAULT_RETRY_TICKS: u64 = 100;
const MAX_RETRY_TICKS: u64 = 20 * 60;

const COLOR_JOIN: u32 = 0x57F287;
const COLOR_LEAVE: u32 = 0x747F8D;
const COLOR_DEATH: u32 = 0xED4245;
const COLOR_CHAT: u32 = 0x5865F2;

/// A player as the bridge tracks them, like a Bukkit `Player`: the SDK
/// player value plus what the bridge learned (online state, last attacker).
/// `tell` / `give` wrap the SDK's `PlayerExt` methods.
#[derive(Clone, Debug)]
struct TrackedPlayer {
    player: Player,
    online: bool,
    /// The last attacker's uuid, from the damage filter.
    last_attacker: Option<(u64, u64)>,
}

#[allow(dead_code)]
impl TrackedPlayer {
    fn uuid(&self) -> (u64, u64) {
        key(&self.player.uuid)
    }

    fn name(&self) -> &str {
        &self.player.name
    }

    fn is_online(&self) -> bool {
        self.online
    }

    fn last_attacker(&self) -> Option<(u64, u64)> {
        self.last_attacker
    }

    /// Messages the player (like Bukkit's `Player#sendMessage`).
    fn tell(&self, text: impl AsRef<str>) -> Result<(), String> {
        self.player.tell(text).map_err(|e| e.to_string())
    }

    /// Gives items to the player (like Bukkit's `Player#give`).
    fn give(&self, item: &str, count: u32) -> Result<(), String> {
        self.player.give(item, count).map_err(|e| e.to_string())
    }
}

#[derive(Default)]
struct Bridge {
    queue: VecDeque<String>,
    sending: bool,
    /// Known players by uuid.
    players: HashMap<(u64, u64), TrackedPlayer>,
}

fn key(uuid: &Uuid) -> (u64, u64) {
    (uuid.high, uuid.low)
}

plugin_state!(BRIDGE: Bridge = Bridge::default());

fn bridge<R>(f: impl FnOnce(&mut Bridge) -> R) -> R {
    BRIDGE.with(f)
}

/// Discord renders markdown and mentions; neutralize what a player can type.
fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '[' | ']' | '(' | ')' => {
                out.push('\\');
                out.push(c);
            }
            '@' => out.push_str("@\u{200b}"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.chars().take(1500).collect()
}

/// A webhook body carrying a single embed.
fn embed(color: u32, title: &str, description: &str) -> String {
    format!(
        "{{\"embeds\":[{{\"title\":{},\"description\":{},\"color\":{}}}],\"allowed_mentions\":{{\"parse\":[]}}}}",
        json_string(title),
        json_string(description),
        color
    )
}

/// Japanese cause for a vanilla damage type (`minecraft:...`).
fn cause(damage_type: &str) -> &'static str {
    match damage_type {
        "minecraft:fall" => "落下",
        "minecraft:falling_block" | "minecraft:falling_stalactite" => "落下したブロック",
        "minecraft:explosion" | "minecraft:explosion.player" => "爆発",
        "minecraft:fire" | "minecraft:in_fire" | "minecraft:hot_floor" => "火",
        "minecraft:lava" => "溶岩",
        "minecraft:drowning" => "溺死",
        "minecraft:cramming" => "窒息",
        "minecraft:starve" => "飢餓",
        "minecraft:cactus" => "サボテン",
        "minecraft:lightning_bolt" => "雷",
        "minecraft:trident" => "トライデント",
        "minecraft:mob_attack" | "minecraft:mob_attack_no_aggro" => "モブの攻撃",
        "minecraft:player_attack" => "プレイヤーの攻撃",
        "minecraft:arrow" | "minecraft:spectral_arrow" => "矢",
        "minecraft:spit" => " spit",
        "minecraft:sonic_boom" => "ソニックブーム",
        "minecraft:dragon_breath" => "ドラゴンブレス",
        "minecraft:fly_into_wall" => "壁への衝突",
        "minecraft:freeze" => "凍結",
        "minecraft:stalagmite" => "鍾乳石",
        "minecraft:out_of_world" | "minecraft:generic_kill" => "奈落",
        "minecraft:indirect_magic" | "minecraft:magic" => "魔法",
        "minecraft:wither" | "minecraft:wither_skull" => "ウィザー",
        "minecraft:bad_respawn_point" => "リスポーン地点の欠如",
        _ => "不明",
    }
}

fn retry_ticks(response: &net::Response) -> u64 {
    let seconds = response
        .header("retry-after")
        .and_then(|v| v.trim().parse::<f64>().ok());
    match seconds {
        Some(s) if s.is_finite() && s >= 0.0 => {
            ((s * 20.0).ceil() as u64).clamp(1, MAX_RETRY_TICKS)
        }
        _ => DEFAULT_RETRY_TICKS,
    }
}

async fn deliver(url: &str, body: &str) -> Result<(), String> {
    for _ in 0..MAX_ATTEMPTS {
        let response = Request::new("POST", url)
            .json(body.to_owned())
            .timeout_ms(10_000)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        match response.status {
            200..=299 => return Ok(()),
            429 => sleep(retry_ticks(&response)).await,
            status => return Err(format!("discord answered {status}")),
        }
    }
    Err("rate limited".to_owned())
}

async fn drain() {
    loop {
        let url = WEBHOOK.get();
        let next = bridge(|b| match b.queue.pop_front() {
            Some(body) if !url.is_empty() => Some((body, url)),
            _ => {
                b.queue.clear();
                b.sending = false;
                None
            }
        });
        let Some((body, url)) = next else { return };
        if let Err(reason) = deliver(&url, &body).await {
            log(Level::Warn, &format!("discord-srv delivery failed: {reason}"));
        }
    }
}

fn enqueue(body: String) {
    let start = bridge(|b| {
        if WEBHOOK.get().is_empty() || b.queue.len() >= QUEUE_LIMIT {
            return false;
        }
        b.queue.push_back(body);
        !std::mem::replace(&mut b.sending, true)
    });
    if start {
        spawn(drain());
    }
}

struct DiscordSrv;

impl Plugin for DiscordSrv {
    fn register() -> Result<(), String> {
        WEBHOOK.declare()?;
        // Match every hit on players (scale 1.0 leaves damage unchanged) so
        // the `damage-filtered` event reports the attacker, which the death
        // event itself does not carry.
        combat::damage().scale(1.0)?;

        on::<ev::Join>(|player| {
            bridge(|b| {
                b.players.insert(
                    key(&player.uuid),
                    TrackedPlayer {
                        player: player.clone(),
                        online: true,
                        last_attacker: None,
                    },
                );
            });
            enqueue(embed(
                COLOR_JOIN,
                "参加",
                &format!("{} がサーバーに参加しました", sanitize(&player.name)),
            ));
        })?;

        on::<ev::Leave>(|player| {
            bridge(|b| {
                if let Some(p) = b.players.get_mut(&key(&player.uuid)) {
                    p.online = false;
                }
            });
            enqueue(embed(
                COLOR_LEAVE,
                "退出",
                &format!("{} がサーバーから退出しました", sanitize(&player.name)),
            ));
        })?;

        on::<ev::Chat>(|chat| {
            bridge(|b| {
                b.players
                    .entry(key(&chat.player.uuid))
                    .and_modify(|p| {
                        p.player = chat.player.clone();
                        p.online = true;
                    })
                    .or_insert_with(|| TrackedPlayer {
                        player: chat.player.clone(),
                        online: true,
                        last_attacker: None,
                    });
            });
            enqueue(embed(
                COLOR_CHAT,
                &sanitize(&chat.player.name),
                &sanitize(&chat.message),
            ));
        })?;

        on::<ev::DamageFiltered>(|hit| {
            let DamageVictim::Player(victim) = &hit.victim else {
                return;
            };
            let Some(attacker) = &hit.attacker else {
                return;
            };
            let attacker = key(attacker);
            bridge(|b| {
                b.players
                    .entry(key(&victim.uuid))
                    .and_modify(|p| p.last_attacker = Some(attacker))
                    .or_insert_with(|| TrackedPlayer {
                        player: victim.clone(),
                        online: true,
                        last_attacker: Some(attacker),
                    });
            });
        })?;

        on::<ev::PlayerDeath>(|death| {
            let name = sanitize(&death.player.name);
            let coords = format!(
                "{:.1}, {:.1}, {:.1}",
                death.pos.x, death.pos.y, death.pos.z
            );
            // A player killer's name is known from the tracked player; a mob
            // killer is not in the event, so fall back to the cause.
            let killer = bridge(|b| {
                b.players
                    .get(&key(&death.player.uuid))
                    .and_then(|p| p.last_attacker)
                    .and_then(|attacker| b.players.get(&attacker).map(|p| p.player.name.clone()))
            });
            let description = match killer {
                Some(killer) => format!(
                    "{} が {} に殺害された\n{}",
                    name,
                    sanitize(&killer),
                    coords
                ),
                None => format!(
                    "{} が{}で死亡しました\n{}",
                    name,
                    cause(&death.damage_type),
                    coords
                ),
            };
            enqueue(embed(COLOR_DEATH, "死亡", &description));
        })?;

        Ok(())
    }

    fn enable() {
        if WEBHOOK.get().is_empty() {
            log(
                Level::Warn,
                "set plugins.discord-srv.webhook to the Discord webhook URL",
            );
        }
    }

    fn disable() {
        bridge(|b| *b = Bridge::default());
    }
}

plugin!(DiscordSrv {
    id: "discord-srv",
    version: "1.0.0",
    description: "Bridges joins, leaves, deaths (Japanese embeds) and chat to a Discord webhook",
    caps: [
        http("discord.com/api/webhooks/", "Posts joins, leaves, deaths and chat to your Discord webhook"),
    ],
    requests: [
        "cap.player-write = all -- reads the last attacker (damage filter) for death messages",
    ],
});