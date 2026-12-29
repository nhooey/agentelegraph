// Command agentelegraph is the Go single-binary entrypoint for the agentelegraph broker.
package main

import (
	"fmt"
	"os"

	"github.com/nhooey/agentelegraph/internal/cli"
)

func main() {
	if err := cli.Execute(newMigrateSqliteCmd(), newArchiveCmd()); err != nil {
		if msg := err.Error(); msg != "" {
			fmt.Fprintf(os.Stderr, "error: %s\n", msg)
		}
		os.Exit(cli.ExitCode(err))
	}
}
