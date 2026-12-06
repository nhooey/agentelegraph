def non_empty_lines:
  split("\n")
  | map(select(length > 0));

def parse_windows:
  ($raw_windows | non_empty_lines)
  | map(
      split("|@@|")
      | select(length >= 3)
      | {
          id: .[0],
          name: .[1],
          pane_count: ((.[2] | tonumber?) // 0)
        }
    );

def parse_panes:
  ($raw_panes | non_empty_lines)
  | map(
      split("|@@|")
      | select(length >= 6)
      | (.[5:] | join("|@@|")) as $title
      | {
          pane_id: .[0],
          window_name: .[1],
          title: $title,
          role: (if ($title | startswith($prefix)) then ($title | ltrimstr($prefix)) else .[1] end),
          pid: ((.[2] | tonumber?) // null),
          alive: (.[3] == "0"),
          dead_status: (if .[3] == "0" then null else ((.[4] | tonumber?) // null) end)
        }
    );

{
  backend: "tmux",
  target: $socket,
  server_alive: $server_alive,
  session_name: $session,
  session_exists: $session_exists,
  windows: parse_windows,
  panes: parse_panes
}
