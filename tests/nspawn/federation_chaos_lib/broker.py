"""Thin I/O shell for container broker HTTP/CLI calls, storage checks, and cluster bootstrap."""

import datetime as dt
import functools
from collections.abc import Mapping
from types import MappingProxyType
from typing import Any

from federation_chaos_lib.models import (
    BROKER_BBOLT_RELPATHS,
    LOCAL_BASE_URL,
    NATS_STORE_RELPATH,
    HttpResult,
    NspawnMachineLike,
    RuntimeSecrets,
    build_curl_command,
    build_secret_install_command,
    build_secret_install_plan,
    is_bbolt_header,
    parse_container_ipv4,
    parse_curl_output,
)
from federation_chaos_lib.netns import run_host_command, wait_for


def container_http(
    machine: NspawnMachineLike,
    method: str,
    url: str,
    payload: Any = None,
    headers: Mapping[str, str] = MappingProxyType({}),
    max_time_seconds: int = 15,
) -> HttpResult:
    """Run an HTTP request via `curl` inside `machine` and return parsed `HttpResult`."""
    cmd = build_curl_command(
        method=method,
        url=url,
        payload=payload,
        headers=headers,
        max_time_seconds=max_time_seconds,
    )
    return parse_curl_output(machine.succeed(cmd))


def local_http(
    machine: NspawnMachineLike,
    method: str,
    path: str,
    payload: Any = None,
    headers: Mapping[str, str] = MappingProxyType({}),
    expected_status: int = 200,
    max_time_seconds: int = 15,
) -> Any:
    """Call `machine`'s local `127.0.0.1:7337` broker endpoint and assert `expected_status`."""
    result = container_http(
        machine=machine,
        method=method,
        url=f"{LOCAL_BASE_URL}{path}",
        payload=payload,
        headers=headers,
        max_time_seconds=max_time_seconds,
    )
    assert result.status == expected_status, (
        f"{machine.name} {method} {path} returned HTTP {result.status} "
        f"(expected {expected_status}): {result.body_text}"
    )
    return result.json_body


def wait_for_healthz(machine: NspawnMachineLike, timeout_seconds: float = 30.0) -> None:
    """Wait until `machine`'s local `/healthz` endpoint returns HTTP 200 `{status: 'ok'}`."""

    def check_health() -> bool:
        code, stdout = machine.execute(
            build_curl_command("GET", f"{LOCAL_BASE_URL}/healthz", max_time_seconds=5)
        )
        if code != 0:
            return False
        parsed = parse_curl_output(stdout)
        return (
            parsed.status == 200
            and isinstance(parsed.json_body, Mapping)
            and parsed.json_body.get("status") == "ok"
        )

    wait_for(
        f"{machine.name} /healthz ok", check_health, timeout_seconds=timeout_seconds
    )


def register_session(
    machine: NspawnMachineLike,
    session_id: str,
    session_secret: str | None = None,
) -> str:
    """Register or rebind a local broker session and return its `session_secret`."""
    payload = MappingProxyType(
        {
            "session_id": session_id,
            "vendor": "codex",
            "workspace": "/repo",
            "mode": "listen",
        }
        | ({"session_secret": session_secret} if session_secret is not None else {})
    )
    resp = local_http(machine, "POST", "/sessions/register", payload=payload)
    return str(resp["session_secret"])


def _expect_mapping(value: Any, context: str) -> Mapping[str, Any]:
    """Assert that a decoded JSON value is a mapping and return it typed as `Mapping[str, Any]`."""
    assert isinstance(value, Mapping), (
        f"expected JSON object for {context}, got {value!r}"
    )
    return value


def send_message(
    machine: NspawnMachineLike,
    from_session: str,
    session_secret: str,
    to_session: str,
    body: str,
    thread_id: str,
    *,
    require_ack: bool = False,
    ack_timeout_seconds: int | None = None,
) -> Mapping[str, Any]:
    """Send a broker message via `POST /messages/send` and return the JSON response."""
    payload = MappingProxyType(
        {
            "from_session": from_session,
            "session_secret": session_secret,
            "to_session": to_session,
            "body": body,
            "thread_id": thread_id,
        }
        | ({"require_ack": True} if require_ack else {})
        | (
            {"ack_timeout_seconds": ack_timeout_seconds}
            if ack_timeout_seconds is not None
            else {}
        )
    )
    return _expect_mapping(
        local_http(machine, "POST", "/messages/send", payload=payload),
        f"{machine.name} POST /messages/send",
    )


