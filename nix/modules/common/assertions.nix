{ lib }:
let
  inherit (lib)
    concatLists
    hasPrefix
    mapAttrsToList
    optional
    ;

  isStorePathStr = value: hasPrefix builtins.storeDir (toString value);

  mkOutsideStoreAssertion =
    {
      optionPath,
      value,
      kind,
    }:
    optional (value != null) {
      assertion = !(isStorePathStr value);
      message = "${optionPath} must reference a ${kind} outside ${builtins.storeDir}.";
    };

  mkAssertions =
    cfg:
    let
      staticPaths = [
        {
          optionPath = "services.agentelegraph.server.adminTokenFile";
          value = (cfg.server or { }).adminTokenFile or null;
          kind = "runtime secret file";
        }
        {
          optionPath = "services.agentelegraph.federation.nats.storeDir";
          value = ((cfg.federation or { }).nats or { }).storeDir or null;
          kind = "writable runtime directory";
        }
        {
          optionPath = "services.agentelegraph.tailscale.stateDir";
          value = (cfg.tailscale or { }).stateDir or null;
          kind = "writable runtime directory";
        }
        {
          optionPath = "services.agentelegraph.tailscale.authKeyFile";
          value = (cfg.tailscale or { }).authKeyFile or null;
          kind = "runtime secret file";
        }
        {
          optionPath = "services.agentelegraph.storage.bboltPath";
          value = (cfg.storage or { }).bboltPath or null;
          kind = "writable runtime file";
        }
        {
          optionPath = "services.agentelegraph.storage.archive.dir";
          value = ((cfg.storage or { }).archive or { }).dir or null;
          kind = "writable runtime directory";
        }
        {
          optionPath = "services.agentelegraph.eventLog.sinks.file.path";
          value = (((cfg.eventLog or { }).sinks or { }).file or { }).path or null;
          kind = "writable runtime file";
        }
      ];

      identityPaths = mapAttrsToList (name: identity: {
        optionPath = "services.agentelegraph.sessions.identities.${name}.secretFile";
        value = identity.secretFile or null;
        kind = "runtime secret file";
      }) ((cfg.sessions or { }).identities or { });

      peerPaths = mapAttrsToList (peerId: peer: {
        optionPath = "services.agentelegraph.federation.peers.${peerId}.secretFile";
        value = peer.secretFile or null;
        kind = "runtime secret file";
      }) ((cfg.federation or { }).peers or { });

      ttlConflict =
        optional ((cfg.ttlSeconds or null) != null && ((cfg.sessions or { }).ttlSeconds or null) != null)
          {
            assertion = false;
            message = "services.agentelegraph.ttlSeconds and services.agentelegraph.sessions.ttlSeconds must not both be set; specify at most one.";
          };
    in
    ttlConflict
    ++ concatLists (map mkOutsideStoreAssertion (staticPaths ++ identityPaths ++ peerPaths));
in
{
  inherit isStorePathStr mkAssertions;
}
