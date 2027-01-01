"""Thin I/O shell for host netns fault injection, bounded polling, and NATS probes."""

import contextlib
import functools
import itertools
import socket
import subprocess
import time
from collections.abc import Callable, Generator
from typing import Any

from federation_chaos_lib.models import (
    FEDERATION_PORT,
    NFT_ASYM_TABLE,
    PollAttempt,
    build_nats_leaf_wire,
    build_nft_asymmetric_drop_script,
)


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


def _keep_latest_attempt(_previous: PollAttempt, current: PollAttempt) -> PollAttempt:
    """Reducer step retaining the most recent poll attempt."""
    return current


def wait_for(
    description: str,
    predicate: Callable[[], Any],
    timeout_seconds: float = 30.0,
    interval_seconds: float = 0.25,
) -> Any:
    """Poll `predicate()` until it returns a truthy value or raise AssertionError."""
    deadline = time.monotonic() + timeout_seconds
    final_attempt = functools.reduce(
        _keep_latest_attempt,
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


def _recv_nats_chunk(sock: socket.socket) -> str | None:
    """Read one decoded TCP chunk from `sock`, returning None on EOF or timeout."""
    try:
        data = sock.recv(4096)
    except TimeoutError:
        return None
    return data.decode("utf-8", "replace") if data else None


def _append_nats_chunk(
    previous: tuple[str, str], current: tuple[str, str]
) -> tuple[str, str]:
    """Advance `(latest_chunk, accumulated_reply)` with the next decoded TCP chunk."""
    return (current[0], previous[1] + current[0])


def _iter_nats_response_chunks(sock: socket.socket) -> Generator[str, None, None]:
    """Yield decoded TCP chunks from a NATS LeafNode socket until EOF, timeout, or terminal frame."""
    raw_chunks = iter(functools.partial(_recv_nats_chunk, sock), None)
    for chunk, accumulated in itertools.accumulate(
        ((chunk, chunk) for chunk in raw_chunks),
        _append_nats_chunk,
    ):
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
