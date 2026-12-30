#!/bin/sh
# Builds the program that holds the agents and puts it where `bundle.conf.json` takes it from.
# Without it in the bundle the agents end with the app.
set -eu
cd "$(dirname "$0")/../.."
triple=$(rustc -vV | sed -n 's/^host: //p')
case $triple in *windows*) ext=.exe ;; *) ext= ;; esac
cargo build --release --locked -p octo-holder
mkdir -p target/bundled
cp "target/release/octo-holder$ext" "target/bundled/octo-holder-$triple$ext"
