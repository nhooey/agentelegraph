let
  cliSubcommands = [
    "session-title"
    "status"
    "activity"
    "query"
    "unread"
    "send"
    "wait"
    "revoke"
    "ack"
    "messages"
    "cancel-waiter"
    "preview"
    "config show"
    "config check"
    "config print-default"
    "config schema"
  ];
in
{
  antigravity.allow = [
    "mcp(agentelegraph_broker/*)"
  ]
  ++ map (subcmd: "command(agentelegraph ${subcmd})") cliSubcommands;

  claude.allow = [
    "mcp__plugin_agentelegraph_agentelegraph__*"
    "mcp__agentelegraph__*"
  ]
  ++ map (subcmd: "Bash(agentelegraph ${subcmd}:*)") cliSubcommands;

  grok.allow = [
    "MCPTool(agentelegraph__*)"
  ]
  ++ map (subcmd: "Bash(agentelegraph ${subcmd} *)") cliSubcommands;
}
