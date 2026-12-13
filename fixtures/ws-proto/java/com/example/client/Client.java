package com.example.client;

import com.example.greeter.GreeterGrpc;
import com.example.greeter.HelloRequest;
import com.google.common.base.Strings;
import io.grpc.Channel;

/** Uses protoc and grpc-java output that only exists as generated sources. */
public final class Client {
  private Client() {}

  public static HelloRequest request(String name) {
    return HelloRequest.newBuilder().setName(Strings.nullToEmpty(name)).build();
  }

  public static GreeterGrpc.GreeterStub stub(Channel channel) {
    return GreeterGrpc.newStub(channel);
  }
}
