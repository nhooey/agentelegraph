package config

import (
	"errors"
	"fmt"
	"math"
	"strconv"
	"strings"
	"time"

	"github.com/gobwas/glob"

	"github.com/nhooey/agentelegraph/internal/core/retention"
)

const dayDuration = 24 * time.Hour

// ParseRetentionDuration parses a non-negative duration string supporting day suffixes
// (`d`, e.g. "30d", "1.5d", "7d12h") alongside standard Go time.ParseDuration units.
func ParseRetentionDuration(raw string) (time.Duration, error) {
	if raw == "" || strings.TrimSpace(raw) != raw {
		return 0, errors.New("duration must be non-empty without leading or trailing whitespace")
	}
	if strings.HasPrefix(raw, "-") {
		return 0, errors.New("duration must be non-negative")
	}
	if raw == "0" {
		return 0, nil
	}

	s := raw
	if strings.HasPrefix(s, "+") {
		s = s[1:]
		if s == "" {
			return 0, errors.New("invalid duration")
		}
	}

	var total time.Duration
	for len(s) > 0 {
		// Parse numeric prefix: digits with optional single decimal point.
		numEnd := 0
		dotCount := 0
		digitCount := 0
		for numEnd < len(s) {
			b := s[numEnd]
			if b >= '0' && b <= '9' {
				digitCount++
				numEnd++
				continue
			}
			if b == '.' && dotCount == 0 {
				dotCount++
				numEnd++
				continue
			}
			break
		}
		if digitCount == 0 {
			return 0, fmt.Errorf("invalid duration %q: expected numeric value", raw)
		}
		numStr := s[:numEnd]
		s = s[numEnd:]

		// Parse unit suffix: all non-digit, non-dot characters until next segment.
		unitEnd := 0
		for unitEnd < len(s) {
			b := s[unitEnd]
			if (b >= '0' && b <= '9') || b == '.' {
				break
			}
			unitEnd++
		}
		if unitEnd == 0 {
			return 0, fmt.Errorf("invalid duration %q: missing unit", raw)
		}
		unitStr := s[:unitEnd]
		s = s[unitEnd:]

		var seg time.Duration
		if unitStr == "d" {
			d, err := parseDaysSegment(numStr, raw)
			if err != nil {
				return 0, err
			}
			seg = d
		} else {
			d, err := time.ParseDuration(numStr + unitStr)
			if err != nil {
				return 0, fmt.Errorf("invalid duration %q: %w", raw, err)
			}
			if d < 0 {
				return 0, fmt.Errorf("invalid duration %q: duration must be non-negative", raw)
			}
			seg = d
		}

		if total > math.MaxInt64-seg {
			return 0, fmt.Errorf("invalid duration %q: duration overflows int64 nanoseconds", raw)
		}
		total += seg
	}

	return total, nil
}

func parseDaysSegment(numStr, raw string) (time.Duration, error) {
	if !strings.Contains(numStr, ".") {
		days, err := strconv.ParseInt(numStr, 10, 64)
		if err != nil || days < 0 || days > math.MaxInt64/int64(dayDuration) {
			return 0, fmt.Errorf("invalid duration %q: day value overflows int64 nanoseconds", raw)
		}
		return time.Duration(days) * dayDuration, nil
	}
	f, err := strconv.ParseFloat(numStr, 64)
	if err != nil || math.IsNaN(f) || math.IsInf(f, 0) || f < 0 {
		return 0, fmt.Errorf("invalid duration %q: invalid day value", raw)
	}
	ns := f * float64(dayDuration)
	if ns >= float64(math.MaxInt64) {
		return 0, fmt.Errorf("invalid duration %q: day value overflows int64 nanoseconds", raw)
	}
	return time.Duration(ns), nil
}

