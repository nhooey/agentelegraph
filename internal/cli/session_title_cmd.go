package cli

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/hooks"
	"github.com/nhooey/agentelegraph/internal/launch"
)

type sessionTitleActionKind int

const (
	sessionTitleGet sessionTitleActionKind = iota
	sessionTitleSet
	sessionTitleEnsure
)

type sessionTitleAction struct {
	kind  sessionTitleActionKind
	value string
}

type sessionTitleOutput struct {
	Title   *string `json:"title"`
	Updated bool    `json:"updated"`
}

func newSessionTitleCmd() *cobra.Command {
	var (
		setTitle    string
		ensureTitle string
		jsonOut     bool
	)
	cmd := &cobra.Command{
		Use:   "session-title",
		Short: "Read or update the current Antigravity conversation title via local ConversationService",
		Args:  cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			setChanged := cmd.Flags().Changed("set")
			ensureChanged := cmd.Flags().Changed("ensure")

			var action sessionTitleAction
			switch {
			case setChanged && ensureChanged:
				return fmt.Errorf("session-title error: --set and --ensure are mutually exclusive")
			case setChanged:
				trimmed := strings.TrimSpace(setTitle)
				if trimmed == "" {
					return fmt.Errorf("session-title error: --set value must not be empty")
				}
				action = sessionTitleAction{kind: sessionTitleSet, value: trimmed}
			case ensureChanged:
				trimmed := strings.TrimSpace(ensureTitle)
				if trimmed == "" {
					return fmt.Errorf("session-title error: --ensure value must not be empty")
				}
				action = sessionTitleAction{kind: sessionTitleEnsure, value: trimmed}
			default:
				action = sessionTitleAction{kind: sessionTitleGet}
			}

			env, ok := hooks.ConversationServiceEnvFromEnv("")
			if !ok {
				return fmt.Errorf("session-title error: ANTIGRAVITY_LS_ADDRESS, ANTIGRAVITY_CSRF_TOKEN, and ANTIGRAVITY_CONVERSATION_ID must be set")
			}

			ctx := cmd.Context()
			if ctx == nil {
				ctx = context.Background()
			}
			httpClient := hooks.NewConversationServiceClient()
			stateDir := hooks.DefaultAntigravityStateDir()

			out, err := executeSessionTitleAction(ctx, httpClient, *env, action, stateDir, time.Now().UnixMilli())
			if err != nil {
				return fmt.Errorf("session-title error: %w", err)
			}

			if out.Updated && out.Title != nil && *out.Title != "" {
				launch.SyncMuxTitleFromEnv(*out.Title)
			}

			if jsonOut {
				raw, err := json.MarshalIndent(out, "", "  ")
				if err != nil {
					return fmt.Errorf("session-title error: failed to format JSON: %w", err)
				}
				_, _ = fmt.Fprintln(cmd.OutOrStdout(), string(raw))
			} else if out.Title != nil {
				_, _ = fmt.Fprintln(cmd.OutOrStdout(), *out.Title)
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&setTitle, "set", "", "Unconditionally set the conversation title to <NAME>")
	cmd.Flags().StringVar(&ensureTitle, "ensure", "", "Set the conversation title to <DEFAULT> only if currently unset")
	cmd.MarkFlagsMutuallyExclusive("set", "ensure")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Output structured JSON")
	return cmd
}

func executeSessionTitleAction(
	ctx context.Context,
	httpClient *http.Client,
	env hooks.ConversationServiceEnv,
	action sessionTitleAction,
	stateDir string,
	nowMs int64,
) (sessionTitleOutput, error) {
	var out sessionTitleOutput
	switch action.kind {
	case sessionTitleGet:
		title, err := hooks.GetConversationTitle(ctx, httpClient, env)
		if err != nil {
			return sessionTitleOutput{}, err
		}
		if title != "" {
			out.Title = &title
		}
	case sessionTitleSet:
		if err := hooks.UpdateConversationTitle(ctx, httpClient, env, action.value); err != nil {
			return sessionTitleOutput{}, err
		}
		t := action.value
		out.Title = &t
		out.Updated = true
	case sessionTitleEnsure:
		existing, err := hooks.GetConversationTitle(ctx, httpClient, env)
		if err != nil {
			return sessionTitleOutput{}, err
		}
		if existing != "" {
			out.Title = &existing
		} else {
			if err := hooks.UpdateConversationTitle(ctx, httpClient, env, action.value); err != nil {
				return sessionTitleOutput{}, err
			}
			t := action.value
			out.Title = &t
			out.Updated = true
		}
	}

	if stateDir != "" && out.Title != nil && *out.Title != "" {
		_, _ = hooks.UpdateConversationState(stateDir, env.ConversationID, hooks.ConversationStateUpdate{
			Title:      *out.Title,
			AppDataDir: client.ReadNonEmptyEnv(hooks.EnvAntigravityAppDataDir),
		}, nowMs)
	}
	return out, nil
}
