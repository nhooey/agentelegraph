package core

import "testing"

func TestShellQuote(t *testing.T) {
	cases := []struct {
		raw  string
		want string
	}{
		{raw: "", want: "''"},
		{raw: "/nix/store/abc123-agentelegraph/bin/agentelegraph", want: "/nix/store/abc123-agentelegraph/bin/agentelegraph"},
		{raw: "/opt/foo+bar/bin/agy", want: "/opt/foo+bar/bin/agy"},
		{raw: "--conversation=conv-1", want: "--conversation=conv-1"},
		{raw: "FOO=bar", want: "'FOO=bar'"},
		{raw: `/opt/my "dir"/bin/agentelegraph`, want: `'/opt/my "dir"/bin/agentelegraph'`},
		{raw: "it's a path", want: `'it'\''s a path'`},
		{raw: "a&b<c>", want: "'a&b<c>'"},
	}

	for _, tc := range cases {
		if got := ShellQuote(tc.raw); got != tc.want {
			t.Errorf("ShellQuote(%q) = %q, want %q", tc.raw, got, tc.want)
		}
	}
}
