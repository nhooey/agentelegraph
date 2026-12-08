def mux_section:
  if $backend == "tmux" then
    {
      socket_name: $prefix,
      session_name: $prefix,
      target: ("tmux:" + $prefix)
    }
  else
    {
      workspace_title: ("agentelegraph-e2e (" + $run_id + ")"),
      workspace_description: ("agentelegraph-e2e run=" + $run_id + " scenario=" + $scenario),
      target: ("cmux:agentelegraph-e2e (" + $run_id + ")")
    }
  end;

def pane_title_for($role):
  if $backend == "tmux" then
    ($prefix + ":" + $role)
  else
    ("agentelegraph-e2e (" + $run_id + "): " + $role)
  end;

{
  run_id: $run_id,
  prefix: $prefix,
  backend: $backend,
  scenario: $scenario,
  run_dir: $run_dir,
  db_path: ($run_dir + "/broker.sqlite3"),
  host: "127.0.0.1",
  timeout_seconds: $timeout_seconds,
  checkpoints: $checkpoints,
  broker_bin: $broker_bin,
  mux: mux_section,
  broker: {
    role: "broker",
    window_name: "broker",
    pane_title: pane_title_for("broker"),
    work_dir: ($run_dir + "/work-" + $prefix + "-broker"),
    launcher_path: ($run_dir + "/bin/" + $prefix + "-broker"),
    pid_file: ($run_dir + "/pids/broker.pid")
  },
  peers: [
    $peers[]
    | . + {
        session_id: ($prefix + "-" + .role),
        window_name: .role,
        pane_title: pane_title_for(.role),
        work_dir: ($run_dir + "/work-" + $prefix + "-" + .role),
        launcher_path: ($run_dir + "/bin/" + $prefix + "-" + .role),
        pid_file: ($run_dir + "/pids/" + .role + ".pid"),
        config_marker: ($run_dir + "/config/ready-" + .role + ".json")
      }
  ]
}
