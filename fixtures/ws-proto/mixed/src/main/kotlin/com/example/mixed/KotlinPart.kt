package com.example.mixed

import com.google.common.collect.ImmutableList

object KotlinPart {
    fun names(): List<String> = ImmutableList.of(JavaPart.describe("a"))
}
