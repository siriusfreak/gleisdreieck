package com.example.plugins.agent

import com.example.common.model.Build
import com.example.common.util.Names
import com.example.libs.ids.BuildId
import org.apache.commons.io.FilenameUtils

/** Kotlin module on the `maven_teamcity` repository. */
class Agent(private val home: String) {
    fun start(name: String): Build {
        val base = FilenameUtils.getBaseName(home)
        return Build(BuildId(1).next(), Names.display("$base $name"))
    }
}
