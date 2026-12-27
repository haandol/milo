#!/bin/sh
set -e

# VS Code copies the machine's ~/.gitconfig into the container. Its credential helpers name programs that exist
# only on the machine, so every Git call would print "not found"; VS Code answers credentials itself.
git config --global --get-regexp '^credential\..*helper$' 2>/dev/null |
    awk '{ print $1 }' | sort -u |
    while read -r key; do
        git config --global --unset-all "$key" || true
    done

# The mounted checkout belongs to the machine's user, which Git otherwise refuses as "dubious ownership".
workspace=$(pwd)
if ! git config --global --get-all safe.directory 2>/dev/null | grep -qxF "$workspace"; then
    git config --global --add safe.directory "$workspace"
fi
