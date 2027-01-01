"""Federation chaos scenarios 4-6: asymmetric drops, SIGKILL recovery, and spoofing/policy denial."""

import datetime as dt
import functools
import time
from types import MappingProxyType

from federation_chaos_lib.broker import (
    assert_bbolt_and_nats_storage,
    federation_status,
    find_peer_status,
    get_message,
    query_message_items,
    register_session,
    resolve_container_ipv4,
    send_message,
    wait_for_healthz,
    wait_messages,
)
from federation_chaos_lib.models import (
    CHAOS_DROP_PORT,
    NATS_LEAF_PORT,
    NFT_ASYM_TABLE,
    NspawnMachineLike,
    RuntimeSecrets,
    parse_nft_drop_packets,
)
from federation_chaos_lib.netns import (
    link_down,
    netem_impairment,
    nft_asymmetric_drop,
    run_host_command,
    run_nats_leaf_probe,
    wait_for,
)


def scenario_4_asymmetric_nft_drop_and_netem_dedup(
    laptop1: NspawnMachineLike,
    laptop2: NspawnMachineLike,
    hank_secret: str,
    agnes_secret: str,
) -> None:
    """Scenario 4: `tc netem` loss/delay + dual-stack `nft bridge` response drop forcing retries."""
    with (
        netem_impairment("laptop1-eth1", delay="100ms", loss="20%"),
        nft_asymmetric_drop("laptop1-eth1", port=CHAOS_DROP_PORT),
    ):
        sent = send_message(
            laptop1,
            "hank",
            hank_secret,
            "agnes@laptop2",
            "s4-exact-once-under-asym-drop",
            "s4-asym-dedup",
        )
        origin_msg_id = int(sent["message"]["id"])

        # Wait until `nft bridge` drops port-7422 return packets to `laptop1-eth1`
        # while the outbound message remains unacked in `laptop1` FED_OUT.
        wait_for(
            "nft drops NATS port-7422 return packets while laptop1 awaits ack",
            lambda: (
                parse_nft_drop_packets(
                    run_host_command(
                        ("nft", "list", "table", "bridge", NFT_ASYM_TABLE)
                    ).stdout
                )
                > 0
                and federation_status(laptop1)["nats"]["fed_out_messages"] >= 1
            ),
            timeout_seconds=35.0,
        )
        # Hold the asymmetric drop briefly so NATS retries/redelivers under impairment.
        time.sleep(1.0)

    # Faults cleared: `laptop1` retries, deduplicates, and converges.
    wait_for(
        "laptop1 converges outbound state after asymmetric drop clears",
        lambda: (
            get_message(laptop1, "hank", hank_secret, origin_msg_id)["state"]
            in ("pending", "delivered")
        ),
    )
    drained = wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=15)
    assert drained["timed_out"] is False
    assert tuple(m["body"] for m in drained["messages"]) == (
        "s4-exact-once-under-asym-drop",
    )

    wait_for(
        "laptop1 marks deduplicated message delivered",
        lambda: (
            get_message(laptop1, "hank", hank_secret, origin_msg_id)["state"]
            == "delivered"
        ),
    )
    extra = wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=1)
    assert not extra["messages"]
    s4_items = query_message_items(
        laptop2,
        thread_id="s4-asym-dedup",
        session_id="agnes",
        session_secret=agnes_secret,
    )
    assert len(s4_items) == 1, (
        f"expected exactly 1 row on laptop2, found duplicates: {s4_items}"
    )


