# rust-discord-srv

A DiscordSRV-style bridge for [tuff](https://github.com/nennneko5787/tuff),
written as a WebAssembly runtime plugin.

This is **not** the Bukkit DiscordSRV plugin (that is a Java/Spigot plugin).
It is a tuff-native reimplementation of the core bridge on the plugin ABI, and
its webhook embeds match Paper's DiscordSRV defaults:

- **Join** → embed, `author.name` = `<name> joined the server.`,
  `author.icon_url` = the player's face.
- **Leave** → embed, `author.name` = `<name> left the server.`
- **Death** → embed, `author.name` = `<name> was slain by <killer>`
  (or the vanilla cause).
- **Advancement** → embed, `author.name` = `<name> has made the advancement
  [<title>]` (challenge/goal wording when applicable).
- **Plugin notifications** → embeds from other plugins through the
  `tuff-discord:api/webhook` interface (`title`, `message`, optional RGB
  `color`), such as Lua game-mode war start, base destruction and
  victory/defeat notices.
- **Chat** → plain webhook message: `username` = player, `avatar_url` = face,
  `content` = message (no embed).
- Every webhook message also sets the webhook `username` and `avatar_url` to
  the target player, so the join/leave/death/advancement embeds appear as that
  player rather than the webhook's default name and avatar.

Avatars use MCHeads. Java UUIDs resolve directly; for Bedrock/Floodgate
players the plugin looks up the converted skin texture id from the Geyser
global API (`https://api.geysermc.org/v2/skin/<xuid>`) and renders that skin
on MCHeads, so 統合版 players show their own face rather than the default one.
Player names and advancement titles are posted verbatim (no Discord markdown
backslash escaping).

## Build

Requires the `wasm32-unknown-unknown` target (the pinned toolchain has it).

```sh
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/rust-discord-srv/Cargo.toml
mkdir -p plugins
cp examples/rust-discord-srv/target/wasm32-unknown-unknown/release/discord_srv.wasm plugins/
```

## Configure

1. Create a Discord bot with the MESSAGE CONTENT intent and invite it to the
   server with permission to manage webhooks in the channel.
2. Set the bot token and channel id (both are secrets):
   ```
   /tuff config plugins.discord-srv.bot-token <token>
   /tuff config plugins.discord-srv.channel-id <channel_id>
   ```
   or in `tuff.properties`:
   ```
   plugins.discord-srv.bot-token=<token>
   plugins.discord-srv.channel-id=<channel_id>
   ```
3. Grant the requested capabilities:
   ```
   /tuff plugin grant discord-srv http all-requested
   /tuff plugin grant discord-srv websocket all-requested
   /tuff plugin grant discord-srv player-write all-requested
   ```
   (`http` covers both `discord.com/api/` and `api.geysermc.org/v2/skin/`;
   if you granted only specific entries before, also grant
   `api.geysermc.org/v2/skin/`.)
4. Load or reload the plugin:
   ```
   /tuff plugin reload discord-srv
   ```
   (or `/tuff plugin load discord-srv` / restart).
   `/tuff plugin grants discord-srv` shows what is granted.

## Notes

- The plugin only forwards; it cannot verify the webhook or send private data.
- Death messages name the killer when it is a **player** (learned from the
  `damage-filtered` event, which carries the attacker uuid). A **mob** killer
  is not in the death event, so those fall back to the cause (e.g.
  `... hit the ground too hard`).
- Advancement events fire for advancements with a display (not recipe
  unlocks), including those granted by `/advancement`.
- Avatars render for both Java and Bedrock (Floodgate) players: Bedrock skins
  come from the Geyser global API via MCHeads. A Bedrock player's first-ever
  join may briefly use the default face if their first upload has not been
  stored yet.
- Other plugins post notifications through `tuff-discord:api/webhook`; for
  example the Lua team-base plugin notifies war start, base destruction and
  victory/defeat when `discord-srv` is loaded and this plugin has its webhook
  configured.
- This is a starting point, not full DiscordSRV parity (no role sync, no
  console relay, no per-channel routing). Those can be added on the same base.