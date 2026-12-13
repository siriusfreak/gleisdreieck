package com.example.apt;

import com.google.auto.value.AutoValue;

/** AutoValue generates {@code AutoValue_Point} during javac. */
@AutoValue
public abstract class Point {
  public abstract int x();

  public abstract int y();

  public static Point of(int x, int y) {
    return new AutoValue_Point(x, y);
  }
}