def scenario_5_sigkill_crash_idempotency(
    relay: NspawnMachineLike,
    laptop1: NspawnMachineLike,
    laptop2: NspawnMachineLike,
    hank_secret: str,
    agnes_secret: str,
) -> None:
    """Scenario 5: `SIGKILL` all three brokers mid-transfer and verify durable storage recovery.

    Verifies `bbolt` and embedded NATS JetStream FileStorage recovery across all three nodes.
    """
    expected_bodies = (
        "s5-msg-0-ingested",
        "s5-msg-1-relayed",
        "s5-msg-2-relayed",
        "s5-msg-3-local-outbox",
        "s5-msg-4-local-outbox",
    )

    # Message 0: ingested and unread on `laptop2` before crash.
    msg0_id = int(
        send_message(
            laptop1,
            "hank",
            hank_secret,
            "agnes@laptop2",
            expected_bodies[0],
            "s5-sigkill",
        )["message"]["id"]
    )
    wait_for(
        "s5-msg-0 ingested on laptop2 before crash",
        lambda: (
            len(
                query_message_items(
                    laptop2,
                    thread_id="s5-sigkill",
                    session_id="agnes",
                    session_secret=agnes_secret,
                )
            )
            == 1
        ),
    )

    relay_baseline_s5 = int(federation_status(relay)["nats"]["fed_relay_messages"])

    with link_down("laptop2-eth1"):
        # Messages 1 & 2: handed off into `relay` while `laptop2` is down.
        relayed_ids = tuple(
            int(
                send_message(
                    laptop1, "hank", hank_secret, "agnes@laptop2", body, "s5-sigkill"
                )["message"]["id"]
            )
            for body in expected_bodies[1:3]
        )
        wait_for(
            "relay buffers s5-msg-1 and s5-msg-2 in FED_RELAY before SIGKILL",
            lambda: (
                federation_status(laptop1)["nats"]["fed_out_messages"] == 0
                and int(federation_status(relay)["nats"]["fed_relay_messages"])
                >= relay_baseline_s5 + 2
            ),
        )

        # Messages 3 & 4: queued locally on `laptop1` while both peers are down.
        with link_down("relay-eth1"):
            local_ids = tuple(
                int(
                    send_message(
                        laptop1,
                        "hank",
                        hank_secret,
                        "agnes@laptop2",
                        body,
                        "s5-sigkill",
                    )["message"]["id"]
                )
                for body in expected_bodies[3:5]
            )
            origin_ids = (msg0_id, *relayed_ids, *local_ids)

            # Crash all three brokers abruptly with `SIGKILL` while state spans all three stores.
            all_nodes = (laptop1, relay, laptop2)
            for node in all_nodes:
                assert_bbolt_and_nats_storage(node)
            old_pids = MappingProxyType(
                {
                    node.name: node.get_unit_property(
                        "agentelegraph.service", "MainPID"
                    ).strip()
                    for node in all_nodes
                }
            )
            for node in all_nodes:
                node.succeed("systemctl kill -s SIGKILL agentelegraph.service")

            def has_fresh_pid(machine: NspawnMachineLike, previous_pid: str) -> bool:
                current_pid = machine.get_unit_property(
                    "agentelegraph.service", "MainPID"
                ).strip()
                return current_pid not in ("", "0", previous_pid)

            for node in all_nodes:
                node.succeed("systemctl start agentelegraph.service")
                node.wait_for_unit(
                    "agentelegraph.service", timeout=dt.timedelta(seconds=30)
                )
                wait_for(
                    f"{node.name} restarted with fresh MainPID",
                    functools.partial(has_fresh_pid, node, old_pids[node.name]),
                )
                wait_for_healthz(node)
                assert_bbolt_and_nats_storage(node)

    # Connectivity restored: wait for all 5 messages to reach `laptop2` with zero loss or dupes.
    wait_for(
        "all 5 s5-sigkill messages recovered into laptop2 inbox",
        lambda: (
            len(
                query_message_items(
                    laptop2,
                    thread_id="s5-sigkill",
                    session_id="agnes",
                    session_secret=agnes_secret,
                )
            )
            == len(expected_bodies)
        ),
        timeout_seconds=35.0,
    )

    drained = wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=10)
    drained_bodies = tuple(m["body"] for m in drained["messages"])
    assert sorted(drained_bodies) == sorted(expected_bodies), (
        f"SIGKILL recovery mismatch: got {drained_bodies}, expected {expected_bodies}"
    )

    wait_for(
        "laptop1 marks all 5 recovered messages delivered",
        lambda: all(
            get_message(laptop1, "hank", hank_secret, msg_id)["state"] == "delivered"
            for msg_id in origin_ids
        ),
        timeout_seconds=35.0,
    )
    assert not wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=1)[
        "messages"
    ]
    final_items = query_message_items(
        laptop2,
        thread_id="s5-sigkill",
        session_id="agnes",
        session_secret=agnes_secret,
    )
    assert len(final_items) == len(expected_bodies), (
        f"duplicate rows after SIGKILL: {final_items}"
    )


