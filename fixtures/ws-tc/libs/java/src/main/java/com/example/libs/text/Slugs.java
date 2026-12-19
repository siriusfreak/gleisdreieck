package com.example.libs.text;

import org.apache.commons.lang3.StringUtils;

/** A library outside the project view. */
public final class Slugs {
  private Slugs() {}

  public static String slug(String text) {
    return StringUtils.lowerCase(StringUtils.strip(text)).replace(' ', '-');
  }
}
