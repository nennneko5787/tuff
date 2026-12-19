// SPDX-License-Identifier: MIT
//! A DiscordSRV-style bridge for tuff, driven by a Discord bot token.
//!
//! On enable it resolves (or creates) a webhook in the configured channel and
//! posts joins, leaves, deaths, advancements and chat there. It also opens
//! the Discord gateway and relays incoming messages back to Minecraft chat.
//!
//! This is not the Bukkit DiscordSRV plugin; it is a tuff-native plugin that
//! reimplements the bridge on the WebAssembly plugin ABI.
//!
//! Setup:
//!   plugins.discord-srv.bot-token  = a bot token with the MESSAGE CONTENT intent
//!   plugins.discord-srv.channel-id = the channel to bridge
//! and grant `cap.http` for `discord.com/api/` and `api.geysermc.org/v2/skin/`
//! and `cap.websocket` for `gateway.discord.gg`.

#![deny(deprecated)]

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use serde_json::{Value, json};
use tuff_discord_api::webhook;
use tuff_plugin_sdk::combat;
use tuff_plugin_sdk::net::{self, Request, json_string};
use tuff_plugin_sdk::prelude::*;
use tuff_plugin_sdk::sockets::ws;
use tuff_plugin_sdk::types::DamageVictim;

static BOT_TOKEN: Setting<String> = Setting::new(
    "bot-token",
    "",
    "Discord bot token (enables the bridge and the Discord -> Minecraft relay)",
)
.secret();
static CHANNEL_ID: Setting<String> =
    Setting::new("channel-id", "", "Discord channel id to bridge to and from");

const QUEUE_LIMIT: usize = 64;
const MAX_ATTEMPTS: u32 = 3;
const DEFAULT_RETRY_TICKS: u64 = 100;
const MAX_RETRY_TICKS: u64 = 20 * 60;
const GEYSER_SKIN_API: &str = "https://api.geysermc.org/v2/skin";

// Gateway intents: GUILDS | GUILD_MESSAGES | MESSAGE_CONTENT.
const INTENTS: u64 = (1 << 0) | (1 << 9) | (1 << 15);

