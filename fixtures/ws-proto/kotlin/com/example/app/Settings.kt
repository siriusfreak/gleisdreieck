package com.example.app

import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/** kotlinx-serialization: `serializer()` exists only when the compiler plugin is applied. */
@Serializable
data class Settings(val name: String, val retries: Int = 3)

fun encode(s: Settings): String = Json.encodeToString(Settings.serializer(), s)
