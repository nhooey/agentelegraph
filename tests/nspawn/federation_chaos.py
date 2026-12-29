"""Multi-node NixOS systemd-nspawn federation fault-injection chaos suite.

Driven by `pkgs.testers.runNixOSTest` (`containers = { relay, laptop1, laptop2 }`).
All peer and identity secrets are generated at test runtime and written with mode
`0600` under `/run/agentelegraph-secrets/` inside each container; zero secret
material resides in `/nix/store`.
"""

import contextlib
import dataclasses
import datetime as dt
import functools
import json
import secrets
import shlex
import socket
import sqlite3
import subprocess
import time
import uuid
from collections.abc import Callable, Generator, Mapping, Sequence
from dataclasses import dataclass
from pathlib import Path
from types import MappingProxyType
from typing import Any

# ---------------------------------------------------------------------------
# Pure immutable domain models & builders (Tier 1 stdlib only)
# ---------------------------------------------------------------------------

FEDERATION_PORT = 7337
NATS_LEAF_PORT = 7422
TRANSPORT = str(globals().get("FEDERATION_TRANSPORT", "http"))
CHAOS_DROP_PORT = NATS_LEAF_PORT if TRANSPORT == "nats" else FEDERATION_PORT
LOCAL_BASE_URL = f"http://127.0.0.1:{FEDERATION_PORT}"
SECRETS_DIR = "/run/agentelegraph-secrets"
AGNES_WAKE_MARKER = "/var/lib/agentelegraph/agnes-woke"
BROKER_DB_RELPATH = Path("var/lib/agentelegraph/broker.sqlite3")
BROKER_BBOLT_RELPATHS = (
    Path("var/lib/agentelegraph/broker.bbolt"),
    Path("var/lib/agentelegraph/.local/share/agentelegraph/broker.bbolt"),
    BROKER_DB_RELPATH,
)
NATS_STORE_RELPATH = Path("var/lib/agentelegraph/nats")
BBOLT_META_MAGIC = 0xED0CDAED
NFT_ASYM_TABLE = "chaos_asym"
NFT_ASYM_CHAIN = "forward"


@dataclass(frozen=True, slots=True)
class RuntimeSecrets:
    l1_relay: str
    l2_relay: str
    l1_l2: str
    agnes: str


@dataclass(frozen=True, slots=True)
class SecretInstall:
    container_name: str
    filename: str
    value: str


@dataclass(frozen=True, slots=True)
class HttpResult:
    status: int
    body_text: str
    json_body: Any


@dataclass(frozen=True, slots=True)
class OutboxRow:
    outbox_id: int
    envelope_kind: str
    target_node: str
    next_hop_node: str
    origin_node: str
    origin_message_id: int | None
    local_message_id: int | None
    envelope_id: str
    payload_json: str
    state: str
    attempts: int


@dataclass(frozen=True, slots=True)
class FederationMessagePayload:
    from_session: str
    to_session: str
    thread_id: str
    body: str
    metadata: Mapping[str, str] = MappingProxyType({})
    require_ack: bool = False
    ack_timeout_seconds: int | None = None


@dataclass(frozen=True, slots=True)
class FederationEnvelope:
    envelope_id: str
    origin_node: str
    target_node: str
    origin_message_id: int
    kind: str
    payload: FederationMessagePayload


@dataclass(frozen=True, slots=True)
class SpoofCaseSpec:
    label: str
    peer_node: str
    bearer_secret: str
    origin_node: str
    target_node: str
    from_session: str
    to_session: str
    body: str
    expected_statuses: frozenset[int]
    metadata: Mapping[str, str] = MappingProxyType({})


@dataclass(frozen=True, slots=True)
class SpoofCase:
    label: str
    peer_node: str
    bearer_secret: str
    envelope: FederationEnvelope
    expected_statuses: frozenset[int]


@dataclass(frozen=True, slots=True)
class PollAttempt:
    succeeded: bool
    value: Any = None
    error: Exception | None = None


SPOOF_CASE_COUNT = 7


def to_json_value(value: Any) -> Any:
    """Convert immutable core values (frozen dataclasses, `MappingProxyType`, tuples) to JSON primitives."""
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        return {
            field.name: to_json_value(getattr(value, field.name))
            for field in dataclasses.fields(value)
        }
    if isinstance(value, Mapping):
        return {str(key): to_json_value(item) for key, item in value.items()}
    if isinstance(value, (tuple, list, frozenset)):
        return [to_json_value(item) for item in value]
    return value


def freeze_json(value: Any) -> Any:
    """Freeze decoded JSON containers recursively into `MappingProxyType` and `tuple`."""
    if isinstance(value, dict):
        return MappingProxyType({key: freeze_json(item) for key, item in value.items()})
    if isinstance(value, list):
        return tuple(freeze_json(item) for item in value)
    return value


