package com.example.multilang;

import com.google.common.base.Joiner;
import java.util.List;

/** Library of the ws-multilang fixture (uses guava so the model has an external jar with sources). */
public final class Lib {
  private Lib() {}

  public static String join(List<String> parts) {
    return Joiner.on(", ").join(parts);
  }

  public static int add(int a, int b) {
    return a + b;
  }
}
