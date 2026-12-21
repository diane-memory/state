#!/bin/bash
# sample.sh PID N [THREADREGEX]: poor man's profiler: N stack samples, top frames of State's own code
P=$1; N=${2:-60}
for i in $(seq $N); do gdb -p $P -batch -ex "set print frame-arguments none" -ex "thread apply all -q bt 40" 2>/dev/null; echo "=== $i"; sleep 0.05; done; kill -CONT $P
