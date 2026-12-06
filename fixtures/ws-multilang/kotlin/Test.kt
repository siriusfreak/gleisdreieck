package com.example.kotlin

import org.junit.Assert.assertEquals
import org.junit.Test

class LibTest {
    @Test
    fun `greets by name`() {
        assertEquals("Hello, Bazel", Lib().greet("Bazel"))
    }

    @Test
    fun `fails on purpose`() {
        assertEquals("deliberate failure", "Hello, you", Lib().greet("me"))
    }
}
