package config_test

import (
	"strings"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core/retention"
)

func TestStorageArchiveShippedDefaults(t *testing.T) {
	eff, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults failed: %v", err)
	}
	if len(eff.Warnings) != 0 {
		t.Fatalf("expected zero warnings on shipped defaults, got %+v", eff.Warnings)
	}

	s := eff.Config.Storage
	if s.DBPath != "~/.local/share/agentelegraph/broker.sqlite3" {
		t.Fatalf("expected legacy storage.db_path preserved, got %q", s.DBPath)
	}
	if s.BusyTimeoutMs != 5000 || s.Synchronous != config.SqliteSynchronousFull {
		t.Fatalf("expected legacy sqlite storage defaults preserved, got busy=%d sync=%q", s.BusyTimeoutMs, s.Synchronous)
	}
	if s.BboltPath != "~/.local/share/agentelegraph/broker.bbolt" {
		t.Fatalf("unexpected storage.bbolt_path: %q", s.BboltPath)
	}
	if s.AutoMigrateSqlite {
		t.Fatalf("expected storage.auto_migrate_sqlite default false")
	}

	a := s.Archive
	if !a.Enabled {
		t.Fatalf("expected storage.archive.enabled default true")
	}
	if a.Dir != "~/.local/share/agentelegraph/archive" {
		t.Fatalf("unexpected storage.archive.dir: %q", a.Dir)
	}
	if !a.IncludeInQueries {
		t.Fatalf("expected storage.archive.include_in_queries default true")
	}
	if a.MinAge != "24h" || a.MaxAge != "30d" {
		t.Fatalf("unexpected min_age/max_age defaults: min=%q max=%q", a.MinAge, a.MaxAge)
	}
	if a.MaxActiveBytes != 67108864 || a.MaxActiveMessages != 50000 {
		t.Fatalf("unexpected watermark defaults: bytes=%d messages=%d", a.MaxActiveBytes, a.MaxActiveMessages)
	}
	if a.TargetRatio != 0.8 || a.Mode != config.ArchiveRetentionModeAny {
		t.Fatalf("unexpected target_ratio/mode defaults: ratio=%v mode=%q", a.TargetRatio, a.Mode)
	}
	if a.SweepInterval != "1h" {
		t.Fatalf("unexpected sweep_interval default: %q", a.SweepInterval)
	}
	if !a.CompactAfterArchive || a.CompactMinReclaimRatio != 0.25 {
		t.Fatalf("unexpected compaction defaults: enabled=%v ratio=%v", a.CompactAfterArchive, a.CompactMinReclaimRatio)
	}
	if len(a.Rules) != 0 {
		t.Fatalf("expected empty default rules, got %+v", a.Rules)
	}

	policy, err := config.CompileRetentionPolicy(a)
	if err != nil {
		t.Fatalf("CompileRetentionPolicy(defaults) failed: %v", err)
	}
	if policy.MinAge != 24*time.Hour || policy.MaxAge != 30*24*time.Hour {
		t.Fatalf("unexpected compiled durations: min=%s max=%s", policy.MinAge, policy.MaxAge)
	}
	if policy.Mode != retention.ModeAny || policy.TargetRatio != 0.8 {
		t.Fatalf("unexpected compiled policy: %+v", policy)
	}
}

func TestParseRetentionDuration(t *testing.T) {
	validCases := []struct {
		raw  string
		want time.Duration
	}{
		{raw: "0", want: 0},
		{raw: "0s", want: 0},
		{raw: "0d", want: 0},
		{raw: "24h", want: 24 * time.Hour},
		{raw: "30d", want: 30 * 24 * time.Hour},
		{raw: "1d12h", want: 36 * time.Hour},
		{raw: "0.5d", want: 12 * time.Hour},
		{raw: "7d30m15s", want: 7*24*time.Hour + 30*time.Minute + 15*time.Second},
		{raw: "500ms", want: 500 * time.Millisecond},
		{raw: "+2d", want: 48 * time.Hour},
	}
	for _, tc := range validCases {
		t.Run("valid_"+tc.raw, func(t *testing.T) {
			got, err := config.ParseRetentionDuration(tc.raw)
			if err != nil {
				t.Fatalf("ParseRetentionDuration(%q) unexpected error: %v", tc.raw, err)
			}
			if got != tc.want {
				t.Fatalf("ParseRetentionDuration(%q) = %s, want %s", tc.raw, got, tc.want)
			}
		})
	}

	invalidCases := []string{
		"",
		"   ",
		" 24h",
		"24h ",
		"-1h",
		"-30d",
		"30",
		"d",
		"30w",
		"30dd",
		"abc",
		"1000000d",
		"1.2.3d",
		"+",
	}
	for _, raw := range invalidCases {
		t.Run("invalid_"+raw, func(t *testing.T) {
			if got, err := config.ParseRetentionDuration(raw); err == nil {
				t.Fatalf("ParseRetentionDuration(%q) succeeded with %s; expected error", raw, got)
			}
		})
	}
}

