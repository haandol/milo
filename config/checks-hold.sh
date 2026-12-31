#!/bin/sh
# What the check container runs while the checks run in it (compose.checks.yaml). What cargo compiles stays in the cache
# volume for the next run (scripts/checks-target.mjs), but only one run at a time may use it: every run builds the same
# paths, so of two at once one would test what the other compiled. The lock ends with the container; a run that finds
# it taken compiles into a directory of its own, which goes with its container.
set -eu
mkdir -p /cache/target
exec 9>/cache/target.lock
if flock --nonblock 9; then ln -s /cache/target /work/target; else mkdir /work/target; fi
exec sleep infinity