def build_secret_install_plan(
    runtime_secrets: RuntimeSecrets,
) -> tuple[SecretInstall, ...]:
    """Build the declarative per-container runtime secret installation table."""
    return (
        SecretInstall("relay", "laptop1.secret", runtime_secrets.l1_relay),
        SecretInstall("relay", "laptop2.secret", runtime_secrets.l2_relay),
        SecretInstall("laptop1", "relay.secret", runtime_secrets.l1_relay),
        SecretInstall("laptop1", "laptop2.secret", runtime_secrets.l1_l2),
        SecretInstall("laptop2", "relay.secret", runtime_secrets.l2_relay),
        SecretInstall("laptop2", "laptop1.secret", runtime_secrets.l1_l2),
        SecretInstall("laptop2", "agnes.secret", runtime_secrets.agnes),
    )


def build_secret_install_command(filename: str, secret_value: str) -> str:
    """Build a shell command writing a `0600` secret file owned by `agentelegraph`."""
    target = f"{SECRETS_DIR}/{filename}"
    return " && ".join(
        (
            f"install -d -o agentelegraph -g agentelegraph -m 0750 {shlex.quote(SECRETS_DIR)}",
            "umask 077",
            f"printf '%s\\n' {shlex.quote(secret_value)} > {shlex.quote(target)}",
            f"chown agentelegraph:agentelegraph {shlex.quote(target)}",
            f"chmod 0600 {shlex.quote(target)}",
        )
    )


def build_curl_command(
    method: str,
    url: str,
    payload: Any = None,
    headers: Mapping[str, str] = MappingProxyType({}),
    max_time_seconds: int = 15,
) -> str:
    """Construct a deterministic `curl` command emitting body plus trailing HTTP status line."""
    header_parts = tuple(
        arg for name, value in headers.items() for arg in ("-H", f"{name}: {value}")
    )
    payload_parts = (
        (
            "-H",
            "Content-Type: application/json",
            "--data-raw",
            json.dumps(to_json_value(payload)),
        )
        if payload is not None
        else ()
    )
    argv = (
        "curl",
        "-sS",
        "--max-time",
        str(max_time_seconds),
        "-X",
        method,
        "-w",
        "\n%{http_code}",
        *header_parts,
        *payload_parts,
        url,
    )
    return shlex.join(argv)


def parse_curl_output(raw_output: str) -> HttpResult:
    """Parse combined body + trailing status-code line from `build_curl_command`."""
    trimmed = raw_output.rstrip("\n")
    raw_body, sep, raw_status = trimmed.rpartition("\n")
    body_text, status_str = (raw_body, raw_status) if sep else ("", trimmed)
    status = int(status_str.strip())
    parsed: Any = None
    if body_text.strip():
        try:
            parsed = freeze_json(json.loads(body_text))
        except json.JSONDecodeError:
            parsed = None
    return HttpResult(status=status, body_text=body_text, json_body=parsed)


def build_nft_asymmetric_drop_script(target_oif: str, port: int) -> str:
    """Build a dual-stack `nft bridge` ruleset dropping HTTP response `PSH` packets to `target_oif`.

    Matching `ether type { ip, ip6 }` prevents IPv6 fallback from bypassing the asymmetric
    partition while still allowing TCP handshakes (`SYN`/`SYN-ACK`/`ACK`) and inbound HTTP
    request payloads to reach and commit on the destination container before the response drops.
    """
    return "\n".join(
        (
            f"table bridge {NFT_ASYM_TABLE} {{",
            f"  chain {NFT_ASYM_CHAIN} {{",
            "    type filter hook forward priority 0; policy accept;",
            (
                f'    oifname "{target_oif}" ether type {{ ip, ip6 }} '
                f"meta l4proto tcp tcp sport {port} tcp flags & psh != 0 counter drop"
            ),
            "  }",
            "}",
            "",
        )
    )


def parse_nft_drop_packets(nft_table_output: str) -> int:
    """Extract the `packets <N>` counter from `nft list table bridge ...` output."""
    tokens = nft_table_output.split()
    return sum(
        int(tokens[idx + 1])
        for idx, token in enumerate(tokens[:-1])
        if token == "packets" and tokens[idx + 1].isdigit()
    )


def build_nats_leaf_wire(
    user: str,
    password: str,
    publish_subject: str | None = None,
) -> bytes:
    """Build the NATS LeafNode wire frames (`CONNECT`, optional `LMSG`, and `PING`)."""
    connect_json = json.dumps(
        {
            "verbose": False,
            "pedantic": False,
            "protocol": 1,
            "user": user,
            "pass": password,
        }
    )
    lmsg_frame = (
        f"LMSG {publish_subject} 2\r\n{{}}\r\n" if publish_subject is not None else ""
    )
    return f"CONNECT {connect_json}\r\n{lmsg_frame}PING\r\n".encode("utf-8")


