#!/bin/sh
# Runs rustc for cargo while it builds the definition checker (scripts/definition-check.mjs). cargo distinguishes a
# crate by a value that, through its build script or macros, depends on the machine it is built on, and rustc orders
# what it generates by it. A crate of the module is distinguished by its name and version alone instead.
case " $* " in
*' --target wasm32-unknown-unknown '*) ;;
*) exec "$@" ;;
esac
count=$#
while [ "$count" -gt 0 ]; do
  argument=$1
  shift
  count=$((count - 1))
  case $argument in metadata=*) argument="metadata=$CARGO_PKG_NAME-$CARGO_PKG_VERSION" ;; esac
  set -- "$@" "$argument"
done
exec "$@"
