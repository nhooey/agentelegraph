"""Federation chaos scenarios 1-3: direct delivery, hard partition revoke, and relay windows."""

import datetime as dt
import functools
import json
import shlex
import time
from types import MappingProxyType

from federation_chaos_lib.broker import (
    ack_message,
    federation_status,
    get_message,
    query_broker,
    query_message_items,
    register_session,
    revoke_message,
    send_message,
    wait_messages,
)
from federation_chaos_lib.models import (
    AGNES_WAKE_MARKER,
    LOCAL_BASE_URL,
    NspawnMachineLike,
    RuntimeSecrets,
    find_pending_outbound_entry,
    freeze_json,
    has_session_status,
    parse_curl_output,
)
from federation_chaos_lib.netns import link_down, run_host_command, wait_for


def scenario_1_direct_send_reply_wake_and_ack(
    laptop1: NspawnMachineLike,
    laptop2: NspawnMachineLike,
    runtime_secrets: RuntimeSecrets,
) -> tuple[str, str]:
    """Scenario 1: direct send, dormant `wake_command`, live parked waiter, reply, and reverse ack."""
    hank_secret = register_session(laptop1, "hank")

    # 1a. Offline `wake_command` delivery: `agnes` is not yet registered on `laptop2`.
    laptop2.fail(f"test -e {shlex.quote(AGNES_WAKE_MARKER)}")
    wake_send = send_message(
        laptop1,
        "hank",
        hank_secret,
        "agnes@laptop2",
        "wake-dormant-agnes",
        "s1-wake",
    )
    wake_msg_id = int(wake_send["message"]["id"])
    laptop2.wait_for_file(AGNES_WAKE_MARKER, timeout=dt.timedelta(seconds=20))
    wait_for(
        "laptop1 wake message ingested on laptop2",
        lambda: (
            get_message(laptop1, "hank", hank_secret, wake_msg_id)["state"] == "pending"
        ),
    )

    # Register `agnes` using its runtime static identity secret and drain the wake message.
    agnes_secret = register_session(
        laptop2, "agnes", session_secret=runtime_secrets.agnes
    )
    wake_drain = wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=0)
    assert len(wake_drain["messages"]) == 1, (
        f"expected 1 wake message, got {wake_drain}"
    )
    assert wake_drain["messages"][0]["from_session"] == "hank@laptop1"
    assert wake_drain["messages"][0]["body"] == "wake-dormant-agnes"
    wait_for(
        "laptop1 receives reverse delivery_receipt for wake message",
        lambda: (
            get_message(laptop1, "hank", hank_secret, wake_msg_id)["state"]
            == "delivered"
        ),
    )

    # 1b. Parked live waiter + reply + reverse ack (`accepted` -> `started` -> `finished`).
    wait_out = "/tmp/s1-agnes-wait.out"
    wait_payload = json.dumps(
        {
            "session_id": "agnes",
            "session_secret": agnes_secret,
            "timeout_seconds": 25,
        }
    )
    bg_wait_cmd = (
        f"rm -f {wait_out} && "
        f"(curl -sS --max-time 30 -X POST -H 'Content-Type: application/json' "
        f"-w '\\n%{{http_code}}' --data-raw {shlex.quote(wait_payload)} "
        f"{LOCAL_BASE_URL}/messages/wait > {wait_out} 2>/dev/null </dev/null & echo $!)"
    )
    wait_pid = laptop2.succeed(bg_wait_cmd).strip()
    wait_for(
        "agnes parked waiter registered as listening",
        lambda: has_session_status(
            query_broker(laptop2, MappingProxyType({"view": "sessions"})),
            "agnes",
            "listening",
        ),
    )

    direct_send = send_message(
        laptop1,
        "hank",
        hank_secret,
        "agnes@laptop2",
        "direct-ack-payload",
        "s1-direct",
        require_ack=True,
        ack_timeout_seconds=120,
    )
    origin_msg_id = int(direct_send["message"]["id"])

    wait_for(
        "parked agnes waiter returns promptly with federated message",
        lambda: (
            laptop2.execute(
                f"! kill -0 {shlex.quote(wait_pid)} 2>/dev/null && test -s {wait_out}"
            )[0]
            == 0
        ),
    )
    parked_result = parse_curl_output(laptop2.succeed(f"cat {wait_out}"))
    assert parked_result.status == 200, f"parked wait failed: {parked_result}"
    parked_body = parked_result.json_body
    assert parked_body["timed_out"] is False
    assert len(parked_body["messages"]) == 1
    delivered = parked_body["messages"][0]
    assert delivered["from_session"] == "hank@laptop1"
    assert delivered["body"] == "direct-ack-payload"
    assert delivered["require_ack"] is True
    dest_msg_id = int(delivered["id"])

    wait_for(
        "laptop1 receives delivery_receipt and starts ack_deadline_at_ms",
        lambda: (
            (msg := get_message(laptop1, "hank", hank_secret, origin_msg_id))["state"]
            == "delivered"
            and msg.get("ack_deadline_at_ms") is not None
        ),
    )

    # Reply `agnes` -> `hank@laptop1` and verify receipt on `laptop1`.
    send_message(
        laptop2, "agnes", agnes_secret, "hank@laptop1", "reply-from-agnes", "s1-direct"
    )
    hank_reply = wait_messages(laptop1, "hank", hank_secret, timeout_seconds=15)
    assert hank_reply["timed_out"] is False
    assert len(hank_reply["messages"]) == 1
    assert hank_reply["messages"][0]["from_session"] == "agnes@laptop2"
    assert hank_reply["messages"][0]["body"] == "reply-from-agnes"

    # Reverse `ack` propagation: `accepted` -> `started` -> `finished`.
    def message_has_ack(expected_status: str, expected_note: str) -> bool:
        msg = get_message(laptop1, "hank", hank_secret, origin_msg_id)
        return (
            msg["ack_state"] == expected_status and msg.get("ack_note") == expected_note
        )

    for ack_status, ack_note in (
        ("accepted", "picked up"),
        ("started", "working on task"),
        ("finished", "completed cleanly"),
    ):
        ack_message(laptop2, "agnes", agnes_secret, dest_msg_id, ack_status, ack_note)
        wait_for(
            f"laptop1 syncs reverse ack={ack_status}",
            functools.partial(message_has_ack, ack_status, ack_note),
        )

    # Exercise the `agentelegraph` CLI directly inside the container.
    cli_summary = freeze_json(
        json.loads(laptop1.succeed("agentelegraph query summary --json"))
    )
    assert cli_summary["view"] == "summary"

    return (hank_secret, agnes_secret)