def parse_container_ipv4(ip_addr_output: str) -> str:
    """Extract the first global IPv4 address from `ip -4 -o addr show scope global` output."""
    tokens_per_line = (line.split() for line in ip_addr_output.splitlines())
    ipv4_addrs = (
        tokens[idx + 1].split("/", maxsplit=1)[0]
        for tokens in tokens_per_line
        for idx, token in enumerate(tokens[:-1])
        if token == "inet"
    )
    addr = next(ipv4_addrs, None)
    if addr is None:
        raise AssertionError(
            f"no global IPv4 address found in `ip addr` output:\n{ip_addr_output}"
        )
    return addr


def build_federation_message_envelope(
    envelope_id: str,
    origin_node: str,
    target_node: str,
    from_session: str,
    to_session: str,
    body: str,
    thread_id: str,
    metadata: Mapping[str, str] = MappingProxyType({}),
    origin_message_id: int = 9001,
) -> FederationEnvelope:
    """Build an immutable `FederationEnvelope` for `/federation/ingest`."""
    return FederationEnvelope(
        envelope_id=envelope_id,
        origin_node=origin_node,
        target_node=target_node,
        origin_message_id=origin_message_id,
        kind="message",
        payload=FederationMessagePayload(
            from_session=from_session,
            to_session=to_session,
            thread_id=thread_id,
            body=body,
            metadata=MappingProxyType(dict(metadata)),
            require_ack=False,
            ack_timeout_seconds=None,
        ),
    )


def build_spoof_case_specs(
    runtime_secrets: RuntimeSecrets,
) -> tuple[SpoofCaseSpec, ...]:
    """Return the declarative specification table of adversarial `/federation/ingest` cases."""
    return (
        SpoofCaseSpec(
            label="forged-origin-rogue",
            peer_node="laptop1",
            bearer_secret=runtime_secrets.l1_l2,
            origin_node="rogue",
            target_node="laptop2",
            from_session="hank",
            to_session="agnes",
            body="spoofed-origin-rogue",
            expected_statuses=frozenset({403}),
        ),
        SpoofCaseSpec(
            label="forged-origin-impersonate-self",
            peer_node="laptop1",
            bearer_secret=runtime_secrets.l1_l2,
            origin_node="laptop2",
            target_node="laptop2",
            from_session="hank",
            to_session="agnes",
            body="spoofed-origin-self",
            expected_statuses=frozenset({403}),
        ),
        SpoofCaseSpec(
            label="forged-broker-sender",
            peer_node="laptop1",
            bearer_secret=runtime_secrets.l1_l2,
            origin_node="laptop1",
            target_node="laptop2",
            from_session="_broker",
            to_session="agnes",
            body="spoofed-broker-alert",
            expected_statuses=frozenset({403}),
        ),
        SpoofCaseSpec(
            label="forged-reserved-metadata",
            peer_node="laptop1",
            bearer_secret=runtime_secrets.l1_l2,
            origin_node="laptop1",
            target_node="laptop2",
            from_session="hank",
            to_session="agnes",
            body="spoofed-metadata",
            expected_statuses=frozenset({403}),
            metadata=MappingProxyType({"agentelegraph.kind": "unread_timeout"}),
        ),
        SpoofCaseSpec(
            label="invalid-bearer-token",
            peer_node="laptop1",
            bearer_secret="definitely-invalid-peer-secret",
            origin_node="laptop1",
            target_node="laptop2",
            from_session="hank",
            to_session="agnes",
            body="wrong-token",
            expected_statuses=frozenset({401}),
        ),
        SpoofCaseSpec(
            label="unknown-peer-node",
            peer_node="rogue-peer",
            bearer_secret=runtime_secrets.l1_l2,
            origin_node="rogue-peer",
            target_node="laptop2",
            from_session="hank",
            to_session="agnes",
            body="unknown-peer",
            expected_statuses=frozenset({401}),
        ),
        SpoofCaseSpec(
            label="policy-denied-sender",
            peer_node="laptop1",
            bearer_secret=runtime_secrets.l1_l2,
            origin_node="laptop1",
            target_node="laptop2",
            from_session="mallory",
            to_session="agnes",
            body="unauthorized-sender",
            expected_statuses=frozenset({403}),
        ),
    )


def build_spoof_cases(
    runtime_secrets: RuntimeSecrets,
    envelope_ids: Sequence[str],
) -> tuple[SpoofCase, ...]:
    """Build immutable adversarial `/federation/ingest` cases paired with caller-provided envelope IDs."""
    specs = build_spoof_case_specs(runtime_secrets)
    return tuple(
        SpoofCase(
            label=spec.label,
            peer_node=spec.peer_node,
            bearer_secret=spec.bearer_secret,
            envelope=build_federation_message_envelope(
                envelope_id=envelope_id,
                origin_node=spec.origin_node,
                target_node=spec.target_node,
                from_session=spec.from_session,
                to_session=spec.to_session,
                body=spec.body,
                thread_id="s6-spoof",
                metadata=spec.metadata,
            ),
            expected_statuses=spec.expected_statuses,
        )
        for spec, envelope_id in zip(specs, envelope_ids, strict=True)
    )


