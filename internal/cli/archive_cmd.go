package cli

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
	"time"

	"github.com/spf13/cobra"
	"github.com/spf13/pflag"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/storage/archive"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

type archiveStorageFlags struct {
	SystemConfig string
	Config       string
	BboltPath    string
	ArchiveDir   string
	flags        *pflag.FlagSet
}

func (f *archiveStorageFlags) addFlags(cmd *cobra.Command) {
	f.flags = cmd.Flags()
	f.flags.StringVar(&f.SystemConfig, "system-config", "", "Path to an optional system YAML config file")
	f.flags.StringVar(&f.Config, "config", "", "Path to a sparse user YAML config file")
	f.flags.StringVar(&f.BboltPath, "bbolt-path", "", "Path to active broker.bbolt file (overrides storage.bbolt_path)")
	f.flags.StringVar(&f.ArchiveDir, "archive-dir", "", "Path to monthly archive directory (overrides storage.archive.dir)")
}

func (f *archiveStorageFlags) flagChanged(name string) bool {
	return f.flags != nil && f.flags.Changed(name)
}

func (f *archiveStorageFlags) resolveConfig() (config.EffectiveConfig, string, string, error) {
	var cfgPath *string
	if f.flagChanged("config") || strings.TrimSpace(f.Config) != "" {
		p := f.Config
		cfgPath = &p
	}
	var overrides config.FlagOverrides
	if f.flagChanged("system-config") || strings.TrimSpace(f.SystemConfig) != "" {
		p := f.SystemConfig
		overrides.SystemConfig = &p
	}
	effective, err := config.LoadFromEnvironment(cfgPath, overrides)
	if err != nil {
		return config.EffectiveConfig{}, "", "", fmt.Errorf("load configuration: %w", err)
	}
	bboltPath := effective.Config.Storage.BboltPath
	if f.flagChanged("bbolt-path") {
		trimmed := strings.TrimSpace(f.BboltPath)
		if trimmed == "" {
			return config.EffectiveConfig{}, "", "", fmt.Errorf("--bbolt-path must not be empty")
		}
		bboltPath = trimmed
	} else if trimmed := strings.TrimSpace(f.BboltPath); trimmed != "" {
		bboltPath = trimmed
	}
	archiveDir := effective.Config.Storage.Archive.Dir
	if f.flagChanged("archive-dir") {
		trimmed := strings.TrimSpace(f.ArchiveDir)
		if trimmed == "" {
			return config.EffectiveConfig{}, "", "", fmt.Errorf("--archive-dir must not be empty")
		}
		archiveDir = trimmed
	} else if trimmed := strings.TrimSpace(f.ArchiveDir); trimmed != "" {
		archiveDir = trimmed
	}
	homeDir, _ := os.UserHomeDir()
	bboltPath = config.ExpandTildePath(bboltPath, homeDir)
	archiveDir = config.ExpandTildePath(archiveDir, homeDir)
	return effective, bboltPath, archiveDir, nil
}

func newArchiveCmd() *cobra.Command {
	cmd := &cobra.Command{
		Use:   "archive",
		Short: "Inspect, sweep, export, and purge tiered monthly message archive partitions",
	}
	cmd.AddCommand(
		newArchiveStatusCmd(),
		newArchiveRunCmd(),
		newArchiveExportCmd(),
		newArchivePurgeCmd(),
	)
	return cmd
}

func newArchiveStatusCmd() *cobra.Command {
	var (
		storageFlags archiveStorageFlags
		jsonOut      bool
	)
	cmd := &cobra.Command{
		Use:   "status",
		Short: "Report active bbolt file size, message counts, and monthly archive partition inventory",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			_, bboltPath, archiveDir, err := storageFlags.resolveConfig()
			if err != nil {
				return err
			}

			var store *bbolt.BboltStore
			if _, statErr := os.Stat(bboltPath); statErr == nil {
				opened, openErr := bbolt.Open(bboltPath, nil)
				if openErr != nil {
					return openErr
				}
				defer func() { _ = opened.Close() }()
				store = opened
			} else if !errors.Is(statErr, os.ErrNotExist) {
				return statErr
			}

			status, err := archive.InspectStatus(store, archiveDir)
			if err != nil {
				return err
			}
			if status.BboltPath == "" {
				status.BboltPath = bboltPath
			}

			if jsonOut {
				return writeJSONOutput(cmd.OutOrStdout(), status)
			}
			return writeArchiveStatusHuman(cmd.OutOrStdout(), status)
		},
	}
	storageFlags.addFlags(cmd)
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output archive status as JSON")
	return cmd
}

