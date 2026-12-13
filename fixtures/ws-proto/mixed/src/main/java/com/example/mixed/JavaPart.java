package com.example.mixed;

public final class JavaPart {
  private JavaPart() {}

  public static String describe(Object o) {
    return switch (o) {
      case String s -> "string " + s;
      default -> "object";
    };
  }
}
