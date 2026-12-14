#!/bin/sh
# Benchmark COMES vs Hermes. Argumenty idą prosto do bench.py (np. --repeat 5 --model ...).
set -e
cd "$(dirname "$0")"
exec python3 -I bench.py "$@"
