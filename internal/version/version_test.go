package version

import (
	"strings"
	"testing"
)

func TestVersionNonEmptyAndTrimmed(t *testing.T) {
	if Version == "" {
		t.Fatal("Version must not be empty")
	}
	if strings.TrimSpace(Version) != Version {
		t.Fatalf("Version %q must not have surrounding whitespace", Version)
	}
}
