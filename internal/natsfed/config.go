package natsfed

import (
	"fmt"
	"net/url"
	"os"
	"slices"

	"github.com/nats-io/nats-server/v2/server"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
)

type resolvedPeer struct {
	NodeID        core.NodeId
	LeafURL       string
	Secret        core.SessionSecret
	Via           *core.NodeId
	TrustedRelay  bool
	RelayForNodes map[core.NodeId]struct{}
}

func (p resolvedPeer) allowsRelayOrigin(origin core.NodeId) bool {
	if !p.TrustedRelay {
		return false
	}
	_, ok := p.RelayForNodes[origin]
	return ok
}

func resolvePeers(
	fedCfg config.FederationConfig,
	homeDir string,
	readEnv func(string) (string, bool),
	readFile func(string) (string, error),
) (map[core.NodeId]resolvedPeer, error) {
	if readEnv == nil {
		readEnv = os.LookupEnv
	}
	if readFile == nil {
		readFile = func(path string) (string, error) {
			data, err := os.ReadFile(path)
			if err != nil {
				return "", err
			}
			return string(data), nil
		}
	}

	out := make(map[core.NodeId]resolvedPeer, len(fedCfg.Peers))
	peerNames := make([]string, 0, len(fedCfg.Peers))
	for name := range fedCfg.Peers {
		peerNames = append(peerNames, name)
	}
	slices.Sort(peerNames)

	for _, name := range peerNames {
		raw := fedCfg.Peers[name]
		peerID, err := core.ParseNodeId(name)
		if err != nil {
			return nil, fmt.Errorf("invalid federation peer node_id %q: %w", name, err)
		}
		if err := config.ValidatePeerLeafURL("leaf_url", raw.LeafURL); err != nil {
			return nil, fmt.Errorf("invalid leaf_url for peer %q: %w", name, err)
		}
		leafURL := raw.LeafURL
		secSrc, err := raw.SecretSource()
		if err != nil {
			return nil, fmt.Errorf("secret source for peer %q: %w", name, err)
		}
		sec, err := secSrc.ResolveWith(homeDir, readEnv, readFile)
		if err != nil {
			return nil, fmt.Errorf("resolve secret for peer %q: %w", name, err)
		}
		var via *core.NodeId
		if raw.Via != nil {
			parsedVia, viaErr := core.ParseNodeId(*raw.Via)
			if viaErr != nil {
				return nil, fmt.Errorf("invalid via relay %q for peer %q: %w", *raw.Via, name, viaErr)
			}
			via = &parsedVia
		}
		relayOrigins := make(map[core.NodeId]struct{}, len(raw.RelayForNodes))
		for _, orig := range raw.RelayForNodes {
			parsedOrig, origErr := core.ParseNodeId(orig)
			if origErr != nil {
				return nil, fmt.Errorf("invalid relay_for_nodes entry %q for peer %q: %w", orig, name, origErr)
			}
			relayOrigins[parsedOrig] = struct{}{}
		}
		out[peerID] = resolvedPeer{
			NodeID:        peerID,
			LeafURL:       leafURL,
			Secret:        sec,
			Via:           via,
			TrustedRelay:  raw.TrustedRelay,
			RelayForNodes: relayOrigins,
		}
	}
	return out, nil
}

// BuildLeafNodeUsers constructs per-peer NATS LeafNode user credentials and strict
// subject-prefix ACLs (`ag.fed.<peer_node>.>`, plus allow-listed `relay_for_nodes`
// exclusively for `trusted_relay: true` peers).
func BuildLeafNodeUsers(
	localNode core.NodeId,
	mode config.FederationMode,
	peers map[core.NodeId]resolvedPeer,
) []*server.User {
	ids := sortedNodeIDs(peers)
	users := make([]*server.User, 0, len(ids))

	for _, peerID := range ids {
		peer := peers[peerID]

		pubAllow := []string{
			fmt.Sprintf("%s.%s.>", SubjectPrefix, peerID.String()),
			"_INBOX.>",
			fmt.Sprintf("$JS.%s.API.>", localNode.String()),
			fmt.Sprintf("$JS.ACK.%s.>", StreamFedOut),
			"$JS.FC.>",
		}
		if mode == config.FederationModeRelay {
			pubAllow = append(pubAllow, fmt.Sprintf("$JS.ACK.%s.>", StreamFedRelay))
		}
		if peer.TrustedRelay {
			relayOrigins := sortedNodeIDSet(peer.RelayForNodes)
			for _, orig := range relayOrigins {
				pubAllow = append(pubAllow, fmt.Sprintf("%s.%s.>", SubjectPrefix, orig.String()))
			}
		}

		subAllow := []string{
			"_INBOX.>",
			fmt.Sprintf("%s.*.%s.>", SubjectPrefix, peerID.String()),
			fmt.Sprintf("$JS.%s.API.>", peerID.String()),
			"$JS.ACK.>",
			"$JS.FC.>",
		}

		users = append(users, &server.User{
			Username: peerID.String(),
			Password: peer.Secret.Expose(),
			Permissions: &server.Permissions{
				Publish:   &server.SubjectPermission{Allow: pubAllow},
				Subscribe: &server.SubjectPermission{Allow: subAllow},
			},
		})
	}
	return users
}

