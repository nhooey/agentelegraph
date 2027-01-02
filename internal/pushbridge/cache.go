package pushbridge

import "time"

const (
	// DefaultOwnershipCacheTTL is the default lifetime for cached conversation ownership checks.
	DefaultOwnershipCacheTTL = 5 * time.Minute

	// DefaultOwnershipCacheMaxEntries bounds the number of cached conversation ownership entries.
	DefaultOwnershipCacheMaxEntries = 256
)

type ownershipEntry struct {
	updatedAtMs int64
	owned       bool
	expiresAt   time.Time
	lastUsedAt  time.Time
	lastUsedSeq uint64
}

// OwnershipCache caches conversation ownership verification results with TTL expiration
// and bounded LRU capacity eviction.
type OwnershipCache struct {
	ttl        time.Duration
	maxEntries int
	accessSeq  uint64
	entries    map[string]ownershipEntry
}

// NewOwnershipCache creates a bounded OwnershipCache with the given TTL and capacity cap.
func NewOwnershipCache(ttl time.Duration, maxEntries int) *OwnershipCache {
	return &OwnershipCache{
		ttl:        ttl,
		maxEntries: maxEntries,
		entries:    make(map[string]ownershipEntry),
	}
}

// Get looks up a cached ownership result for conversationID at updatedAtMs.
// Expired entries are evicted immediately and treated as misses; mismatched updatedAtMs
// values are treated as misses so updated conversation state triggers re-verification.
func (c *OwnershipCache) Get(conversationID string, updatedAtMs int64, now time.Time) (bool, bool) {
	if c == nil || c.ttl <= 0 || c.maxEntries <= 0 {
		return false, false
	}
	entry, ok := c.entries[conversationID]
	if !ok {
		return false, false
	}
	if !now.Before(entry.expiresAt) {
		delete(c.entries, conversationID)
		return false, false
	}
	if entry.updatedAtMs != updatedAtMs {
		return false, false
	}
	c.accessSeq++
	entry.lastUsedAt = now
	entry.lastUsedSeq = c.accessSeq
	c.entries[conversationID] = entry
	return entry.owned, true
}

// Set stores an ownership result, evicting expired entries first and then the least-recently-used
// entry whenever adding a new key would exceed maxEntries.
func (c *OwnershipCache) Set(conversationID string, updatedAtMs int64, owned bool, now time.Time) {
	if c == nil || c.ttl <= 0 || c.maxEntries <= 0 {
		return
	}
	c.EvictExpired(now)
	if _, exists := c.entries[conversationID]; !exists {
		for len(c.entries) >= c.maxEntries {
			victim, ok := c.selectEvictionVictim()
			if !ok {
				break
			}
			delete(c.entries, victim)
		}
	}
	c.accessSeq++
	c.entries[conversationID] = ownershipEntry{
		updatedAtMs: updatedAtMs,
		owned:       owned,
		expiresAt:   now.Add(c.ttl),
		lastUsedAt:  now,
		lastUsedSeq: c.accessSeq,
	}
}

// EvictExpired removes all entries whose TTL has elapsed at now and returns the evicted count.
func (c *OwnershipCache) EvictExpired(now time.Time) int {
	if c == nil {
		return 0
	}
	evicted := 0
	for id, entry := range c.entries {
		if !now.Before(entry.expiresAt) {
			delete(c.entries, id)
			evicted++
		}
	}
	return evicted
}

// Len returns the number of entries currently stored in the cache.
func (c *OwnershipCache) Len() int {
	if c == nil {
		return 0
	}
	return len(c.entries)
}

func (c *OwnershipCache) selectEvictionVictim() (string, bool) {
	var (
		victimID    string
		victimEntry ownershipEntry
		found       bool
	)
	for id, entry := range c.entries {
		if !found || isOlderVictim(id, entry, victimID, victimEntry) {
			victimID = id
			victimEntry = entry
			found = true
		}
	}
	return victimID, found
}

func isOlderVictim(idA string, a ownershipEntry, idB string, b ownershipEntry) bool {
	if !a.lastUsedAt.Equal(b.lastUsedAt) {
		return a.lastUsedAt.Before(b.lastUsedAt)
	}
	if a.lastUsedSeq != b.lastUsedSeq {
		return a.lastUsedSeq < b.lastUsedSeq
	}
	if !a.expiresAt.Equal(b.expiresAt) {
		return a.expiresAt.Before(b.expiresAt)
	}
	return idA < idB
}