def find_pending_outbound_entry(
    query_json: Mapping[str, Any], message_id: int
) -> Mapping[str, Any] | None:
    """Locate a message in `caller_awareness.pending_outbound` by `message_id`."""
    awareness = query_json.get("caller_awareness") or MappingProxyType({})
    pending = awareness.get("pending_outbound") or ()
    return next(
        (item for item in pending if item.get("message_id") == message_id),
        None,
    )


def has_session_status(
    sessions_query_json: Mapping[str, Any], session_id: str, expected_status: str
) -> bool:
    """Return True when `sessions` query response reports `session_id` in `expected_status`."""
    items = sessions_query_json.get("items") or ()
    return any(
        item.get("session_id") == session_id and item.get("status") == expected_status
        for item in items
    )


# ---------------------------------------------------------------------------
# Thin I/O shell: host netns fault injection, container HTTP/SQLite helpers
# ---------------------------------------------------------------------------


def run_host_command(
    argv: tuple[str, ...],
    *,
    input_text: str | None = None,
    check: bool = True,
) -> subprocess.CompletedProcess[str]:
    """Execute a kernel networking command (`ip`, `tc`, `nft`) in the test netns."""
    return subprocess.run(
        argv,
        input=input_text,
        text=True,
        capture_output=True,
        check=check,
    )


@contextlib.contextmanager
def link_down(veth_name: str) -> Generator[None, None, None]:
    """Bring a container host `veth` interface DOWN and restore it UP on exit."""
    run_host_command(("ip", "link", "set", veth_name, "down"))
    try:
        yield
    finally:
        run_host_command(("ip", "link", "set", veth_name, "up"), check=False)


@contextlib.contextmanager
def netem_impairment(
    veth_name: str, delay: str = "100ms", loss: str = "20%"
) -> Generator[None, None, None]:
    """Attach a `tc netem` qdisc to `veth_name` and always remove it on exit."""
    run_host_command(
        (
            "tc",
            "qdisc",
            "replace",
            "dev",
            veth_name,
            "root",
            "netem",
            "delay",
            delay,
            "loss",
            loss,
        )
    )
    try:
        yield
    finally:
        run_host_command(("tc", "qdisc", "del", "dev", veth_name, "root"), check=False)


@contextlib.contextmanager
def nft_asymmetric_drop(
    target_oif: str, port: int = FEDERATION_PORT
) -> Generator[None, None, None]:
    """Install a dual-stack `nft bridge` drop table for responses to `target_oif` and clean up."""
    run_host_command(("nft", "delete", "table", "bridge", NFT_ASYM_TABLE), check=False)
    script = build_nft_asymmetric_drop_script(target_oif, port)
    run_host_command(("nft", "-f", "-"), input_text=script)
    try:
        yield
    finally:
        run_host_command(
            ("nft", "delete", "table", "bridge", NFT_ASYM_TABLE), check=False
        )


def _run_poll_attempt(predicate: Callable[[], Any]) -> PollAttempt:
    """Evaluate a single poll attempt and capture exceptions as an immutable value."""
    try:
        value = predicate()
        return PollAttempt(succeeded=bool(value), value=value)
    except Exception as exc:  # noqa: BLE001
        return PollAttempt(succeeded=False, error=exc)


def _poll_until_deadline(
    predicate: Callable[[], Any],
    deadline: float,
    interval_seconds: float,
) -> Generator[PollAttempt, None, None]:
    """Yield bounded poll attempts until `predicate` succeeds or `deadline` expires."""
    while time.monotonic() < deadline:
        attempt = _run_poll_attempt(predicate)
        yield attempt
        if attempt.succeeded:
            return
        time.sleep(interval_seconds)


def wait_for(
    description: str,
    predicate: Callable[[], Any],
    timeout_seconds: float = 30.0,
    interval_seconds: float = 0.25,
) -> Any:
    """Poll `predicate()` until it returns a truthy value or raise AssertionError."""
    deadline = time.monotonic() + timeout_seconds
    final_attempt = functools.reduce(
        lambda _previous, current: current,
        _poll_until_deadline(predicate, deadline, interval_seconds),
        PollAttempt(succeeded=False),
    )
    if final_attempt.succeeded:
        return final_attempt.value
    suffix = (
        f" (last error: {final_attempt.error})"
        if final_attempt.error is not None
        else ""
    )
    raise AssertionError(
        f"Timed out after {timeout_seconds:.1f}s waiting for: {description}{suffix}"
    )


