package com.tuff.floodgateskin;

import com.velocitypowered.api.event.Subscribe;
import com.velocitypowered.api.event.player.GameProfileRequestEvent;
import com.velocitypowered.api.plugin.Plugin;
import com.velocitypowered.api.util.GameProfile;
import com.velocitypowered.api.util.ProfileProperty;
import org.geysermc.floodgate.api.FloodgateApi;
import org.geysermc.floodgate.api.event.skin.SkinApplyEvent.SkinData;
import org.geysermc.floodgate.api.player.FloodgatePlayer;
import org.geysermc.floodgate.api.player.PropertyKey;
import org.slf4j.Logger;

import jakarta.inject.Inject;
import java.util.ArrayList;
import java.util.List;
import java.util.UUID;

/**
 * Forwards a Bedrock player's Floodgate skin to the backend.
 *
 * <p>Geyser + Floodgate run on the proxy and translate Bedrock to Java, but a
 * backend that is not a Floodgate plugin (such as tuff) never learns the
 * Bedrock skin: the skin lives in Floodgate's encrypted handshake data, not in
 * the Java profile. Floodgate does, however, upload the skin and expose the
 * resulting Java {@code textures} property value on the player (see
 * {@link PropertyKey#SKIN_UPLOADED}). This plugin copies that value onto the
 * profile Velocity forwards with modern forwarding, so the backend (and every
 * Java client) renders the Bedrock skin.
 *
 * <p>Requires Velocity modern forwarding and the Floodgate plugin on the proxy.
 */
@Plugin(
        id = "floodgate-skin",
        name = "Floodgate Skin",
        version = "1.0.0",
        description = "Forwards Bedrock skins from Floodgate to the backend via modern forwarding"
)
public final class FloodgateSkinPlugin {
    private static final String TEXTURES = "textures";

    private final Logger logger;

    @Inject
    public FloodgateSkinPlugin(Logger logger) {
        this.logger = logger;
    }

    @Subscribe
    public void onGameProfileRequest(GameProfileRequestEvent event) {
        try {
            forwardSkin(event);
        } catch (Throwable problem) {
            // Never break a login because Floodgate is missing or misbehaving.
            logger.debug("Could not forward a Floodgate skin: {}", problem.toString());
        }
    }

    private void forwardSkin(GameProfileRequestEvent event) {
        // Mutating the original profile in place is enough: Velocity uses it as
        // the profile to send when no replacement was set (both 3.x and 4.x).
        GameProfile profile = event.getOriginalProfile();
        UUID uuid = profile.getId();
        if (uuid == null) {
            return;
        }

        FloodgateApi api = FloodgateApi.getInstance();
        if (api == null || !api.isFloodgatePlayer(uuid)) {
            return;
        }
        FloodgatePlayer player = api.getPlayer(uuid);
        if (player == null) {
            return;
        }

        // The uploaded skin: the Java "textures" property value (base64 JSON)
        // and its signature, exactly what a Java profile carries.
        Object uploaded = player.getProperty(PropertyKey.SKIN_UPLOADED);
        if (!(uploaded instanceof SkinData skin)) {
            return;
        }
        String value = skin.value();
        if (value == null || value.isEmpty()) {
            return;
        }

        List<ProfileProperty> properties = new ArrayList<>(profile.getProperties());
        properties.removeIf(property -> TEXTURES.equals(property.getName()));
        properties.add(new ProfileProperty(TEXTURES, value, skin.signature()));
        profile.setProperties(properties);
        logger.debug("Forwarded Floodgate skin for {} ({})", profile.getName(), uuid);
    }
}