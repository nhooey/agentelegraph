package core_test

import (
	"fmt"
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/core"
)

func TestNodeIdValidation(t *testing.T) {
	valid := []string{"a", "0", "laptop-1", "mac-mini-01", strings.Repeat("a", core.MaxNodeIDLen)}
	for _, raw := range valid {
		id, err := core.ParseNodeId(raw)
		if err != nil {
			t.Fatalf("ParseNodeId(%q) unexpected error: %v", raw, err)
		}
		if id.String() != raw {
			t.Fatalf("ParseNodeId(%q) = %q", raw, id.String())
		}
	}

	invalid := []string{
		"",
		"_broker",
		"-leading",
		"trailing-",
		"UpperCase",
		"with space",
		"with\tcontrol",
		"has@at",
		"has*star",
		"has?q",
		"has.dot",
		"has_under",
		strings.Repeat("a", core.MaxNodeIDLen+1),
	}
	for _, raw := range invalid {
		if _, err := core.ParseNodeId(raw); !core.HasErrorCode(err, core.ErrCodeInvalidNodeID) {
			t.Fatalf("ParseNodeId(%q) expected InvalidNodeID, got %v", raw, err)
		}
	}
}

func TestPeerAddressParsingAndNormalization(t *testing.T) {
	local, err := core.ParsePeerAddress("agnes")
	if err != nil {
		t.Fatalf("ParsePeerAddress(local): %v", err)
	}
	if !local.IsLocal() || local.IsRemote() || local.Session().String() != "agnes" || local.Node() != nil {
		t.Fatalf("unexpected local PeerAddress: %+v", local)
	}

	remote, err := core.ParsePeerAddress("hank@laptop-1")
	if err != nil {
		t.Fatalf("ParsePeerAddress(remote): %v", err)
	}
	if !remote.IsRemote() || remote.Session().String() != "hank" || remote.Node().String() != "laptop-1" {
		t.Fatalf("unexpected remote PeerAddress: %+v", remote)
	}
	if remote.String() != "hank@laptop-1" {
		t.Fatalf("remote.String() = %q", remote.String())
	}

	laptop1, _ := core.ParseNodeId("laptop-1")
	laptop2, _ := core.ParseNodeId("laptop-2")
	normalizedSelf := remote.NormalizeForLocalNode(&laptop1)
	if !normalizedSelf.IsLocal() || normalizedSelf.Session().String() != "hank" {
		t.Fatalf("expected self-node normalization to Local(hank), got %+v", normalizedSelf)
	}
	normalizedOther := remote.NormalizeForLocalNode(&laptop2)
	if !normalizedOther.IsRemote() || normalizedOther.Node().String() != "laptop-1" {
		t.Fatalf("expected non-self node to stay Remote, got %+v", normalizedOther)
	}

	invalid := []string{"", "   ", "@laptop-1", "hank@", "hank @laptop-1", "a@b@c", "hank@Upper", "hank\x07@laptop-1"}
	for _, raw := range invalid {
		if _, err := core.ParsePeerAddress(raw); err == nil {
			t.Fatalf("ParsePeerAddress(%q) expected error", raw)
		}
	}
}

func TestEnvelopeIdUUIDv7OrderingAndBounds(t *testing.T) {
	t1, _ := core.NewTimestampMs(1_700_000_000_000)
	t2, _ := core.NewTimestampMs(1_700_000_000_500)

	e1, err := core.EnvelopeIdFromTimestampAndCounter(t1, 1)
	if err != nil {
		t.Fatalf("EnvelopeIdFromTimestampAndCounter t1/1: %v", err)
	}
	e2, err := core.EnvelopeIdFromTimestampAndCounter(t1, 2)
	if err != nil {
		t.Fatalf("EnvelopeIdFromTimestampAndCounter t1/2: %v", err)
	}
	e3, err := core.EnvelopeIdFromTimestampAndCounter(t2, 0)
	if err != nil {
		t.Fatalf("EnvelopeIdFromTimestampAndCounter t2/0: %v", err)
	}

	if !e1.IsV7() || !e2.IsV7() || !e3.IsV7() {
		t.Fatalf("expected all generated EnvelopeIds to be UUIDv7")
	}
	if e1.String() >= e2.String() || e2.String() >= e3.String() {
		t.Fatalf("expected strict lexicographical order: %s < %s < %s", e1, e2, e3)
	}
	extracted, ok := e1.TimestampMs()
	if !ok || extracted != t1 {
		t.Fatalf("TimestampMs() = (%v, %v), want %v", extracted, ok, t1)
	}

	gen, err := core.GenerateEnvelopeIdAt(t2)
	if err != nil || !gen.IsV7() {
		t.Fatalf("GenerateEnvelopeIdAt failed: %v", err)
	}

	parsed, err := core.ParseEnvelopeId(strings.ToUpper(e1.String()))
	if err != nil || parsed.String() != e1.String() {
		t.Fatalf("ParseEnvelopeId uppercase normalization failed: %v, %q", err, parsed.String())
	}

	if _, err := core.ParseEnvelopeId("00000000-0000-0000-0000-000000000000"); !core.HasErrorCode(err, core.ErrCodeInvalidEnvelopeID) {
		t.Fatalf("expected nil UUID rejection, got %v", err)
	}
	if _, err := core.ParseEnvelopeId("not-a-uuid"); !core.HasErrorCode(err, core.ErrCodeInvalidEnvelopeID) {
		t.Fatalf("expected malformed UUID rejection, got %v", err)
	}
	tooLarge, _ := core.NewTimestampMs(core.MaxEnvelopeTimestampMs + 1)
	if _, err := core.GenerateEnvelopeIdAt(tooLarge); !core.HasErrorCode(err, core.ErrCodeInvalidEnvelopeID) {
		t.Fatalf("expected >48-bit timestamp rejection, got %v", err)
	}
}

