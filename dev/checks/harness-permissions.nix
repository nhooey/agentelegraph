{
  pkgs,
  harnessPermissions,
}:
let
  inherit (pkgs) lib;
  agyAllow = harnessPermissions.antigravity.allow;
  claudeAllow = harnessPermissions.claude.allow;
  grokAllow = harnessPermissions.grok.allow;
  allRules = agyAllow ++ claudeAllow ++ grokAllow;

  stripRule =
    prefix: suffix: rule:
    lib.removeSuffix suffix (lib.removePrefix prefix rule);
  extractCommands =
    prefix: suffix: rules:
    map (stripRule prefix suffix) (
      builtins.filter (rule: lib.hasPrefix prefix rule && lib.hasSuffix suffix rule) rules
    );

  agyCommands = extractCommands "command(agentelegraph " ")" agyAllow;
  claudeCommands = extractCommands "Bash(agentelegraph " ":*)" claudeAllow;
  grokCommands = extractCommands "Bash(agentelegraph " " *)" grokAllow;

  hasMcpRules =
    (builtins.elem "mcp(agentelegraph_broker/*)" agyAllow)
    && (builtins.elem "mcp__plugin_agentelegraph_agentelegraph__*" claudeAllow)
    && (builtins.elem "mcp__agentelegraph__*" claudeAllow)
    && (builtins.elem "MCPTool(agentelegraph__*)" grokAllow);
  hasExpectedLengths =
    (builtins.length agyAllow == builtins.length agyCommands + 1)
    && (builtins.length claudeAllow == builtins.length claudeCommands + 2)
    && (builtins.length grokAllow == builtins.length grokCommands + 1);
  commandsMatch =
    (agyCommands != [ ]) && (agyCommands == claudeCommands) && (agyCommands == grokCommands);
  hasSessionTitle = builtins.elem "session-title" agyCommands;
  hasForbidden = builtins.any (
    rule: (lib.hasInfix "setup" rule) || (lib.hasInfix "serve" rule)
  ) allRules;
  serialized = builtins.toJSON harnessPermissions;
in
assert lib.assertMsg (
  builtins.isList agyAllow
  && agyAllow != [ ]
  && builtins.isList claudeAllow
  && claudeAllow != [ ]
  && builtins.isList grokAllow
  && grokAllow != [ ]
) "harnessPermissions must export non-empty antigravity.allow, claude.allow, and grok.allow lists";
assert lib.assertMsg hasMcpRules
  "harnessPermissions must include expected MCP rules for antigravity, claude, and grok";
assert lib.assertMsg commandsMatch
  "harnessPermissions must map the exact same CLI subcommand list across antigravity, claude, and grok";
assert lib.assertMsg hasExpectedLengths
  "harnessPermissions must contain only the expected MCP rules plus formatted CLI subcommands";
assert lib.assertMsg hasSessionTitle
  "harnessPermissions must include session-title in antigravity.allow, claude.allow, and grok.allow";
assert lib.assertMsg (!hasForbidden) "harnessPermissions must exclude setup and serve";
pkgs.runCommand "check-harness-permissions" { } ''
  printf '%s\n' ${lib.escapeShellArg serialized} > "$out"
  grep --quiet "session-title" "$out"
  ! grep --quiet --extended-regexp "setup|serve" "$out"
''
