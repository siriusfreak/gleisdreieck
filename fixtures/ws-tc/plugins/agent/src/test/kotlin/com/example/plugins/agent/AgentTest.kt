package com.example.plugins.agent

class AgentTest {
    fun run() {
        check(Agent("/opt/agent").start("x").name.isNotEmpty())
    }
}