def container_http(
    machine: NspawnMachine,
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
    machine: NspawnMachine,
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


def wait_for_healthz(machine: NspawnMachine, timeout_seconds: float = 30.0) -> None:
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


def read_outbox_rows(machine: NspawnMachine) -> tuple[OutboxRow, ...]:
    """Read `federation_outbox` rows from `machine`'s WAL SQLite database in read-only mode."""
    db_path = machine.state_dir / BROKER_DB_RELPATH
    conn = sqlite3.connect(str(db_path), timeout=5.0)
    try:
        conn.execute("PRAGMA query_only = ON")
        cursor = conn.execute(
            "SELECT id, envelope_kind, target_node, next_hop_node, origin_node, "
            "origin_message_id, local_message_id, envelope_id, payload_json, state, attempts "
            "FROM federation_outbox ORDER BY id ASC"
        )
        return tuple(OutboxRow(*row) for row in cursor.fetchall())
    finally:
        conn.close()


def read_message_rows(
    machine: NspawnMachine, thread_id: str | None = None
) -> tuple[tuple[int, str, str, str | None, str, str, str], ...]:
    """Read `(id, from_session, to_session, thread_id, body, delivery_state, ack_state)` rows."""
    db_path = machine.state_dir / BROKER_DB_RELPATH
    base_sql = (
        "SELECT id, from_session, to_session, thread_id, body, delivery_state, ack_state "
        "FROM messages"
    )
    query_sql, params = (
        (f"{base_sql} ORDER BY id ASC", ())
        if thread_id is None
        else (f"{base_sql} WHERE thread_id = ? ORDER BY id ASC", (thread_id,))
    )
    conn = sqlite3.connect(str(db_path), timeout=5.0)
    try:
        conn.execute("PRAGMA query_only = ON")
        cursor = conn.execute(query_sql, params)
        return tuple(cursor.fetchall())
    finally:
        conn.close()


def register_session(
    machine: NspawnMachine,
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


def send_message(
    machine: NspawnMachine,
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
    return local_http(machine, "POST", "/messages/send", payload=payload)


def wait_messages(
    machine: NspawnMachine,
    session_id: str,
    session_secret: str,
    timeout_seconds: int = 0,
) -> Mapping[str, Any]:
    """Call `POST /messages/wait` on `machine` and return the JSON response."""
    return local_http(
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
    )


def get_message(
    machine: NspawnMachine,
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
    return resp["message"]


def ack_message(
    machine: NspawnMachine,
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
    return resp["message"]


def revoke_message(
    machine: NspawnMachine,
    from_session: str,
    session_secret: str,
    message_id: int,
) -> Mapping[str, Any]:
    """Revoke an outbound message via `POST /messages/revoke`."""
    return local_http(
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
    )


def query_broker(
    machine: NspawnMachine,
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
    return local_http(machine, "POST", "/query", payload=query_payload, headers=headers)


def federation_status(machine: NspawnMachine) -> Mapping[str, Any]:
    """Fetch Go's read-only `GET /federation/status` telemetry snapshot."""
    return local_http(machine, "GET", "/federation/status")


def find_peer_status(
    status_json: Mapping[str, Any], peer_node: str
) -> Mapping[str, Any]:
    """Locate `peer_node` inside a `GET /federation/status` response."""
    peers = status_json.get("peers") or ()
    for peer in peers:
        if peer.get("node_id") == peer_node:
            return peer
    raise AssertionError(
        f"peer {peer_node!r} not found in /federation/status: {status_json}"
    )


def query_message_items(
    machine: NspawnMachine,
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


def resolve_container_ipv4(machine: NspawnMachine) -> str:
    """Resolve `machine`'s global IPv4 address on the test netns bridge."""
    return parse_container_ipv4(machine.succeed("ip -4 -o addr show scope global"))


def _iter_nats_response_chunks(sock: socket.socket) -> Generator[str, None, None]:
    """Yield decoded TCP chunks from a NATS LeafNode socket until EOF, timeout, or terminal frame."""
    accumulated = ""
    while True:
        try:
            data = sock.recv(4096)
        except TimeoutError:
            return
        if not data:
            return
        chunk = data.decode("utf-8", "replace")
        accumulated += chunk
        yield chunk
        if "-ERR" in accumulated or "PONG" in accumulated:
            return


def run_nats_leaf_probe(
    host_ip: str,
    port: int,
    user: str,
    password: str,
    publish_subject: str | None = None,
) -> str:
    """Connect directly to a NATS LeafNode TCP port and return the server's protocol response."""
    wire = build_nats_leaf_wire(user, password, publish_subject)
    with socket.create_connection((host_ip, port), timeout=5.0) as sock:
        sock.settimeout(3.0)
        banner = sock.recv(4096).decode("utf-8", "replace")
        sock.sendall(wire)
        reply = "".join(_iter_nats_response_chunks(sock))
    return f"{banner.strip()}\n{reply.strip()}"


def provision_and_start_cluster(
    relay: NspawnMachine,
    laptop1: NspawnMachine,
    laptop2: NspawnMachine,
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

    if TRANSPORT == "nats":
        for peer_machine in (laptop1, laptop2):
            wait_for(
                f"{peer_machine.name} NATS LeafNode connected to relay",
                lambda m=peer_machine: (
                    (st := federation_status(m))["nats"]["running"] is True
                    and find_peer_status(st, "relay")["connected"] is True
                ),
            )


# ---------------------------------------------------------------------------
# Six end-to-end federation chaos scenarios
# ---------------------------------------------------------------------------


def scenario_1_direct_send_reply_wake_and_ack(
    laptop1: NspawnMachine,
    laptop2: NspawnMachine,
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
    laptop1: NspawnMachine,
    laptop2: NspawnMachine,
    hank_secret: str,
    agnes_secret: str,
) -> None:
    """Scenario 2: hard `ip link down` partition, honest `caller_awareness`, guaranteed local revoke."""
    # Drop `laptop2-eth1` and `relay-eth1` so `laptop1` cannot reach either direct peer or relay,
    # keeping outbound messages strictly local in `queued_for_peer` for guaranteed pre-handoff revoke.
    with link_down("laptop2-eth1"), link_down("relay-eth1"):
        if TRANSPORT == "nats":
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

        # `keep_id` has the lower outbox ID and occupies `laptop1`'s single per-hop worker during
        # its initial direct+relay timeout window (`6s`, i.e. 2 x `requestTimeoutMs = 3000`), so
        # `revoke_message` executes immediately while `revoked_id` stays strictly pre-handoff.
        revoked = revoke_message(laptop1, "hank", hank_secret, revoked_id)
        assert revoked.get("remote_revoke_queued", False) is False, (
            f"expected guaranteed local revoke (remote_revoke_queued=false): {revoked}"
        )
        assert revoked["message"]["state"] == "revoked"
        if TRANSPORT == "nats":
            fed_st = federation_status(laptop1)
            assert fed_st["nats"]["fed_out_messages"] == 1, (
                f"expected 1 remaining message in laptop1 FED_OUT after local revoke: {fed_st}"
            )
        else:
            cancelled_rows = tuple(
                row
                for row in read_outbox_rows(laptop1)
                if row.local_message_id == revoked_id and row.state == "cancelled"
            )
            assert len(cancelled_rows) == 1, (
                f"expected cancelled outbox row for {revoked_id}"
            )

    # Links restored: `keep_id` delivers once, while `revoked_id` never reaches `laptop2`.
    drained = wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=20)
    assert drained["timed_out"] is False, f"s2 wait timed out: {drained}"
    assert tuple(m["body"] for m in drained["messages"]) == ("s2-keep-after-partition",), (
        f"s2 unexpected drained messages: {drained}"
    )

    wait_for(
        "laptop1 marks kept message delivered after partition heals",
        lambda: (
            get_message(laptop1, "hank", hank_secret, keep_id)["state"] == "delivered"
        ),
    )
    extra_drain = wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=1)
    assert not extra_drain["messages"], f"s2 unexpected extra_drain: {extra_drain}"
    if TRANSPORT == "nats":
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
    else:
        s2_dest_rows = read_message_rows(laptop2, thread_id="s2-partition")
        assert len(s2_dest_rows) == 1 and s2_dest_rows[0][4] == "s2-keep-after-partition", (
            f"revoked message leaked or duplicated on laptop2: {s2_dest_rows}"
        )


def scenario_3_disjoint_sleep_windows_via_relay(
    relay: NspawnMachine,
    laptop1: NspawnMachine,
    laptop2: NspawnMachine,
    hank_secret: str,
    agnes_secret: str,
) -> None:
    """Scenario 3: strictly zero simultaneous laptop uptime across `laptop1 -> relay -> laptop2`."""
    try:
        # Window 1: `laptop2` asleep (`laptop2-eth1` DOWN), `laptop1` + `relay` awake.
        relay_baseline_w1 = (
            int(federation_status(relay)["nats"]["fed_relay_messages"])
            if TRANSPORT == "nats"
            else 0
        )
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

        if TRANSPORT == "nats":
            wait_for(
                "laptop1 drains FED_OUT to relay and relay holds FED_RELAY custody",
                lambda: (
                    federation_status(laptop1)["nats"]["fed_out_messages"] == 0
                    and int(federation_status(relay)["nats"]["fed_relay_messages"])
                    >= relay_baseline_w1 + 1
                ),
            )
            assert get_message(laptop1, "hank", hank_secret, origin_msg_id)[
                "state"
            ] in ("queued_for_peer", "pending")
            relay_baseline_w2 = int(
                federation_status(relay)["nats"]["fed_relay_messages"]
            )
        else:
            wait_for(
                "laptop1 hands off to relay and relay holds pending custody for laptop2",
                lambda: (
                    any(
                        row.local_message_id == origin_msg_id and row.state == "relayed"
                        for row in read_outbox_rows(laptop1)
                    )
                    and any(
                        row.envelope_kind == "message"
                        and row.origin_node == "laptop1"
                        and row.target_node == "laptop2"
                        and row.state == "pending"
                        and "across-disjoint-sleep-window" in row.payload_json
                        for row in read_outbox_rows(relay)
                    )
                ),
            )
            assert (
                get_message(laptop1, "hank", hank_secret, origin_msg_id)["state"]
                == "queued_for_peer"
            )
            relay_baseline_w2 = 0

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

        if TRANSPORT == "nats":
            wait_for(
                "laptop2 drains reverse receipt and acks into relay FED_RELAY",
                lambda: (
                    federation_status(laptop2)["nats"]["fed_out_messages"] == 0
                    and int(federation_status(relay)["nats"]["fed_relay_messages"])
                    >= relay_baseline_w2 + 3
                ),
                timeout_seconds=35.0,
            )
        else:
            wait_for(
                "relay holds buffered reverse delivery_receipt and finished ack for laptop1",
                lambda: (
                    (rows := read_outbox_rows(relay))
                    and any(
                        row.envelope_kind == "delivery_receipt"
                        and row.target_node == "laptop1"
                        and row.origin_message_id == origin_msg_id
                        and row.state == "pending"
                        for row in rows
                    )
                    and any(
                        row.envelope_kind == "ack"
                        and row.target_node == "laptop1"
                        and row.origin_message_id == origin_msg_id
                        and row.state == "pending"
                        and '"finished"' in row.payload_json
                        and "done while laptop1 slept" in row.payload_json
                        for row in rows
                    )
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


def scenario_4_asymmetric_nft_drop_and_netem_dedup(
    laptop1: NspawnMachine,
    laptop2: NspawnMachine,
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

        if TRANSPORT == "nats":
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
        else:
            # Wait until:
            # 1) `laptop2` already committed the inbound message,
            # 2) `nft bridge` dropped response packets back to `laptop1-eth1`, AND
            # 3) `laptop1` timed out and scheduled a retry (`attempts >= 1`, still `pending`).
            wait_for(
                "laptop2 commits while nft drops responses and laptop1 retries",
                lambda: (
                    len(read_message_rows(laptop2, thread_id="s4-asym-dedup")) == 1
                    and parse_nft_drop_packets(
                        run_host_command(
                            ("nft", "list", "table", "bridge", NFT_ASYM_TABLE)
                        ).stdout
                    )
                    > 0
                    and any(
                        row.local_message_id == origin_msg_id
                        and row.state == "pending"
                        and row.attempts >= 1
                        for row in read_outbox_rows(laptop1)
                    )
                ),
                timeout_seconds=35.0,
            )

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
    if TRANSPORT == "nats":
        s4_items = query_message_items(
            laptop2,
            thread_id="s4-asym-dedup",
            session_id="agnes",
            session_secret=agnes_secret,
        )
        assert len(s4_items) == 1, (
            f"expected exactly 1 row on laptop2, found duplicates: {s4_items}"
        )
    else:
        s4_rows = read_message_rows(laptop2, thread_id="s4-asym-dedup")
        assert len(s4_rows) == 1, (
            f"expected exactly 1 row on laptop2, found duplicates: {s4_rows}"
        )


def is_bbolt_header(header_bytes: bytes) -> bool:
    """Return True when `header_bytes` carries bbolt's meta magic `0xED0CDAED` at offset 16."""
    return (
        len(header_bytes) >= 20
        and int.from_bytes(header_bytes[16:20], "little") == BBOLT_META_MAGIC
    )


def assert_bbolt_and_nats_storage(machine: NspawnMachine) -> None:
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


def scenario_5_sigkill_crash_idempotency(
    relay: NspawnMachine,
    laptop1: NspawnMachine,
    laptop2: NspawnMachine,
    hank_secret: str,
    agnes_secret: str,
) -> None:
    """Scenario 5: `SIGKILL` all three brokers mid-transfer and verify durable storage recovery.

    Verifies WAL SQLite recovery under `transport == "http"` and `bbolt` + embedded NATS
    JetStream FileStorage recovery under `transport == "nats"`.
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
            if TRANSPORT == "nats"
            else len(read_message_rows(laptop2, thread_id="s5-sigkill")) == 1
        ),
    )

    relay_baseline_s5 = (
        int(federation_status(relay)["nats"]["fed_relay_messages"])
        if TRANSPORT == "nats"
        else 0
    )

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
        if TRANSPORT == "nats":
            wait_for(
                "relay buffers s5-msg-1 and s5-msg-2 in FED_RELAY before SIGKILL",
                lambda: (
                    federation_status(laptop1)["nats"]["fed_out_messages"] == 0
                    and int(federation_status(relay)["nats"]["fed_relay_messages"])
                    >= relay_baseline_s5 + 2
                ),
            )
        else:
            wait_for(
                "relay buffers s5-msg-1 and s5-msg-2 before SIGKILL",
                lambda: (
                    sum(
                        1
                        for row in read_outbox_rows(relay)
                        if row.envelope_kind == "message"
                        and row.target_node == "laptop2"
                        and row.state == "pending"
                        and "s5-msg-" in row.payload_json
                    )
                    >= 2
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
            if TRANSPORT == "nats":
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

            def has_fresh_pid(machine: NspawnMachine, previous_pid: str) -> bool:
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
                if TRANSPORT == "nats":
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
            if TRANSPORT == "nats"
            else len(read_message_rows(laptop2, thread_id="s5-sigkill"))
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
    if TRANSPORT == "nats":
        final_items = query_message_items(
            laptop2,
            thread_id="s5-sigkill",
            session_id="agnes",
            session_secret=agnes_secret,
        )
        assert len(final_items) == len(expected_bodies), (
            f"duplicate rows after SIGKILL: {final_items}"
        )
    else:
        final_rows = read_message_rows(laptop2, thread_id="s5-sigkill")
        assert len(final_rows) == len(expected_bodies), (
            f"duplicate rows after SIGKILL: {final_rows}"
        )


def scenario_6_rogue_spoofing_and_policy_denial(
    laptop1: NspawnMachine,
    laptop2: NspawnMachine,
    runtime_secrets: RuntimeSecrets,
    agnes_secret: str,
) -> None:
    """Scenario 6: reject forged `origin_node`, `_broker`, reserved metadata, bad auth, and policy denials."""
    if TRANSPORT == "nats":
        baseline_count = len(
            query_message_items(
                laptop2, session_id="agnes", session_secret=agnes_secret
            )
        )

        # 6a. Direct adversarial NATS LeafNode probes against `laptop2:7422` and verify
        #     legacy HTTP `/federation/ingest` is absent (404).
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

        legacy_ingest = container_http(
            machine=laptop1,
            method="POST",
            url=f"http://laptop2:{FEDERATION_PORT}/federation/ingest",
            payload=MappingProxyType({}),
        )
        assert legacy_ingest.status == 404, (
            f"expected HTTP 404 for removed /federation/ingest on Go, got {legacy_ingest.status}"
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
                int(
                    find_peer_status(federation_status(laptop2), "relay")[
                        "dead_lettered"
                    ]
                )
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
            query_message_items(
                laptop2, session_id="agnes", session_secret=agnes_secret
            )
        )
        assert final_count == baseline_count, (
            f"laptop2 message count changed from {baseline_count} to {final_count}"
        )
        assert not wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=0)[
            "messages"
        ]
        return

    baseline_count = len(read_message_rows(laptop2))
    ingest_url = f"http://laptop2:{FEDERATION_PORT}/federation/ingest"

    # 6a. Direct adversarial HTTP calls to `laptop2`'s `/federation/ingest`.
    envelope_ids = tuple(str(uuid.uuid4()) for _ in range(SPOOF_CASE_COUNT))
    for case in build_spoof_cases(runtime_secrets, envelope_ids):
        result = container_http(
            machine=laptop1,
            method="POST",
            url=ingest_url,
            payload=MappingProxyType({"envelope": case.envelope}),
            headers=MappingProxyType(
                {
                    "X-Agentelegraph-Node-Id": case.peer_node,
                    "Authorization": f"Bearer {case.bearer_secret}",
                }
            ),
        )
        assert result.status in case.expected_statuses, (
            f"spoof case {case.label!r} returned HTTP {result.status} "
            f"(expected {sorted(case.expected_statuses)}): {result.body_text}"
        )

    # 6b. Real outbound send from unauthorized `mallory@laptop1` -> `agnes@laptop2`:
    #     destination `policy.grants` rejects with permanent 403, so `laptop1` dead-letters on
    #     attempt 1 with zero retry loops.
    mallory_secret = register_session(laptop1, "mallory")
    denied_send = send_message(
        laptop1,
        "mallory",
        mallory_secret,
        "agnes@laptop2",
        "policy-denied-end-to-end",
        "s6-policy-denied",
    )
    denied_msg_id = int(denied_send["message"]["id"])

    wait_for(
        "laptop1 dead-letters permanent 403 policy denial on first attempt",
        lambda: any(
            row.local_message_id == denied_msg_id
            and row.state == "dead_letter"
            and row.attempts == 1
            for row in read_outbox_rows(laptop1)
        ),
    )

    # Confirm zero retry loops continue after permanent 403 dead-lettering.
    time.sleep(1.5)
    denied_outbox = tuple(
        row
        for row in read_outbox_rows(laptop1)
        if row.local_message_id == denied_msg_id
    )
    assert len(denied_outbox) == 1
    assert denied_outbox[0].state == "dead_letter"
    assert denied_outbox[0].attempts == 1, (
        f"unexpected retry loop on permanent 403: {denied_outbox}"
    )

    # Zero new rows written on `laptop2` across all spoofing and policy-denial attempts.
    assert len(read_message_rows(laptop2)) == baseline_count, (
        f"laptop2 message count changed from {baseline_count} to {len(read_message_rows(laptop2))}"
    )
    assert not wait_messages(laptop2, "agnes", agnes_secret, timeout_seconds=0)[
        "messages"
    ]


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
