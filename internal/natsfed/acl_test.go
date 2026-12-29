package natsfed

import (
	"slices"
	"testing"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
)

func TestBuildLeafNodeUsersStrictSubjectPrefixACLs(t *testing.T) {
	local, _ := core.ParseNodeId("laptop-b")
	peerA, _ := core.ParseNodeId("laptop-a")
	relay, _ := core.ParseNodeId("relay-1")
	peerC, _ := core.ParseNodeId("laptop-c")
	secA, _ := core.ParseSessionSecret("secret-a")
	secR, _ := core.ParseSessionSecret("secret-r")

	peers := map[core.NodeId]resolvedPeer{
		peerA: {
			NodeID:       peerA,
			LeafURL:      "nats://127.0.0.1:7422",
			Secret:       secA,
			TrustedRelay: false,
			// Even if somehow populated, non-trusted peers must NOT gain relay publish prefixes.
			RelayForNodes: map[core.NodeId]struct{}{peerC: {}},
		},
		relay: {
			NodeID:        relay,
			LeafURL:       "nats://127.0.0.1:7423",
			Secret:        secR,
			TrustedRelay:  true,
			RelayForNodes: map[core.NodeId]struct{}{peerC: {}},
		},
	}

	users := BuildLeafNodeUsers(local, config.FederationModePeer, peers)
	if len(users) != 2 {
		t.Fatalf("expected 2 leaf users, got %d", len(users))
	}

	byName := map[string]*struct {
		pub []string
		sub []string
	}{}
	for _, u := range users {
		byName[u.Username] = &struct {
			pub []string
			sub []string
		}{
			pub: u.Permissions.Publish.Allow,
			sub: u.Permissions.Subscribe.Allow,
		}
	}

	aPerms := byName["laptop-a"]
	if !slices.Contains(aPerms.pub, "ag.fed.laptop-a.>") {
		t.Fatalf("laptop-a missing own publish prefix: %v", aPerms.pub)
	}
	if slices.Contains(aPerms.pub, "ag.fed.laptop-c.>") {
		t.Fatalf("non-trusted peer laptop-a must NOT have relay publish prefix ag.fed.laptop-c.>: %v", aPerms.pub)
	}
	if slices.Contains(aPerms.pub, "ag.events.>") {
		t.Fatalf("leaf user must never be allowed to publish ag.events.>: %v", aPerms.pub)
	}

	rPerms := byName["relay-1"]
	if !slices.Contains(rPerms.pub, "ag.fed.relay-1.>") || !slices.Contains(rPerms.pub, "ag.fed.laptop-c.>") {
		t.Fatalf("trusted relay-1 missing expected publish prefixes: %v", rPerms.pub)
	}
}
