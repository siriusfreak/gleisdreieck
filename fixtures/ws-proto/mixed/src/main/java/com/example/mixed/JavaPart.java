package com.example.mixed;

import com.google.common.collect.ImmutableList;

public final class JavaPart {
  private JavaPart() {}

  /** Second Maven repository: guava from {@code @maven_tc} (the -android flavour). */
  public static ImmutableList<String> names() {
    return ImmutableList.of("a", "b");
  }

  public static String describe(Object o) {
    return switch (o) {
      case String s -> "string " + s;
      default -> "object";
    };
  }
}
