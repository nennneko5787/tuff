# rust-discord-srv

A DiscordSRV-style bridge for [tuff](https://github.com/nennneko5787/tuff),
written as a WebAssembly runtime plugin.

This is **not** the Bukkit DiscordSRV plugin (that is a Java/Spigot plugin).
It is a tuff-native reimplementation of the core bridge on the plugin ABI:

- **Join / leave** → a Discord embed.
- **Death** → a Discord embed with a Japanese cause (落下, 爆発, 溶岩, ...).
- **Chat** → relayed to the webhook as an embed.

## Build

Requires the `wasm32-unknown-unknown` target (the pinned toolchain has it).

```sh
cargo build --release --target wasm32-unknown-unknown --manifest-path examples/rust-discord-srv/Cargo.toml
mkdir -p plugins
cp examples/rust-discord-srv/target/wasm32-unknown-unknown/release/discord_srv.wasm plugins/
```

## Configure

1. Create a Discord webhook in the channel you want the logs in.
2. Set the webhook URL (secret setting):
   ```
   /tuff config plugins.discord-srv.webhook <url>
   ```
   or in `tuff.properties`:
   ```
   plugins.discord-srv.webhook=<url>
   ```
3. Grant the capabilities (the plugin requests `discord.com/api/webhooks/`
   and `cap.player-write` for the damage filter that learns the killer):
   ```
   /tuff plugin grant discord-srv http discord.com/api/webhooks/
   /tuff plugin grant discord-srv player-write all
   ```
   (or `all-requested`).
4. Load it: `/tuff plugin load discord-srv` (or restart).

## Notes

- The plugin only forwards; it cannot verify the webhook or send private data.
- Death messages name the killer when it is a **player** (learned from the
  `damage-filtered` event, which carries the attacker uuid). A **mob** killer
  is not in the death event, so those fall back to the cause (e.g.
  `... が落下で死亡しました`).
- This is a starting point, not full DiscordSRV parity (no role sync, no
  console relay, no per-channel routing). Those can be added on the same base.