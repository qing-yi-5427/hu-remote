"""One-click, local-only Windows display recorder for a remote #6 reproduction."""
import argparse
from datetime import datetime
from pathlib import Path
import sys

from fullscreen_modes import capture, display_verdict, windows_reader


def describe(displays):
    def pixels(pair):
        return f"{pair[0]}×{pair[1]}"

    def rate(pair):
        n, d = pair
        return f"{n / d:.3f} Hz ({n}/{d})" if d else "未知"

    for name, screen in sorted(displays.items()):
        role = "主屏" if screen["primary"] else "副屏"
        yield (f"{role} {name}  桌面 {pixels(screen['pixels'])} {screen['hz']} Hz (GDI)"
               f"  DPI {screen['dpi']}  范围 {screen['bounds']}")
        for target in screen["signals"]:
            if not target["available"]:
                yield "  输出暂时不可用"
                continue
            yield (f"  CCD 源 {pixels(target['sourcePixels'])}  路径刷新率 {rate(target['pathHz'])}"
                   f"  活动信号 {pixels(target['pixels'])} {rate(target['hz'])}"
                   f"  旋转 {target['rotation']}  缩放 {target['scaling']}")


def record(out, samples):
    """Flush the baseline and each change immediately, even if the user exits early."""
    rows, last = [], None
    print("互 · Windows 显示记录 #6\n仅记录显示状态，时间从采样开始算起。", file=out)
    for row in samples:
        rows.append(row)
        state = row.get("displays"), row.get("error")
        if state == last:
            continue
        last = state
        print(f"\n第 {len(rows)} 次采样  +{row['elapsedMs']:.1f} ms", file=out)
        if state[0]:
            for line in describe(state[0]):
                print(line, file=out)
        else:
            print("读取显示状态失败，不能判定这一段。", file=out)
        out.flush()

    failures = display_verdict(rows, max_gap_ms=50)
    print(f"\n结束，共 {len(rows)} 次采样。", file=out)
    if failures:
        print("检测到显示变化或采样不完整。", *failures, sep="\n", file=out)
    else:
        print("采样期间未检测到显示模式变化。", file=out)
    print("记录不包含画面，无法判断黑屏或两次采样间的瞬态。", file=out)
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=65)
    parser.add_argument("--out", type=Path, help="a new local text file")
    args = parser.parse_args()
    if sys.platform != "win32" or not 5 <= args.seconds <= 300:
        parser.error("requires Windows and a duration between 5 and 300 seconds")
    destination = args.out or Path(sys.executable if getattr(sys, "frozen", False) else __file__).with_name(
        datetime.now().strftime("hu-display-%Y%m%d-%H%M%S.txt"))
    print("只读采集 Windows 显示模式，不截图、不访问远程连接、不上传。")
    print(f"请在 {args.seconds} 秒内到副屏反复全屏和退出。记录文件为 {destination.name}", flush=True)
    with destination.open("x", encoding="utf-8-sig") as out:
        record(out, capture(windows_reader(0), args.seconds, 10))
    print(f"已完成，请查看 {destination.name}。")


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError) as exc:
        print(f"无法完成显示采集。请解压到可写目录重试。\n{exc}", file=sys.stderr)
        if getattr(sys, "frozen", False) and sys.stdin.isatty():
            input("按回车结束。")
        sys.exit(1)
