{ lib }:
let
  inherit (lib)
    concatLists
    hasInfix
    hasPrefix
    isDerivation
    mapAttrsToList
    removePrefix
    toIntBase10
    ;

  isNonEmptyStr = value: builtins.isString value && builtins.match "[[:space:]]*" value == null;

  hasNoWhitespaceOrControl =
    value: builtins.isString value && builtins.match "[^[:space:][:cntrl:]]+" value != null;

  isValidEnvVarName =
    value: builtins.isString value && builtins.match "[^[:space:][:cntrl:]=]+" value != null;

  isValidNodeId =
    value:
    builtins.isString value
    && builtins.stringLength value >= 1
    && builtins.stringLength value <= 63
    && builtins.match "[a-z0-9]([a-z0-9-]*[a-z0-9])?" value != null;

  isValidPortStr =
    portStr:
    builtins.isString portStr
    && builtins.match "[0-9]+" portStr != null
    && builtins.stringLength portStr <= 5
    && (
      let
        port = toIntBase10 portStr;
      in
      port >= 1 && port <= 65535
    );

  isValidPeerUrl =
    raw:
    hasNoWhitespaceOrControl raw
    && (
      let
        schemeMatch = builtins.match "(https?)://(.*)" raw;
        rest = if schemeMatch == null then "" else builtins.elemAt schemeMatch 1;
        slashMatch = builtins.match "([^/]*)(/.*)?" rest;
        authority = if slashMatch == null then "" else builtins.elemAt slashMatch 0;
        hasForbiddenChars = hasInfix "?" rest || hasInfix "#" rest || hasInfix "\\" rest;
        hasUserinfo = hasInfix "@" authority;
        ipv6Match = builtins.match "([0-9A-Fa-f:.]+)](:([0-9]+))?" (removePrefix "[" authority);
        hostPortMatch = builtins.match "([A-Za-z0-9.-]+)(:([0-9]+))?" authority;
        validIpv6Authority =
          ipv6Match != null
          && hasInfix ":" (builtins.elemAt ipv6Match 0)
          && (
            let
              portCapture = builtins.elemAt ipv6Match 2;
            in
            portCapture == null || isValidPortStr portCapture
          );
        validHostAuthority =
          !(hasInfix "[" authority)
          && !(hasInfix "]" authority)
          && hostPortMatch != null
          && (
            let
              host = builtins.elemAt hostPortMatch 0;
              portCapture = builtins.elemAt hostPortMatch 2;
            in
            builtins.match "[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?" host != null
            && (portCapture == null || isValidPortStr portCapture)
          );
      in
      schemeMatch != null
      && !hasForbiddenChars
      && authority != ""
      && !hasUserinfo
      && (if hasPrefix "[" authority then validIpv6Authority else validHostAuthority)
    );

  isValidLeafUrl =
    raw:
    hasNoWhitespaceOrControl raw
    && (
      let
        schemeMatch = builtins.match "(nats|tls)://(.*)" raw;
        rest = if schemeMatch == null then "" else builtins.elemAt schemeMatch 1;
        hasForbiddenChars =
          hasInfix "/" rest || hasInfix "?" rest || hasInfix "#" rest || hasInfix "\\" rest;
        hasUserinfo = hasInfix "@" rest;
        ipv6Match = builtins.match "([0-9A-Fa-f:.]+)]:([0-9]+)" (removePrefix "[" rest);
        hostPortMatch = builtins.match "([A-Za-z0-9.-]+):([0-9]+)" rest;
        validIpv6Authority =
          ipv6Match != null
          && hasInfix ":" (builtins.elemAt ipv6Match 0)
          && isValidPortStr (builtins.elemAt ipv6Match 1);
        validHostAuthority =
          !(hasInfix "[" rest)
          && !(hasInfix "]" rest)
          && hostPortMatch != null
          && (
            let
              host = builtins.elemAt hostPortMatch 0;
              portCapture = builtins.elemAt hostPortMatch 1;
            in
            builtins.match "[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?" host != null && isValidPortStr portCapture
          );
      in
      schemeMatch != null
      && !hasForbiddenChars
      && rest != ""
      && !hasUserinfo
      && (if hasPrefix "[" rest then validIpv6Authority else validHostAuthority)
    );

  isValidStreamName = value: builtins.isString value && builtins.match "[A-Za-z0-9_-]+" value != null;

  isValidRetentionDuration =
    value:
    builtins.isString value
    && (
      value == "0" || builtins.match "\\+?([0-9]+(\\.[0-9]+)?(ns|us|µs|μs|ms|s|m|h|d))+" value != null
    );

  isPositiveRetentionDuration =
    value: isValidRetentionDuration value && builtins.match ".*[1-9].*" value != null;

  isValidOrigin =
    raw:
    hasNoWhitespaceOrControl raw
    && (
      let
        schemeMatch = builtins.match "(https?)://(.+)" raw;
        authority = if schemeMatch == null then "" else builtins.elemAt schemeMatch 1;
      in
      schemeMatch != null
      && !(hasInfix "/" authority)
      && !(hasInfix "?" authority)
      && !(hasInfix "#" authority)
    );

  isStorePathStr = value: hasPrefix builtins.storeDir (toString value);

  isExternalPlugin = value: builtins.isAttrs value && (value._isExternalPlugin or false);

  collectExternalPlugins =
    path: value:
    if isExternalPlugin value then
      [
        {
          inherit path;
          plugin = value;
        }
      ]
    else if builtins.isAttrs value && !isDerivation value then
      concatLists (
        mapAttrsToList (
          name: child: if hasPrefix "_" name then [ ] else collectExternalPlugins (path ++ [ name ]) child
        ) value
      )
    else
      [ ];
in
{
  inherit
    collectExternalPlugins
    hasNoWhitespaceOrControl
    isExternalPlugin
    isNonEmptyStr
    isPositiveRetentionDuration
    isStorePathStr
    isValidEnvVarName
    isValidLeafUrl
    isValidNodeId
    isValidOrigin
    isValidPeerUrl
    isValidPortStr
    isValidRetentionDuration
    isValidStreamName
    ;
}
