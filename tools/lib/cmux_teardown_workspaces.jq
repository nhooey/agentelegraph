.windows[].workspaces[]
| select(
    ($recorded_ws_id != "" and .id == $recorded_ws_id)
    or (.title == $title and ((.description // "") | startswith("agentelegraph-e2e run=" + $run_id + " ")))
  )
| .id
