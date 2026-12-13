package com.example.app

import com.example.greeter.GreeterGrpcKt
import com.example.greeter.HelloRequest
import io.grpc.Channel

/** Uses protoc (Java) and grpc-kotlin output that only exists as generated sources. */
object App {
    fun request(name: String): HelloRequest = HelloRequest.newBuilder().setName(name).build()

    fun stub(channel: Channel): GreeterGrpcKt.GreeterCoroutineStub = GreeterGrpcKt.GreeterCoroutineStub(channel)
}
