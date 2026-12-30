package cli

import (
	"encoding/json"
	"fmt"
	"io"
	"os"
	"strings"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/protocol"
	"github.com/nhooey/agentelegraph/internal/server"
)

func reportClientError(errOut io.Writer, err error) error {
	if client.IsBrokerConnectivityError(err) {
		_, _ = fmt.Fprintln(errOut, "hint: start the broker with `agentelegraph serve` (or pass --host/--port)")
	}
	return err
}

func emitBrokerResponse[T any](
	out io.Writer,
	errOut io.Writer,
	resp client.BrokerResponse[T],
	command string,
	jsonOutput bool,
	fmtCfg *display.DisplayFormat,
	awareness *query.CallerAwareness,
	errorHint string,
	renderHuman func(T) string,
) error {
	if jsonOutput {
		var payload any
		if resp.IsSuccess() {
			payload = resp.Data
		} else {
			payload = resp.APIError
		}
		encoded, err := json.MarshalIndent(payload, "", "  ")
		if err != nil {
			return fmt.Errorf("%s error: failed to format JSON: %w", command, err)
		}
		_, _ = fmt.Fprintln(out, string(encoded))
		if !resp.IsSuccess() {
			return &ExitError{Code: 1}
		}
		return nil
	}

	if !resp.IsSuccess() {
		msg := "unknown error"
		if resp.APIError != nil {
			msg = resp.APIError.Error
		}
		if errorHint != "" {
			_, _ = fmt.Fprintln(errOut, errorHint)
		}
		return fmt.Errorf("%s error (HTTP %d): %s", command, resp.StatusCode, msg)
	}

	rendered := renderHuman(*resp.Data)
	if fmtCfg != nil && awareness != nil {
		rendered = display.AppendAwarenessFooter(rendered, awareness, *fmtCfg)
	}
	_, err := fmt.Fprintln(out, rendered)
	return err
}

func emitBrokerEnvelope[T any](
	out io.Writer,
	errOut io.Writer,
	resp client.BrokerResponse[query.CommandEnvelope[T]],
	command string,
	jsonOutput bool,
	fmtCfg display.DisplayFormat,
	errorHint string,
	renderHuman func(T) string,
) error {
	var awareness *query.CallerAwareness
	if resp.IsSuccess() && resp.Data != nil {
		awareness = resp.Data.CallerAwareness
	}
	return emitBrokerResponse(out, errOut, resp, command, jsonOutput, &fmtCfg, awareness, errorHint, func(env query.CommandEnvelope[T]) string {
		return renderHuman(env.Data)
	})
}

// --- status ---

