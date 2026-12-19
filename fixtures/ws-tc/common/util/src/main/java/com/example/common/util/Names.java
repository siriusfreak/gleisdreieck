package com.example.common.util;

import com.example.libs.text.Slugs;
import com.google.common.base.Strings;
import com.google.common.collect.ImmutableList;
import java.util.List;

/** Java module on the `maven` repository. */
public final class Names {
  private Names() {}

  public static String display(String name) {
    return Strings.nullToEmpty(name).trim();
  }

  public static List<String> slugs(String... names) {
    ImmutableList.Builder<String> out = ImmutableList.builder();
    for (String n : names) {
      out.add(Slugs.slug(n));
    }
    return out.build();
  }
}
