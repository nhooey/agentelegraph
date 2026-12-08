def pane_for($obs; $role):
  [($obs.mux.panes // [])[] | select(.role == $role)][0] // null;

def peer_obs($obs; $role):
  [($obs.peers // [])[] | select(.role == $role)][0] // null;

def make_op($id; $target; $depends_on; $pre; $post; $satisfied; $create_summary; $repair_needed):
  {
    id: $id,
    target: $target,
    depends_on: $depends_on,
    precondition: $pre,
    postcondition: $post,
    status: (if $satisfied then "satisfied" else "pending" end),
    kind: (if $satisfied then "noop" elif $repair_needed then "repair" else "create" end),
    summary: (if $satisfied then "Already converged" else $create_summary end)
  };

def peer_ops($desired; $obs):
  [
    $desired.peers[] as $p
    | (peer_obs($obs; $p.role)) as $po
    | (pane_for($obs; $p.role)) as $pane
    | (($po != null) and ($po.work_dir_exists == true) and ($po.config_ready == true)) as $cfg_ok
    | (
        ($pane != null)
        and ($pane.alive == true)
        and ($po != null)
        and ($po.pid_alive == true)
        and ($po.registered_in_http == true)
        and ($po.registered_in_sqlite == true)
      ) as $peer_ok
    | (
        make_op(
          ("ensure-config-" + $p.role);
          $p.work_dir;
          ["ensure-broker-ready"];
          "Broker port is allocated and GET /healthz returns ok";
          ("Isolated git workdir and broker-scoped config exist for " + $p.role);
          $cfg_ok;
          ("Create isolated git workdir and config for " + $p.role);
          false
        ),
        make_op(
          ("ensure-pane-" + $p.role);
          ("pane:" + $p.role);
          ["ensure-mux-session", ("ensure-config-" + $p.role)];
          ("Mux session exists and isolated config exists for " + $p.role);
          ("Pane " + $p.pane_title + " is alive and session " + $p.session_id + " is registered");
          $peer_ok;
          ("Ensure mux pane and start interactive peer " + $p.session_id);
          (($pane != null) and ($pane.alive == false))
        )
      )
  ];

(
  ($obs.workspace.run_dir_exists == true)
  and ($obs.workspace.broker_launcher_exists == true)
  and ($obs.workspace.broker_port != null)
) as $ws_ok
| ($obs.mux.session_exists == true) as $mux_ok
| (pane_for($obs; "broker")) as $broker_pane
| (
    ($broker_pane != null)
    and ($broker_pane.title == $desired.broker.pane_title)
    and ($broker_pane.alive == true)
    and ($obs.broker.pid_alive == true)
  ) as $broker_pane_ok
| (
    ($obs.broker.healthz_ok == true)
    and ($obs.workspace.db_exists == true)
  ) as $broker_ready_ok
| (
    [
      make_op(
        "ensure-workspace";
        $desired.run_dir;
        [];
        "Parent --state-dir is writable and broker binary resolves";
        "Run workspace, subdirs, role symlinks, and broker.port exist";
        $ws_ok;
        ("Create run workspace " + $desired.run_dir + " and allocate loopback port");
        false
      ),
      make_op(
        "ensure-mux-session";
        $desired.mux.target;
        ["ensure-workspace"];
        "Run workspace exists and mux binary is available";
        ("Run-scoped " + $desired.backend + " target " + $desired.mux.target + " exists");
        $mux_ok;
        ("Create isolated " + $desired.backend + " target " + $desired.mux.target);
        false
      ),
      make_op(
        "ensure-pane-broker";
        "pane:broker";
        ["ensure-mux-session"];
        ("Run-scoped " + $desired.backend + " target exists");
        ("Pane " + $desired.broker.pane_title + " is alive and broker PID is running");
        $broker_pane_ok;
        ("Start agentelegraph broker in pane " + $desired.broker.pane_title);
        (($broker_pane != null) and ($broker_pane.alive == false))
      ),
      make_op(
        "ensure-broker-ready";
        (if $obs.workspace.broker_port != null then ("http://127.0.0.1:" + ($obs.workspace.broker_port | tostring) + "/healthz") else "http://127.0.0.1:<ephemeral>/healthz" end);
        ["ensure-pane-broker"];
        "Broker process is running in broker pane";
        ("GET /healthz returns status=ok and SQLite database exists at " + $desired.db_path);
        $broker_ready_ok;
        "Wait for broker /healthz status=ok and SQLite schema initialization";
        false
      )
    ] + peer_ops($desired; $obs)
  ) as $ops
| {
    run_id: $desired.run_id,
    backend: $desired.backend,
    scenario: $desired.scenario,
    checkpoints: $desired.checkpoints,
    operations: $ops,
    summary: {
      total_ops: ($ops | length),
      satisfied_ops: ([ $ops[] | select(.status == "satisfied") ] | length),
      pending_ops: ([ $ops[] | select(.status == "pending") ] | length),
      converged: (([ $ops[] | select(.status == "pending") ] | length) == 0)
    }
  }
