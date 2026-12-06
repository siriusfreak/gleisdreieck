package com.example.kotlin

import kotlin.test.Test
import kotlin.test.assertEquals

class LibTest {
    @Test
    fun `fails on purpose`() {
        val s = """ @Test fun fake() { """
        assertEquals("Hello, you", greet("me"))
    }

    @Test fun passes() = Unit

    fun helper(): Int = 1

    inner class Nested {
        @Test
        fun nestedTest() {}
    }

    companion object {
        @JvmStatic
        fun main(args: Array<String>) {}
    }
}

data class Point(val x: Int, val y: Int)

fun main() {
    println(Point(1, 2))
}