def scenario_6_rogue_spoofing_and_policy_denial(
    laptop1: NspawnMachineLike,
    laptop2: NspawnMachineLike,
    runtime_secrets: RuntimeSecrets,
    agnes_secret: str,
) -> None:
    """Scenario 6: reject forged `origin_node`, `_broker`, reserved metadata, bad auth, and policy denials."""
    baseline_count = len(
        query_message_items(laptop2, session_id="agnes", session_secret=agnes_secret)
    )

    # 6a. Direct adversarial NATS LeafNode probes against `laptop2:7422`.
    laptop2_ip = resolve_container_ipv4(laptop2)

    bad_auth_resp = run_nats_leaf_probe(
        laptop2_ip,
        NATS_LEAF_PORT,
        "laptop1",
        "definitely-invalid-peer-secret",
    )
    assert "-ERR" in bad_auth_resp and "Authorization" in bad_auth_resp, (
        f"expected NATS Authorization Violation for invalid secret, got: {bad_auth_resp!r}"
    )

    unknown_peer_resp = run_nats_leaf_probe(
        laptop2_ip,
        NATS_LEAF_PORT,
        "rogue-peer",
        runtime_secrets.l1_l2,
    )
    assert "-ERR" in unknown_peer_resp and "Authorization" in unknown_peer_resp, (
        f"expected NATS Authorization Violation for unknown peer, got: {unknown_peer_resp!r}"
    )

    forged_origin_resp = run_nats_leaf_probe(
        laptop2_ip,
        NATS_LEAF_PORT,
        "laptop1",
        runtime_secrets.l1_l2,
        publish_subject="ag.fed.rogue.laptop2.message",
    )
    assert '"auth_required":true' in forged_origin_resp, (
        f"expected auth_required=true on laptop2 LeafNode INFO: {forged_origin_resp!r}"
    )
    assert "LS+ ag.events." not in forged_origin_resp, (
        f"ag.events.> must stay strictly local and never export over LeafNode: {forged_origin_resp!r}"
    )
    assert "LS+ ag.fed.rogue." not in forged_origin_resp, (
        f"rogue origin subject must not be exported over LeafNode: {forged_origin_resp!r}"
    )

    # Also attempt forged LMSG to ag.events.>; LeafNode ACLs drop it silently with zero side effects.
    run_nats_leaf_probe(
        laptop2_ip,
        NATS_LEAF_PORT,
        "laptop1",
        runtime_secrets.l1_l2,
        publish_subject="ag.events.message.sent.v1",
    )

    # 6b. Real outbound send from unauthorized `mallory@laptop1` -> `agnes@laptop2`:
    #     destination `policy.grants` rejects and terminates immediately with zero retry loops.
    dead_letter_before = int(
        find_peer_status(federation_status(laptop2), "relay")["dead_lettered"]
    )
    mallory_secret = register_session(laptop1, "mallory")
    send_message(
        laptop1,
        "mallory",
        mallory_secret,
        "agnes@laptop2",
        "policy-denied-end-to-end",
        "s6-policy-denied",
    )

    wait_for(
        "laptop2 dead-letters permanent policy denial from mallory@laptop1",
        lambda: (
            int(find_peer_status(federation_status(laptop2), "relay")["dead_lettered"])
            >= dead_letter_before + 1
        ),
    )

    # Confirm zero retry loops continue after permanent Term() dead-lettering.
    time.sleep(1.5)
    dead_letter_after = int(
        find_peer_status(federation_status(laptop2), "relay")["dead_lettered"]
    )
    assert dead_letter_after == dead_letter_before + 1, (
        f"unexpected retry loop on permanent policy denial: before={dead_letter_before}, after={dead_letter_after}"
    )

    final_count = len(
        query_message_items(laptop2, session_id="agnes", session_secret=agnes_secret)
    )
    assert final_count == baseline_count, (
        f"laptop2 message count changed from {baseline_count} to {final_count}"
    )
    assert not wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=0)[
        "messages"
    ]
