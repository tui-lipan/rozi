#!/usr/bin/env python3
"""pace.py SOURCE MARKS PLAN OUT

Fits a recording to a fixed timeline. MARKS holds a `NAME EPOCH_SECONDS` line for every moment
`stage mark` noted; the first is the start of the clip and the last its end. PLAN gives the seconds
each stretch lasts in OUT, as `NAME=SECONDS`, keyed by the mark it starts at; 0 leaves it out.

A longer stretch plays faster and a shorter one holds its last frame, so a wait for an agent never
drags, and a clip and its desktop twin reach every mark at the same second.
"""
import subprocess
import sys

source, marks_file, plan, out = sys.argv[1:]
marks = [(name, float(at)) for name, at in (line.split() for line in open(marks_file, encoding="utf-8"))]
want = {name: float(seconds) for name, seconds in (item.split("=") for item in plan.split())}
names = [name for name, _ in marks[:-1]]
if names != list(want):
    sys.exit(f"pace.py: the plan covers {list(want)}, the recording has {names}")

length = float(subprocess.run(
    ["ffprobe", "-v", "error", "-i", source, "-show_entries", "format=duration", "-of", "csv=p=0"],
    check=True, capture_output=True, text=True).stdout)
# Recordings start a little before the first mark and stop right at the last one.
zero = marks[-1][1] - length

parts = []
for index, (name, start) in enumerate(marks[:-1]):
    end, seconds = marks[index + 1][1], want[name]
    if not seconds:
        print(f"{name}: left out")
        continue
    real = end - start
    part = len(parts)
    speed = max(1.0, real / seconds)
    print(f"{name}: {real:.1f}s -> {seconds:.1f}s, {speed:.1f}x")
    parts.append(
        f"[v{part}]trim={max(0, start - zero):.3f}:{end - zero:.3f},setpts=(PTS-STARTPTS)/{speed:.5f},"
        f"fps=60,tpad=stop_mode=clone:stop_duration={seconds},trim=duration={seconds},setpts=PTS-STARTPTS[p{part}]")
count = len(parts)
graph = (f"[0]fps=60,split={count}" + "".join(f"[v{i}]" for i in range(count)) + ";" + ";".join(parts)
         + ";" + "".join(f"[p{i}]" for i in range(count)) + f"concat=n={count}[out]")
subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-i", source, "-filter_complex", graph, "-map", "[out]",
                "-c:v", "libx264rgb", "-preset", "ultrafast", "-crf", "4", out], check=True)
