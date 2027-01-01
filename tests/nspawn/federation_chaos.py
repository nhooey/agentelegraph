"""Multi-node NixOS systemd-nspawn federation fault-injection chaos suite.

Driven by `pkgs.testers.runNixOSTest` (`containers = { relay, laptop1, laptop2 }`).
All peer and identity secrets are generated at test runtime and written with mode
`0600` under `/run/agentelegraph-secrets/` inside each container; zero secret
material resides in `/nix/store`.
"""

import secrets

from federation_chaos_lib import (
    RuntimeSecrets,
    provision_and_start_cluster,
    scenario_1_direct_send_reply_wake_and_ack,
    scenario_2_hard_partition_and_guaranteed_local_revoke,
    scenario_3_disjoint_sleep_windows_via_relay,
    scenario_4_asymmetric_nft_drop_and_netem_dedup,
    scenario_5_sigkill_crash_idempotency,
    scenario_6_rogue_spoofing_and_policy_denial,
)


def run_federation_chaos_suite(
    relay_node: NspawnMachine,
    laptop1_node: NspawnMachine,
    laptop2_node: NspawnMachine,
) -> None:
    """Execute runtime provisioning and all six federation fault-injection scenarios."""
    runtime_secrets = RuntimeSecrets(
        l1_relay=secrets.token_hex(16),
        l2_relay=secrets.token_hex(16),
        l1_l2=secrets.token_hex(16),
        agnes=secrets.token_hex(16),
    )

    with subtest("Boot containers, provision runtime secrets, and start brokers"):
        provision_and_start_cluster(
            relay_node, laptop1_node, laptop2_node, runtime_secrets
        )

    with subtest("Scenario 1: Direct send, reply, wake, and reverse ack"):
        hank_secret, agnes_secret = scenario_1_direct_send_reply_wake_and_ack(
            laptop1_node, laptop2_node, runtime_secrets
        )

    with subtest(
        "Scenario 2: Hard partition (ip link down) and guaranteed local revoke"
    ):
        scenario_2_hard_partition_and_guaranteed_local_revoke(
            laptop1_node, laptop2_node, hank_secret, agnes_secret
        )

    with subtest("Scenario 3: Disjoint laptop sleep windows via relay"):
        scenario_3_disjoint_sleep_windows_via_relay(
            relay_node, laptop1_node, laptop2_node, hank_secret, agnes_secret
        )

    with subtest("Scenario 4: Asymmetric nft bridge drop and tc netem loss/delay"):
        scenario_4_asymmetric_nft_drop_and_netem_dedup(
            laptop1_node, laptop2_node, hank_secret, agnes_secret
        )

    with subtest("Scenario 5: SIGKILL crash idempotency"):
        scenario_5_sigkill_crash_idempotency(
            relay_node, laptop1_node, laptop2_node, hank_secret, agnes_secret
        )

    with subtest("Scenario 6: Rogue-node spoofing and destination policy denial"):
        scenario_6_rogue_spoofing_and_policy_denial(
            laptop1_node, laptop2_node, runtime_secrets, agnes_secret
        )


start_all()
run_federation_chaos_suite(relay, laptop1, laptop2)