// CompileRetentionPolicy validates cfg and compiles it into an immutable retention.Policy.
func CompileRetentionPolicy(cfg StorageArchiveConfig) (retention.Policy, error) {
	minAge, err := ParseRetentionDuration(cfg.MinAge)
	if err != nil {
		return retention.Policy{}, invalidValue("storage.archive.min_age", cfg.MinAge, err.Error())
	}
	maxAge, err := ParseRetentionDuration(cfg.MaxAge)
	if err != nil {
		return retention.Policy{}, invalidValue("storage.archive.max_age", cfg.MaxAge, err.Error())
	}
	if minAge > maxAge {
		return retention.Policy{}, invalidValue(
			"storage.archive.min_age",
			cfg.MinAge,
			fmt.Sprintf("must be <= storage.archive.max_age (%s)", cfg.MaxAge),
		)
	}
	if math.IsNaN(cfg.TargetRatio) || math.IsInf(cfg.TargetRatio, 0) || cfg.TargetRatio <= 0 || cfg.TargetRatio >= 1 {
		return retention.Policy{}, invalidValue(
			"storage.archive.target_ratio",
			fmt.Sprintf("%v", cfg.TargetRatio),
			"must be strictly between 0 and 1 (0 < target_ratio < 1)",
		)
	}
	var mode retention.Mode
	switch cfg.Mode {
	case ArchiveRetentionModeAny:
		mode = retention.ModeAny
	case ArchiveRetentionModeAll:
		mode = retention.ModeAll
	default:
		return retention.Policy{}, invalidValue("storage.archive.mode", string(cfg.Mode), `must be "any" or "all"`)
	}

	rules := make([]retention.RuleSpec, 0, len(cfg.Rules))
	for i, rule := range cfg.Rules {
		prefix := fmt.Sprintf("storage.archive.rules[%d]", i)
		if rule.WhenAge == nil && rule.WhenSizeBytes == nil && rule.WhenCount == nil && rule.MatchSession == nil && rule.MatchThread == nil {
			return retention.Policy{}, invalidValue(prefix, "{}", "rule must specify at least one condition or matcher")
		}
		var spec retention.RuleSpec
		if rule.WhenAge != nil {
			d, err := ParseRetentionDuration(*rule.WhenAge)
			if err != nil {
				return retention.Policy{}, invalidValue(prefix+".when_age", *rule.WhenAge, err.Error())
			}
			spec.WhenAge = &d
		}
		if rule.WhenSizeBytes != nil {
			if *rule.WhenSizeBytes == 0 {
				return retention.Policy{}, invalidValue(prefix+".when_size_bytes", "0", "must be >= 1")
			}
			v := *rule.WhenSizeBytes
			spec.WhenSizeBytes = &v
		}
		if rule.WhenCount != nil {
			if *rule.WhenCount == 0 {
				return retention.Policy{}, invalidValue(prefix+".when_count", "0", "must be >= 1")
			}
			v := *rule.WhenCount
			spec.WhenCount = &v
		}
		if rule.MatchSession != nil {
			pat := *rule.MatchSession
			if strings.TrimSpace(pat) == "" {
				return retention.Policy{}, invalidValue(prefix+".match_session", pat, "must not be empty")
			}
			if _, err := glob.Compile(pat); err != nil {
				return retention.Policy{}, &ConfigError{
					Key:    prefix + ".match_session",
					Value:  pat,
					Reason: fmt.Sprintf("invalid glob pattern: %v", err),
					Cause:  err,
				}
			}
			spec.MatchSession = &pat
		}
		if rule.MatchThread != nil {
			pat := *rule.MatchThread
			if strings.TrimSpace(pat) == "" {
				return retention.Policy{}, invalidValue(prefix+".match_thread", pat, "must not be empty")
			}
			if _, err := glob.Compile(pat); err != nil {
				return retention.Policy{}, &ConfigError{
					Key:    prefix + ".match_thread",
					Value:  pat,
					Reason: fmt.Sprintf("invalid glob pattern: %v", err),
					Cause:  err,
				}
			}
			spec.MatchThread = &pat
		}
		rules = append(rules, spec)
	}

	policy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            minAge,
		MaxAge:            maxAge,
		MaxActiveBytes:    cfg.MaxActiveBytes,
		MaxActiveMessages: cfg.MaxActiveMessages,
		TargetRatio:       cfg.TargetRatio,
		Mode:              mode,
		Rules:             rules,
	})
	if err != nil {
		return retention.Policy{}, &ConfigError{
			Key:    "storage.archive",
			Reason: err.Error(),
			Cause:  err,
		}
	}
	return policy, nil
}

func validateStorageExtensions(s StorageConfig) error {
	if strings.TrimSpace(s.BboltPath) == "" {
		return invalidValue("storage.bbolt_path", s.BboltPath, "must not be empty")
	}
	if strings.ContainsRune(s.BboltPath, 0) {
		return invalidValue("storage.bbolt_path", strings.ReplaceAll(s.BboltPath, "\x00", `\0`), "must not contain NUL bytes")
	}
	return validateStorageArchiveConfig(s.Archive)
}

func validateStorageArchiveConfig(a StorageArchiveConfig) error {
	if strings.TrimSpace(a.Dir) == "" {
		return invalidValue("storage.archive.dir", a.Dir, "must not be empty")
	}
	if strings.ContainsRune(a.Dir, 0) {
		return invalidValue("storage.archive.dir", strings.ReplaceAll(a.Dir, "\x00", `\0`), "must not contain NUL bytes")
	}
	sweepInterval, err := ParseRetentionDuration(a.SweepInterval)
	if err != nil {
		return invalidValue("storage.archive.sweep_interval", a.SweepInterval, err.Error())
	}
	if sweepInterval <= 0 {
		return invalidValue("storage.archive.sweep_interval", a.SweepInterval, "must be > 0")
	}
	if math.IsNaN(a.CompactMinReclaimRatio) || math.IsInf(a.CompactMinReclaimRatio, 0) || a.CompactMinReclaimRatio < 0 || a.CompactMinReclaimRatio > 1 {
		return invalidValue(
			"storage.archive.compact_min_reclaim_ratio",
			fmt.Sprintf("%v", a.CompactMinReclaimRatio),
			"must be in 0..=1",
		)
	}
	_, err = CompileRetentionPolicy(a)
	return err
}
