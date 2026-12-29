#!/usr/bin/env bash
# Runs the full local test suite before building and restarting the deployment stack.
# Usage: ./scripts/deploy.sh
set -euo pipefail

echo "==> Running pre-deploy checks & tests..."
./scripts/test.sh

echo "==> Tests passed. Building and starting containers..."
docker compose up -d --build
docker compose ps
