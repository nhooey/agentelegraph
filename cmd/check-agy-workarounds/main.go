// Command check-agy-workarounds runs upstream Antigravity CLI (agy) workaround
// retirement canaries against a local mock MCP server.
package main

import (
	"encoding/json"
	"fmt"
	"io"
	"os"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/workarounds"
)

type cliOptions struct {
	check                   string
	filter                  string
	agyBin                  string
	timeoutSeconds          uint64
	jsonOutput              bool
	dryRun                  bool
	listProbes              bool
	internalStdioMockServer bool
	stdioLogFile            string
}

func newRootCmd(stdout, stderr io.Writer, exitCode *int) *cobra.Command {
	opts := &cliOptions{}
	cmd := &cobra.Command{
		Use:   "check-agy-workarounds",
		Short: "Run upstream Antigravity CLI (agy) workaround retirement canaries against a local mock MCP server",
		Long: `Run upstream Antigravity CLI (agy) workaround retirement canaries against a local mock MCP server.

EXIT CODES:
  0  still-broken  All checked upstream bugs still reproduce; keep the workarounds.
  1  fixed         One or more upstream bugs are FIXED in the installed agy version.
  2  inconclusive  Missing agy/tmux, OAuth/network failure, invalid arguments, or unexpected error.`,
		SilenceUsage:  true,
		SilenceErrors: true,
		RunE: func(_ *cobra.Command, _ []string) error {
			*exitCode = execute(opts, os.Stdin, stdout, stderr)
			return nil
		},
	}

	flags := cmd.Flags()
	flags.StringVar(&opts.check, "check", "all", "Which upstream bug probe(s) to run")
	flags.StringVar(&opts.filter, "filter", "", "Alias for --check")
	flags.StringVar(&opts.agyBin, "agy-bin", "", "Explicit path to bare agy binary (default: resolve on PATH, skipping wrappers)")
	flags.Uint64Var(&opts.timeoutSeconds, "timeout-seconds", 20, "Per-probe timeout in seconds")
	flags.BoolVar(&opts.jsonOutput, "json", false, "Emit machine-readable JSON report on stdout")
	flags.BoolVar(&opts.dryRun, "dry-run", false, "Print planned probes and exit 0 without spawning agy or tmux")
	flags.BoolVar(&opts.listProbes, "list", false, "List all available workaround retirement probes and exit 0")
	flags.BoolVar(&opts.internalStdioMockServer, "internal-stdio-mock-server", false, "Internal stdio mock MCP server mode")
	flags.StringVar(&opts.stdioLogFile, "stdio-log-file", "", "Internal stdio mock event log file")
	_ = flags.MarkHidden("internal-stdio-mock-server")
	_ = flags.MarkHidden("stdio-log-file")

	cmd.SetOut(stdout)
	cmd.SetErr(stderr)
	return cmd
}

func execute(opts *cliOptions, stdin io.Reader, stdout, stderr io.Writer) int {
	if opts.internalStdioMockServer {
		return workarounds.RunInternalStdioMockServer(stdin, stdout, opts.stdioLogFile)
	}
	if opts.timeoutSeconds == 0 {
		_, _ = fmt.Fprintln(stderr, "error: --timeout-seconds must be greater than zero")
		return 2
	}

	selection := opts.check
	if opts.filter != "" {
		selection = opts.filter
	}
	checks, err := workarounds.ExpandChecks(selection)
	if err != nil {
		_, _ = fmt.Fprintf(stderr, "error: %v\n", err)
		return 2
	}

	if opts.listProbes {
		specs := make([]workarounds.ProbeSpec, len(checks))
		for i, c := range checks {
			specs[i] = c.Spec()
		}
		if opts.jsonOutput {
			emitJSON(stdout, specs)
		} else {
			for _, spec := range specs {
				_, _ = fmt.Fprintf(stdout, "%s\t%s\t%s\n", spec.Name, spec.PRRef, spec.Summary)
			}
		}
		return 0
	}

	resolvedAgy := workarounds.ResolveBareAgyBin(opts.agyBin)
	agyVersion := workarounds.ReadAgyVersion(resolvedAgy)
	agyBinDisplay := resolvedAgy
	if agyBinDisplay == "" {
		agyBinDisplay = "not-found"
	}

	if opts.dryRun {
		report := workarounds.BuildDryRunReport(checks, agyBinDisplay, agyVersion, opts.timeoutSeconds)
		if opts.jsonOutput {
			emitJSON(stdout, report)
		} else {
			_, _ = fmt.Fprint(stdout, workarounds.FormatDryRunHuman(report))
		}
		return 0
	}

	if resolvedAgy == "" || !workarounds.IsExecutable(resolvedAgy) {
		return emitReport(stdout, workarounds.BuildInconclusiveReport(
			agyBinDisplay, agyVersion, "bare agy binary not found (pass --agy-bin <path>)",
		), opts.jsonOutput)
	}

	needsTmux := false
	for _, c := range checks {
		if c.RequiresTmux() {
			needsTmux = true
			break
		}
	}
	if needsTmux && !workarounds.BinaryOnPath("tmux") {
		return emitReport(stdout, workarounds.BuildInconclusiveReport(
			agyBinDisplay, agyVersion, "tmux executable not found on PATH",
		), opts.jsonOutput)
	}

	results := make([]workarounds.ProbeResult, 0, len(checks))
	for _, probe := range checks {
		res, runErr := workarounds.RunProbe(probe, resolvedAgy, opts.timeoutSeconds)
		if runErr != nil {
			return emitReport(stdout, workarounds.BuildInconclusiveReport(
				agyBinDisplay, agyVersion, runErr.Error(),
			), opts.jsonOutput)
		}
		results = append(results, res)
	}

	report := workarounds.BuildFinalReport(agyBinDisplay, agyVersion, results)
	return emitReport(stdout, report, opts.jsonOutput)
}

func emitReport(stdout io.Writer, report workarounds.FinalReport, asJSON bool) int {
	if asJSON {
		emitJSON(stdout, report)
	} else {
		_, _ = fmt.Fprint(stdout, workarounds.FormatFinalHuman(report))
	}
	return report.ExitCode
}

func emitJSON(stdout io.Writer, v any) {
	enc := json.NewEncoder(stdout)
	enc.SetIndent("", "  ")
	_ = enc.Encode(v)
}

func main() {
	exitCode := 0
	cmd := newRootCmd(os.Stdout, os.Stderr, &exitCode)
	if err := cmd.Execute(); err != nil {
		_, _ = fmt.Fprintf(os.Stderr, "error: %v\n", err)
		os.Exit(2)
	}
	os.Exit(exitCode)
}
