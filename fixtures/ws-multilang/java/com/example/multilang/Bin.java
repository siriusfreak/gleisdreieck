package com.example.multilang;

import java.util.Arrays;

/** Binary of the ws-multilang fixture. */
public final class Bin {
  private Bin() {}

  public static void main(String[] args) {
    System.out.println("sum=" + Lib.add(2, 3) + " args=" + Lib.join(Arrays.asList(args)));
  }
}
