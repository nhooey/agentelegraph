def matched_workspaces:
  [
    (.windows // [])[]
    | (.workspaces // [])[]
    | select(
        ($recorded_ws_id != "" and .id == $recorded_ws_id)
        or (.title == $ws_title and ((.description // "") | startswith("agentelegraph-e2e run=" + $run_id + " ")))
      )
  ];

def workspace_windows($workspaces):
  [
    $workspaces[]
    | {
        id: .id,
        name: .title,
        pane_count: ((.panes // []) | length)
      }
  ];

def workspace_panes($workspaces):
  [
    $workspaces[] as $ws
    | ($ws.panes // [])[] as $pane
    | ($pane.surfaces // [])[]
    | select((.title // "") | startswith($prefix))
    | (.title | ltrimstr($prefix)) as $role
    | {
        pane_id: .ref,
        window_name: $role,
        title: .title,
        role: $role,
        pid: ($pids[$role] // null),
        alive: (if ($pids[$role] == null) then true else ($alive[$role] // false) end),
        dead_status: null
      }
  ];

(if $server_alive then matched_workspaces else [] end) as $wss
| {
    backend: "cmux",
    target: (if ($wss | length) > 0 then $wss[0].id else $ws_title end),
    server_alive: $server_alive,
    session_name: $ws_title,
    session_exists: (($wss | length) > 0),
    windows: workspace_windows($wss),
    panes: workspace_panes($wss)
  }
