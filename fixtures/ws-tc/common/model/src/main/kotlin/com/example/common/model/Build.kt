package com.example.common.model

import com.example.common.util.Names
import com.example.libs.ids.BuildId
import com.google.common.collect.ImmutableMap
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flowOf

/** Kotlin module on the `maven` repository, used from Java (plugins/server). */
data class Build(val id: BuildId, val name: String) {
    val title: String get() = Names.display(name)

    fun labels(): ImmutableMap<String, String> = ImmutableMap.of("name", title)

    fun events(): Flow<String> = flowOf(title)
}
