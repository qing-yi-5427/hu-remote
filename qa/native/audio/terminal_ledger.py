"""Verify worker-owned audio balances before teardown, without media data.

The historical authorized_audio count is dispatch to playback. Admission
also includes accepted units that never left the inbox or the local batch.
Only a successful, uninterrupted, muted single epoch can prove final PCM.
"""

FRAME = 480
MAX_FRAMES = 25
COUNTS = (
    "decoded", "decode_errors", "unavailable", "concealed",
    "device_starts", "errors", "rendered", "silent",
)


def integer(value):
    if type(value) is not int or not 0 <= value < (1 << 64):
        raise ValueError("invalid terminal count")
    return value


def counts(source, fields):
    if not isinstance(source, dict):
        raise ValueError("missing terminal counters")
    return {k: integer(source.get(k)) for k in fields}


def owner(source, *extra):
    data = counts(source, ("revision", "cancelled", "pending", *extra))
    if "generation" not in source or data["pending"] > MAX_FRAMES:
        raise ValueError("missing generation or impossible pending count")
    gen = source["generation"]
    if gen is not None and not integer(gen):
        raise ValueError("invalid terminal generation")
    return {**data, "generation": gen}


def clock_trim(data, played):
    """The device frame count and the PCM source count are independently measured."""
    if "trim" not in data:
        return None
    t = data["trim"]
    c = counts(t, ("extra", "integral", "active_frames", "phase", "peak_millihz", "rate_millihz"))
    # A discontinuity cancels a fractional position, never a whole frame.
    retired = integer(t.get("retired_phase", 0))
    relearns = integer(t.get("relearns", 0))
    if (type(t.get("stopped")) is not bool
            or not c["rate_millihz"] <= c["peak_millihz"] <= 1750
            or c["phase"] >= 48_000_000
            or retired > relearns * 47_999_999
            or c["integral"] != c["extra"] * 48_000_000 + c["phase"] + retired
            or c["active_frames"] > played
            or not 250 * c["active_frames"] <= c["integral"] <= c["peak_millihz"] * c["active_frames"]):
        raise ValueError("invalid application sample rate or accumulated phase")
    if c["active_frames"] and integer(t.get("minimum")) < 1584 + 57:
        raise ValueError("insufficient reserve during clock correction")
    return t


def inspect(summary, prefix):
    """Absence is a legacy log. A null or malformed new snapshot is not."""
    if "terminal" not in summary:
        return None
    t = summary["terminal"]
    if (summary.get("complete") is not True or not isinstance(t, dict)
            or integer(t.get("version")) != 1 or type(t.get("active")) is not bool):
        raise ValueError("missing or invalid audio terminal snapshot")
    admission = owner(t.get("admission"), "accepted", "rejected", "queue_drops")
    worker = owner(t.get("worker"), "dispatched")
    pcm = counts(t.get("pcm"), ("written", "played", "queued", "dropped", "cleared", "underflows"))
    totals = counts(t, COUNTS)
    pending = admission["pending"] + worker["pending"]
    cancelled = admission["cancelled"] + worker["cancelled"]
    dispatched = worker["dispatched"]
    if (dispatched != summary["authorized_audio"]
            or admission["accepted"] != dispatched + admission["queue_drops"] + cancelled + pending
            or dispatched != t["decoded"] + t["decode_errors"] + t["unavailable"]):
        raise ValueError("terminal packet counts do not balance")
    if (pcm["written"] != (t["decoded"] + t["concealed"]) * FRAME
            or pcm["written"] != pcm["played"] + pcm["queued"] + pcm["dropped"] + pcm["cleared"]
            or pcm["queued"] > FRAME * MAX_FRAMES):
        raise ValueError("terminal PCM counts do not balance")
    trim = clock_trim(t, summary["played"])
    inputs = summary["played"] + (trim["extra"] if trim else 0)
    if (t["rendered"] != summary["rendered"] or pcm["played"] != inputs
            or pcm["underflows"] != summary["underflows"]):
        raise ValueError("terminal submission counts disagree with the journal")
    if (worker["revision"] > admission["revision"]
            or (worker["revision"] == admission["revision"]
                and worker["generation"] != admission["generation"])):
        raise ValueError("impossible terminal epoch ordering")
    if worker["revision"] != admission["revision"] and worker["pending"]:
        raise ValueError("superseded batch cannot still be pending")

    reasons = []
    if (not summary["clocks"]["single_revision"] or worker["generation"] is None
            or worker["revision"] != admission["revision"] or not worker["revision"]
            or not prefix or any(r["revision"] != worker["revision"] for r in prefix)):
        reasons.append("epoch_changed")
    if pending:
        reasons.append("pending_at_close")
    if cancelled:
        reasons.append("cancelled_before_close")
    if admission["queue_drops"] or admission["rejected"]:
        reasons.append("dropped_or_rejected_input")
    if t["decode_errors"] or t["unavailable"] or t["concealed"]:
        reasons.append("incomplete_decode")
    if pcm["dropped"] or pcm["cleared"]:
        reasons.append("discarded_pcm")
    if (t["errors"] or not t["active"] or not summary["clocks"]["continuous"]
            or t["device_starts"] != 1 or summary["starts"] != 1
            or summary["triggers"] or summary["waits"] != summary["rescued"]):
        reasons.append("unverified_device_continuity")
    if trim and trim["stopped"]:
        reasons.append("trim_stopped")
    if trim and trim.get("relearns"):
        reasons.append("trim_interrupted")
    if t["silent"] != t["rendered"] or t["rendered"] < summary["played"]:
        reasons.append("not_a_verified_muted_release")
    return {
        "version": 1,
        "admission": admission,
        "worker": worker,
        "pcm": pcm,
        **({"trim": trim} if trim else {}),
        "active": t["active"],
        **totals,
        "pending_at_close": pending,
        "cancelled_before_close": cancelled,
        "unverified": reasons,
        "closed_muted_ledger": not reasons,
    }


def compare_snapshot(tail, row):
    """Check that an older snapshot can lead to the actual worker endpoint.

    Never treat a difference between snapshots as lost audio, or include
    that difference in the synchronous PCM proof.
    """
    if not tail or not tail["closed_muted_ledger"]:
        raise ValueError("missing or unverified terminal PCM ledger")
    a = row["audio"]
    if integer(row["video"]["gen"]) != tail["worker"]["generation"]:
        raise ValueError("window and terminal generation differ")
    accepted = tail["admission"]["accepted"] - integer(a["received"])
    decoded = tail["decoded"] - integer(a["decoded"])
    released = tail["rendered"] - integer(a["silent"])
    queued = tail["pcm"]["queued"] - integer(a["queue"])
    trim = clock_trim(a, integer(a["silent"]))
    if (trim is None) != ("trim" not in tail):
        raise ValueError("application clock changed")
    extra = tail["trim"]["extra"] - trim["extra"] if trim else 0
    if (not 0 <= accepted <= decoded or released < 0 or extra < 0
            or decoded * FRAME != released + extra + queued):
        raise ValueError("snapshot and terminal observations conflict")
    return {
        "window_pending_input": decoded - accepted,
        "after_window_accepted": accepted,
        "after_window_decoded": decoded,
        "after_window_released_pairs": released,
        "queue_change_pairs": queued,
        **({"after_window_trim_pairs": extra} if trim else {}),
        "same_pcm_ledger": decoded == released == queued == 0,
    }
