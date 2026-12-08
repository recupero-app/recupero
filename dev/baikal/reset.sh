#!/bin/sh
# Resets the Baïkal mock to its seeded state: removes the container and its
# volumes, then starts it again and waits until it is healthy.
set -eu
cd "$(dirname "$0")"
docker compose down --volumes --remove-orphans
docker compose up --detach --wait