func TestStorageConfigSchemaDeepMergeAndOverrides(t *testing.T) {
	validYAML := `
storage:
  db_path: "/tmp/legacy.sqlite3"
  busy_timeout_ms: 2500
  synchronous: normal
  bbolt_path: "/tmp/broker.bbolt"
  auto_migrate_sqlite: true
  archive:
    enabled: true
    dir: "/tmp/archive"
    include_in_queries: false
    min_age: "12h"
    max_age: "14d"
    max_active_bytes: 16777216
    max_active_messages: 10000
    target_ratio: 0.75
    mode: "all"
    sweep_interval: "30m"
    compact_after_archive: false
    compact_min_reclaim_ratio: 0.5
    rules:
      - match_session: "ephemeral-*"
        when_age: "2d"
      - match_thread: "ci/{build,test}-*"
        when_count: 500
        when_size_bytes: 1048576
`
	eff, err := config.LoadConfig(&config.NamedYAML{Label: "test", YAML: validYAML}, nil, config.FlagOverrides{})
	if err != nil {
		t.Fatalf("valid storage + archive config failed: %v", err)
	}
	s := eff.Config.Storage
	if s.BboltPath != "/tmp/broker.bbolt" || !s.AutoMigrateSqlite {
		t.Fatalf("unexpected storage overrides: %+v", s)
	}
	if s.Archive.Mode != config.ArchiveRetentionModeAll || s.Archive.TargetRatio != 0.75 || len(s.Archive.Rules) != 2 {
		t.Fatalf("unexpected storage.archive overrides: %+v", s.Archive)
	}
	if _, err := config.CompileRetentionPolicy(s.Archive); err != nil {
		t.Fatalf("CompileRetentionPolicy failed on valid override: %v", err)
	}
}

func TestStorageArchiveInvalidConfigFailFast(t *testing.T) {
	cases := []struct {
		name       string
		yaml       string
		wantSubstr string
	}{
		{
			name: "unknown key under storage preserves additionalProperties false",
			yaml: "storage:\n  unknown_storage_key: true\n",
		},
		{
			name: "unknown key under storage.archive",
			yaml: "storage:\n  archive:\n    bogus_archive_key: 1\n",
		},
		{
			name: "unknown key under storage.archive.rules",
			yaml: "storage:\n  archive:\n    rules:\n      - unknown_rule_field: \"x\"\n",
		},
		{
			name:       "min_age greater than max_age",
			yaml:       "storage:\n  archive:\n    min_age: \"40d\"\n    max_age: \"30d\"\n",
			wantSubstr: "storage.archive.min_age",
		},
		{
			name: "target_ratio zero",
			yaml: "storage:\n  archive:\n    target_ratio: 0\n",
		},
		{
			name: "target_ratio negative",
			yaml: "storage:\n  archive:\n    target_ratio: -0.1\n",
		},
		{
			name: "target_ratio one",
			yaml: "storage:\n  archive:\n    target_ratio: 1\n",
		},
		{
			name: "target_ratio above one",
			yaml: "storage:\n  archive:\n    target_ratio: 1.5\n",
		},
		{
			name: "unknown retention mode",
			yaml: "storage:\n  archive:\n    mode: \"either\"\n",
		},
		{
			name:       "invalid min_age duration",
			yaml:       "storage:\n  archive:\n    min_age: \"not-a-duration\"\n",
			wantSubstr: "storage.archive.min_age",
		},
		{
			name:       "invalid max_age duration",
			yaml:       "storage:\n  archive:\n    max_age: \"30w\"\n",
			wantSubstr: "storage.archive.max_age",
		},
		{
			name:       "negative min_age duration",
			yaml:       "storage:\n  archive:\n    min_age: \"-1h\"\n",
			wantSubstr: "storage.archive.min_age",
		},
		{
			name:       "zero sweep_interval",
			yaml:       "storage:\n  archive:\n    sweep_interval: \"0s\"\n",
			wantSubstr: "storage.archive.sweep_interval",
		},
		{
			name:       "invalid sweep_interval",
			yaml:       "storage:\n  archive:\n    sweep_interval: \"hourly\"\n",
			wantSubstr: "storage.archive.sweep_interval",
		},
		{
			name: "compact_min_reclaim_ratio above one",
			yaml: "storage:\n  archive:\n    compact_min_reclaim_ratio: 1.2\n",
		},
		{
			name:       "invalid match_session glob pattern",
			yaml:       "storage:\n  archive:\n    rules:\n      - match_session: \"[unclosed\"\n        when_age: \"2d\"\n",
			wantSubstr: "match_session",
		},
		{
			name:       "invalid match_thread glob pattern",
			yaml:       "storage:\n  archive:\n    rules:\n      - match_thread: \"{broken\"\n        when_age: \"2d\"\n",
			wantSubstr: "match_thread",
		},
		{
			name:       "invalid rule when_age duration",
			yaml:       "storage:\n  archive:\n    rules:\n      - when_age: \"7weeks\"\n",
			wantSubstr: "when_age",
		},
		{
			name: "zero rule when_count",
			yaml: "storage:\n  archive:\n    rules:\n      - when_count: 0\n",
		},
		{
			name: "zero rule when_size_bytes",
			yaml: "storage:\n  archive:\n    rules:\n      - when_size_bytes: 0\n",
		},
		{
			name:       "empty rule object",
			yaml:       "storage:\n  archive:\n    rules:\n      - {}\n",
			wantSubstr: "rules[0]",
		},
		{
			name: "empty bbolt_path",
			yaml: "storage:\n  bbolt_path: \"\"\n",
		},
		{
			name: "empty archive dir",
			yaml: "storage:\n  archive:\n    dir: \"\"\n",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			_, err := config.LoadConfig(&config.NamedYAML{Label: "test", YAML: tc.yaml}, nil, config.FlagOverrides{})
			if err == nil {
				t.Fatalf("expected config load error for %s", tc.name)
			}
			if tc.wantSubstr != "" && !strings.Contains(err.Error(), tc.wantSubstr) {
				t.Fatalf("error %q does not contain %q", err.Error(), tc.wantSubstr)
			}
		})
	}
}