type archiveRunReport struct {
	DryRun             bool                        `json:"dry_run"`
	EligibleCount      int                         `json:"eligible_count"`
	SelectedCount      int                         `json:"selected_count"`
	ArchivedCount      int                         `json:"archived_count"`
	DeletedCount       int                         `json:"deleted_count"`
	ExcludedNonTerm    int                         `json:"excluded_non_terminal"`
	ExcludedMinAge     int                         `json:"excluded_min_age"`
	EstimatedReclaimB  uint64                      `json:"estimated_reclaim_bytes"`
	ActiveBytesBefore  int64                       `json:"active_bytes_before"`
	ActiveBytesAfter   int64                       `json:"active_bytes_after"`
	ReclaimedFileBytes int64                       `json:"reclaimed_file_bytes"`
	ReclaimRatio       float64                     `json:"reclaim_ratio"`
	Compacted          bool                        `json:"compacted"`
	PartitionsUpdated  []archive.PartitionManifest `json:"partitions_updated"`
}

func newArchiveRunCmd() *cobra.Command {
	var (
		storageFlags archiveStorageFlags
		compact      bool
		dryRun       bool
		jsonOut      bool
	)
	cmd := &cobra.Command{
		Use:   "run",
		Short: "Execute an immediate retention sweep and optional bbolt compaction",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			effective, bboltPath, archiveDir, err := storageFlags.resolveConfig()
			if err != nil {
				return err
			}
			policy, err := config.CompileRetentionPolicy(effective.Config.Storage.Archive)
			if err != nil {
				return fmt.Errorf("compile retention policy: %w", err)
			}

			if _, statErr := os.Stat(bboltPath); errors.Is(statErr, os.ErrNotExist) {
				report := archiveRunReport{
					DryRun:            dryRun,
					PartitionsUpdated: []archive.PartitionManifest{},
				}
				if jsonOut {
					return writeJSONOutput(cmd.OutOrStdout(), report)
				}
				return writeArchiveRunHuman(cmd.OutOrStdout(), report)
			} else if statErr != nil {
				return statErr
			}

			store, err := bbolt.Open(bboltPath, nil)
			if err != nil {
				return err
			}
			defer func() { _ = store.Close() }()

			compactAfter := effective.Config.Storage.Archive.CompactAfterArchive
			compactMinRatio := effective.Config.Storage.Archive.CompactMinReclaimRatio
			if compact {
				compactAfter = true
				compactMinRatio = 0
			}

			sweeper, err := archive.NewSweeper(archive.SweeperOptions{
				Store:                  store,
				ArchiveDir:             archiveDir,
				Policy:                 policy,
				CompactAfterArchive:    compactAfter,
				CompactMinReclaimRatio: compactMinRatio,
			})
			if err != nil {
				return err
			}

			var res archive.SweepResult
			if dryRun {
				res, err = sweeper.DryRun()
				if err != nil {
					return err
				}
			} else {
				res, err = sweeper.Sweep()
				if err != nil {
					return err
				}
				// If the operator explicitly passed --compact and no messages were archived
				// (so Sweep returned early before Phase 3), still run bbolt.Compact now.
				if compact && !res.Compacted {
					if err := store.Compact(0); err != nil {
						return err
					}
					res.Compacted = true
					afterSize, sizeErr := store.FileSize()
					if sizeErr != nil {
						return sizeErr
					}
					res.ActiveBytesAfter = afterSize
				}
			}

			reclaimedFile := max(res.ActiveBytesBefore-res.ActiveBytesAfter, 0)
			updated := res.PartitionsUpdated
			if updated == nil {
				updated = []archive.PartitionManifest{}
			}
			report := archiveRunReport{
				DryRun:             dryRun,
				EligibleCount:      res.Plan.EligibleCount,
				SelectedCount:      len(res.Plan.Selected),
				ArchivedCount:      res.ArchivedCount,
				DeletedCount:       res.DeletedCount,
				ExcludedNonTerm:    res.Plan.ExcludedNonTerminal,
				ExcludedMinAge:     res.Plan.ExcludedMinAge,
				EstimatedReclaimB:  res.Plan.ReclaimedBytes,
				ActiveBytesBefore:  res.ActiveBytesBefore,
				ActiveBytesAfter:   res.ActiveBytesAfter,
				ReclaimedFileBytes: reclaimedFile,
				ReclaimRatio:       res.ReclaimRatio,
				Compacted:          res.Compacted,
				PartitionsUpdated:  updated,
			}

			if jsonOut {
				return writeJSONOutput(cmd.OutOrStdout(), report)
			}
			return writeArchiveRunHuman(cmd.OutOrStdout(), report)
		},
	}
	storageFlags.addFlags(cmd)
	cmd.Flags().BoolVar(&compact, "compact", false, "Compact the active broker.bbolt file after archiving")
	cmd.Flags().BoolVar(&dryRun, "dry-run", false, "Evaluate retention policy without modifying bbolt or writing archive files")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output sweep summary as JSON")
	return cmd
}

