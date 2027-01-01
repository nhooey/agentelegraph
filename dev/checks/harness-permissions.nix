{
  pkgs,
  harnessPermissions,
}:
let
  agyAllow = harnessPermissions.antigravity.allow;
  claudeAllow = harnessPermissions.claude.allow;
  grokAllow = harnessPermissions.grok.allow;
  allRules = agyAllow ++ claudeAllow ++ grokAllow;
  hasSessionTitle =
    (builtins.any (pkgs.lib.hasInfix "session-title") agyAllow)
    && (builtins.any (pkgs.lib.hasInfix "session-title") claudeAllow)
    && (builtins.any (pkgs.lib.hasInfix "session-title") grokAllow);
  hasGrokMcpRule = builtins.elem "MCPTool(agentelegraph__*)" grokAllow;
  hasForbidden = builtins.any (
    rule: (pkgs.lib.hasInfix "setup" rule) || (pkgs.lib.hasInfix "serve" rule)
  ) allRules;
  serialized = builtins.toJSON harnessPermissions;
in
assert pkgs.lib.assertMsg (
  builtins.isList agyAllow
  && agyAllow != [ ]
  && builtins.isList claudeAllow
  && claudeAllow != [ ]
  && builtins.isList grokAllow
  && grokAllow != [ ]
) "harnessPermissions must export non-empty antigravity.allow, claude.allow, and grok.allow lists";
assert pkgs.lib.assertMsg hasSessionTitle
  "harnessPermissions must include session-title in antigravity.allow, claude.allow, and grok.allow";
assert pkgs.lib.assertMsg hasGrokMcpRule
  "harnessPermissions.grok.allow must include MCPTool(agentelegraph__*)";
assert pkgs.lib.assertMsg (!hasForbidden) "harnessPermissions must exclude setup and serve";
pkgs.runCommand "check-harness-permissions" { } ''
  printf '%s\n' ${pkgs.lib.escapeShellArg serialized} > "$out"
  grep --quiet "session-title" "$out"
  ! grep --quiet --extended-regexp "setup|serve" "$out"
''
