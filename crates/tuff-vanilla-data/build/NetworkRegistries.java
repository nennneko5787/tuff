import java.io.BufferedOutputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;

import com.mojang.serialization.DynamicOps;

import net.minecraft.SharedConstants;
import net.minecraft.core.HolderLookup;
import net.minecraft.data.registries.VanillaRegistries;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.NbtOps;
import net.minecraft.nbt.Tag;
import net.minecraft.resources.RegistryDataLoader;
import net.minecraft.server.Bootstrap;

/**
 * Dumps the data-driven registries the server synchronizes to clients
 * during configuration (Registry Data, and the data registries whose tags
 * Update Tags carries), which no data generator report lists, together with
 * the network NBT of every entry.
 *
 * Binary format, big-endian:
 *   magic "TRND"
 *   repeated, in the order the server sends them:
 *     u32 registry key byte length, UTF-8 bytes
 *     u32 entry count
 *     per entry:
 *       u32 entry id byte length, UTF-8 bytes
 *       u32 NBT byte length, network NBT bytes
 */
public class NetworkRegistries {
    static void writeString(DataOutputStream out, String value) throws Exception {
        byte[] bytes = value.getBytes(StandardCharsets.UTF_8);
        out.writeInt(bytes.length);
        out.write(bytes);
    }

    static <T> void dumpRegistry(DataOutputStream out, HolderLookup.Provider provider, DynamicOps<Tag> ops,
            RegistryDataLoader.RegistryData<T> data) throws Exception {
        var lookup = provider.lookupOrThrow(data.key());
        var holders = lookup.listElements().toList();
        writeString(out, data.key().identifier().toString());
        out.writeInt(holders.size());
        for (var holder : holders) {
            String id = holder.key().identifier().toString();
            Tag tag = data.elementCodec().encodeStart(ops, holder.value())
                    .getOrThrow(message -> new IllegalStateException(id + ": " + message));
            ByteArrayOutputStream buf = new ByteArrayOutputStream();
            NbtIo.writeAnyTag(tag, new DataOutputStream(buf));
            byte[] bytes = buf.toByteArray();
            writeString(out, id);
            out.writeInt(bytes.length);
            out.write(bytes);
        }
    }

    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        HolderLookup.Provider provider = VanillaRegistries.createWorldLookup();
        DynamicOps<Tag> ops = provider.createSerializationContext(NbtOps.INSTANCE);
        try (DataOutputStream out = new DataOutputStream(
                new BufferedOutputStream(Files.newOutputStream(Path.of(args[0]))))) {
            out.write("TRND".getBytes(StandardCharsets.US_ASCII));
            for (RegistryDataLoader.RegistryData<?> data : RegistryDataLoader.SYNCHRONIZED_REGISTRIES) {
                dumpRegistry(out, provider, ops, data);
            }
        }
    }
}
