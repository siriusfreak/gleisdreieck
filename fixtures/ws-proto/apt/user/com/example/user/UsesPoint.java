package com.example.user;

import com.example.apt.Point;

/** Depends on a target with annotation processing. */
public final class UsesPoint {
  private UsesPoint() {}

  public static int sum() {
    Point p = Point.of(1, 2);
    return p.x() + p.y();
  }
}
