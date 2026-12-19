package com.example.plugins.server;

import com.example.common.model.Build;
import com.example.libs.ids.BuildId;
import com.google.common.collect.ImmutableSet;
import com.google.gson.Gson;

/** Java module on the `maven_teamcity` repository that uses a Kotlin module. */
public final class ServerPlugin {
  private final Gson gson = new Gson();

  public String describe(long id, String name) {
    Build build = new Build(new BuildId(id), name);
    ImmutableSet<String> keys = build.labels().keySet();
    return gson.toJson(keys) + build.getTitle();
  }
}