func TestSessionSecretRedactionAndConstantTimeCompare(t *testing.T) {
	secA, err := core.ParseSessionSecret("  super-secret-token-123  ")
	if err != nil {
		t.Fatalf("ParseSessionSecret: %v", err)
	}
	secB, _ := core.ParseSessionSecret("super-secret-token-123")
	secC, _ := core.ParseSessionSecret("different-secret-token")

	if !secA.ConstantTimeEqual(secB) {
		t.Fatalf("expected equal secrets to match")
	}
	if secA.ConstantTimeEqual(secC) {
		t.Fatalf("expected different secrets not to match")
	}
	if strings.Contains(fmt.Sprintf("%v %s %#v", secA, secA, secA), "super-secret-token-123") {
		t.Fatalf("SessionSecret leaked raw secret in formatting output")
	}
	if _, err := core.ParseSessionSecret("   "); !core.HasErrorCode(err, core.ErrCodeInvalidSessionSecret) {
		t.Fatalf("expected blank secret rejection")
	}
	if _, err := core.ParseSessionSecret("bad\x07secret"); !core.HasErrorCode(err, core.ErrCodeInvalidSessionSecret) {
		t.Fatalf("expected control char secret rejection")
	}
}

func TestGlobMatchAcrossSlashAndLiteralBrackets(t *testing.T) {
	cases := []struct {
		pattern string
		text    string
		want    bool
	}{
		{"*/agentelegraph", "/Users/dev/repos/agentelegraph", true},
		{"*/agentelegraph", "/Users/dev/repos/other", false},
		{"ephemeral-?", "ephemeral-1", true},
		{"ephemeral-?", "ephemeral-12", false},
		{"*@laptop-1", "hank@laptop-1", true},
		{"worker[1]*", "worker[1]-abc", true},
		{"worker[1]*", "worker1-abc", false},
		{"team{a,b}", "team{a,b}", true},
		{"team{a,b}", "teama", false},
	}
	for _, tc := range cases {
		if got := core.GlobMatch(tc.pattern, tc.text); got != tc.want {
			t.Fatalf("GlobMatch(%q, %q) = %v, want %v", tc.pattern, tc.text, got, tc.want)
		}
	}
}

func TestWorkspaceAndMessageMetadataValidation(t *testing.T) {
	if _, err := core.ParseWorkspace("/nix/store/abc-agentelegraph"); !core.HasErrorCode(err, core.ErrCodeNixStoreWorkspace) {
		t.Fatalf("expected /nix/store workspace rejection, got %v", err)
	}
	if _, err := core.ParseWorkspace("   "); !core.HasErrorCode(err, core.ErrCodeEmptyWorkspace) {
		t.Fatalf("expected empty workspace rejection, got %v", err)
	}
	if err := core.ValidateUserMessageMetadata(map[string]string{"agentelegraph.kind": "spoof"}); !core.HasErrorCode(err, core.ErrCodeInvalidMessageMetadata) {
		t.Fatalf("expected reserved prefix rejection, got %v", err)
	}
	if err := core.ValidateUserMessageMetadata(map[string]string{"from_session": "spoof"}); !core.HasErrorCode(err, core.ErrCodeInvalidMessageMetadata) {
		t.Fatalf("expected reserved key rejection, got %v", err)
	}
	if err := core.ValidateUserMessageMetadata(map[string]string{"priority": "high"}); err != nil {
		t.Fatalf("unexpected error for valid user metadata: %v", err)
	}
}
