"""Public entrypoints for the multi-node NixOS systemd-nspawn federation chaos suite."""

from federation_chaos_lib.broker import provision_and_start_cluster
from federation_chaos_lib.models import NspawnMachineLike, RuntimeSecrets
from federation_chaos_lib.scenarios_delivery import (
    scenario_1_direct_send_reply_wake_and_ack,
    scenario_2_hard_partition_and_guaranteed_local_revoke,
    scenario_3_disjoint_sleep_windows_via_relay,
)
from federation_chaos_lib.scenarios_faults import (
    scenario_4_asymmetric_nft_drop_and_netem_dedup,
    scenario_5_sigkill_crash_idempotency,
    scenario_6_rogue_spoofing_and_policy_denial,
)

__all__ = (
    "NspawnMachineLike",
    "RuntimeSecrets",
    "provision_and_start_cluster",
    "scenario_1_direct_send_reply_wake_and_ack",
    "scenario_2_hard_partition_and_guaranteed_local_revoke",
    "scenario_3_disjoint_sleep_windows_via_relay",
    "scenario_4_asymmetric_nft_drop_and_netem_dedup",
    "scenario_5_sigkill_crash_idempotency",
    "scenario_6_rogue_spoofing_and_policy_denial",
)
