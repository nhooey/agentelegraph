// Package broker implements the stateful BrokerService coordinator: injectable Clock,
// WakeupHub, StaticIdentities, argv-only WakeRunner, supervised AlertSweeper, unified
// notifyLocalArrival fan-out, and CloudEvents EventDispatcher emission.
package broker

import (
	"math"
	"sync/atomic"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
)

// Clock is the effect boundary providing current Unix timestamps in milliseconds.
type Clock interface {
	NowMs() (core.TimestampMs, error)
}

// SystemClock is the production Clock backed by time.Now().
type SystemClock struct{}

// NowMs returns the current system Unix timestamp in milliseconds.
func (SystemClock) NowMs() (core.TimestampMs, error) {
	return core.NewTimestampMs(time.Now().UnixMilli())
}

// ManualClock is a thread-safe deterministic Clock test double supporting atomic
// timestamp reads and advances without wall-clock sleeps.
type ManualClock struct {
	nowMs   *atomic.Int64
	initial core.TimestampMs
}

// NewManualClock creates a ManualClock initialized to initial.
func NewManualClock(initial core.TimestampMs) *ManualClock {
	v := &atomic.Int64{}
	v.Store(initial.Int64())
	return &ManualClock{
		nowMs:   v,
		initial: initial,
	}
}

// NewManualClockMillis validates ms and creates a ManualClock initialized to ms.
func NewManualClockMillis(ms int64) (*ManualClock, error) {
	ts, err := core.NewTimestampMs(ms)
	if err != nil {
		return nil, err
	}
	return NewManualClock(ts), nil
}

// NowMs implements Clock.
func (c *ManualClock) NowMs() (core.TimestampMs, error) {
	return core.NewTimestampMs(c.nowMs.Load())
}

// Current returns the current manual timestamp.
func (c *ManualClock) Current() core.TimestampMs {
	ts, err := core.NewTimestampMs(c.nowMs.Load())
	if err != nil {
		return c.initial
	}
	return ts
}

// Set atomically sets the clock to ts.
func (c *ManualClock) Set(ts core.TimestampMs) {
	c.nowMs.Store(ts.Int64())
}

// SetMillis validates ms and atomically sets the clock.
func (c *ManualClock) SetMillis(ms int64) (core.TimestampMs, error) {
	ts, err := core.NewTimestampMs(ms)
	if err != nil {
		return core.TimestampMs{}, err
	}
	c.Set(ts)
	return ts, nil
}

// AdvanceMs atomically advances the clock by deltaMs milliseconds with saturation.
func (c *ManualClock) AdvanceMs(deltaMs uint64) core.TimestampMs {
	var delta int64
	if deltaMs > math.MaxInt64 {
		delta = math.MaxInt64
	} else {
		delta = int64(deltaMs)
	}
	for {
		cur := c.nowMs.Load()
		var next int64
		if cur > math.MaxInt64-delta {
			next = math.MaxInt64
		} else {
			next = cur + delta
		}
		if next < 0 {
			next = 0
		}
		if c.nowMs.CompareAndSwap(cur, next) {
			ts, err := core.NewTimestampMs(next)
			if err != nil {
				return c.initial
			}
			return ts
		}
	}
}

// AdvanceSecs atomically advances the clock by deltaSecs seconds.
func (c *ManualClock) AdvanceSecs(deltaSecs uint64) core.TimestampMs {
	if deltaSecs > math.MaxUint64/1_000 {
		return c.AdvanceMs(math.MaxUint64)
	}
	return c.AdvanceMs(deltaSecs * 1_000)
}

// Advance atomically advances the clock by d.
func (c *ManualClock) Advance(d time.Duration) core.TimestampMs {
	if d <= 0 {
		return c.Current()
	}
	return c.AdvanceMs(uint64(d.Milliseconds()))
}
