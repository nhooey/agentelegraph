"""Pure immutable domain models, constants, and builders for the nspawn chaos suite.

Strictly Tier-1 standard library only: zero I/O, zero clocks, zero mutation.
"""

import dataclasses
import datetime as dt
import json
import shlex
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path
from types import MappingProxyType
from typing import Any, Protocol

FEDERATION_PORT = 7337
NATS_LEAF_PORT = 7422
CHAOS_DROP_PORT = NATS_LEAF_PORT
LOCAL_BASE_URL = f"http://127.0.0.1:{FEDERATION_PORT}"
SECRETS_DIR = "/run/agentelegraph-secrets"
AGNES_WAKE_MARKER = "/var/lib/agentelegraph/agnes-woke"
BROKER_BBOLT_RELPATHS = (
    Path("var/lib/agentelegraph/broker.bbolt"),
    Path("var/lib/agentelegraph/.local/share/agentelegraph/broker.bbolt"),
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
class PollAttempt:
    succeeded: bool
    value: Any = None
    error: Exception | None = None


class NspawnMachineLike(Protocol):
    name: str
    state_dir: Path

    def succeed(self, *commands: str, timeout: dt.timedelta | None = None) -> str: ...
    def fail(self, *commands: str, timeout: dt.timedelta | None = None) -> str: ...
    def execute(self, command: str) -> tuple[int, str]: ...
    def wait_for_unit(
        self,
        unit: str,
        user: str | None = None,
        timeout: dt.timedelta = ...,
    ) -> None: ...
    def wait_for_file(
        self,
        filename: str,
        timeout: dt.timedelta = ...,
    ) -> None: ...
    def get_unit_property(
        self,
        unit: str,
        property: str,
        user: str | None = None,
    ) -> str: ...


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


def _parse_optional_json(body_text: str) -> Any:
    """Decode and freeze JSON text when non-empty and valid, else return None."""
    if not body_text.strip():
        return None
    try:
        return freeze_json(json.loads(body_text))
    except json.JSONDecodeError:
        return None


def parse_curl_output(raw_output: str) -> HttpResult:
    """Parse combined body + trailing status-code line from `build_curl_command`."""
    trimmed = raw_output.rstrip("\n")
    raw_body, sep, raw_status = trimmed.rpartition("\n")
    body_text, status_str = (raw_body, raw_status) if sep else ("", trimmed)
    return HttpResult(
        status=int(status_str.strip()),
        body_text=body_text,
        json_body=_parse_optional_json(body_text),
    )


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
    return f"CONNECT {connect_json}\r\n{lmsg_frame}PING\r\n".encode()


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


def is_bbolt_header(header_bytes: bytes) -> bool:
    """Return True when `header_bytes` carries bbolt's meta magic `0xED0CDAED` at offset 16."""
    return (
        len(header_bytes) >= 20
        and int.from_bytes(header_bytes[16:20], "little") == BBOLT_META_MAGIC
    )
