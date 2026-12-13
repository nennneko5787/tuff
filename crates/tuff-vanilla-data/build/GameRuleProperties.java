import java.io.PrintWriter;
import java.lang.reflect.Field;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.stream.Collectors;

import com.mojang.brigadier.arguments.ArgumentType;

import net.minecraft.SharedConstants;
import net.minecraft.advancements.predicates.MinMaxBounds;
import net.minecraft.commands.arguments.IntegerArgument;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.server.Bootstrap;
import net.minecraft.world.flag.FeatureFlags;
import net.minecraft.world.level.gamerules.GameRule;

/**
 * Dumps every game rule's type and default, which no data generator report
 * contains.
 *
 * Output lines:
 *   rule <id> bool <default> <features>
 *   rule <id> int <default> <min> <max> <features>
 *     features: the feature flags the rule needs, comma separated and
 *     sorted, or - when it needs none.
 */
public class GameRuleProperties {
    public static void main(String[] args) throws Exception {
        SharedConstants.tryDetectVersion();
        Bootstrap.bootStrap();
        try (PrintWriter out = new PrintWriter(Files.newBufferedWriter(Path.of(args[0])))) {
            for (GameRule<?> rule : BuiltInRegistries.GAME_RULE) {
                String id = BuiltInRegistries.GAME_RULE.getKey(rule).toString();
                Object defaultValue = rule.defaultValue();
                String features = FeatureFlags.REGISTRY.toNames(rule.requiredFeatures()).stream()
                    .map(Object::toString)
                    .sorted()
                    .collect(Collectors.joining(","));
                if (features.isEmpty()) {
                    features = "-";
                }
                ArgumentType<?> argument = rule.argument();
                if (defaultValue instanceof Boolean value) {
                    out.println("rule " + id + " bool " + value + " " + features);
                } else if (defaultValue instanceof Integer value) {
                    int min = Integer.MIN_VALUE;
                    int max = Integer.MAX_VALUE;
                    Field argumentField = GameRule.class.getDeclaredField("argument");
                    argumentField.setAccessible(true);
                    if (argumentField.get(rule) instanceof IntegerArgument integer) {
                        Field boundsField = IntegerArgument.class.getDeclaredField("bounds");
                        boundsField.setAccessible(true);
                        @SuppressWarnings("unchecked")
                        MinMaxBounds.Bounds<Integer> bounds =
                            (MinMaxBounds.Bounds<Integer>) boundsField.get(integer);
                        min = bounds.min().orElse(Integer.MIN_VALUE);
                        max = bounds.max().orElse(Integer.MAX_VALUE);
                    }
                    out.println("rule " + id + " int " + value + " " + min + " "
                        + max + " " + features);
                } else {
                    throw new IllegalStateException("game rule " + id + " has an unsupported type");
                }
            }
        }
    }
}
