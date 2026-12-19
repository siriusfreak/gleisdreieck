package com.example.libs.ids

/** A Kotlin library outside the project view. */
data class BuildId(val value: Long) {
    fun next(): BuildId = BuildId(value + 1)
}
