package retention

import (
	"errors"
	"fmt"
	"math"
	"strings"
	"time"

	"github.com/gobwas/glob"

	"github.com/nhooey/agentelegraph/internal/core"
)

// Mode controls how age (max_age) and active-set watermarks (max_active_bytes,
// max_active_messages) combine to trigger archival.
type Mode string

const (
	// ModeAny archives eligible terminal messages when any configured trigger fires.
	ModeAny Mode = "any"
	// ModeAll archives eligible terminal messages only when both age (max_age)
	// and active-set watermark pressure (bytes or message count) are active.
	ModeAll Mode = "all"
)

// RuleSpec describes an uncompiled ordered retention rule.
type RuleSpec struct {
	WhenAge       *time.Duration
	WhenSizeBytes *uint64
	WhenCount     *uint64
	MatchSession  *string
	MatchThread   *string
}

// CompiledRule is a validated, pre-compiled ordered retention rule.
type CompiledRule struct {
	WhenAge       *time.Duration
	WhenSizeBytes *uint64
	WhenCount     *uint64
	MatchSession  *glob.Pattern
	MatchThread   *glob.Pattern
}

// PolicySpec describes an uncompiled retention policy.
type PolicySpec struct {
	MinAge            time.Duration
	MaxAge            time.Duration
	MaxActiveBytes    uint64
	MaxActiveMessages uint64
	TargetRatio       float64
	Mode              Mode
	Rules             []RuleSpec
}

// Policy is a validated, immutable retention policy ready for pure evaluation.
type Policy struct {
	MinAge            time.Duration
	MaxAge            time.Duration
	MaxActiveBytes    uint64
	MaxActiveMessages uint64
	TargetRatio       float64
	Mode              Mode
	Rules             []CompiledRule
}

// CompilePolicy validates spec and compiles any rule glob patterns into an immutable Policy.
func CompilePolicy(spec PolicySpec) (Policy, error) {
	if spec.MinAge < 0 {
		return Policy{}, errors.New("min_age must be >= 0")
	}
	if spec.MaxAge < 0 {
		return Policy{}, errors.New("max_age must be >= 0")
	}
	if spec.MinAge > spec.MaxAge {
		return Policy{}, fmt.Errorf("min_age (%s) must be <= max_age (%s)", spec.MinAge, spec.MaxAge)
	}
	if math.IsNaN(spec.TargetRatio) || math.IsInf(spec.TargetRatio, 0) || spec.TargetRatio <= 0 || spec.TargetRatio >= 1 {
		return Policy{}, fmt.Errorf("target_ratio (%v) must be strictly between 0 and 1", spec.TargetRatio)
	}
	switch spec.Mode {
	case ModeAny, ModeAll:
	default:
		return Policy{}, fmt.Errorf("unsupported retention mode %q (expected %q or %q)", spec.Mode, ModeAny, ModeAll)
	}

	compiledRules := make([]CompiledRule, 0, len(spec.Rules))
	for i, r := range spec.Rules {
		cr, err := compileRule(r)
		if err != nil {
			return Policy{}, fmt.Errorf("rules[%d]: %w", i, err)
		}
		compiledRules = append(compiledRules, cr)
	}

	return Policy{
		MinAge:            spec.MinAge,
		MaxAge:            spec.MaxAge,
		MaxActiveBytes:    spec.MaxActiveBytes,
		MaxActiveMessages: spec.MaxActiveMessages,
		TargetRatio:       spec.TargetRatio,
		Mode:              spec.Mode,
		Rules:             compiledRules,
	}, nil
}

func compileRule(r RuleSpec) (CompiledRule, error) {
	if r.WhenAge == nil && r.WhenSizeBytes == nil && r.WhenCount == nil && r.MatchSession == nil && r.MatchThread == nil {
		return CompiledRule{}, errors.New("rule must specify at least one condition or matcher")
	}

	var out CompiledRule
	if r.WhenAge != nil {
		if *r.WhenAge < 0 {
			return CompiledRule{}, fmt.Errorf("when_age (%s) must be >= 0", *r.WhenAge)
		}
		d := *r.WhenAge
		out.WhenAge = &d
	}
	if r.WhenSizeBytes != nil {
		if *r.WhenSizeBytes == 0 {
			return CompiledRule{}, errors.New("when_size_bytes must be >= 1")
		}
		v := *r.WhenSizeBytes
		out.WhenSizeBytes = &v
	}
	if r.WhenCount != nil {
		if *r.WhenCount == 0 {
			return CompiledRule{}, errors.New("when_count must be >= 1")
		}
		v := *r.WhenCount
		out.WhenCount = &v
	}
	if r.MatchSession != nil {
		pat := *r.MatchSession
		if strings.TrimSpace(pat) == "" {
			return CompiledRule{}, errors.New("match_session must not be empty")
		}
		compiled, err := core.CompileGlob(pat)
		if err != nil {
			return CompiledRule{}, fmt.Errorf("invalid match_session glob %q: %w", pat, err)
		}
		out.MatchSession = compiled
	}
	if r.MatchThread != nil {
		pat := *r.MatchThread
		if strings.TrimSpace(pat) == "" {
			return CompiledRule{}, errors.New("match_thread must not be empty")
		}
		compiled, err := core.CompileGlob(pat)
		if err != nil {
			return CompiledRule{}, fmt.Errorf("invalid match_thread glob %q: %w", pat, err)
		}
		out.MatchThread = compiled
	}
	return out, nil
}