/// A player as the bridge tracks them, like a Bukkit `Player`: the SDK
/// player value plus what the bridge learned (online state, last attacker).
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
    /// Resolved webhook URL (empty until the bot has set it up).
    webhook: String,
    /// The bot's own user id, so its messages are not relayed back.
    bot_id: String,
    /// Known players by uuid.
    players: HashMap<(u64, u64), TrackedPlayer>,
    /// Resolved avatar URLs by uuid.
    avatars: HashMap<(u64, u64), String>,
    /// Cache-busting counter for the Geyser skin API.
    avatar_serial: u64,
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
            '\\' | '*' | '~' | '`' | '|' | '>' | '[' | ']' | '(' | ')' => {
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

const COLOR_JOIN: u32 = 0x57F287;
const COLOR_LEAVE: u32 = 0x747F8D;
const COLOR_DEATH: u32 = 0xED4245;
const COLOR_ADVANCEMENT: u32 = 0xF1C40F;

/// The Bedrock xuid of an unlinked Floodgate player, whose UUID has its top
/// 64 bits zero and the xuid in the low half (`Utils.getJavaUuid`).
fn floodgate_xuid(uuid: &Uuid) -> Option<u64> {
    (uuid.high == 0 && uuid.low != 0).then_some(uuid.low)
}

/// Resolves the converted skin texture id for a Bedrock player from the
/// Geyser global API, so MCHeads can render their actual skin face (MCHeads
/// cannot look up a synthetic Floodgate UUID).
async fn fetch_floodgate_texture(xuid: u64) -> Option<String> {
    let nonce = bridge(|b| {
        b.avatar_serial = b.avatar_serial.wrapping_add(1);
        b.avatar_serial
    });
    let response = Request::new(
        "GET",
        &format!("{GEYSER_SKIN_API}/{xuid}?cachebust={nonce}"),
    )
    .header(
        "user-agent",
        "tuff-discord-srv (https://github.com/nennneko5787/tuff)",
    )
    .timeout_ms(2_500)
    .send()
    .await
    .ok()?;
    if !response.ok() {
        return None;
    }
    let json: Value = serde_json::from_str(&response.text()).ok()?;
    let texture = json.get("texture_id")?.as_str()?;
    (!texture.is_empty() && texture.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| texture.to_owned())
}

/// A player's face avatar, used as the embed author's icon and webhook
/// avatar. Java players use their UUID directly; Bedrock/Floodgate players
/// resolve their skin texture through the Geyser global API and render that
/// on MCHeads (a Floodgate UUID alone only gets the default face).
async fn avatar(uuid: &Uuid) -> String {
    let key = key(uuid);
    if let Some(icon) = bridge(|b| b.avatars.get(&key).cloned()) {
        return icon;
    }
    if let Some(xuid) = floodgate_xuid(uuid) {
        if let Some(texture) = fetch_floodgate_texture(xuid).await {
            let icon = format!("https://mc-heads.net/avatar/{texture}/128");
            bridge(|b| {
                b.avatars.insert(key, icon.clone());
            });
            return icon;
        }
        // No stored skin yet (first join while Geyser uploads it) or the API
        // was unreachable: use the UUID fallback now and try again next time.
        return format!("https://mc-heads.net/avatar/{uuid}/128");
    }
    let icon = format!("https://mc-heads.net/avatar/{uuid}/128");
    bridge(|b| {
        b.avatars.insert(key, icon.clone());
    });
    icon
}

/// A webhook body carrying a single embed whose author is the message: the
/// join/leave/death/advancement text in `author.name` and the player's face in
/// `author.icon_url`. The webhook's own `username` and `avatar_url` are also
/// the target player's, so every log is posted as that player.
fn author_embed(color: u32, username: &str, icon: &str, message: &str) -> String {
    format!(
        "{{\"username\":{},\"avatar_url\":{},\"embeds\":[{{\"color\":{},\"author\":{{\"name\":{},\"icon_url\":{}}}}}],\"allowed_mentions\":{{\"parse\":[]}}}}",
        json_string(username),
        json_string(icon),
        color,
        json_string(message),
        json_string(icon)
    )
}

/// A plain webhook message: the player as the webhook `username`/`avatar_url`
/// and the text as `content` (DiscordSRV's chat style, no embed).
fn webhook_message(username: &str, avatar: &str, content: &str) -> String {
    format!(
        "{{\"username\":{},\"avatar_url\":{},\"content\":{},\"allowed_mentions\":{{\"parse\":[]}}}}",
        json_string(username),
        json_string(avatar),
        json_string(content)
    )
}

const COLOR_NOTIFICATION: u32 = 0x5865F2;

/// A webhook embed posted by another plugin through the notification
/// interface: a title, description and optional RGB color. Posted as the
/// webhook itself rather than a player.
fn notification_embed(title: &str, message: &str, color: Option<u32>) -> String {
    let color = color.unwrap_or(COLOR_NOTIFICATION) & 0x00ff_ffff;
    format!(
        "{{\"embeds\":[{{\"title\":{},\"description\":{},\"color\":{},\"author\":{{\"name\":\"tuff\"}}}}],\"allowed_mentions\":{{\"parse\":[]}}}}",
        json_string(&sanitize(title)),
        json_string(&sanitize(message)),
        color
    )
}

struct Webhooks;

impl webhook::Serve for Webhooks {
    fn embed(&mut self, _from: &str, title: String, message: String, color: Option<u32>) {
        enqueue(notification_embed(&title, &message, color));
    }
}

/// English cause for a vanilla damage type (`minecraft:...`), matching the
/// vanilla death message wording DiscordSRV uses.
fn cause(damage_type: &str) -> &'static str {
    match damage_type {
        "minecraft:fall" => "hit the ground too hard",
        "minecraft:falling_block" | "minecraft:falling_stalactite" => {
            "was crushed by a falling block"
        }
        "minecraft:explosion" | "minecraft:explosion.player" => "blew up",
        "minecraft:fire" | "minecraft:in_fire" | "minecraft:hot_floor" => "went up in flames",
        "minecraft:lava" => "tried to swim in lava",
        "minecraft:drowning" => "drowned",
        "minecraft:cramming" => "was squished too much",
        "minecraft:starve" => "starved to death",
        "minecraft:cactus" => "was pricked to death",
        "minecraft:lightning_bolt" => "was struck by lightning",
        "minecraft:trident" => "was impaled by a trident",
        "minecraft:mob_attack" | "minecraft:mob_attack_no_aggro" => "was slain by a mob",
        "minecraft:player_attack" => "was slain by a player",
        "minecraft:arrow" | "minecraft:spectral_arrow" => "was shot by a skeleton",
        "minecraft:spit" => "was spat at",
        "minecraft:sonic_boom" => "was blown up by a sonic boom",
        "minecraft:dragon_breath" => "was roasted in dragon breath",
        "minecraft:fly_into_wall" => "experienced kinetic energy",
        "minecraft:freeze" => "froze to death",
        "minecraft:stalagmite" => "was killed by a stalagmite",
        "minecraft:out_of_world" | "minecraft:generic_kill" => "fell out of the world",
        "minecraft:indirect_magic" | "minecraft:magic" => "was killed by magic",
        "minecraft:wither" | "minecraft:wither_skull" => "was withered",
        "minecraft:bad_respawn_point" => "was killed by a bad respawn point",
        _ => "died",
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
        let next = bridge(|b| match b.queue.pop_front() {
            Some(body) if !b.webhook.is_empty() => Some((body, b.webhook.clone())),
            _ => {
                b.queue.clear();
                b.sending = false;
                None
            }
        });
        let Some((body, url)) = next else { return };
        if let Err(reason) = deliver(&url, &body).await {
            log(
                Level::Warn,
                &format!("discord-srv delivery failed: {reason}"),
            );
        }
    }
}