// BuildLeafNodeRemotes constructs outbound RemoteLeafOpts for directly dialed peers and relays.
// Relay nodes accept outbound peer Leaf Node connections and do not dial peers.
func BuildLeafNodeRemotes(
	localNode core.NodeId,
	mode config.FederationMode,
	peers map[core.NodeId]resolvedPeer,
	defaultRelay *core.NodeId,
) ([]*server.RemoteLeafOpts, error) {
	if mode != config.FederationModePeer {
		return nil, nil
	}

	ids := sortedNodeIDs(peers)
	var remotes []*server.RemoteLeafOpts
	for _, peerID := range ids {
		peer := peers[peerID]
		if !shouldDialPeer(peer, defaultRelay) {
			continue
		}
		parsedURL, err := url.Parse(peer.LeafURL)
		if err != nil {
			return nil, fmt.Errorf("parse leaf_url for peer %q: %w", peerID, err)
		}
		parsedURL.User = url.UserPassword(localNode.String(), peer.Secret.Expose())
		remotes = append(remotes, &server.RemoteLeafOpts{
			URLs:                    []*url.URL{parsedURL},
			DenyExports:             []string{"ag.events.>", "ag.fed.>"},
			DenyImports:             []string{"ag.events.>", "ag.fed.>"},
			LocalIsolation:          true,
			RequestIsolation:        true,
			IgnoreDiscoveredServers: true,
		})
	}
	return remotes, nil
}

func shouldDialPeer(peer resolvedPeer, defaultRelay *core.NodeId) bool {
	if peer.TrustedRelay {
		return true
	}
	if peer.Via != nil {
		return false
	}
	if defaultRelay != nil && *defaultRelay != peer.NodeID {
		return false
	}
	return true
}

// OutboundPeerTargets returns the map of peer NodeID -> resolved LeafURL for every peer
// that embedded NATS LeafNode remotes will dial under fedCfg (empty for disabled/relay modes).
func OutboundPeerTargets(fedCfg config.FederationConfig) (map[core.NodeId]string, error) {
	if fedCfg.Mode != config.FederationModePeer {
		return nil, nil
	}
	var defaultRelay *core.NodeId
	if fedCfg.DefaultRelay != nil {
		dr, err := core.ParseNodeId(*fedCfg.DefaultRelay)
		if err != nil {
			return nil, fmt.Errorf("invalid federation.default_relay: %w", err)
		}
		defaultRelay = &dr
	}

	targets := map[core.NodeId]string{}
	peerNames := make([]string, 0, len(fedCfg.Peers))
	for name := range fedCfg.Peers {
		peerNames = append(peerNames, name)
	}
	slices.Sort(peerNames)

	for _, name := range peerNames {
		raw := fedCfg.Peers[name]
		peerID, err := core.ParseNodeId(name)
		if err != nil {
			return nil, fmt.Errorf("invalid federation peer node_id %q: %w", name, err)
		}
		var via *core.NodeId
		if raw.Via != nil {
			parsedVia, viaErr := core.ParseNodeId(*raw.Via)
			if viaErr != nil {
				return nil, fmt.Errorf("invalid via relay %q for peer %q: %w", *raw.Via, name, viaErr)
			}
			via = &parsedVia
		}
		rp := resolvedPeer{
			NodeID:       peerID,
			Via:          via,
			TrustedRelay: raw.TrustedRelay,
		}
		if !shouldDialPeer(rp, defaultRelay) {
			continue
		}
		if err := config.ValidatePeerLeafURL("leaf_url", raw.LeafURL); err != nil {
			return nil, fmt.Errorf("invalid leaf_url for peer %q: %w", name, err)
		}
		targets[peerID] = raw.LeafURL
	}
	return targets, nil
}

func buildRelaySubjects(localNode core.NodeId, peers map[core.NodeId]resolvedPeer) []string {
	ids := sortedNodeIDs(peers)
	var subjects []string
	for _, from := range ids {
		if from == localNode {
			continue
		}
		for _, to := range ids {
			if to == localNode || to == from {
				continue
			}
			subjects = append(subjects, fmt.Sprintf("%s.%s.%s.>", SubjectPrefix, from.String(), to.String()))
		}
	}
	return subjects
}

func sortedNodeIDs[V any](m map[core.NodeId]V) []core.NodeId {
	out := make([]core.NodeId, 0, len(m))
	for id := range m {
		out = append(out, id)
	}
	slices.SortFunc(out, func(a, b core.NodeId) int {
		if a.String() < b.String() {
			return -1
		}
		if a.String() > b.String() {
			return 1
		}
		return 0
	})
	return out
}

func sortedNodeIDSet(m map[core.NodeId]struct{}) []core.NodeId {
	return sortedNodeIDs(m)
}