func newStatusCmd() *cobra.Command {
	var (
		brokerArgs BrokerEndpointArgs
		messageID  int64
		from       string
		secret     string
		jsonOut    bool
	)
	cmd := &cobra.Command{
		Use:   "status",
		Short: "Check whether the local broker is running, or inspect a single message's status",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			msgSet := cmd.Flags().Changed("message")
			if !msgSet && (cmd.Flags().Changed("from") || cmd.Flags().Changed("secret")) {
				return fmt.Errorf("--from and --secret require --message")
			}
			_, c, err := openBrokerClient(&brokerArgs)
			if err != nil {
				return err
			}
			if msgSet {
				creds := client.ResolveCredentialsFromEnv(from, secret)
				resp, err := c.GetMessage(cmd.Context(), creds.SessionID, creds.SessionSecret, messageID)
				if err != nil {
					return reportClientError(cmd.ErrOrStderr(), err)
				}
				return emitBrokerResponse(cmd.OutOrStdout(), cmd.ErrOrStderr(), resp, "status", jsonOut, nil, nil, "", formatMessageStatus)
			}

			reply, err := c.Healthz(cmd.Context())
			if err != nil {
				return reportClientError(cmd.ErrOrStderr(), err)
			}
			if jsonOut {
				encoded, err := json.MarshalIndent(reply.Body, "", "  ")
				if err != nil {
					return fmt.Errorf("status error: failed to format JSON: %w", err)
				}
				_, _ = fmt.Fprintln(cmd.OutOrStdout(), string(encoded))
			} else {
				_, _ = fmt.Fprintf(cmd.OutOrStdout(), "status: %s\n", reply.Body.Status)
				_, _ = fmt.Fprintf(cmd.OutOrStdout(), "endpoint: %s\n", reply.URL)
				if reply.Body.Version != nil {
					_, _ = fmt.Fprintf(cmd.OutOrStdout(), "version: %s\n", *reply.Body.Version)
				}
				if reply.Body.ActiveSessions != nil {
					_, _ = fmt.Fprintf(cmd.OutOrStdout(), "active_sessions: %d\n", *reply.Body.ActiveSessions)
				}
				if reply.Body.PendingMessages != nil {
					_, _ = fmt.Fprintf(cmd.OutOrStdout(), "pending_messages: %d\n", *reply.Body.PendingMessages)
				}
				if reply.Body.ChannelSubscribers != nil {
					_, _ = fmt.Fprintf(cmd.OutOrStdout(), "channel_subscribers: %d\n", *reply.Body.ChannelSubscribers)
				}
				if reply.Body.Error != nil {
					_, _ = fmt.Fprintf(cmd.OutOrStdout(), "error: %s\n", *reply.Body.Error)
				}
			}
			if reply.StatusCode < 200 || reply.StatusCode >= 300 {
				return &ExitError{Code: 1}
			}
			return nil
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().Int64Var(&messageID, "message", 0, "Inspect delivery and acknowledgment status for a single message ID")
	cmd.Flags().StringVar(&from, "from", "", "Caller session ID when inspecting --message")
	cmd.Flags().StringVar(&secret, "secret", "", "Caller session_secret when inspecting --message")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output raw JSON from /healthz or /messages/{id}")
	return cmd
}

func formatMessageStatus(resp protocol.MessageStatusResponse) string {
	msg := resp.Message
	lines := []string{
		fmt.Sprintf("message_id: %d", msg.ID.Int64()),
		fmt.Sprintf("from: %s", msg.FromSession.String()),
		fmt.Sprintf("to: %s", msg.ToSession.String()),
	}
	if msg.ThreadID != nil {
		lines = append(lines, fmt.Sprintf("thread_id: %s", *msg.ThreadID))
	}
	lines = append(lines, fmt.Sprintf("state: %s", string(msg.Status.State())))
	lines = append(lines, fmt.Sprintf("created_at: %d", msg.CreatedAt.Int64()))
	if at := msg.Status.DeliveredAt(); at != nil {
		lines = append(lines, fmt.Sprintf("delivered_at: %d", at.Int64()))
	}
	if at := msg.Status.RevokedAt(); at != nil {
		lines = append(lines, fmt.Sprintf("revoked_at: %d", at.Int64()))
	}
	lines = append(lines, fmt.Sprintf("ack_state: %s", string(msg.AckState)))
	if msg.AckUpdatedAtMs != nil {
		lines = append(lines, fmt.Sprintf("ack_updated_at_ms: %d", msg.AckUpdatedAtMs.Int64()))
	}
	if msg.AckNote != nil {
		lines = append(lines, fmt.Sprintf("ack_note: %s", *msg.AckNote))
	}
	if msg.RequireAck {
		lines = append(lines, "require_ack: true")
	}
	if msg.AckTimeoutSeconds != nil {
		lines = append(lines, fmt.Sprintf("ack_timeout_seconds: %d", *msg.AckTimeoutSeconds))
	}
	if msg.AckDeadlineAtMs != nil {
		lines = append(lines, fmt.Sprintf("ack_deadline_at_ms: %d", msg.AckDeadlineAtMs.Int64()))
	}
	if msg.DeliveryAttempts > 0 || msg.RequireAck {
		lines = append(lines, fmt.Sprintf("delivery_attempts: %d", msg.DeliveryAttempts))
	}
	if msg.RequireAck || msg.AckExpired {
		lines = append(lines, fmt.Sprintf("ack_expired: %v", msg.AckExpired))
	}
	return strings.Join(lines, "\n")
}

// --- cancel-waiter ---

func newCancelWaiterCmd() *cobra.Command {
	var (
		brokerArgs BrokerEndpointArgs
		all        bool
		secret     string
		adminToken string
		jsonOut    bool
	)
	cmd := &cobra.Command{
		Use:   "cancel-waiter [session_id]",
		Short: "Cancel parked wait_for_message listeners on the local broker",
		Args:  cobra.MaximumNArgs(1),
		RunE: func(cmd *cobra.Command, args []string) error {
			if all && len(args) > 0 {
				return fmt.Errorf("cannot combine <session_id> with --all")
			}
			if !all && len(args) == 0 {
				return fmt.Errorf("cancel-waiter error: pass <session_id> or --all")
			}
			if all && cmd.Flags().Changed("secret") {
				return fmt.Errorf("--secret cannot be combined with --all")
			}
			if !all && cmd.Flags().Changed("admin-token") {
				return fmt.Errorf("--admin-token requires --all")
			}

			effective, c, err := openBrokerClient(&brokerArgs)
			if err != nil {
				return err
			}

			var target protocol.CancelTarget
			var sessSecret, admTok string
			if all {
				target = protocol.CancelTarget{Kind: protocol.CancelTargetAll}
				admTok = strings.TrimSpace(adminToken)
				if admTok == "" {
					admTok = client.ReadNonEmptyEnv("AGENTELEGRAPH_ADMIN_TOKEN")
				}
				if admTok == "" {
					home, _ := os.UserHomeDir()
					if resolved, err := server.ResolveAdminToken(effective.Config.Server, home); err == nil && resolved != nil {
						admTok = resolved.Expose()
					}
				}
			} else {
				sid, err := core.ParseSessionId(args[0])
				if err != nil {
					return fmt.Errorf("cancel-waiter error: %w", err)
				}
				target = protocol.CancelTarget{Kind: protocol.CancelTargetSession, SessionID: sid}
				resolved := client.ResolveCredentialsFromEnv(sid.String(), secret)
				sessSecret = resolved.SessionSecret
			}

			resp, err := c.CancelWaitersWithAuth(cmd.Context(), target, sessSecret, admTok)
			if err != nil {
				return reportClientError(cmd.ErrOrStderr(), err)
			}
			return emitBrokerResponse(cmd.OutOrStdout(), cmd.ErrOrStderr(), resp, "cancel-waiter", jsonOut, nil, nil, "", func(payload protocol.CancelWaitersResponse) string {
				return fmt.Sprintf("Cancelled %d parked wait listener(s).", payload.Cancelled)
			})
		},
	}
	brokerArgs.AddFlags(cmd.Flags())
	cmd.Flags().BoolVar(&all, "all", false, "Cancel all parked wait listeners across all sessions (requires admin token)")
	cmd.Flags().StringVar(&secret, "secret", "", "Caller session_secret for scoped cancellation")
	cmd.Flags().StringVar(&adminToken, "admin-token", "", "Operator admin token for --all")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output raw JSON from /waiters/cancel")
	return cmd
}
