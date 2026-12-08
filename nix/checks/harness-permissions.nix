{
  pkgs,
  harnessPermissions,
}:
let
  agyAllow = harnessPermissions.antigravity.allow;
  claudeAllow = harnessPermissions.claude.allow;
  allRules = agyAllow ++ claudeAllow;
  hasSessionTitle =
    (builtins.any (pkgs.lib.hasInfix "session-title") agyAllow)
    && (builtins.any (pkgs.lib.hasInfix "session-title") claudeAllow);
  hasForbidden = builtins.any (
    rule: (pkgs.lib.hasInfix "setup" rule) || (pkgs.lib.hasInfix "serve" rule)
  ) allRules;
  serialized = builtins.toJSON harnessPermissions;
in
assert pkgs.lib.assertMsg (
  builtins.isList agyAllow && agyAllow != [ ] && builtins.isList claudeAllow && claudeAllow != [ ]
) "harnessPermissions must export non-empty antigravity.allow and claude.allow lists";
assert pkgs.lib.assertMsg hasSessionTitle
  "harnessPermissions must include session-title in both antigravity.allow and claude.allow";
assert pkgs.lib.assertMsg (!hasForbidden) "harnessPermissions must exclude setup and serve";
pkgs.runCommand "check-harness-permissions" { } ''
  printf '%s\n' ${pkgs.lib.escapeShellArg serialized} > "$out"
  grep --quiet "session-title" "$out"
  ! grep --quiet --extended-regexp "setup|serve" "$out"
''