def scenario_2_hard_partition_and_guaranteed_local_revoke(
    laptop1: NspawnMachineLike,
    laptop2: NspawnMachineLike,
    hank_secret: str,
    agnes_secret: str,
) -> None:
    """Scenario 2: hard `ip link down` partition, honest `caller_awareness`, guaranteed local revoke."""
    # Drop `laptop2-eth1` and `relay-eth1` so `laptop1` cannot reach either direct peer or relay,
    # keeping outbound messages strictly local in `queued_for_peer` for guaranteed pre-handoff revoke.
    with link_down("laptop2-eth1"), link_down("relay-eth1"):
        # Allow any pre-partition 500ms JetStream pull request from `relay` to expire
        # before sending local-only messages so pre-handoff revoke stays strictly local.
        time.sleep(0.7)
        keep_resp = send_message(
            laptop1,
            "hank",
            hank_secret,
            "agnes@laptop2",
            "s2-keep-after-partition",
            "s2-partition",
        )
        revoke_resp_send = send_message(
            laptop1,
            "hank",
            hank_secret,
            "agnes@laptop2",
            "s2-revoked-locally",
            "s2-partition",
        )
        keep_id = int(keep_resp["message"]["id"])
        revoked_id = int(revoke_resp_send["message"]["id"])

        assert (
            get_message(laptop1, "hank", hank_secret, keep_id)["state"]
            == "queued_for_peer"
        )
        assert (
            get_message(laptop1, "hank", hank_secret, revoked_id)["state"]
            == "queued_for_peer"
        )

        awareness_query = query_broker(
            laptop1,
            MappingProxyType({"view": "summary"}),
            session_id="hank",
            session_secret=hank_secret,
        )
        keep_awareness = find_pending_outbound_entry(awareness_query, keep_id)
        revoked_awareness = find_pending_outbound_entry(awareness_query, revoked_id)
        assert (
            keep_awareness is not None
            and keep_awareness.get("delivery_state") == "queued_for_peer"
        ), (
            f"expected keep_id={keep_id} queued_for_peer in caller_awareness: {awareness_query}"
        )
        assert (
            revoked_awareness is not None
            and revoked_awareness.get("delivery_state") == "queued_for_peer"
        ), (
            f"expected revoked_id={revoked_id} queued_for_peer in caller_awareness: {awareness_query}"
        )
        assert keep_awareness.get("recipient_status") is None

        revoked = revoke_message(laptop1, "hank", hank_secret, revoked_id)
        assert revoked.get("remote_revoke_queued", False) is False, (
            f"expected guaranteed local revoke (remote_revoke_queued=false): {revoked}"
        )
        assert revoked["message"]["state"] == "revoked"
        fed_st = federation_status(laptop1)
        assert fed_st["nats"]["fed_out_messages"] == 1, (
            f"expected 1 remaining message in laptop1 FED_OUT after local revoke: {fed_st}"
        )

    # Links restored: `keep_id` delivers once, while `revoked_id` never reaches `laptop2`.
    drained = wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=20)
    assert drained["timed_out"] is False, f"s2 wait timed out: {drained}"
    assert tuple(m["body"] for m in drained["messages"]) == (
        "s2-keep-after-partition",
    ), f"s2 unexpected drained messages: {drained}"

    wait_for(
        "laptop1 marks kept message delivered after partition heals",
        lambda: (
            get_message(laptop1, "hank", hank_secret, keep_id)["state"] == "delivered"
        ),
    )
    extra_drain = wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=1)
    assert not extra_drain["messages"], f"s2 unexpected extra_drain: {extra_drain}"
    s2_items = query_message_items(
        laptop2,
        thread_id="s2-partition",
        session_id="agnes",
        session_secret=agnes_secret,
        include_body=True,
    )
    assert len(s2_items) == 1 and s2_items[0]["body"] == "s2-keep-after-partition", (
        f"revoked message leaked or duplicated on laptop2: {s2_items}"
    )


