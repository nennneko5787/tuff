# velocity-floodgate-skin

A tiny Velocity plugin that makes Bedrock skins show up on a backend that is
**not** a Floodgate plugin (such as [tuff](https://github.com/nennneko5787/tuff)).

## Why

Geyser + Floodgate on the proxy translate Bedrock players to Java, but the
Bedrock skin lives inside Floodgate's encrypted handshake data. A normal Java
backend only receives the Java profile via Velocity modern forwarding, which
has no `textures` property for a Floodgate player, so the skin is lost.

Floodgate uploads the skin and exposes the resulting Java `textures` property
value on the player (`PropertyKey.SKIN_UPLOADED`). This plugin copies that
value onto the profile in `GameProfileRequestEvent`, so Velocity forwards it
and the backend renders the Bedrock skin.

## Requirements

- Velocity with **modern forwarding** (`forwarding-mode = modern`).
- Geyser + Floodgate on the proxy.
- A backend that reads the `textures` property from the forwarded profile
  (tuff already does).

## Build

Requires JDK 17+ and Gradle (or use the Gradle wrapper if you add one).

```sh
cd tools/velocity-floodgate-skin
gradle build
# produces build/libs/floodgate-skin.jar
```

## Install

Drop `floodgate-skin.jar` into the proxy's `plugins/` directory and restart
Velocity. No configuration.

## Notes / caveats

- The skin is uploaded asynchronously during the Floodgate handshake. If
  `GameProfileRequestEvent` fires before the upload finishes, the skin is
  skipped for that join (the player still connects, just without a skin).
  In practice the upload is fast and this is rare.
- Uses `FloodgatePlayer#getProperty(PropertyKey.SKIN_UPLOADED)`, which is
  deprecated in the Floodgate API but still present in 2.x. If a future
  Floodgate removes it, switch to the `SkinApplyEvent`/`SkinUploadManager`
  internals.
- Targets the Velocity 3.x API (`velocity-api:3.4.0`). On Velocity 4.x the
  event uses `getGameProfile()`/`setGameProfile()` instead of
  `getOriginalProfile()`; mutating the original profile in place still works,
  so only the dependency version needs bumping.