def wait_messages(
    machine: NspawnMachineLike,
    session_id: str,
    session_secret: str,
    timeout_seconds: int = 0,
) -> Mapping[str, Any]:
    """Call `POST /messages/wait` on `machine` and return the JSON response."""
    return _expect_mapping(
        local_http(
            machine,
            "POST",
            "/messages/wait",
            payload=MappingProxyType(
                {
                    "session_id": session_id,
                    "session_secret": session_secret,
                    "timeout_seconds": timeout_seconds,
                }
            ),
            max_time_seconds=max(15, timeout_seconds + 10),
        ),
        f"{machine.name} POST /messages/wait",
    )


def get_message(
    machine: NspawnMachineLike,
    session_id: str,
    session_secret: str,
    message_id: int,
) -> Mapping[str, Any]:
    """Fetch `GET /messages/{id}` authenticated as `session_id`."""
    resp = local_http(
        machine,
        "GET",
        f"/messages/{message_id}",
        headers=MappingProxyType(
            {
                "X-Agentelegraph-Session-Id": session_id,
                "X-Agentelegraph-Session-Secret": session_secret,
            }
        ),
    )
    return _expect_mapping(
        resp["message"], f"{machine.name} GET /messages/{message_id}"
    )


def ack_message(
    machine: NspawnMachineLike,
    session_id: str,
    session_secret: str,
    message_id: int,
    status: str,
    note: str,
) -> Mapping[str, Any]:
    """Transition a delivered message's ack status via `POST /messages/{id}/status`."""
    resp = local_http(
        machine,
        "POST",
        f"/messages/{message_id}/status",
        payload=MappingProxyType(
            {
                "session_id": session_id,
                "session_secret": session_secret,
                "status": status,
                "note": note,
            }
        ),
    )
    return _expect_mapping(
        resp["message"], f"{machine.name} POST /messages/{message_id}/status"
    )


def revoke_message(
    machine: NspawnMachineLike,
    from_session: str,
    session_secret: str,
    message_id: int,
) -> Mapping[str, Any]:
    """Revoke an outbound message via `POST /messages/revoke`."""
    return _expect_mapping(
        local_http(
            machine,
            "POST",
            "/messages/revoke",
            payload=MappingProxyType(
                {
                    "from_session": from_session,
                    "session_secret": session_secret,
                    "message_id": message_id,
                }
            ),
        ),
        f"{machine.name} POST /messages/revoke",
    )


def query_broker(
    machine: NspawnMachineLike,
    query_payload: Mapping[str, Any],
    *,
    session_id: str | None = None,
    session_secret: str | None = None,
) -> Mapping[str, Any]:
    """Execute `POST /query` against `machine`'s local broker."""
    headers: Mapping[str, str] = (
        MappingProxyType(
            {
                "X-Agentelegraph-Session-Id": session_id,
                "X-Agentelegraph-Session-Secret": session_secret,
            }
        )
        if session_id is not None and session_secret is not None
        else MappingProxyType({})
    )
    return _expect_mapping(
        local_http(machine, "POST", "/query", payload=query_payload, headers=headers),
        f"{machine.name} POST /query",
    )


def federation_status(machine: NspawnMachineLike) -> Mapping[str, Any]:
    """Fetch Go's read-only `GET /federation/status` telemetry snapshot."""
    return _expect_mapping(
        local_http(machine, "GET", "/federation/status"),
        f"{machine.name} GET /federation/status",
    )


def find_peer_status(
    status_json: Mapping[str, Any], peer_node: str
) -> Mapping[str, Any]:
    """Locate `peer_node` inside a `GET /federation/status` response."""
    peers = status_json.get("peers") or ()
    matched = next(
        (peer for peer in peers if peer.get("node_id") == peer_node),
        None,
    )
    if matched is None:
        raise AssertionError(
            f"peer {peer_node!r} not found in /federation/status: {status_json}"
        )
    return _expect_mapping(matched, f"peer {peer_node!r} status")


