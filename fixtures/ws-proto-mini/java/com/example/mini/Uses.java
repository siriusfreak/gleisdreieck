package com.example.mini;

import com.example.mini.proto.Ping;

public final class Uses {
  private Uses() {}

  public static Ping ping() {
    return Ping.newBuilder().setText(Version.V).build();
  }
}