fn enqueue(body: String) {
    let start = bridge(|b| {
        if b.webhook.is_empty() || b.queue.len() >= QUEUE_LIMIT {
            return false;
        }
        b.queue.push_back(body);
        !std::mem::replace(&mut b.sending, true)
    });
    if start {
        spawn(drain());
    }
}

/// One authenticated REST call to the Discord API; the JSON body is returned.
async fn rest(
    token: &str,
    method: &str,
    path: &str,
    body: Option<String>,
) -> Result<Value, String> {
    let mut request = Request::new(method, &format!("https://discord.com/api/{path}"))
        .header("authorization", format!("Bot {token}"))
        .header(
            "user-agent",
            "tuff-discord-srv (https://github.com/nennneko5787/tuff)",
        );
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request
        .timeout_ms(10_000)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.ok() {
        return Err(format!(
            "discord {method} {path} answered {}",
            response.status
        ));
    }
    serde_json::from_str(&response.text()).map_err(|e| format!("bad json from {path}: {e}"))
}

/// Finds the bot's webhook in `channel_id`, creating one if there is none.
/// Returns the webhook URL and the bot's own user id.
async fn resolve_webhook(token: &str, channel_id: &str) -> Result<(String, String), String> {
    let me = rest(token, "GET", "users/@me", None).await?;
    let bot_id = me["id"].as_str().unwrap_or_default().to_owned();
    let hooks = rest(
        token,
        "GET",
        &format!("channels/{channel_id}/webhooks"),
        None,
    )
    .await?;
    for hook in hooks.as_array().into_iter().flatten() {
        if hook["user"]["id"].as_str() == Some(bot_id.as_str()) {
            if let Some(url) = hook["url"].as_str() {
                return Ok((url.to_owned(), bot_id));
            }
        }
    }
    let created = rest(
        token,
        "POST",
        &format!("channels/{channel_id}/webhooks"),
        Some(r#"{"name":"tuff"}"#.to_owned()),
    )
    .await?;
    let url = created["url"]
        .as_str()
        .ok_or_else(|| "discord did not return a webhook url".to_owned())?;
    Ok((url.to_owned(), bot_id))
}

/// Relays a Discord message to Minecraft chat, skipping the bot itself.
fn relay(data: &Value, bot_id: &str) {
    // Only relay the configured channel, not every channel the bot can see.
    let channel = CHANNEL_ID.get();
    if !channel.is_empty() && data["channel_id"].as_str() != Some(channel.as_str()) {
        return;
    }
    let author = &data["author"];
    if author["id"].as_str() == Some(bot_id) {
        return;
    }
    if author["bot"].as_bool().unwrap_or(false) || data["webhook_id"].is_string() {
        return;
    }
    let content = data["content"].as_str().unwrap_or_default();
    if content.trim().is_empty() {
        return;
    }
    let name = author["username"].as_str().unwrap_or("?");
    broadcast(&format!("[Discord] {name}: {}", sanitize(content)));
}

/// Connects to the gateway and relays messages until the socket closes.
async fn gateway_loop(token: &str, bot_id: &str) -> Result<(), String> {
    let info = rest(token, "GET", "gateway/bot", None).await?;
    let base = info["url"]
        .as_str()
        .ok_or_else(|| "no gateway url".to_owned())?;
    let url = format!("{base}/?v=10&encoding=json");
    let socket = Rc::new(
        ws::connect(&url, &[("user-agent", "tuff-discord-srv")], &[])
            .await
            .map_err(|e| e.to_string())?,
    );

    let seq = Rc::new(Cell::new(None::<u64>));
    let done = Rc::new(Cell::new(false));

    let result = gateway_session(&socket, token, bot_id, &seq, &done).await;
    done.set(true);
    result
}

async fn gateway_session(
    socket: &Rc<ws::WebSocket>,
    token: &str,
    bot_id: &str,
    seq: &Rc<Cell<Option<u64>>>,
    done: &Rc<Cell<bool>>,
) -> Result<(), String> {
    loop {
        let event = socket.recv().await.ok_or("gateway closed")?;
        let text = match event {
            ws::Event::Text(text) => text,
            ws::Event::Binary(_) => continue,
            ws::Event::Closed(close) => {
                return Err(format!("gateway closed: {:?}", close));
            }
        };
        let message: Value = match serde_json::from_str(&text) {
            Ok(message) => message,
            Err(_) => continue,
        };
        if let Some(sequence) = message["s"].as_u64() {
            seq.set(Some(sequence));
        }
        match message["op"].as_u64() {
            // Hello: start heartbeating and identify.
            Some(10) => {
                let interval = message["d"]["heartbeat_interval"]
                    .as_u64()
                    .unwrap_or(41_250);
                // Discord sends the interval in milliseconds; `sleep` takes ticks (20/s).
                let interval_ticks = (interval / 50).max(1);
                let identify = json!({
                    "op": 2,
                    "d": {
                        "token": token,
                        "intents": INTENTS,
                        "properties": { "os": "linux", "browser": "tuff", "device": "tuff" },
                    },
                });
                socket
                    .send_text(&identify.to_string())
                    .map_err(|e| e.to_string())?;
                let heartbeat = socket.clone();
                let heartbeat_seq = seq.clone();
                let heartbeat_done = done.clone();
                spawn(async move {
                    while !heartbeat_done.get() {
                        sleep(interval_ticks).await;
                        if heartbeat_done.get() {
                            break;
                        }
                        let sequence = match heartbeat_seq.get() {
                            Some(sequence) => sequence.to_string(),
                            None => "null".to_owned(),
                        };
                        let _ = heartbeat.send_text(&format!("{{\"op\":1,\"d\":{sequence}}}"));
                    }
                });
            }
            // Heartbeat request from Discord.
            Some(1) => {
                let sequence = match seq.get() {
                    Some(sequence) => sequence.to_string(),
                    None => "null".to_owned(),
                };
                let _ = socket.send_text(&format!("{{\"op\":1,\"d\":{sequence}}}"));
            }
            // Heartbeat ack.
            Some(11) => {}
            // Dispatch.
            Some(0) => {
                if message["t"].as_str() == Some("MESSAGE_CREATE") {
                    relay(&message["d"], bot_id);
                }
            }
            // Reconnect / invalid session.
            Some(7) => return Err("gateway asked to reconnect".to_owned()),
            Some(9) => return Err("invalid session".to_owned()),
            _ => {}
        }
    }
}

struct DiscordSrv;

impl Plugin for DiscordSrv {
    fn register() -> Result<(), String> {
        BOT_TOKEN.declare()?;
        CHANNEL_ID.declare()?;
        // Serve `tuff-discord:api/webhook` so other plugins (for example the
        // Lua team-base game mode) can post war notifications to Discord.
        webhook::serve(Webhooks).map_err(|e| format!("{e:?}"))?;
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
            let name = player.name.clone();
            let uuid = player.uuid;
            spawn(async move {
                let icon = avatar(&uuid).await;
                enqueue(author_embed(
                    COLOR_JOIN,
                    &name,
                    &icon,
                    &format!("{name} joined the server."),
                ));
            });
        })?;

        on::<ev::Leave>(|player| {
            bridge(|b| {
                if let Some(p) = b.players.get_mut(&key(&player.uuid)) {
                    p.online = false;
                }
            });
            let name = player.name.clone();
            let uuid = player.uuid;
            spawn(async move {
                let icon = avatar(&uuid).await;
                enqueue(author_embed(
                    COLOR_LEAVE,
                    &name,
                    &icon,
                    &format!("{name} left the server."),
                ));
            });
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
            let name = chat.player.name.clone();
            let uuid = chat.player.uuid;
            let message = sanitize(&chat.message);
            spawn(async move {
                let icon = avatar(&uuid).await;
                enqueue(webhook_message(&name, &icon, &message));
            });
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
            let name = death.player.name.clone();
            // A player killer's name is known from the tracked player; a mob
            // killer is not in the event, so fall back to the cause.
            let killer = bridge(|b| {
                b.players
                    .get(&key(&death.player.uuid))
                    .and_then(|p| p.last_attacker)
                    .and_then(|attacker| b.players.get(&attacker).map(|p| p.player.name.clone()))
            });
            let description = match killer {
                Some(killer) => format!("{name} was slain by {killer}"),
                None => format!("{name} {}", cause(&death.damage_type)),
            };
            let uuid = death.player.uuid;
            spawn(async move {
                let icon = avatar(&uuid).await;
                enqueue(author_embed(COLOR_DEATH, &name, &icon, &description));
            });
        })?;

        on::<ev::AdvancementCompleted>(|advancement| {
            let name = advancement.player.name.clone();
            let uuid = advancement.player.uuid;
            let title = if advancement.title.is_empty() {
                advancement.id.as_str()
            } else {
                advancement.title.as_str()
            };
            let description = match advancement.frame.as_str() {
                "challenge" => format!("{name} has completed the challenge [{title}]"),
                "goal" => format!("{name} has reached the goal [{title}]"),
                _ => format!("{name} has made the advancement [{title}]"),
            };
            spawn(async move {
                let icon = avatar(&uuid).await;
                enqueue(author_embed(COLOR_ADVANCEMENT, &name, &icon, &description));
            });
        })?;

        Ok(())
    }

    fn enable() {
        let token = BOT_TOKEN.get();
        let channel = CHANNEL_ID.get();
        if token.is_empty() || channel.is_empty() {
            log(
                Level::Warn,
                "set plugins.discord-srv.bot-token and plugins.discord-srv.channel-id",
            );
            return;
        }
        spawn(async move {
            match resolve_webhook(&token, &channel).await {
                Ok((url, bot_id)) => bridge(|b| {
                    b.webhook = url;
                    b.bot_id = bot_id;
                }),
                Err(error) => {
                    log(Level::Error, &format!("discord-srv setup failed: {error}"));
                    return;
                }
            }
            // Reconnect with backoff whenever the gateway drops.
            loop {
                let bot_id = bridge(|b| b.bot_id.clone());
                match gateway_loop(&token, &bot_id).await {
                    Ok(()) => break,
                    Err(error) => {
                        log(Level::Warn, &format!("discord-srv gateway: {error}"));
                        sleep(DEFAULT_RETRY_TICKS).await;
                    }
                }
            }
        });
    }

    fn disable() {
        bridge(|b| *b = Bridge::default());
    }
}

plugin!(DiscordSrv {
    id: "discord-srv",
    version: "2.1.0",
    description: "Bridges joins, leaves, deaths, advancements, chat and plugin notifications to Discord, and relays Discord messages to chat",
    caps: [
        http(
            "discord.com/api/",
            "Resolves or creates the channel webhook and reads the gateway URL"
        ),
        http(
            "api.geysermc.org/v2/skin/",
            "Resolves Bedrock/Floodgate player skins for avatars"
        ),
        websocket(
            "gateway.discord.gg",
            "Receives Discord messages to relay to Minecraft"
        ),
    ],
    requests: [
        "cap.player-write = all -- reads the last attacker (damage filter) for death messages",
    ],
});