func TestValidateConfigDirectRejectsInvalidArchivePolicy(t *testing.T) {
	eff, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults: %v", err)
	}

	badMode := eff.Config
	badMode.Storage.Archive.Mode = "bogus"
	if err := config.ValidateConfig(badMode); err == nil {
		t.Fatalf("expected ValidateConfig to reject unknown mode")
	}

	badRatio := eff.Config
	badRatio.Storage.Archive.TargetRatio = 1.0
	if err := config.ValidateConfig(badRatio); err == nil {
		t.Fatalf("expected ValidateConfig to reject target_ratio=1.0")
	}

	badOrder := eff.Config
	badOrder.Storage.Archive.MinAge = "10d"
	badOrder.Storage.Archive.MaxAge = "5d"
	if err := config.ValidateConfig(badOrder); err == nil {
		t.Fatalf("expected ValidateConfig to reject min_age > max_age")
	}
}

func TestDBPathFlagOverridesDefaultBboltPath(t *testing.T) {
	customPath := "/tmp/isolated-broker.db"
	eff, err := config.LoadConfig(nil, nil, config.FlagOverrides{DBPath: &customPath})
	if err != nil {
		t.Fatalf("LoadConfig with --db-path: %v", err)
	}
	if eff.Config.Storage.BboltPath != customPath {
		t.Fatalf("expected --db-path to override default bbolt_path to %q, got %q", customPath, eff.Config.Storage.BboltPath)
	}

	// Explicit user storage.bbolt_path must take precedence over --db-path.
	explicitYAML := &config.NamedYAML{
		Label: "explicit-bbolt",
		YAML:  "storage:\n  bbolt_path: \"/tmp/explicit.bbolt\"\n",
	}
	effExplicit, err := config.LoadConfig(explicitYAML, nil, config.FlagOverrides{DBPath: &customPath})
	if err != nil {
		t.Fatalf("LoadConfig with explicit bbolt_path: %v", err)
	}
	if effExplicit.Config.Storage.BboltPath != "/tmp/explicit.bbolt" {
		t.Fatalf("expected explicit bbolt_path preserved, got %q", effExplicit.Config.Storage.BboltPath)
	}

	// auto_migrate_sqlite: true must not overwrite bbolt_path with the SQLite source path.
	autoMigYAML := &config.NamedYAML{
		Label: "auto-migrate",
		YAML:  "storage:\n  auto_migrate_sqlite: true\n",
	}
	effMig, err := config.LoadConfig(autoMigYAML, nil, config.FlagOverrides{DBPath: &customPath})
	if err != nil {
		t.Fatalf("LoadConfig with auto_migrate_sqlite: %v", err)
	}
	if effMig.Config.Storage.BboltPath != "~/.local/share/agentelegraph/broker.bbolt" {
		t.Fatalf("expected default bbolt_path preserved when auto_migrate_sqlite=true, got %q", effMig.Config.Storage.BboltPath)
	}
}
