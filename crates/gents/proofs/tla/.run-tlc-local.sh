#!/usr/bin/env bash
# Runs TLC directly with the locally pinned jar and JDK.
set -euo pipefail
cd /Users/islam/dev/sourcenetwork/gents-agent-workers-release-on-wait/crates/gents/proofs/tla
JAVA=/opt/homebrew/opt/openjdk@21/libexec/openjdk.jdk/Contents/Home/bin/java
JAR="$HOME/.cache/gents-tla/tla2tools-1.7.4.jar"
HEAP="${HEAP:-4g}"
mkdir -p .scratch/states
exec "$JAVA" "-Xmx$HEAP" -Xss16m -XX:+UseParallelGC \
  -Djava.io.tmpdir="$PWD/.scratch" \
  -DTLA-Library="$PWD/generated" -cp "$JAR" tlc2.TLC \
  -workers 1 -fp 1 -metadir .scratch/states "$@"
