{
  lib,
  pkgs,
}:
let
  inherit (lib)
    concatStrings
    foldlAttrs
    getExe
    hasPrefix
    isDerivation
    optionalAttrs
    stringToCharacters
    toLower
    upperChars
    ;

  yamlFormat = pkgs.formats.yaml { };

  camelToSnake =
    name:
    concatStrings (
      map (ch: if builtins.elem ch upperChars then "_${toLower ch}" else ch) (stringToCharacters name)
    );

  # Attrsets whose keys are user-chosen identifiers (session IDs, peer node IDs)
  # rather than schema fields, so keys stay verbatim and empty entries reach
  # `agentelegraph config check` instead of being silently dropped.
  userMapPaths = [
    [
      "sessions"
      "identities"
    ]
    [
      "federation"
      "peers"
    ]
  ];

  # Options typed as non-nullable `types.bool` with `default = false` whose
  # shipped YAML default is already `false`.
  isDefaultFalsePath =
    path:
    path == [
      "tailscale"
      "enabled"
    ]
    ||
      path == [
        "eventLog"
        "enabled"
      ]
    || (
      builtins.length path == 4
      && builtins.elemAt path 0 == "federation"
      && builtins.elemAt path 1 == "peers"
      && builtins.elemAt path 3 == "trustedRelay"
    );

  pruneListElem =
    path: value:
    if builtins.isPath value || isDerivation value then
      toString value
    else if builtins.isAttrs value then
      pruneRecord path false value
    else if builtins.isList value then
      map (pruneListElem path) value
    else
      value;

  pruneRecord =
    path: preserveKeys: attrs:
    foldlAttrs (
      acc: name: value:
      let
        childPath = path ++ [ name ];
        outKey = if preserveKeys then name else camelToSnake name;
      in
      if !preserveKeys && hasPrefix "_" name then
        acc
      else if value == null then
        acc
      else if value == false && isDefaultFalsePath childPath then
        acc
      else if builtins.isPath value || isDerivation value then
        acc // { ${outKey} = toString value; }
      else if builtins.isList value then
        let
          rendered = map (pruneListElem childPath) value;
        in
        if rendered == [ ] then acc else acc // { ${outKey} = rendered; }
      else if builtins.isAttrs value then
        let
          childIsUserMap = builtins.elem childPath userMapPaths;
          rendered = pruneRecord childPath childIsUserMap value;
        in
        if rendered == { } && !preserveKeys then acc else acc // { ${outKey} = rendered; }
      else
        acc // { ${outKey} = value; }
    ) { } attrs;

  mkSystemConfigAttrs =
    cfg:
    let
      rawConfig = {
        server =
          (cfg.server or { })
          // optionalAttrs ((cfg.host or null) != null) { inherit (cfg) host; }
          // optionalAttrs ((cfg.port or null) != null) { inherit (cfg) port; }
          // optionalAttrs ((cfg.mcpPath or null) != null) { inherit (cfg) mcpPath; };
        sessions =
          (cfg.sessions or { })
          // optionalAttrs ((cfg.ttlSeconds or null) != null) { inherit (cfg) ttlSeconds; };
        logging = optionalAttrs ((cfg.logLevel or null) != null) {
          level = cfg.logLevel;
        };
        node = cfg.node or { };
        federation = cfg.federation or { };
        tailscale = cfg.tailscale or { };
        storage = cfg.storage or { };
        eventLog = cfg.eventLog or { };
        multiplexer = cfg.multiplexer or { };
        messages = cfg.messages or { };
        policy = cfg.policy or { };
        display = cfg.display or { };
      };
    in
    pruneRecord [ ] false rawConfig;

  mkRawSystemConfigFile =
    cfg:
    let
      attrs = mkSystemConfigAttrs cfg;
    in
    if attrs == { } then null else yamlFormat.generate "agentelegraph-system-config-raw.yaml" attrs;

  mkSystemConfigFile =
    cfg:
    let
      rawFile = mkRawSystemConfigFile cfg;
    in
    if rawFile == null then
      null
    else
      pkgs.runCommand "agentelegraph-system-config.yaml" { } ''
        HOME="$TMPDIR" XDG_CONFIG_HOME="$TMPDIR/xdg" \
          ${getExe cfg.package} config check --system-config ${rawFile}
        cp ${rawFile} "$out"
      '';
in
{
  inherit
    camelToSnake
    mkRawSystemConfigFile
    mkSystemConfigAttrs
    mkSystemConfigFile
    ;
}