func newArchiveExportCmd() *cobra.Command {
	var (
		storageFlags archiveStorageFlags
		formatRaw    string
		includeBody  bool
		redactBody   bool
		afterRaw     string
		beforeRaw    string
		outPath      string
	)
	cmd := &cobra.Command{
		Use:   "export",
		Short: "Stream sealed archive records in CloudEvents 1.0 NDJSON or canonical JSONL format",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if cmd.Flags().Changed("include-body") && cmd.Flags().Changed("redact-body") {
				return fmt.Errorf("--include-body and --redact-body cannot be combined")
			}
			format, err := archive.ParseExportFormat(formatRaw)
			if err != nil {
				return err
			}

			var afterTime, beforeTime *time.Time
			if strings.TrimSpace(afterRaw) != "" {
				ts, err := parseArchiveTimestamp(afterRaw, "--after")
				if err != nil {
					return err
				}
				afterTime = &ts
			}
			if strings.TrimSpace(beforeRaw) != "" {
				ts, err := parseArchiveTimestamp(beforeRaw, "--before")
				if err != nil {
					return err
				}
				beforeTime = &ts
			}

			effective, _, archiveDir, err := storageFlags.resolveConfig()
			if err != nil {
				return err
			}

			nodeID := ""
			if effective.Config.Node.ID != nil {
				nodeID = *effective.Config.Node.ID
			}
			opts := archive.ExportOptions{
				Format:      format,
				IncludeBody: includeBody && !redactBody,
				After:       afterTime,
				Before:      beforeTime,
				NodeID:      nodeID,
			}

			if strings.TrimSpace(outPath) != "" {
				_, err := archive.ExportToFile(archiveDir, outPath, opts)
				return err
			}
			_, err = archive.Export(archiveDir, cmd.OutOrStdout(), opts)
			return err
		},
	}
	storageFlags.addFlags(cmd)
	cmd.Flags().StringVar(&formatRaw, "format", string(archive.ExportFormatCloudEvents), "Export format (cloudevents or jsonl)")
	cmd.Flags().BoolVar(&includeBody, "include-body", false, "Include raw message bodies and ack notes in exported records")
	cmd.Flags().BoolVar(&redactBody, "redact-body", false, "Redact raw message bodies and ack notes (default)")
	cmd.Flags().StringVar(&afterRaw, "after", "", "Inclusive lower bound on creation timestamp (RFC 3339 or Unix ms)")
	cmd.Flags().StringVar(&beforeRaw, "before", "", "Inclusive upper bound on creation timestamp (RFC 3339 or Unix ms)")
	cmd.Flags().StringVar(&outPath, "out", "", "Write export atomically to a 0o600 file instead of stdout")
	cmd.MarkFlagsMutuallyExclusive("include-body", "redact-body")
	return cmd
}

