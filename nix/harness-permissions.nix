{
  antigravity.allow = [
    "mcp(agentelegraph_broker/*)"
    "command(agentelegraph session-title)"
    "command(agentelegraph status)"
    "command(agentelegraph sessions)"
    "command(agentelegraph list)"
    "command(agentelegraph send)"
    "command(agentelegraph wait)"
    "command(agentelegraph revoke)"
    "command(agentelegraph messages)"
    "command(agentelegraph cancel-waiter)"
    "command(agentelegraph preview)"
    "command(agentelegraph config show)"
    "command(agentelegraph config check)"
    "command(agentelegraph config print-default)"
    "command(agentelegraph config schema)"
  ];

  claude.allow = [
    "mcp__plugin_agentelegraph_agentelegraph__*"
    "mcp__agentelegraph__*"
    "Bash(agentelegraph session-title:*)"
    "Bash(agentelegraph status:*)"
    "Bash(agentelegraph sessions:*)"
    "Bash(agentelegraph list:*)"
    "Bash(agentelegraph send:*)"
    "Bash(agentelegraph wait:*)"
    "Bash(agentelegraph revoke:*)"
    "Bash(agentelegraph messages:*)"
    "Bash(agentelegraph cancel-waiter:*)"
    "Bash(agentelegraph preview:*)"
    "Bash(agentelegraph config show:*)"
    "Bash(agentelegraph config check:*)"
    "Bash(agentelegraph config print-default:*)"
    "Bash(agentelegraph config schema:*)"
  ];
}
