// Command agentelegraph is the Go single-binary entrypoint for the agentelegraph broker.
package main

import (
	"fmt"
	"os"

	"github.com/nhooey/agentelegraph/internal/config"
)

const version = "0.3.0-go"

func main() {
	if err := run(os.Args[1:]); err != nil {
		fmt.Fprintf(os.Stderr, "agentelegraph: %v\n", err)
		os.Exit(1)
	}
}

func run(args []string) error {
	if len(args) > 0 {
		switch args[0] {
		case "--version", "-V", "version":
			fmt.Printf("agentelegraph %s\n", version)
			return nil
		case "migrate-sqlite":
			return runMigrateSqlite(args[1:], os.Stdout)
		}
	}
	if _, err := config.LoadShippedDefaults(); err != nil {
		return fmt.Errorf("validate shipped defaults: %w", err)
	}
	fmt.Printf("agentelegraph %s (pure core and config ready)\n", version)
	return nil
}