def query_message_items(
    machine: NspawnMachineLike,
    *,
    thread_id: str | None = None,
    session_id: str | None = None,
    session_secret: str | None = None,
    include_body: bool = False,
) -> tuple[Mapping[str, Any], ...]:
    """Query local messages via `POST /query` (storage-backend-agnostic)."""
    payload = MappingProxyType(
        {"view": "messages", "limit": 500}
        | ({"include_body": True} if include_body else {})
    )
    resp = query_broker(
        machine,
        payload,
        session_id=session_id,
        session_secret=session_secret,
    )
    items = tuple(resp.get("items") or ())
    if thread_id is None:
        return items
    return tuple(item for item in items if item.get("thread_id") == thread_id)


def resolve_container_ipv4(machine: NspawnMachineLike) -> str:
    """Resolve `machine`'s global IPv4 address on the test netns bridge."""
    return parse_container_ipv4(machine.succeed("ip -4 -o addr show scope global"))


def assert_bbolt_and_nats_storage(machine: NspawnMachineLike) -> None:
    """Verify `machine` has a valid `0600` bbolt database and non-empty NATS JetStream storage."""
    existing_db = next(
        (
            candidate
            for rel in BROKER_BBOLT_RELPATHS
            if (candidate := machine.state_dir / rel).is_file()
        ),
        None,
    )
    assert existing_db is not None, (
        f"{machine.name}: expected bbolt database under {machine.state_dir}"
    )
    st = existing_db.stat()
    assert st.st_size > 0, f"{machine.name}: bbolt file {existing_db} is empty"
    assert (st.st_mode & 0o777) == 0o600, (
        f"{machine.name}: expected mode 0600 on {existing_db}, got {oct(st.st_mode & 0o777)}"
    )
    with existing_db.open("rb") as handle:
        header = handle.read(64)
    assert is_bbolt_header(header), (
        f"{machine.name}: {existing_db} does not have bbolt meta magic 0xED0CDAED"
    )
    nats_dir = machine.state_dir / NATS_STORE_RELPATH
    assert nats_dir.is_dir(), (
        f"{machine.name}: expected embedded NATS JetStream store directory at {nats_dir}"
    )
    assert any(nats_dir.rglob("*")), (
        f"{machine.name}: embedded NATS JetStream store directory {nats_dir} is empty"
    )


def _peer_connected_to_relay(machine: NspawnMachineLike) -> bool:
    """Return True when `machine`'s embedded NATS LeafNode is connected to `relay`."""
    status = federation_status(machine)
    return (
        status["nats"]["running"] is True
        and find_peer_status(status, "relay")["connected"] is True
    )


def provision_and_start_cluster(
    relay: NspawnMachineLike,
    laptop1: NspawnMachineLike,
    laptop2: NspawnMachineLike,
    runtime_secrets: RuntimeSecrets,
) -> None:
    """Boot all three containers, install runtime secrets, and start `agentelegraph.service`."""
    nodes = MappingProxyType({"relay": relay, "laptop1": laptop1, "laptop2": laptop2})
    for machine in nodes.values():
        machine.wait_for_unit("multi-user.target", timeout=dt.timedelta(seconds=60))

    # Confirm expected host-side veth interfaces exist inside the sandbox netns.
    links_output = run_host_command(("ip", "-o", "link", "show")).stdout
    for iface in ("relay-eth1", "laptop1-eth1", "laptop2-eth1"):
        assert f" {iface}@" in links_output or f" {iface}:" in links_output, (
            f"Expected host veth `{iface}` missing from netns:\n{links_output}"
        )

    for install in build_secret_install_plan(runtime_secrets):
        nodes[install.container_name].succeed(
            build_secret_install_command(install.filename, install.value)
        )

    for machine in nodes.values():
        machine.succeed("systemctl start agentelegraph.service")
        machine.wait_for_unit("agentelegraph.service", timeout=dt.timedelta(seconds=30))
        wait_for_healthz(machine)

    for peer_machine in (laptop1, laptop2):
        wait_for(
            f"{peer_machine.name} NATS LeafNode connected to relay",
            functools.partial(_peer_connected_to_relay, peer_machine),
        )