func newArchivePurgeCmd() *cobra.Command {
	var (
		storageFlags archiveStorageFlags
		beforeRaw    string
		all          bool
		yes          bool
		jsonOut      bool
	)
	cmd := &cobra.Command{
		Use:   "purge",
		Short: "Safely delete sealed monthly archive partitions that are fully enclosed by --before or --all",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if !yes {
				return fmt.Errorf("archive purge requires --yes to confirm deletion")
			}
			beforeSet := strings.TrimSpace(beforeRaw) != ""
			if all && beforeSet {
				return fmt.Errorf("--all and --before cannot be combined")
			}
			if !all && !beforeSet {
				return fmt.Errorf("archive purge requires either --before <timestamp> or --all")
			}

			var beforeTime *time.Time
			if beforeSet {
				ts, err := parseArchiveTimestamp(beforeRaw, "--before")
				if err != nil {
					return err
				}
				beforeTime = &ts
			}

			_, _, archiveDir, err := storageFlags.resolveConfig()
			if err != nil {
				return err
			}

			res, err := archive.PurgePartitions(archiveDir, archive.PurgeOptions{
				All:    all,
				Before: beforeTime,
			})
			if err != nil {
				return err
			}

			if jsonOut {
				return writeJSONOutput(cmd.OutOrStdout(), res)
			}
			return writeArchivePurgeHuman(cmd.OutOrStdout(), res)
		},
	}
	storageFlags.addFlags(cmd)
	cmd.Flags().StringVar(&beforeRaw, "before", "", "Delete monthly partitions whose max_created_at_ms <= timestamp (RFC 3339 or Unix ms)")
	cmd.Flags().BoolVar(&all, "all", false, "Delete all monthly archive partitions")
	cmd.Flags().BoolVar(&yes, "yes", false, "Confirm irreversible deletion of archive partitions")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output purge summary as JSON")
	return cmd
}

func parseArchiveTimestamp(raw, flagName string) (time.Time, error) {
	ts, err := ParseTimestampMs(raw, flagName)
	if err != nil {
		return time.Time{}, err
	}
	return time.UnixMilli(ts.Int64()).UTC(), nil
}

func writeJSONOutput(w io.Writer, v any) error {
	raw, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		return fmt.Errorf("format JSON output: %w", err)
	}
	_, err = fmt.Fprintln(w, string(raw))
	return err
}

func writeArchiveStatusHuman(w io.Writer, s archive.ArchiveStatus) error {
	if _, err := fmt.Fprintf(
		w,
		"bbolt_path: %s\n"+
			"bbolt_file_bytes: %d\n"+
			"active_messages: %d (live: %d, terminal: %d)\n"+
			"archive_dir: %s\n"+
			"archive_segments: %d\n"+
			"archived_messages: %d\n"+
			"compressed_bytes: %d\n"+
			"uncompressed_bytes: %d\n",
		s.BboltPath,
		s.BboltFileBytes,
		s.ActiveMessages,
		s.ActiveLiveMessages,
		s.ActiveTerminalMessages,
		s.ArchiveDir,
		s.SegmentCount,
		s.ArchivedMessages,
		s.TotalCompressedBytes,
		s.TotalUncompressedBytes,
	); err != nil {
		return err
	}
	for _, seg := range s.Segments {
		if _, err := fmt.Fprintf(
			w,
			"  %s: messages=%d range=%s..%s compressed=%d uncompressed=%d\n",
			seg.Month,
			seg.MessageCount,
			seg.MinCreatedAt,
			seg.MaxCreatedAt,
			seg.CompressedBytes,
			seg.UncompressedBytes,
		); err != nil {
			return err
		}
	}
	return nil
}

func writeArchiveRunHuman(w io.Writer, r archiveRunReport) error {
	mode := "sweep"
	if r.DryRun {
		mode = "dry-run"
	}
	_, err := fmt.Fprintf(
		w,
		"archive %s complete\n"+
			"  eligible: %d\n"+
			"  selected: %d\n"+
			"  archived: %d\n"+
			"  deleted: %d\n"+
			"  active_bytes_before: %d\n"+
			"  active_bytes_after: %d\n"+
			"  reclaimed_file_bytes: %d\n"+
			"  compacted: %v\n"+
			"  partitions_updated: %d\n",
		mode,
		r.EligibleCount,
		r.SelectedCount,
		r.ArchivedCount,
		r.DeletedCount,
		r.ActiveBytesBefore,
		r.ActiveBytesAfter,
		r.ReclaimedFileBytes,
		r.Compacted,
		len(r.PartitionsUpdated),
	)
	return err
}

func writeArchivePurgeHuman(w io.Writer, r archive.PurgeResult) error {
	_, err := fmt.Fprintf(
		w,
		"archive purge complete\n"+
			"  deleted_segments: %d\n"+
			"  skipped_segments: %d\n"+
			"  deleted_messages: %d\n"+
			"  reclaimed_bytes: %d\n",
		len(r.Deleted),
		len(r.Skipped),
		r.DeletedMessages,
		r.ReclaimedBytes,
	)
	return err
}
