package main

import (
	"flag"
	"fmt"
	"io"
	"strings"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/storage/migrate"
)

func newMigrateSqliteCmd() *cobra.Command {
	var (
		fromPath string
		toPath   string
		force    bool
	)
	cmd := &cobra.Command{
		Use:   "migrate-sqlite",
		Short: "Migrate a legacy SQLite broker database to bbolt",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			args := make([]string, 0, 5)
			if strings.TrimSpace(fromPath) != "" {
				args = append(args, "--from", fromPath)
			}
			if strings.TrimSpace(toPath) != "" {
				args = append(args, "--to", toPath)
			}
			if force {
				args = append(args, "--force")
			}
			return runMigrateSqlite(args, cmd.OutOrStdout())
		},
	}
	cmd.Flags().StringVar(&fromPath, "from", "", "path to source broker.sqlite3 file")
	cmd.Flags().StringVar(&toPath, "to", "", "path to destination broker.bbolt file")
	cmd.Flags().BoolVar(&force, "force", false, "overwrite an existing destination broker.bbolt file")
	return cmd
}

func runMigrateSqlite(args []string, out io.Writer) error {
	fs := flag.NewFlagSet("migrate-sqlite", flag.ContinueOnError)
	fs.SetOutput(io.Discard)

	var (
		fromPath string
		toPath   string
		force    bool
	)
	fs.StringVar(&fromPath, "from", "", "path to source broker.sqlite3 file")
	fs.StringVar(&toPath, "to", "", "path to destination broker.bbolt file")
	fs.BoolVar(&force, "force", false, "overwrite an existing destination broker.bbolt file")

	if err := fs.Parse(args); err != nil {
		return fmt.Errorf("parse migrate-sqlite flags: %w", err)
	}
	if fs.NArg() > 0 {
		return fmt.Errorf("unexpected arguments to migrate-sqlite: %s", strings.Join(fs.Args(), " "))
	}

	if strings.TrimSpace(fromPath) == "" || strings.TrimSpace(toPath) == "" {
		effective, err := config.LoadFromEnvironment(nil, config.FlagOverrides{})
		if err != nil {
			return fmt.Errorf("load configuration defaults: %w", err)
		}
		if strings.TrimSpace(fromPath) == "" {
			fromPath = effective.Config.Storage.DBPath
		}
		if strings.TrimSpace(toPath) == "" {
			toPath = effective.Config.Storage.BboltPath
		}
	}

	summary, err := migrate.MigrateSqliteToBbolt(migrate.Options{
		SourcePath:      fromPath,
		DestinationPath: toPath,
		Force:           force,
	})
	if err != nil {
		return err
	}

	return writeMigrationSummary(out, summary)
}

func autoMigrateSqliteOnStartup(cfg config.StorageConfig, out io.Writer) (migrate.AutoMigrateResult, error) {
	result, err := migrate.AutoMigrateIfNeeded(cfg)
	if err != nil {
		return result, err
	}
	if result.Migrated && result.Summary != nil && out != nil {
		if err := writeMigrationSummary(out, *result.Summary); err != nil {
			return result, err
		}
	}
	return result, nil
}

func writeMigrationSummary(out io.Writer, s migrate.Summary) error {
	_, err := fmt.Fprintf(
		out,
		"migrated broker.sqlite3 -> broker.bbolt\n"+
			"  source: %s\n"+
			"  destination: %s\n"+
			"  schema_version: %d\n"+
			"  sessions: %d\n"+
			"  session_secrets: %d\n"+
			"  messages: %d\n"+
			"  federated_messages: %d\n"+
			"  mcp_sessions: %d\n"+
			"  max_message_id: %d\n"+
			"  next_message_id: %d\n",
		s.SourcePath,
		s.DestinationPath,
		s.SchemaVersion,
		s.Sessions,
		s.SessionSecrets,
		s.Messages,
		s.FederatedMessages,
		s.McpSessions,
		s.MaxMessageID,
		s.NextMessageID,
	)
	return err
}
