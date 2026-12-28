"""Render audited high-rate captures without merging latency distributions."""

import math


def fmt(value, precision=2):
    return f"{value:.{precision}f}" if type(value) in (int, float) and math.isfinite(value) else "—"


def triple(data):
    if not data:
        return "—"
    return " / ".join(fmt(data.get(k)) for k in ("p50", "p95", "p99"))


def table(headers, rows):
    def row(values):
        values = [str(cell).replace("|", "／").replace("\n", " ") for cell in values]
        if len(values) != len(headers):
            raise ValueError("unequal table columns")
        return "| " + " | ".join(values) + " |"

    return [row(headers), row(["---"] + ["---:"] * (len(headers) - 1)), *map(row, rows), ""]


def run_id(index, run):
    return f"{index} " + {"native": "B", "reference": "A"}.get(run["build"], "?")


def render(groups):
    status, timing, pacing, resources, clicks = [], [], [], [], []
    for name, group in groups.items():
        ids = group["ids"]
        if len(ids) != 4:
            raise ValueError("expected four runs per group")
        errors = group["errors"]
        status.append([name, f"{ids[0]}–{ids[-1]}", "、".join(errors) if errors else "通过"])
        for index, run in zip(ids, group["runs"], strict=True):
            label = run_id(index, run)
            if attempts := run.get("unmatched_offers"):
                timing.append([label, f"—/{run['sent']}", "—", "—", f"协商 {attempts} 次", "—"])
                pacing.append([label, "—", run["acks"], "—", "—", "—", "—", "—"])
                continue
            all_frames = run["all"]
            timing.append(
                [
                    label,
                    f"{run['unique']}/{run['sent']}",
                    fmt(run["missing_pct"], 3),
                    fmt(run["launch_to_submit_ms"], 1),
                    triple(all_frames["interval_ms"]),
                    triple(all_frames["sent_to_submit_ms"]),
                ]
            )
            pacing.append(
                [
                    label,
                    fmt(run["actual_send_hz"]),
                    run["acks"],
                    run["repeated"],
                    run["source_gaps_over_two_periods"],
                    all_frames["submit_gaps_over_two_periods"],
                    all_frames.get("submitted_before_send", "—"),
                    all_frames.get("submitted_during_send", "—"),
                ]
            )
            if c := run.get("clicks"):
                # A missed input shifts ordinal pairing for every following
                # response. Preserve raw counts, but suppress those percentiles.
                complete = all(
                    c.get(k, c["matched"]) == c["requested"]
                    for k in ("posted", "pressed", "released", "matched")
                )
                spans = (c.get("intervals_ms") or {}) if complete else {}
                clicks.append(
                    [
                        label,
                        f"{c['matched']}/{c['requested']}",
                        triple(spans.get("posted_to_peer")),
                        triple(spans.get("peer_to_latch")),
                        triple(spans.get("posted_to_submit")),
                    ]
                )

        if errors:
            continue
        means = group["resource_means"]
        for build, suffix in (("reference", "A"), ("native", "B")):
            resources.append(
                [
                    f"{name} {suffix}",
                    fmt(means["cpu_cores"][build], 3),
                    fmt(means["gpu_3D_pct"][build]),
                    fmt(means["gpu_VideoDecode_pct"][build]),
                    *[
                        fmt(means[key][build], 1)
                        for key in ("working_set_mib", "private_mib", "vram_mib", "shared_mib")
                    ],
                    fmt(means["host_cpu_pct"][build], 1),
                    fmt(means["background_gpu_3D_pct"][build]),
                ]
            )

    return "\n".join(
        [
            "# Windows 4K 原生与参考版回环对照",
            "",
            (
                "A 为 v0.3.5 源码加提交计时，B 为原生 QA。每组按 A、B、B、A 运行。"
                "每轮 12 秒，3840×2160、四条带、独立资源采样。AVC 使用 H.264，HEVC 使用 P3 4:4:4。"
                "用例名末尾是每秒输入帧数，click 表示 AVC 合成点击。"
            ),
            "",
            "## 结构检查",
            "",
            "只核对记录是否可比较。存在错误的组保留逐轮结果，不汇总资源，不得据此判断性能。",
            "",
            *table(["用例", "轮次", "检查结果"], status),
            "## 每轮提交",
            "",
            (
                "时延单位为毫秒。三项依次为 P50 / P95 / P99，包含启动阶段。"
                "使用各源帧第一次完整的 DXGI 提交。未提交率按不同源帧计，无法据此判断物理屏幕丢帧率。"
                "末包时间从发送返回开始计算。负值和调用区间内的提交均保留为异常。"
            ),
            "",
            *table(
                ["轮次", "完整 / 输入", "未提交 %", "启动到首帧", "提交间隔", "末包到提交"], timing
            ),
            "## 合成点击",
            "",
            (
                "投递为私有桌面窗口消息。对端实际收到按下后，下一帧选择相应的画面标记。"
                "表中均为毫秒，依次为 P50 / P95 / P99。全程时间从消息投递算到响应帧首次提交，未计实体输入设备和面板扫描。"
            ),
            "",
            *table(["轮次", "匹配 / 请求", "投递到对端", "对端到选帧", "投递到提交"], clicks),
            "## 资源",
            "",
            (
                "每轮剔除媒体首秒，同一程序的两轮均值等权。CPU 按逻辑核折算，"
                "解码和 3D 为进程树对应引擎占用。工作集、私有内存、专用和共享显存的单位为 MiB。"
                "后两列提供整机 CPU 和背景 3D 负载。"
            ),
            "",
            *table(
                [
                    "用例",
                    "CPU 核",
                    "3D %",
                    "解码 %",
                    "工作集",
                    "私有",
                    "专用",
                    "共享",
                    "整机 CPU %",
                    "背景 3D %",
                ],
                resources,
            ),
            "## 节奏与计时异常",
            "",
            (
                "重复为同一完整条带组的额外提交。发送和提交长间隔分别统计超过两个源帧周期的次数。"
                "提前和重叠分别统计早于末包发送调用、落在该调用时间区间内的提交。"
            ),
            "",
            *table(
                ["轮次", "发送 Hz", "视频 ACK", "重复", "发送长间隔", "提交长间隔", "提前", "重叠"],
                pacing,
            ),
        ]
    )