def scenario_3_disjoint_sleep_windows_via_relay(
    relay: NspawnMachineLike,
    laptop1: NspawnMachineLike,
    laptop2: NspawnMachineLike,
    hank_secret: str,
    agnes_secret: str,
) -> None:
    """Scenario 3: strictly zero simultaneous laptop uptime across `laptop1 -> relay -> laptop2`."""
    try:
        # Window 1: `laptop2` asleep (`laptop2-eth1` DOWN), `laptop1` + `relay` awake.
        relay_baseline_w1 = int(federation_status(relay)["nats"]["fed_relay_messages"])
        run_host_command(("ip", "link", "set", "laptop2-eth1", "down"))
        sent = send_message(
            laptop1,
            "hank",
            hank_secret,
            "agnes@laptop2",
            "across-disjoint-sleep-window",
            "s3-disjoint",
            require_ack=True,
            ack_timeout_seconds=120,
        )
        origin_msg_id = int(sent["message"]["id"])

        wait_for(
            "laptop1 drains FED_OUT to relay and relay holds FED_RELAY custody",
            lambda: (
                federation_status(laptop1)["nats"]["fed_out_messages"] == 0
                and int(federation_status(relay)["nats"]["fed_relay_messages"])
                >= relay_baseline_w1 + 1
            ),
        )
        assert get_message(laptop1, "hank", hank_secret, origin_msg_id)["state"] in (
            "queued_for_peer",
            "pending",
        )
        relay_baseline_w2 = int(federation_status(relay)["nats"]["fed_relay_messages"])

        # Transition: put `laptop1` to sleep BEFORE waking `laptop2` (zero overlap!).
        run_host_command(("ip", "link", "set", "laptop1-eth1", "down"))
        run_host_command(("ip", "link", "set", "laptop2-eth1", "up"))

        # Window 2: `laptop2` wakes, pulls from `relay`, drains, and sends reverse acks while `laptop1` sleeps.
        drained = wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=20)
        assert drained["timed_out"] is False
        assert tuple(m["body"] for m in drained["messages"]) == (
            "across-disjoint-sleep-window",
        )
        dest_msg_id = int(drained["messages"][0]["id"])

        ack_message(
            laptop2, "agnes", agnes_secret, dest_msg_id, "accepted", "queued on relay"
        )
        ack_message(
            laptop2,
            "agnes",
            agnes_secret,
            dest_msg_id,
            "finished",
            "done while laptop1 slept",
        )

        wait_for(
            "laptop2 drains reverse receipt and acks into relay FED_RELAY",
            lambda: (
                federation_status(laptop2)["nats"]["fed_out_messages"] == 0
                and int(federation_status(relay)["nats"]["fed_relay_messages"])
                >= relay_baseline_w2 + 3
            ),
            timeout_seconds=35.0,
        )

        # Transition: put `laptop2` back to sleep BEFORE waking `laptop1` (zero overlap!).
        run_host_command(("ip", "link", "set", "laptop2-eth1", "down"))
        run_host_command(("ip", "link", "set", "laptop1-eth1", "up"))

        # Window 3: `laptop1` wakes and drains reverse delivery_receipt + finished ack from `relay`.
        wait_for(
            "laptop1 pulls buffered reverse delivery_receipt and finished ack from relay",
            lambda: (
                (msg := get_message(laptop1, "hank", hank_secret, origin_msg_id))[
                    "state"
                ]
                == "delivered"
                and msg["ack_state"] == "finished"
                and msg.get("ack_note") == "done while laptop1 slept"
            ),
        )
    finally:
        run_host_command(("ip", "link", "set", "laptop1-eth1", "up"), check=False)
        run_host_command(("ip", "link", "set", "laptop2-eth1", "up"), check=False)
