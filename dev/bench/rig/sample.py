#!/usr/bin/env python3
"""Once a second, what the rig's containers and the machine are doing.

    sample.py OUT.tsv LABEL:CONTAINER=CPUSET [LABEL:CONTAINER=CPUSET ...]

One line a second until SIGTERM: for each container (by Docker name; one that
does not exist yet is looked up again every second) its cgroup's CPU time and
memory, and the current frequency of the CPUs it is pinned to; the CPU
temperature (`k10temp`, `coretemp` or the hottest thermal zone); pages swapped
in and out since boot. Reads `/sys` and `/proc` only, and asks Docker only for
a container's id.
"""

from __future__ import annotations

import glob
import pathlib
import signal
import subprocess
import sys
import time


def cpus(spec: str) -> list[int]:
    found: list[int] = []
    for part in spec.split(","):
        first, _, last = part.partition("-")
        found += range(int(first), int(last or first) + 1)
    return found


def read(path: str) -> str | None:
    try:
        return pathlib.Path(path).read_text().strip()
    except OSError:
        return None


def cgroup(name: str) -> str | None:
    try:
        done = subprocess.run(
            ["docker", "inspect", "-f", "{{.Id}}", name], capture_output=True, text=True, timeout=5, check=False
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    ident = done.stdout.strip()
    if done.returncode or not ident:
        return None
    for path in (f"/sys/fs/cgroup/system.slice/docker-{ident}.scope", f"/sys/fs/cgroup/docker/{ident}"):
        if pathlib.Path(path, "cpu.stat").exists():
            return path
    return None


def cpu_usec(path: str) -> str:
    for line in (read(f"{path}/cpu.stat") or "").splitlines():
        if line.startswith("usage_usec "):
            return line.split()[1]
    return ""


def throttled_usec(path: str) -> str:
    for line in (read(f"{path}/cpu.stat") or "").splitlines():
        if line.startswith("throttled_usec "):
            return line.split()[1]
    return ""


def megahertz(pinned: list[int]) -> tuple[str, str]:
    found = []
    for cpu in pinned:
        text = read(f"/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_cur_freq")
        if text and text.isdigit():
            found.append(int(text) / 1000)
    if not found:
        return "", ""
    return f"{sum(found) / len(found):.0f}", f"{min(found):.0f}"


def temperature_files() -> list[str]:
    for wanted in ("k10temp", "coretemp", "zenpower"):
        for name in glob.glob("/sys/class/hwmon/hwmon*/name"):
            if read(name) == wanted:
                return sorted(glob.glob(name.removesuffix("name") + "temp*_input"))
    return sorted(glob.glob("/sys/class/thermal/thermal_zone*/temp"))


def temperature(files: list[str]) -> str:
    found = [int(text) / 1000 for text in map(read, files) if text and text.lstrip("-").isdigit()]
    return f"{max(found):.1f}" if found else ""


def swapped() -> tuple[str, str]:
    counts = dict(line.split() for line in (read("/proc/vmstat") or "").splitlines() if line.startswith("pswp"))
    return counts.get("pswpin", ""), counts.get("pswpout", "")


def main() -> int:
    out = pathlib.Path(sys.argv[1])
    watched = []
    for arg in sys.argv[2:]:
        named, _, spec = arg.partition("=")
        label, _, container = named.partition(":")
        watched.append((label, container or label, cpus(spec)))
    stopping = []
    signal.signal(signal.SIGTERM, lambda *_: stopping.append(True))
    signal.signal(signal.SIGINT, lambda *_: stopping.append(True))
    sensors = temperature_files()
    paths: dict[str, str | None] = {name: None for name, _, _ in watched}
    head = ["unix_seconds"]
    for name, _, _ in watched:
        head += [f"{name}:cpu_usec", f"{name}:throttled_usec", f"{name}:memory_bytes", f"{name}:mhz_mean", f"{name}:mhz_min"]
    head += ["temperature_c", "pswpin", "pswpout"]
    with out.open("w") as file:
        file.write("\t".join(head) + "\n")
        due = time.monotonic()
        while not stopping:
            row = [f"{time.time():.3f}"]
            for name, container, pinned in watched:
                path = paths[name]
                if path is None or not pathlib.Path(path, "cpu.stat").exists():
                    path = paths[name] = cgroup(container)
                mean, least = megahertz(pinned)
                if path is None:
                    row += ["", "", "", mean, least]
                else:
                    row += [cpu_usec(path), throttled_usec(path), read(f"{path}/memory.current") or "", mean, least]
            row += [temperature(sensors), *swapped()]
            file.write("\t".join(row) + "\n")
            file.flush()
            due += 1.0
            time.sleep(max(0.0, due - time.monotonic()))
    return 0


if __name__ == "__main__":
    sys.exit(main())
